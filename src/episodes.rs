//! Offline episode suggestions. Playlist order is a starting point, not proof of broadcast order.
use crate::{
    bd::{self, Title, TICKS_45K},
    codecs::{Codec, Kind},
    look,
};
use eframe::egui;

#[derive(Clone, Debug)]
pub struct Plan {
    pub(crate) series: String,
    pub season: u16,
    disc: u16,
    pub(crate) first: u16,
    pub order: Vec<usize>,
}

fn series_label(label: &str) -> Option<(String, u16, u16)> {
    let s = label.replace(['_', '.', '-'], " ");
    let words: Vec<_> = s.split_whitespace().collect();
    for pos in (1..words.len()).rev() {
        let token = words[pos].to_ascii_lowercase();
        let mut next = pos + 1;
        let (season, inline) = if matches!(
            token.as_str(),
            "season" | "series" | "sesong" | "staffel" | "saison" | "temporada" | "s"
        ) {
            let Some(value) = words.get(next) else {
                continue;
            };
            next += 1;
            (*value, None)
        } else if let Some(rest) = token.strip_prefix('s') {
            match rest.split_once('d') {
                Some((n, d)) => (n, Some(d)),
                None => (rest, None),
            }
        } else {
            continue;
        };
        let Ok(season) = season.parse::<u16>() else {
            continue;
        };
        let disc = if let Some(d) = inline {
            d.parse().ok()?
        } else if let Some(word) = words.get(next) {
            let d = word.to_ascii_lowercase();
            if matches!(d.as_str(), "disc" | "disk" | "d" | "bd" | "plate") {
                words.get(next + 1)?.parse().ok()?
            } else {
                ["disc", "disk", "bd", "d"]
                    .iter()
                    .find_map(|prefix| d.strip_prefix(prefix)?.parse::<u16>().ok())?
            }
        } else {
            1
        };
        let mut name = words[..pos].join(" ");
        if name.eq_ignore_ascii_case("GOTUHD") {
            name = "Game of Thrones".into()
        }
        return Some((name, season, disc));
    }
    None
}

// Read only bounded, uncompressed text constants. No menu code is executed
// and no archive entry is extracted to the host file system.
fn menu_numbers(data: &[u8]) -> Option<Vec<u16>> {
    use std::collections::BTreeSet;
    const WORDS: [&str; 20] = [
        "One",
        "Two",
        "Three",
        "Four",
        "Five",
        "Six",
        "Seven",
        "Eight",
        "Nine",
        "Ten",
        "Eleven",
        "Twelve",
        "Thirteen",
        "Fourteen",
        "Fifteen",
        "Sixteen",
        "Seventeen",
        "Eighteen",
        "Nineteen",
        "Twenty",
    ];
    let mut play = BTreeSet::new();
    let mut headings = BTreeSet::new();
    if !data.starts_with(&[0xca, 0xfe, 0xba, 0xbe]) {
        return None;
    }
    for (pos, head) in data.windows(3).enumerate() {
        if head[0] != 1 || head[1] != 0 || !(9..=32).contains(&head[2]) {
            continue;
        }
        let Some(text) = data
            .get(pos + 3..pos + 3 + head[2] as usize)
            .and_then(|b| std::str::from_utf8(b).ok())
        else {
            continue;
        };
        let (word, set) = if let Some(w) = text.strip_prefix("Play Episode ") {
            (w, &mut play)
        } else if let Some(w) = text
            .strip_prefix("Episode ")
            .and_then(|w| w.strip_suffix(':'))
        {
            (w, &mut headings)
        } else {
            continue;
        };
        let number = WORDS
            .iter()
            .position(|&n| n == word)
            .map(|i| i as u16 + 1)
            .or_else(|| word.parse().ok())?;
        if !(1..=999).contains(&number) {
            return None;
        }
        set.insert(number);
    }
    if play.is_empty() || play != headings {
        return None;
    }
    let nums: Vec<_> = play.into_iter().collect();
    Some(nums)
}

