//! Offline metadata. A disc never gets to choose a host path or network address.
use crate::{bd, vfs::DiscFs};
use eframe::egui;
use image::{ImageFormat, ImageReader};
use std::{io::Cursor, sync::Arc};

#[derive(Clone)]
pub struct Cover {
    pub bytes: Vec<u8>,
    pub mime: &'static str,
    pub name: &'static str,
    pub preview: egui::ColorImage,
}

const MAX_IMAGE: u64 = 8 << 20;
fn decode(bytes: Vec<u8>) -> Option<Cover> {
    if bytes.len() as u64 > MAX_IMAGE {
        return None;
    }
    let format = image::guess_format(&bytes).ok()?;
    let (mime, name) = match format {
        ImageFormat::Jpeg => ("image/jpeg", "cover.jpg"),
        ImageFormat::Png => ("image/png", "cover.png"),
        _ => return None,
    };
    let mut reader = ImageReader::with_format(Cursor::new(&bytes), format);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    limits.max_alloc = Some(64 << 20);
    reader.limits(limits);
    let picture = reader.decode().ok()?.thumbnail(480, 300).to_rgba8();
    let preview = egui::ColorImage::from_rgba_unmultiplied(
        [picture.width() as usize, picture.height() as usize],
        &picture,
    );
    Some(Cover {
        bytes,
        mime,
        name,
        preview,
    })
}

