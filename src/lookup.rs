//! Optional desktop-only lookups. Dropping the receiver isolates each scan.
use crate::{
    bd::{self, Disc, DiscKind},
    episodes::Plan,
    look,
    movie::clean,
    settings::Settings,
};
use eframe::egui;
use serde_json::Value;
use std::{sync::mpsc, time::Duration};

pub const NOTICE:&str="Series → TVmaze. Films → Wikidata. With a token, TMDB also receives the title and season. Results are cached locally. Automatic search uses embedded Blu-ray titles only. Review suggestions before applying.";
type Answer = Result<Vec<Entry>, &'static str>;
const OFFLINE: &str = "Lookup unavailable. Keep the disc names or retry later.";
const MISSING: &str = "No unique match. Check the spelling or keep the disc names.";

#[derive(Debug)]
struct Entry {
    season: u16,
    number: u16,
    name: String,
    link: String,
    source: &'static str,
    minutes: Option<u64>,
}
fn query(s: &str) -> String {
    s.bytes()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                (c as char).to_string()
            } else {
                format!("%{c:02X}")
            }
        })
        .collect()
}
fn show_id(data: &Value, title: &str) -> Result<u64, &'static str> {
    let mut ids = data.as_array().ok_or(OFFLINE)?.iter().filter_map(|v| {
        let show = &v["show"];
        (show["name"].as_str()?.to_lowercase() == title.to_lowercase())
            .then(|| show["id"].as_u64())
            .flatten()
    });
    let id = ids.next().ok_or(MISSING)?;
    if ids.next().is_some() {
        return Err("Multiple shows share this name. Keep the disc names.");
    }
    Ok(id)
}
fn entries(data: &Value, series: bool, title: &str) -> Answer {
    let rows = if series { data } else { &data["search"] };
    let mut out = Vec::new();
    for row in rows.as_array().ok_or(OFFLINE)? {
        if series {
            let (Some(s), Some(n), Some(name), Some(id)) = (
                row["season"].as_u64(),
                row["number"].as_u64(),
                row["name"].as_str(),
                row["id"].as_u64(),
            ) else {
                continue;
            };
            if s > 999 || !(1..=999).contains(&n) || clean(name).is_empty() {
                continue;
            }
            out.push(Entry {
                season: s as u16,
                number: n as u16,
                name: clean(name),
                source: "TVmaze",
                minutes: minutes(row),
                link: format!("https://www.tvmaze.com/episodes/{id}"),
            });
        } else {
            let (Some(label), Some(description), Some(id)) = (
                row["label"].as_str(),
                row["description"].as_str(),
                row["id"]
                    .as_str()
                    .and_then(|v| v.strip_prefix('Q')?.parse::<u64>().ok()),
            ) else {
                continue;
            };
            let Some((year, rest)) = description.split_once(' ') else {
                continue;
            };
            if label.to_lowercase() != title.to_lowercase()
                || !matches!(year.parse::<u16>(), Ok(1880..=2100))
                || !rest.split_whitespace().take(5).any(|x| x == "film")
                || rest.contains("film series")
            {
                continue;
            }
            out.push(Entry {
                season: 0,
                number: 0,
                name: format!("{} ({year})", clean(label)),
                source: "Wikidata",
                minutes: None,
                link: format!("https://www.wikidata.org/wiki/Q{id}"),
            });
        }
    }
    if out.is_empty() {
        Err(MISSING)
    } else {
        Ok(out)
    }
}
const BASE: &str = "https://api.themoviedb.org/3/";
const LIMIT: u64 = 4 * 1024 * 1024;
fn request(url: &str, token: &str) -> Result<Value, &'static str> {
    let agent = ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .https_only(true)
            .max_redirects(0)
            .timeout_global(Some(Duration::from_secs(7)))
            .build(),
    );
    let mut req = agent.get(url).header(
        "User-Agent",
        "MKVCraft/0.4 (https://github.com/SoloSaftis/MKVCraft)",
    );
    if url.starts_with(BASE) {
        let mut value =
            ureq::http::HeaderValue::from_str(&format!("Bearer {token}")).map_err(|_| OFFLINE)?;
        value.set_sensitive(true);
        req = req.header("Authorization", value);
    }
    let bytes = req
        .call()
        .map_err(|_| OFFLINE)?
        .body_mut()
        .with_config()
        .limit(LIMIT)
        .read_to_vec()
        .map_err(|_| OFFLINE)?;
    serde_json::from_slice(&bytes).map_err(|_| OFFLINE)
}