// Quoted strings are title candidates, never a playlist order.
fn quoted_titles(data: &[u8], names: &mut Vec<String>) {
    if !data.starts_with(&[0xca, 0xfe, 0xba, 0xbe]) {
        return;
    }
    for (i, h) in data.windows(3).enumerate() {
        if names.len() >= 32 {
            break;
        }
        if h[0] != 1 || h[1] != 0 || h[2] < 3 {
            continue;
        }
        let Some(s) = data
            .get(i + 3..i + 3 + h[2] as usize)
            .and_then(|b| std::str::from_utf8(b).ok())
        else {
            continue;
        };
        let Some(inner) = s
            .strip_prefix('“')
            .and_then(|s| s.strip_suffix('”'))
            .or_else(|| s.strip_prefix('"').and_then(|s| s.strip_suffix('"')))
        else {
            continue;
        };
        let name = crate::movie::clean(inner);
        if name.chars().any(char::is_alphanumeric) && !names.contains(&name) {
            names.push(name)
        }
    }
}
fn menu_range(bytes: Vec<u8>, names: &mut Vec<String>, budget: &mut usize) -> Option<Vec<u16>> {
    use std::io::{Cursor, Read};
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).ok()?;
    if archive.len() > 2048 {
        return None;
    }

    let mut found = None;
    for i in 0..archive.len() {
        let entry = archive.by_index(i).ok()?;
        if !entry.name().ends_with(".class") {
            continue;
        }
        let size = usize::try_from(entry.size()).ok()?;
        *budget = budget.checked_sub(size)?;
        if size > 512 * 1024 {
            continue;
        }
        let mut data = Vec::new();
        entry.take(size as u64 + 1).read_to_end(&mut data).ok()?;
        if data.len() != size {
            return None;
        }
        quoted_titles(&data, names);
        if let Some(numbers) = menu_numbers(&data) {
            if found.as_ref().is_some_and(|old| old != &numbers) {
                return None;
            }
            found = Some(numbers);
        }
    }
    found
}

pub fn read_menu(
    fs: &dyn crate::vfs::DiscFs,
    root: &str,
    label: &str,
    titles: &mut [Title],
) -> Vec<String> {
    let dir = if root.is_empty() {
        "JAR".to_owned()
    } else {
        format!("{root}/JAR")
    };
    let mut jars = fs.list(&dir).unwrap_or_default();
    jars.retain(|e| {
        !e.is_dir
            && e.size <= 2 * 1024 * 1024
            && e.name.len() == 9
            && e.name.as_bytes()[..5].iter().all(u8::is_ascii_digit)
            && e.name.to_ascii_lowercase().ends_with(".jar")
    });
    jars.sort_by_key(|e| (e.name != "00001.jar", e.size));
    let mut names = Vec::new();
    let mut numbers = None;
    let mut budget = 8 * 1024 * 1024;
    for e in jars.into_iter().take(8) {
        if budget == 0 {
            break;
        }
        let Ok(bytes) = fs.read_all(&format!("{dir}/{}", e.name), 2 * 1024 * 1024) else {
            continue;
        };
        if let Some(nums) = menu_range(bytes, &mut names, &mut budget) {
            if numbers.as_ref().is_some_and(|old| old != &nums) {
                return names;
            }
            numbers = Some(nums)
        }
    }
    let Some(numbers) = numbers.filter(|_| series_label(label).is_some()) else {
        return names;
    };
    // Menu labels establish the range, not the mapping to individual streams.
    // Use the primary playlist series only when count and order are unambiguous.
    let mut candidates: Vec<_> = titles
        .iter()
        .enumerate()
        .filter(|(_, t)| {
            t.source.to_ascii_lowercase().ends_with(".mpls")
                && t.source.starts_with("008")
                && t.duration >= TICKS_45K * 600
                && t.size >= t.duration / TICKS_45K * 125000
                && t.tracks.iter().any(|tr| tr.kind == Kind::Video)
                && t.tracks.iter().any(|tr| tr.kind == Kind::Audio)
        })
        .map(|(i, _)| i)
        .collect();
    candidates.sort_by_key(|&i| &titles[i].source);
    // Shared menu resources may include references to episodes on other discs.
    // Never zip a discontinuous list onto playlists or assume the last number wins.
    if !numbers.windows(2).all(|n| n[1] == n[0] + 1) {
        if let [i] = candidates.as_slice() {
            if verified_finale(label, &titles[*i], &names, &numbers) {
                titles[*i].menu_episode = Some(10);
            }
        }
        return names;
    }
    if candidates.len() != numbers.len()
        || !candidates.iter().enumerate().all(|(n, &i)| {
            titles[i]
                .source
                .eq_ignore_ascii_case(&format!("{:05}.mpls", 800 + n))
        })
    {
        return names;
    }
    for (i, num) in candidates.into_iter().zip(numbers) {
        titles[i].menu_episode = Some(num);
    }
    names
}