pub(crate) fn clean(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .filter(|c| !c.is_control() && !matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'))
        .take(100)
        .collect()
}

fn metadata(xml: &str) -> Option<(String, Vec<String>)> {
    let doc = roxmltree::Document::parse_with_options(
        xml,
        roxmltree::ParsingOptions {
            nodes_limit: 6000,
            ..Default::default()
        },
    )
    .ok()?;
    let title = doc
        .descendants()
        .find(|n| {
            n.tag_name().name() == "name"
                && n.parent().is_some_and(|p| p.tag_name().name() == "title")
        })
        .and_then(|n| n.text())
        .map(clean)
        .unwrap_or_default();
    let mut art: Vec<_> = doc
        .descendants()
        .filter(|n| n.tag_name().name() == "thumbnail")
        .filter_map(|n| {
            let href = n.attribute("href")?;
            let file = href.strip_prefix("./").unwrap_or(href);
            if !safe_image(file) {
                return None;
            }
            let width = n
                .attribute("size")
                .and_then(|v| v.split('x').next()?.parse::<u32>().ok())
                .unwrap_or(0);
            Some((width, file.to_string()))
        })
        .take(16)
        .collect();
    art.sort_by_key(|(w, _)| std::cmp::Reverse(*w));
    Some((title, art.into_iter().map(|(_, f)| f).collect()))
}

fn safe_image(name: &str) -> bool {
    !name.contains(['/', '\\', ':'])
        && name.len() <= 255
        && !name.chars().any(char::is_control)
        && ["jpg", "jpeg", "png"].iter().any(|ext| {
            name.rsplit_once('.')
                .is_some_and(|(_, e)| e.eq_ignore_ascii_case(ext))
        })
}

pub fn read(fs: &dyn DiscFs, root: &str, lang: &str) -> (String, Option<Arc<Cover>>, bool) {
    let dir = if root.is_empty() {
        "META/DL".into()
    } else {
        format!("{root}/META/DL")
    };
    let mut files = fs.list(&dir).unwrap_or_default();
    files.retain(|e| !e.is_dir && !e.name.contains(['/', '\\', ':']));
    let pref = format!("bdmt_{lang}.xml");
    files.sort_by_key(|e| {
        if e.name.eq_ignore_ascii_case(&pref) {
            0
        } else if e.name.eq_ignore_ascii_case("bdmt_eng.xml") {
            1
        } else {
            2
        }
    });
    let mut title = String::new();
    let mut images = Vec::new();
    for entry in files
        .iter()
        .filter(|e| {
            e.name.to_ascii_lowercase().starts_with("bdmt_")
                && e.name.to_ascii_lowercase().ends_with(".xml")
                && e.size <= 262144
        })
        .take(8)
    {
        let Ok(xml) = fs.read_all(&format!("{dir}/{}", entry.name), 262144) else {
            continue;
        };
        let Some((t, art)) = std::str::from_utf8(&xml).ok().and_then(metadata) else {
            continue;
        };
        if title.is_empty() {
            title = t;
        }
        images.extend(art);
        if !title.is_empty() && !images.is_empty() {
            break;
        }
    }
    files.sort_by_key(|e| std::cmp::Reverse(e.size));
    images.extend(
        files
            .iter()
            .filter(|e| safe_image(&e.name) && e.size <= MAX_IMAGE)
            .map(|e| e.name.clone()),
    );
    let cover = images.iter().take(6).find_map(|name| {
        let entry = files
            .iter()
            .find(|e| e.name.eq_ignore_ascii_case(name) && e.size <= MAX_IMAGE)?;
        decode(
            fs.read_all(&format!("{dir}/{}", entry.name), MAX_IMAGE + 1)
                .ok()?,
        )
        .map(Arc::new)
    });
    let embedded = !title.is_empty();
    if !embedded {
        title = clean(&fs.label().replace('_', " "));
    }
    (title, cover, embedded)
}

pub fn rename(titles: &mut [bd::Title], movie: &str, pattern: &str) {
    let plan = crate::episodes::Plan::detect(movie, titles);
    rename_with_plan(titles, movie, pattern, plan.as_ref());
}

pub fn rename_with_plan(
    titles: &mut [bd::Title],
    movie: &str,
    pattern: &str,
    plan: Option<&crate::episodes::Plan>,
) {
    let mut episodes = vec![None; titles.len()];
    if let Some(plan) = plan {
        for (n, &i) in plan.order.iter().enumerate() {
            episodes[i] = Some(plan.name(n));
        }
    }
    let feature = if plan.is_none() {
        bd::main_title(titles)
    } else {
        None
    };
    let mut extra = 0;
    for (pos, t) in titles.iter_mut().enumerate() {
        let standard = pattern == crate::settings::DEFAULT_NAME_TEMPLATE && !movie.is_empty();
        let suggested = if let Some(name) = episodes[pos].take().filter(|_| standard) {
            name
        } else if standard && Some(pos) != feature {
            extra += 1;
            format!("{movie} - Extra {extra:02}")
        } else {
            movie.to_string()
        };
        if standard {
            t.name.clone_from(&suggested);
        }
        t.file_name = bd::file_name_from_template(
            if standard { "{NAME1}" } else { pattern },
            &suggested,
            t.index,
            &t.source,
        );
        let stem = t
            .file_name
            .split('.')
            .next()
            .unwrap_or_default()
            .trim()
            .to_ascii_uppercase();
        if matches!(
            stem.as_str(),
            "CON" | "PRN" | "NUL" | "AUX" | "CONIN$" | "CONOUT$"
        ) || stem.starts_with("COM") && stem.len() == 4
            || stem.starts_with("LPT") && stem.len() == 4
        {
            t.file_name.insert(0, '_');
        }
    }
    bd::name_titles(titles);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn feature_ranking_uses_distinct_video_without_hiding_extras() {
        use crate::codecs::{Codec, Kind};
        let playlist = |index, seconds, bytes, parts| bd::Title {
            index,
            duration: seconds * bd::TICKS_45K,
            size: bytes,
            source: format!("{index:05}.mpls"),
            items: vec![
                bd::PlayItem {
                    path: "clip.m2ts".into(),
                    in_time: Some(0),
                    out_time: Some(45000),
                    size: bytes
                };
                parts
            ],
            tracks: vec![bd::Track {
                pid: 4113,
                codec: Codec::Hevc,
                kind: Kind::Video,
                lang: String::new(),
                format: 0,
                rate: 0,
                selected: false,
                weight: 0,
                detail: None,
            }],
            selected: true,
            menu_episode: None,
            angles: 1,
            chapters: vec![],
            name: String::new(),
            file_name: String::new(),
        };
        assert_eq!(bd::main_title(&[]), None);
        let mut pair = [
            playlist(0, 9732u64, 473_954_304, 252),
            playlist(1, 8870u64, 90_785_230_848, 1),
        ];
        rename(&mut pair, "Film", crate::settings::DEFAULT_NAME_TEMPLATE);
        assert_eq!(pair[1].file_name, "Film.mkv");
        assert_eq!(pair[0].file_name, "Film - Extra 01.mkv");
        assert!(pair.iter().all(|t| t.selected));
        pair.swap(0, 1);
        pair[0].selected = false;
        assert_eq!(bd::main_title(&pair), Some(0));
        // A real seamless-branching feature can have hundreds of parts.
        pair[1].size = 70_000_000_000;
        assert_eq!(bd::main_title(&pair), Some(1));
        pair[1].tracks.clear();
        assert_eq!(bd::main_title(&pair), Some(0));
        pair[1] = pair[0].clone();
        assert_eq!(bd::main_title(&pair), Some(0));
        pair[1].duration += 1;
        pair[1].size = 0;
        assert_eq!(bd::main_title(&pair), Some(1));
    }

    #[test]
    fn automatic_labels_and_custom_patterns() {
        let title = |index, duration| bd::Title {
            index,
            duration,
            menu_episode: None,
            angles: 1,
            source: format!("{index:05}.mpls"),
            items: vec![],
            chapters: vec![],
            size: 0,
            tracks: vec![],
            selected: true,
            name: "Film".into(),
            file_name: String::new(),
        };
        let mut titles = [title(0, 4000), title(1, 90), title(2, 95)];
        rename(&mut titles, "Film", crate::settings::DEFAULT_NAME_TEMPLATE);
        assert_eq!(titles[0].file_name, "Film.mkv");
        assert_eq!(titles[1].file_name, "Film - Extra 01.mkv");
        assert_eq!(titles[2].name, "Film - Extra 02");
        rename(&mut titles, "Film", "{SN}");
        assert_eq!(titles[0].file_name, "00000.mkv");
        rename(&mut titles, "CON", crate::settings::DEFAULT_NAME_TEMPLATE);
        assert_eq!(titles[0].file_name, "_CON.mkv");
    }

    #[test]
    fn output_plan_resolves_collisions_after_cleaning_selected_titles() {
        let title = |index, name: &str, selected| bd::Title {
            index,
            duration: 1,
            menu_episode: None,
            angles: 1,
            source: String::new(),
            items: vec![],
            chapters: vec![],
            size: 0,
            tracks: vec![],
            selected,
            name: String::new(),
            file_name: name.into(),
        };
        let titles = [
            title(0, "A_B", false),
            title(1, "A/B.mkv", true),
            title(2, "a:b", true),
            title(3, "A_B_t02.mkv", true),
        ];
        assert_eq!(
            crate::rip::output_names(&titles),
            ["A_B.mkv", "a_b_t02.mkv", "A_B_t02_t03.mkv"]
        );
    }

    #[test]
    fn title_and_largest_safe_cover() {
        let (name,art)=metadata(r#"<disc><title><name> One &amp; Two </name></title><thumbnail href="./s.jpg" size="120x90"/><thumbnail href="../bad.jpg" size="5000x2"/><thumbnail href="big.jpg" size="640x360"/></disc>"#).unwrap();
        assert_eq!(name, "One & Two");
        assert_eq!(art, ["big.jpg", "s.jpg"]);
        assert!(decode(vec![0; 24]).is_none());
        assert!(metadata("<!DOCTYPE test><test/>").is_none());
    }
}