// Only cache public metadata. URLs, authorization headers and disc paths stay out of the files.
fn cached(
    path: &std::path::Path,
    refresh: bool,
    fetch: impl FnOnce() -> Result<Value, &'static str>,
) -> Result<(Value, &'static str), &'static str> {
    use std::{
        fs,
        io::{Read, Write},
    };
    let old = (|| {
        let meta = fs::symlink_metadata(path).ok()?;
        if !meta.is_file() || meta.len() > LIMIT {
            return None;
        }
        let age = meta.modified().ok()?.elapsed().ok()?;
        let data: Value = serde_json::from_reader(fs::File::open(path).ok()?.take(LIMIT)).ok()?;
        Some((data, age))
    })();
    if !refresh
        && old
            .as_ref()
            .is_some_and(|(_, age)| age.as_secs() < 7 * 86400)
    {
        return Ok((old.unwrap().0, "cache"));
    }
    match fetch() {
        Ok(data) => {
            let _ = (|| -> std::io::Result<()> {
                let dir = path.parent().unwrap();
                fs::create_dir_all(dir)?;
                let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
                serde_json::to_writer(&mut tmp, &data)?;
                tmp.flush()?;
                tmp.persist(path)?;
                Ok(())
            })();
            Ok((data, "online"))
        }
        Err(e) => old.map(|(v, _)| (v, "offline cache")).ok_or(e),
    }
}

type Fetch<'a> = dyn FnMut(&str) -> Result<Value, &'static str> + 'a;
fn primary(title: &str, season: Option<u16>, get: &mut Fetch<'_>) -> Answer {
    if season.is_some() {
        let matches = get(&format!(
            "https://api.tvmaze.com/search/shows?q={}",
            query(&title.to_lowercase())
        ))?;
        let id = show_id(&matches, title)?;
        let mut rows = get(&format!("https://api.tvmaze.com/shows/{id}/episodes"))
            .and_then(|data| entries(&data, true, title))
            .unwrap_or_default();
        if let Ok(lists) = get(&format!("https://api.tvmaze.com/shows/{id}/alternatelists")) {
            let mut dvd = lists
                .as_array()
                .into_iter()
                .flatten()
                .filter(|v| v["dvd_release"] == true)
                .filter_map(|v| v["id"].as_u64());
            if let Some(list) = dvd.next().filter(|_| dvd.next().is_none()) {
                if let Ok(mut alt) = get(&format!(
                    "https://api.tvmaze.com/alternatelists/{list}/alternateepisodes"
                ))
                .and_then(|data| entries(&data, true, title))
                {
                    for e in &mut alt {
                        e.source = "TVmaze DVD";
                        e.link = format!("https://www.tvmaze.com/alternatelists/{list}")
                    }
                    rows.extend(alt)
                }
            }
        }
        if rows.is_empty() {
            return Err(OFFLINE);
        }
        Ok(rows)
    } else {
        let data=get(&format!("https://www.wikidata.org/w/api.php?action=wbsearchentities&search={}&language=en&format=json",query(title)))?;
        entries(&data, false, title)
    }
}
fn minutes(row: &Value) -> Option<u64> {
    row["runtime"].as_u64().filter(|n| (1..=1440).contains(n))
}
fn tmdb(title: &str, season: Option<u16>, get: &mut Fetch<'_>) -> Answer {
    let (kind, key) = if season.is_some() {
        ("tv", "name")
    } else {
        ("movie", "title")
    };
    let found = get(&format!(
        "{BASE}search/{kind}?query={}&include_adult=false",
        query(title)
    ))?;
    let mut matches = found["results"]
        .as_array()
        .ok_or(OFFLINE)?
        .iter()
        .filter(|v| {
            v[key]
                .as_str()
                .is_some_and(|s| s.to_lowercase() == title.to_lowercase())
        });
    let first = matches.next().ok_or(MISSING)?;
    if matches.next().is_some() || found["total_pages"].as_u64().unwrap_or(1) > 1 {
        return Err("Multiple TMDB candidates");
    }
    let id = first["id"].as_u64().ok_or(MISSING)?;
    if let Some(season) = season {
        let data = get(&format!("{BASE}tv/{id}/season/{season}"))?;
        let rows: Vec<_> = data["episodes"]
            .as_array()
            .ok_or(OFFLINE)?
            .iter()
            .filter_map(|row| {
                let n = row["episode_number"].as_u64()?;
                let name = clean(row["name"].as_str()?);
                if row["season_number"].as_u64() != Some(season as u64)
                    || !(1..=999).contains(&n)
                    || name.is_empty()
                {
                    return None;
                }
                Some(Entry {
                    season,
                    number: n as u16,
                    name,
                    source: "TMDB",
                    minutes: minutes(row),
                    link: format!("https://www.themoviedb.org/tv/{id}/season/{season}/episode/{n}"),
                })
            })
            .collect();
        if rows.is_empty() {
            return Err(MISSING);
        }
        Ok(rows)
    } else {
        let year = first["release_date"]
            .as_str()
            .and_then(|s| s.get(..4))
            .and_then(|s| s.parse::<u16>().ok())
            .filter(|n| (1880..=2100).contains(n))
            .ok_or(MISSING)?;
        let runtime = get(&format!("{BASE}movie/{id}"))
            .ok()
            .as_ref()
            .and_then(minutes);
        Ok(vec![Entry {
            season: 0,
            number: 0,
            name: format!("{title} ({year})"),
            source: "TMDB",
            minutes: runtime,
            link: format!("https://www.themoviedb.org/movie/{id}"),
        }])
    }
}
fn combine(main: Answer, other: Option<Answer>) -> Result<(Vec<Entry>, String), &'static str> {
    match (main, other) {
        (Ok(mut rows), Some(Ok(extra))) => {
            rows.extend(extra);
            Ok((rows, "Cross-check available".into()))
        }
        (Ok(rows), Some(Err(_))) => {
            Ok((rows, "TMDB unavailable or ambiguous · using primary".into()))
        }
        (Ok(rows), None) => Ok((rows, "Review matches".into())),
        (Err(_), Some(Ok(rows))) => Ok((
            rows,
            "Primary unavailable or ambiguous · TMDB fallback".into(),
        )),
        (Err(e), _) => Err(e),
    }
}
type Report = Result<(Vec<Entry>, String), &'static str>;
fn search(title: &str, season: Option<u16>, token: &str, refresh: bool) -> Report {
    use sha2::{Digest, Sha256};
    let mut modes = std::collections::BTreeSet::new();
    let mut get = |url: &str| {
        let Some(root) = crate::settings::settings_path() else {
            return request(url, token);
        };
        let path = root
            .with_file_name("title-cache")
            .join(format!("{:x}.json", Sha256::digest(url)));
        let (data, mode) = cached(&path, refresh, || request(url, token))?;
        modes.insert(mode);
        Ok(data)
    };
    let main = primary(title, season, &mut get);
    let other = (!token.is_empty()).then(|| tmdb(title, season, &mut get));
    let (rows, status) = combine(main, other)?;
    Ok((
        rows,
        format!(
            "{status} · {}",
            modes.into_iter().collect::<Vec<_>>().join(" + ")
        ),
    ))
}
fn supported(d: &Disc) -> bool {
    matches!(
        d.kind,
        DiscKind::BluRay | DiscKind::UltraHd | DiscKind::Avchd
    ) && !d.titles.is_empty()
}
#[derive(Default)]
pub struct Lookup {
    open: bool,
    title: String,
    series: bool,
    rx: Option<mpsc::Receiver<Report>>,
    season: Option<u16>,
    token: zeroize::Zeroizing<String>,
    refresh: bool,
    rows: Vec<Entry>,
    status: String,
}
impl Lookup {
    pub fn reset(&mut self, d: &Disc, plan: Option<&Plan>, auto: bool, ctx: &egui::Context) {
        let token = std::mem::take(&mut self.token);
        *self = Self {
            token,
            season: plan.map(|p| p.season),
            title: plan.map_or_else(|| d.label.clone(), |p| p.series.clone()),
            series: plan.is_some(),
            ..Default::default()
        };
        if !supported(d) || !auto || !d.embedded_title || d.protection.locked {
            return;
        }
        if plan.is_none()
            && (bd::main_title(&d.titles).is_none()
                || self
                    .title
                    .strip_suffix(')')
                    .and_then(|s| s.rsplit_once('('))
                    .is_some_and(|(_, year)| year.len() == 4 && year.parse::<u16>().is_ok()))
        {
            return;
        }
        self.start(ctx);
    }
    fn start(&mut self, ctx: &egui::Context) {
        self.rows.clear();
        self.title = clean(&self.title);
        if self.title.is_empty()
            || self.title.contains(['/', '\\'])
            || self.title.starts_with("file:")
        {
            self.status = "Enter a title without a path.".into();
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        self.status = "Looking up titles…".into();
        let title = self.title.clone();
        let season = self.season;
        let refresh = std::mem::take(&mut self.refresh);
        let token = if self.token.is_empty() {
            zeroize::Zeroizing::new(std::env::var("MKVCRAFT_TMDB_TOKEN").unwrap_or_default())
        } else {
            self.token.clone()
        };
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(search(&title, season, token.trim(), refresh));
            ctx.request_repaint();
        });
    }
    fn poll(&mut self) {
        let Some(rx) = &self.rx else { return };
        let result = match rx.try_recv() {
            Ok(r) => r,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(_) => Err(OFFLINE),
        };
        self.rx = None;
        match result {
            Ok((rows, status)) => {
                self.rows = rows;
                self.status = status
            }
            Err(e) => self.status = e.into(),
        }
    }
    pub fn controls(&mut self, ui: &mut egui::Ui, d: &Disc, plan: Option<&Plan>, busy: bool) {
        if !supported(d) {
            return;
        }
        if self.season != plan.map(|p| p.season) {
            self.reset(d, plan, false, ui.ctx())
        }
        self.poll();
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(!busy, egui::Button::new("Disc titles & online lookup…"))
                .clicked()
            {
                self.open = true
            }
            if !self.status.is_empty() {
                ui.small(&self.status);
            }
        });
    }
    pub fn dialog(
        &mut self,
        ctx: &egui::Context,
        d: &mut Disc,
        plan: Option<&Plan>,
        settings: &mut Settings,
    ) {
        if !self.open || self.season != plan.map(|p| p.season) {
            return;
        }
        self.poll();
        let mut close = false;
        let modal =
            egui::Modal::new(egui::Id::unique("title_lookup")).frame(look::dialog_frame(ctx));
        let response = modal.show(ctx, |ui| {
            ui.set_width((ctx.content_rect().width() - 80.).clamp(240., 640.));
            close = look::dialog_header(ui, "Disc titles & online lookup");
            egui::ScrollArea::vertical()
                .max_height(ctx.content_rect().height() * 0.68)
                .show(ui, |ui| {
                    self.content(ui, ctx, d, plan, settings);
                });
        });
        if close || response.should_close() {
            self.open = false
        }
    }
    fn content(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        d: &mut Disc,
        plan: Option<&Plan>,
        settings: &mut Settings,
    ) {
        ui.strong(format!("Disc · {}", d.label));
        if !d.menu_titles.is_empty() {
            ui.label("Quoted menu text · order may differ from playback");
            ui.label(d.menu_titles.join("  •  "));
        }
        ui.separator();
        ui.label(NOTICE);
        ui.collapsing("Optional TMDB cross-check and fallback", |ui| {
            ui.hyperlink_to(
                "Get a TMDB API Read Access Token",
                "https://www.themoviedb.org/settings/api",
            );
            ui.label("Session only. Search again after changing the token.");
            ui.add(
                egui::TextEdit::singleline(&mut *self.token)
                    .password(true)
                    .char_limit(2048)
                    .hint_text("API Read Access Token"),
            );
            if std::env::var_os("MKVCRAFT_TMDB_TOKEN").is_some() {
                ui.small("A token is also configured via MKVCRAFT_TMDB_TOKEN.");
            }
        });
        if ui
            .checkbox(
                &mut settings.auto_titles,
                "Look up missing details automatically on each scan",
            )
            .changed()
        {
            settings.save();
            if settings.auto_titles && self.rx.is_none() && self.rows.is_empty() {
                let open = self.open;
                self.reset(d, plan, true, ctx);
                self.open = open;
            }
        }
        ui.horizontal_wrapped(|ui| {
            ui.label(if self.series { "Series" } else { "Film" });
            if ui
                .add_enabled(
                    self.rx.is_none(),
                    egui::TextEdit::singleline(&mut self.title).char_limit(100),
                )
                .changed()
            {
                self.rows.clear();
                self.status.clear()
            }
            if ui
                .add_enabled(self.rx.is_none(), egui::Button::new("Search online"))
                .clicked()
            {
                self.start(ctx)
            }
        });
        if ui
            .add_enabled(self.rx.is_none(), egui::Button::new("Refresh from network"))
            .clicked()
        {
            self.refresh = true;
            self.start(ctx)
        }
        ui.label(&self.status);
        if self.rows.is_empty() {
            return;
        }
        ui.separator();
        ui.small("Use name replaces only the displayed title and filename. Check the playlist before saving.");
        if let Some(p) = plan {
            ui.hyperlink_to(
                "Episode data · TVmaze (CC BY-SA)",
                "https://www.tvmaze.com/",
            );
            if p.first == 0 {
                ui.label("Set the first episode in Review episode order before matching titles.");
                return;
            }
            for (n, &i) in p.order.iter().enumerate() {
                let t = &mut d.titles[i];
                let number = p.first as usize + n;
                let rows: Vec<_> = self
                    .rows
                    .iter()
                    .filter(|e| e.season == p.season && e.number as usize == number)
                    .collect();
                if rows.is_empty() {
                    ui.label(format!("{} · No match", p.code(n)));
                    continue;
                }
                let numbered = t.menu_episode.is_some_and(|v| usize::from(v) == number);
                review(ui, t, &rows, &d.menu_titles, Some((&p.name(n), numbered)));
            }
        } else if let Some(i) = bd::main_title(&d.titles) {
            let rows: Vec<_> = self.rows.iter().collect();
            review(ui, &mut d.titles[i], &rows, &d.menu_titles, None);
        } else {
            ui.label("No single main feature identified. Review the playlist selection.");
        }
    }
}
#[cfg(test)]
fn episode(rows: &[Entry], season: u16, number: usize) -> Option<&Entry> {
    let mut matches = rows
        .iter()
        .filter(|e| e.season == season && e.number as usize == number);
    matches.next().filter(|_| matches.next().is_none())
}
fn same(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}
fn confidence(rows: &[&Entry], seconds: u64, local: bool, numbered: bool) -> &'static str {
    if rows.iter().any(|r| !same(&r.name, &rows[0].name)) {
        return "Conflict · check order, edition or year";
    }
    if rows
        .iter()
        .filter_map(|e| e.minutes)
        .any(|m| seconds.abs_diff(m * 60) > 120)
    {
        return "Review runtime · listings may include breaks";
    }
    let consistent = rows.iter().any(|r| r.minutes.is_some());
    let independent =
        rows.iter().any(|r| r.source == "TMDB") && rows.iter().any(|r| r.source != "TMDB");
    if numbered && local && consistent {
        return "High confidence · menu and runtime match";
    }
    if local || independent {
        return "Moderate confidence · check playlist";
    }
    "Limited evidence · verify before use"
}
fn review(
    ui: &mut egui::Ui,
    t: &mut bd::Title,
    rows: &[&Entry],
    menu: &[String],
    episode: Option<(&str, bool)>,
) {
    ui.separator();
    ui.strong(format!(
        "{} · Disc {} · {}",
        t.source,
        bd::format_duration(t.duration),
        t.file_name
    ));
    let seconds = t.duration / bd::TICKS_45K;
    let local = |e: &Entry| menu.iter().find(|s| same(s, &e.name));
    let numbered = episode.is_some_and(|(_, ok)| ok);
    if episode.is_some() {
        ui.label(if numbered {
            "Menu number matches · playlist order suggested"
        } else {
            "Episode number needs review"
        });
    }
    ui.label(confidence(
        rows,
        seconds,
        rows.iter().any(|e| local(e).is_some()),
        numbered,
    ));
    let mut options: Vec<&Entry> = rows.to_vec();
    options.sort_by_key(|e| local(e).is_none());
    for e in &options {
        ui.horizontal_wrapped(|ui| {
            ui.hyperlink_to(e.source, &e.link);
            ui.label(&e.name);
            if local(e).is_some() {
                ui.strong("Menu text matched");
            }
            if let Some(m) = e.minutes {
                let diff = seconds.abs_diff(m * 60);
                ui.label(format!(
                    "{m} min · difference {}:{:02}",
                    diff / 60,
                    diff % 60
                ));
            } else {
                ui.small("Runtime unavailable");
            }
        });
    }
    let mut seen = std::collections::HashSet::new();
    for e in options {
        if !seen.insert(e.name.to_lowercase()) {
            continue;
        }
        let title = local(e).unwrap_or(&e.name);
        let name = if let Some((prefix, _)) = episode {
            format!("{prefix} - {title}")
        } else {
            title.clone()
        };
        let file = format!(
            "{}.mkv",
            bd::file_name_from_template("{NAME1}", &name, t.index, &t.source)
        );
        ui.horizontal_wrapped(|ui| {
            ui.strong(&file);
            if ui
                .add_enabled(
                    t.file_name != file && file.len() <= 255,
                    egui::Button::new("Use name"),
                )
                .clicked()
            {
                t.name = name;
                t.file_name = file
            }
        });
    }
}
pub fn credits(ui: &mut egui::Ui) {
    // TMDB logo, https://commons.wikimedia.org/wiki/File:Tmdb.new.logo.svg
    let key = egui::Id::unique("tmdb_logo");
    let logo = ui
        .ctx()
        .data_mut(|data| data.get_temp::<egui::TextureHandle>(key))
        .or_else(|| {
            let img = ::image::load_from_memory(include_bytes!("../packaging/tmdb.png"))
                .ok()?
                .to_rgba8();
            let pixels = egui::ColorImage::from_rgba_unmultiplied(
                [img.width() as usize, img.height() as usize],
                img.as_raw(),
            );
            let tex = ui
                .ctx()
                .load_texture("tmdb", pixels, egui::TextureOptions::LINEAR);
            ui.ctx().data_mut(|data| data.insert_temp(key, tex.clone()));
            Some(tex)
        });
    ui.horizontal(|ui| {
        if let Some(tex) = logo {
            ui.image((tex.id(), tex.size_vec2() / 3.));
        }
        ui.add(
            egui::Label::new(
                "This product uses the TMDB API but is not endorsed or certified by TMDB.",
            )
            .wrap(),
        );
    });
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn exact_series_only() {
        let show = json!({"show":{"id":123,"name":"Example"}});
        assert_eq!(show_id(&json!([show]), "example"), Ok(123));
        assert!(show_id(&json!([show, show]), "Example").is_err());
        assert!(show_id(&json!([show]), "Example II").is_err());
        assert_eq!(query("A&B #2"), "A%26B%20%232");
    }
    #[test]
    fn match_by_number_and_reject_ambiguous_or_missing() {
        let row = json!({"id":42,"season":2,"number":7,"name":"Chapter"});
        let mut rows = entries(&json!([{"number":null},row]), true, "Example").unwrap();
        assert_eq!(episode(&rows, 2, 7).unwrap().name, "Chapter");
        assert!(episode(&rows, 1, 7).is_none());
        rows.extend(entries(&json!([row]), true, "Example").unwrap());
        assert!(episode(&rows, 2, 7).is_none());
    }
    #[test]
    fn film_filters_unrelated_results() {
        let data = json!({"search":[{"id":"Q99","label":"Example","description":"2022 film directed by A"},{"id":"Q3","label":"Example","description":"2023 album"},{"id":"Q12","label":"Example II","description":"2024 film"}]});
        let rows = entries(&data, false, "example").unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].name, "Example (2022)");
        assert!(entries(&json!({}), false, "Example").is_err());
    }
    #[test]
    fn interrupted_and_invalid_requests_stay_offline() {
        let (tx, rx) = mpsc::channel();
        let mut state = Lookup {
            rx: Some(rx),
            title: "/private/example".into(),
            ..Default::default()
        };
        drop(tx);
        state.poll();
        assert_eq!(state.status, OFFLINE);
        state.start(&egui::Context::default());
        assert!(state.rx.is_none() && state.rows.is_empty());
        assert!(!Settings::default().auto_titles)
    }
    #[test]
    fn cache_hit_offline_fallback_and_corrupt_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.json");
        let v = json!({"name":"Test"});
        assert_eq!(cached(&path, false, || Ok(v.clone())).unwrap().1, "online");
        assert_eq!(
            cached(&path, false, || panic!("unexpected request"))
                .unwrap()
                .0,
            v
        );
        assert_eq!(
            cached(&path, true, || Err(OFFLINE)).unwrap().1,
            "offline cache"
        );
        std::fs::write(&path, "{").unwrap();
        assert!(cached(&path, false, || Err(OFFLINE)).is_err());
    }
    #[test]
    fn fallback_in_both_directions() {
        let mut mock = |url: &str| {
            if url.contains("search/tv") {
                Ok(json!({"results":[{"name":"Example","id":77}]}))
            } else {
                assert_eq!(url, "https://api.themoviedb.org/3/tv/77/season/2");
                Ok(
                    json!({"episodes":[{"name":"Title","season_number":2,"episode_number":7,"runtime":53}]}),
                )
            }
        };
        let (rows, status) =
            combine(Err(OFFLINE), Some(tmdb("Example", Some(2), &mut mock))).unwrap();
        assert!(status.contains("fallback"));
        assert_eq!(episode(&rows, 2, 7).unwrap().minutes, Some(53));
        let data = json!([{"id":8,"name":"Title","season":2,"number":7,"runtime":60}]);
        let (rows, status) = combine(entries(&data, true, "Example"), Some(Err(OFFLINE))).unwrap();
        assert_eq!(rows[0].source, "TVmaze");
        assert!(status.contains("primary"));
        assert!(combine(Err(OFFLINE), Some(Err(OFFLINE))).is_err());
    }
    #[test]
    fn film_runtime_and_remake_ambiguity() {
        let movie = json!({"id":42,"title":"Film","release_date":"2024-01-01"});
        let rows = tmdb("Film", None, &mut |url| {
            if url.contains("search/movie") {
                Ok(json!({"results":[movie]}))
            } else {
                Ok(json!({"runtime":122}))
            }
        })
        .unwrap();
        assert_eq!(rows[0].name, "Film (2024)");
        assert_eq!(rows[0].minutes, Some(122));
        assert!(tmdb("Film", None, &mut |_| Ok(json!({"results":[movie,movie]}))).is_err());
    }
    #[test]
    fn dvd_order_conflicts_are_visible() {
        let rows = primary("Show", Some(1), &mut |url| {
            if url.contains("search/") {
                Ok(json!([{"show":{"name":"Show","id":7}}]))
            } else if url.ends_with("/alternatelists") {
                Ok(json!([{"id":97,"dvd_release":true}]))
            } else {
                let name = if url.ends_with("alternateepisodes") {
                    "Pilot"
                } else {
                    "Other"
                };
                Ok(json!([{"id":1,"name":name,"season":1,"number":1,"runtime":50}]))
            }
        })
        .unwrap();
        assert_eq!(rows[1].source, "TVmaze DVD");
        assert!(confidence(&[&rows[0], &rows[1]], 3000, true, true).contains("Conflict"));
        assert!(confidence(&[&rows[1]], 3000, true, true).starts_with("High"));
        assert!(confidence(&[&rows[1]], 2400, true, true).contains("Review"));
        assert!(!confidence(&[&rows[1]], 3000, true, false).starts_with("High"));
    }
}