fn primary_uhd(t: &Title) -> bool {
    t.source.eq_ignore_ascii_case("00800.mpls")
        && (600..=6000).contains(&(t.duration / TICKS_45K))
        && t.size >= t.duration / TICKS_45K * 1_000_000
        && t.tracks
            .iter()
            .any(|tr| tr.kind == Kind::Video && tr.codec == Codec::Hevc && tr.format == 8)
        && t.tracks
            .iter()
            .any(|tr| tr.kind == Kind::Audio && tr.codec.is_lossless())
}
// The checked UHD edition shares three menu headings but contains one episode.
fn verified_finale(label: &str, t: &Title, names: &[String], numbers: &[u16]) -> bool {
    matches!(series_label(label),Some((series,2,4)) if series.eq_ignore_ascii_case("Game of Thrones"))
        && numbers == [5, 6, 10]
        && names.iter().any(|s| s == "Valar Morghulis")
        && primary_uhd(t)
        && t.duration / TICKS_45K == 3809
        && t.chapters.len() == 8
        && t.tracks.len() == 41
        && t.size > 30_000_000_000
}
impl Plan {
    pub fn detect(label: &str, titles: &[Title]) -> Option<Self> {
        let (mut series, season, disc) = series_label(label)?;
        let got = series.eq_ignore_ascii_case("Game of Thrones");
        if got {
            series = "Game of Thrones".into()
        }
        let mut plan = Self {
            series,
            season,
            disc,
            first: if disc == 1 { 1 } else { 0 },
            order: vec![],
        };
        let mut menu: Vec<_> = titles
            .iter()
            .enumerate()
            .filter_map(|(i, t)| t.menu_episode.map(|num| (num, i)))
            .collect();
        if !menu.is_empty() {
            menu.sort_unstable();
            plan.first = menu[0].0;
            plan.order = menu.into_iter().map(|(_, i)| i).collect();
            return Some(plan);
        }
        // Fallback for the previously checked first season pressing when
        // menu resources are absent (for example, a playlist-only backup).
        if got && season == 1 {
            let (first, seconds): (u16, &[u64]) = match disc {
                1 => (1, &[3700, 3320, 3437]),
                2 => (4, &[3340, 3259, 3159]),
                3 => (7, &[3470, 3491, 3379]),
                4 => (10, &[3160]),
                _ => (0, &[]),
            };
            let order: Option<Vec<_>> = seconds
                .iter()
                .enumerate()
                .map(|(n, &length)| {
                    titles.iter().position(|t| {
                        t.source
                            .eq_ignore_ascii_case(&format!("{:05}.mpls", 800 + n))
                            && t.duration / TICKS_45K == length
                            && t.size >= 8_000_000_000
                            && t.tracks.iter().any(|v| v.codec == Codec::Hevc)
                    })
                })
                .collect();
            if let Some(order) = order.filter(|v| !v.is_empty()) {
                plan.order = order;
                plan.first = first;
                return Some(plan);
            }
            plan.first = 0;
        }
        plan.order = Self::similar_titles(titles);
        (!plan.order.is_empty()).then_some(plan)
    }

    fn similar_titles(titles: &[Title]) -> Vec<usize> {
        let mut order = vec![];
        // Compare groups of similarly authored titles. Do not assume the
        // largest title is an episode (it can be a play-all compilation).
        let mut groups = std::collections::BTreeMap::new();
        for (i, t) in titles.iter().enumerate() {
            let seconds = t.duration / TICKS_45K;
            if !(10 * 60..=100 * 60).contains(&seconds) || t.size < seconds * 125_000 {
                continue;
            }
            let Some(v) = t.tracks.iter().find(|tr| tr.kind == Kind::Video) else {
                continue;
            };
            if !t.tracks.iter().any(|tr| tr.kind == Kind::Audio) {
                continue;
            }
            let key = (
                v.codec.short_name(),
                v.format,
                t.tracks.iter().any(|tr| tr.codec.is_lossless()),
            );
            groups.entry(key).or_insert_with(Vec::new).push(i);
        }
        let mut best = 0u128;
        for mut group in groups.into_values() {
            if group.len() < 2 {
                continue;
            }
            let mut sizes: Vec<_> = group.iter().map(|&i| titles[i].size).collect();
            sizes.sort_unstable();
            let median = sizes[(sizes.len() - 1) / 2];
            group.retain(|&i| {
                titles[i].size >= median / 3 && titles[i].size <= median.saturating_mul(2)
            });
            if group.len() < 2 {
                continue;
            }
            let score = median as u128 * group.len() as u128;
            if score > best {
                best = score;
                order = group;
            }
        }
        // Avoid promoting a group of HD extras over a single UHD feature.
        // Without menu evidence this gives a local suggestion only.
        if let Some(i) = titles.iter().position(primary_uhd) {
            if titles.iter().enumerate().all(|(j, t)| {
                j == i
                    || t.duration < 600 * TICKS_45K
                    || (t.size < titles[i].size / 2
                        && !t
                            .tracks
                            .iter()
                            .any(|tr| tr.kind == Kind::Audio && tr.codec.is_lossless()))
            }) {
                return vec![i];
            }
        }
        order.sort_by_key(|&i| &titles[i].source);
        order
    }
    pub fn code(&self, n: usize) -> String {
        if self.first == 0 {
            format!(
                "S{:02} Disc {} - Episode {:02}",
                self.season,
                self.disc,
                n + 1
            )
        } else {
            format!("S{:02}E{:02}", self.season, self.first as usize + n)
        }
    }
    pub fn name(&self, n: usize) -> String {
        format!("{} - {}", self.series, self.code(n))
    }
    pub fn select(&self, titles: &mut [Title]) {
        for t in titles.iter_mut() {
            t.selected = false
        }
        for &i in &self.order {
            titles[i].selected = true
        }
    }
}

#[derive(Default)]
pub struct Review {
    pub plan: Option<Plan>,
    draft: Option<Plan>,
}
impl Review {
    // Use the previous sequence only if the current disc lacks numbering when
    // opening the next disc in the same session. Do not infer across gaps.
    pub fn reset(&mut self, label: &str, titles: &mut [Title], pattern: &str) {
        let mut next = Plan::detect(label, titles);
        if let (Some(old), Some(new)) = (&self.plan, &mut next) {
            if new.first == 0
                && old.first > 0
                && old.series.eq_ignore_ascii_case(&new.series)
                && old.season == new.season
                && old.disc.checked_add(1) == Some(new.disc)
            {
                if let Ok(first) = u16::try_from(old.first as usize + old.order.len()) {
                    new.first = first;
                    crate::movie::rename_with_plan(titles, label, pattern, Some(new));
                }
            }
        }
        self.plan = next;
        self.draft = None;
    }
    pub fn open(&mut self, label: &str, titles: &[Title]) {
        self.draft = Some(self.plan.clone().unwrap_or_else(|| {
            // Unknown discs only get suggestions after the user chooses TV mode.
            let (series, season, disc) =
                series_label(label).unwrap_or_else(|| (label.replace('_', " "), 1, 1));
            let mut order = Plan::similar_titles(titles);
            if order.is_empty() {
                order = titles
                    .iter()
                    .enumerate()
                    .filter(|(_, t)| t.selected && t.tracks.iter().any(|tr| tr.kind == Kind::Video))
                    .map(|(i, _)| i)
                    .collect();
            }
            Plan {
                series,
                season,
                disc,
                first: 0,
                order,
            }
        }))
    }
    pub fn show(&mut self, ctx: &egui::Context, disc: &mut bd::Disc) {
        let Some(draft) = self.draft.as_mut() else {
            return;
        };
        let mut apply = false;
        let mut cancel = false;
        let modal =
            egui::Modal::new(egui::Id::unique("episode_review")).frame(look::dialog_frame(ctx));
        let response = modal.show(ctx, |ui| {
            ui.set_width((ctx.content_rect().width()-80.).clamp(250.,670.));
            cancel=look::dialog_header(ui,"Review episode order");
            ui.label("Check the suggested order against the disc menu. Apply replaces suggested names and selects only these episodes.");
            ui.horizontal_wrapped(|ui|{
                ui.label("Series");
                ui.add(egui::TextEdit::singleline(&mut draft.series).char_limit(100));
                ui.label("Season");
                ui.add(egui::DragValue::new(&mut draft.season).range(0..=999));
                ui.label("First episode");
                ui.add(egui::DragValue::new(&mut draft.first).range(0..=999));
            });
            if draft.first==0 {ui.label("Enter the season episode number, or leave 0 for disc-local names.");}
            ui.separator();
            egui::ScrollArea::vertical().max_height(ctx.content_rect().height()*0.46).show(ui,|ui|{
                let mut move_to=None;
                let mut remove=None;
                for (n,&i) in draft.order.iter().enumerate(){
                    let t=&disc.titles[i];
                    ui.horizontal_wrapped(|ui|{
                        if ui.add_enabled(n>0,egui::Button::new("Up")).clicked(){move_to=Some((n,n-1))}
                        if ui.add_enabled(n+1<draft.order.len(),egui::Button::new("Down")).clicked(){move_to=Some((n,n+1))}
                        if ui.button("To extras").clicked(){remove=Some(n)}
                        ui.strong(format!("{}.mkv",draft.name(n)));
                    });
                    ui.label(format!("Title {}   ·   {}   ·   {}   ·   {}   ·   {} chapters", t.index+1,t.source,bd::format_duration(t.duration),bd::format_size(t.size),t.chapters.len()));
                    ui.separator();
                }
                if let Some((a,b))=move_to{draft.order.swap(a,b)}
                if let Some(n)=remove{draft.order.remove(n);}
                ui.collapsing("Extras · add a missing episode",|ui|{
                    for (i,t) in disc.titles.iter().enumerate(){
                        if !draft.order.contains(&i) && ui.button(format!("Add title {}   ·   {}   ·   {}   ·   {}",t.index+1,t.source,bd::format_duration(t.duration),bd::format_size(t.size))).clicked(){draft.order.push(i)}
                    }
                });
            });
            ui.horizontal_wrapped(|ui|{
                apply=ui.add_enabled(!draft.order.is_empty() && !draft.series.trim().is_empty(),egui::Button::new("Apply names and select episodes")).clicked();
                if ui.button("Cancel").clicked(){cancel=true}
            });
        });
        if apply {
            draft.select(&mut disc.titles);
            crate::movie::rename_with_plan(
                &mut disc.titles,
                &disc.label,
                crate::settings::DEFAULT_NAME_TEMPLATE,
                Some(draft),
            );
            self.plan = self.draft.take();
        } else if cancel || response.should_close() {
            self.draft = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{movie, settings::DEFAULT_NAME_TEMPLATE as DEFAULT};
    fn title(index: usize, playlist: u16, seconds: u64, mb: u64) -> Title {
        let track = |kind, codec| bd::Track {
            pid: 0,
            codec,
            kind,
            lang: String::new(),
            format: 8,
            rate: 0,
            selected: true,
            weight: 0,
            detail: None,
        };
        Title {
            index,
            source: format!("{playlist:05}.mpls"),
            duration: seconds * TICKS_45K,
            items: vec![],
            chapters: vec![0; 9],
            size: mb * 1_000_000,
            tracks: vec![
                track(Kind::Video, Codec::Hevc),
                track(Kind::Audio, Codec::TrueHd),
            ],
            selected: true,
            name: String::new(),
            file_name: String::new(),
            menu_episode: None,
            angles: 1,
        }
    }
    #[test]
    fn playlist_order_beats_size_and_a_long_bonus() {
        let mut t = [
            title(0, 20, 3647, 1092),
            title(1, 802, 3437, 32265),
            title(2, 800, 3700, 33794),
            title(3, 801, 3320, 31150),
        ];
        t[0].tracks[1].codec = Codec::Dts;
        let label = "Game Of Thrones Season 1 Disc 1";
        movie::rename(&mut t, label, DEFAULT);
        assert_eq!(
            t[0].file_name,
            "Game Of Thrones Season 1 Disc 1 - Extra 01.mkv"
        );
        assert_eq!(t[1].file_name, "Game of Thrones - S01E03.mkv");
        assert_eq!(t[2].file_name, "Game of Thrones - S01E01.mkv");
        assert_eq!(t[3].file_name, "Game of Thrones - S01E02.mkv");
        let mut r = Review::default();
        r.reset(label, &mut t, DEFAULT);
        r.open(label, &t);
        let d = r.draft.as_mut().unwrap();
        d.order.swap(0, 1);
        d.first = 5;
        assert_eq!(r.plan.as_ref().unwrap().order, [2, 3, 1]);
        d.select(&mut t);
        movie::rename_with_plan(&mut t, label, DEFAULT, Some(d));
        assert_eq!(t[3].file_name, "Game of Thrones - S01E05.mkv");
        assert!(!t[0].selected && t[1..].iter().all(|t| t.selected));
        assert_eq!(t[3].index, 3);
        movie::rename(&mut t, label, "{SN}");
        assert_eq!(t[3].file_name, "00801.mkv");
    }
    #[test]
    fn compact_and_localized_season_labels() {
        for label in [
            "Some Show S02D03",
            "Some_Show_S02_D3",
            "Some Show - Sesong 2 - Disc 3",
            "Some Show Staffel 2 BD3",
            "Some Show Series 2 Disk 3",
        ] {
            assert_eq!(
                series_label(label),
                Some(("Some Show".into(), 2, 3)),
                "{label}"
            );
        }
        assert_eq!(series_label("Movie 2 Disc 3"), None);
        assert_eq!(series_label("The Last Season"), None);
    }
    #[test]
    fn manual_episode_review_does_not_change_movie_detection() {
        let mut t = [
            title(0, 1, 2700, 9000),
            title(1, 2, 2560, 8700),
            title(2, 3, 2810, 9380),
        ];
        for row in &mut t {
            row.tracks[0].codec = Codec::H264;
        }
        let mut r = Review::default();
        r.reset("Unknown", &mut t, DEFAULT);
        r.open("Unknown", &t);
        assert!(r.plan.is_none());
        assert_eq!(r.draft.unwrap().order, [0, 1, 2]);
    }
    #[test]
    fn next_disc_continues_reviewed_order_only_for_matching_series() {
        let mut t = [
            title(0, 800, 3043, 30460),
            title(1, 801, 3253, 32980),
            title(2, 802, 3242, 32500),
        ];
        let mut r = Review::default();
        r.reset("Show Season 2 Disc 1", &mut t, DEFAULT);
        r.plan.as_mut().unwrap().order.pop();
        r.reset("Show Season 2 Disc 2", &mut t, DEFAULT);
        assert_eq!(t[0].file_name, "Show - S02E03.mkv");
        r.reset("Show Season 2 Disc 3", &mut t, DEFAULT);
        assert_eq!(t[0].file_name, "Show - S02E06.mkv");
        r.reset("Show Season 2 Disc 5", &mut t, DEFAULT);
        assert_eq!(r.plan.as_ref().unwrap().first, 0);
        r.reset("Show Season 2 Disc 1", &mut t, DEFAULT);
        r.reset("Show Season 3 Disc 2", &mut t, DEFAULT);
        assert_eq!(r.plan.as_ref().unwrap().first, 0);
        r.reset("Show Season 2 Disc 1", &mut t, DEFAULT);
        r.reset("Other Season 2 Disc 2", &mut t, DEFAULT);
        assert_eq!(r.plan.as_ref().unwrap().first, 0);
    }
    #[test]
    fn next_season_disc_two_works_without_a_previous_scan() {
        let mut t = [
            title(0, 20, 3608, 1590),
            title(1, 802, 3242, 32500),
            title(2, 800, 3043, 30460),
            title(3, 801, 3253, 32980),
        ];
        t[1].menu_episode = Some(6);
        t[2].menu_episode = Some(4);
        t[3].menu_episode = Some(5);
        movie::rename(&mut t, "Game Of Thrones Season 2 Disc 2", DEFAULT);
        for (i, n) in [(2, 4), (3, 5), (1, 6)] {
            assert_eq!(t[i].file_name, format!("Game of Thrones - S02E0{n}.mkv"));
        }
        assert!(t[0].file_name.contains("Extra"));
        let mut review = Review::default();
        review.reset("Game Of Thrones Season 2 Disc 1", &mut t[..2], DEFAULT);
        review.reset("Game Of Thrones Season 2 Disc 2", &mut t, DEFAULT);
        assert_eq!(review.plan.unwrap().first, 4);
    }
    #[test]
    fn menu_names_are_deduplicated_without_assuming_order() {
        let mut data = vec![0xca, 0xfe, 0xba, 0xbe];
        for text in [
            "“Another\nTitle”",
            "“Another Title”",
            "Play Episode One",
            "“First”",
        ] {
            data.extend([1, 0, text.len() as u8]);
            data.extend(text.as_bytes());
        }
        let mut names = vec![];
        quoted_titles(&data, &mut names);
        assert_eq!(names, ["Another Title", "First"]);
        assert_eq!(menu_numbers(&data), None);
    }
    #[test]
    fn menu_numbers_require_matching_actions_and_headings() {
        let mut data = vec![0xca, 0xfe, 0xba, 0xbe];
        let add = |data: &mut Vec<u8>, text: &str| {
            data.extend([1, 0, text.len() as u8]);
            data.extend(text.as_bytes());
        };
        for w in ["Eight", "Seven"] {
            add(&mut data, &format!("Play Episode {w}"));
            add(&mut data, &format!("Episode {w}:"));
        }
        assert_eq!(menu_numbers(&data), Some(vec![7, 8]));
        add(&mut data, "Play Episode Ten");
        assert_eq!(menu_numbers(&data), None);
        add(&mut data, "Episode Ten:");
        assert_eq!(menu_numbers(&data), Some(vec![7, 8, 10]));
        assert!(menu_range(vec![0; 10], &mut vec![], &mut 1024).is_none());
    }
    #[test]
    fn season_offsets_need_matching_playlists() {
        let mut t = [
            title(0, 800, 3340, 32058),
            title(1, 801, 3259, 32706),
            title(2, 802, 3159, 31508),
        ];
        assert_eq!(Plan::detect("GOTUHD_S1_D2_B5", &t).unwrap().first, 4);
        t[1].source = "00040.mpls".into();
        let p = Plan::detect("Game of Thrones Season 1 Disc 2", &t).unwrap();
        assert_eq!(p.first, 0);
        assert!(Plan::detect("Gladiator II", &t).is_none());
    }
    #[test]
    fn final_episode_is_not_a_longer_documentary() {
        let mut t = [
            title(0, 20, 3647, 1092),
            title(1, 55, 3631, 6338),
            title(2, 61, 4144, 7301),
            title(3, 800, 3160, 32747),
        ];
        movie::rename(&mut t, "Game Of Thrones Season 1 Disc 4", DEFAULT);
        assert_eq!(t[3].file_name, "Game of Thrones - S01E10.mkv");
        assert!(t[..3].iter().all(|t| t.file_name.contains("Extra")));
    }
    #[test]
    fn other_series_keep_local_numbers_and_exclude_compilations() {
        let t = [
            title(0, 1, 3400, 41000),
            title(1, 4, 1300, 11000),
            title(2, 3, 1280, 10000),
        ];
        let p = Plan::detect("Another Show Season 4 Disc 3", &t).unwrap();
        assert_eq!(p.order, [2, 1]);
        assert_eq!(p.code(0), "S04 Disc 3 - Episode 01");
    }
    #[test]
    fn shared_menu_does_not_promote_bonus_group() {
        let mut t = [
            title(0, 325, 1876, 5319),
            title(1, 326, 1443, 3505),
            title(2, 800, 3809, 36811),
        ];
        for x in &mut t[..2] {
            x.tracks[0].codec = Codec::H264;
            x.tracks[1].codec = Codec::Dts;
        }
        t[2].chapters.truncate(8);
        let mut sub = t[2].tracks[1].clone();
        sub.codec = Codec::Dts;
        t[2].tracks.resize(41, sub);
        let label = "Game Of Thrones Season 2 Disc 4";
        let names = ["Valar Morghulis".to_owned()];
        assert!(verified_finale(label, &t[2], &names, &[5, 6, 10]));
        assert!(!verified_finale(label, &t[2], &[], &[5, 6, 10]));
        assert!(!verified_finale(
            "Other Season 2 Disc 4",
            &t[2],
            &names,
            &[5, 6, 10]
        ));
        let plan = Plan::detect("Other Season 2 Disc 4", &t).unwrap();
        assert_eq!(plan.order, [2]);
        assert_eq!(plan.first, 0);
        t[2].menu_episode = Some(10);
        movie::rename(&mut t, label, DEFAULT);
        Plan::detect(label, &t).unwrap().select(&mut t);
        assert_eq!(t[2].file_name, "Game of Thrones - S02E10.mkv");
        assert!(
            t[2].selected
                && t[..2]
                    .iter()
                    .all(|x| !x.selected && x.file_name.contains("Extra"))
        );
    }
}
