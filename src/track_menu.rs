//! Draft changes stay local to the dialog until Apply. IDs are source indices
//! for FFmpeg and disc tracks, and output track numbers for season exports.
use crate::{bd, codecs::Kind, lang, look, rip};
use eframe::egui;
use std::collections::BTreeSet;

#[derive(Clone, Debug)]
pub struct Row {
    pub id: u64,
    pub group: usize,
    pub keep: bool,
    pub audio: bool,
    pub language: String,
    pub codec: String,
    pub title: String,
    pub channels: u32,
    pub lossless: bool,
    pub original: bool,
    pub default: bool,
    pub forced: bool,
    pub commentary: bool,
    pub partial: bool,
}
impl Row {
    pub fn new(id: u64, audio: bool, code: &str, codec: &str) -> Self {
        let name = lang::name(code);
        let language = if name.is_empty() {
            if code.is_empty() {
                "Unknown".into()
            } else {
                code.chars().take(24).collect()
            }
        } else {
            name
        };
        let codec = match codec {
            "truehd" | "A_TRUEHD" => "Dolby TrueHD",
            "A_AC3" | "ac3" => "Dolby Digital",
            "A_EAC3" | "eac3" => "Dolby Digital Plus",
            "A_DTS" | "dts" => "DTS",
            "A_FLAC" | "flac" => "FLAC",
            "S_HDMV/PGS" | "hdmv_pgs_subtitle" => "PGS",
            "S_TEXT/UTF8" | "subrip" => "Text (SRT)",
            other => other,
        };
        let lower = codec.to_ascii_lowercase();
        let lossless = ["truehd", "dts-hd ma", "master audio", "pcm", "flac", "alac"]
            .iter()
            .any(|s| lower.contains(s))
            && !lower.contains("adpcm");
        Self {
            id,
            group: 0,
            keep: true,
            audio,
            language,
            codec: codec.chars().take(60).collect(),
            title: String::new(),
            channels: 0,
            lossless,
            original: code == "qaa",
            default: false,
            forced: false,
            commentary: false,
            partial: false,
        }
    }
    fn rank(&self) -> (bool, bool, bool, bool, u32, bool) {
        (
            !self.partial,
            !(self.commentary || self.title.to_lowercase().contains("commentary")),
            self.original,
            self.lossless,
            self.channels,
            self.default,
        )
    }
    fn label(&self) -> String {
        let mut fields = vec![self.language.clone(), self.codec.clone()];
        if self.channels != 0 {
            fields.push(rip::channel_text(self.channels))
        }
        if self.audio && self.lossless {
            fields.push("Lossless".into())
        }
        if self.original {
            fields.push("Original".into())
        }
        if self.default {
            fields.push("Default".into())
        }
        if self.commentary {
            fields.push("Commentary".into())
        }
        if self.forced {
            fields.push("Forced".into())
        }
        if self.partial {
            fields.push("Some episodes only".into())
        }
        if !self.title.is_empty() && !fields.contains(&self.title) {
            fields.push(self.title.chars().take(64).collect())
        }
        fields.push(format!("#{}", self.id));
        fields.join("  ·  ")
    }
}
pub fn disc_rows(titles: &[bd::Title]) -> Vec<Row> {
    let mut rows = vec![];
    for (ti, t) in titles.iter().enumerate().filter(|(_, t)| t.selected) {
        for (i, tr) in t.tracks.iter().enumerate() {
            if tr.kind == Kind::Video || !tr.codec.can_save() {
                continue;
            }
            let mut r = Row::new(
                i as u64 + 1,
                tr.kind == Kind::Audio,
                &tr.lang,
                tr.codec.short_name(),
            );
            r.group = ti + 1;
            r.keep = tr.selected;
            r.channels = if r.audio { bd::channels_of(tr) } else { 0 };
            r.lossless = tr.codec.is_lossless();
            rows.push(r)
        }
    }
    rows
}
pub fn apply_disc(titles: &mut [bd::Title], rows: Vec<Row>) {
    for r in rows {
        if let Some(t) = titles.get_mut(r.group - 1).filter(|t| t.selected) {
            if let Some(tr) = t.tracks.get_mut(r.id as usize - 1) {
                tr.selected = r.keep;
            }
        }
    }
}
pub fn summary(rows: &[Row]) -> String {
    let count = |audio| rows.iter().filter(|r| r.audio == audio && r.keep).count();
    format!("{} audio · {} subtitles", count(true), count(false))
}
#[derive(Default)]
pub struct Picker {
    rows: Vec<Row>,
    open: bool,
    hint: String,
    subtitles: bool,
    season: bool,
}
impl Picker {
    pub fn start(&mut self, mut rows: Vec<Row>, hint: &str) {
        rows.sort_by_key(|r| (r.group, !r.audio, std::cmp::Reverse(r.rank())));
        self.season = false;
        self.subtitles = !rows.iter().any(|r| r.audio);
        self.rows = rows;
        self.hint = hint.into();
        self.open = true;
    }
    pub fn start_season(&mut self, rows: Vec<Row>) {
        self.start(
            rows,
            "Checked tracks are kept in the season movie and join previews.",
        );
        self.season = true;
    }
    fn deselect_partial(&mut self) {
        for row in &mut self.rows {
            if row.partial {
                row.keep = false;
            }
        }
    }
    fn season_filter(&mut self, ui: &mut egui::Ui) {
        let count = self.rows.iter().filter(|r| r.keep && r.partial).count();
        ui.horizontal_wrapped(|ui| {
            let button = egui::Button::new("Deselect tracks with gaps");
            if ui.add_enabled(count > 0, button)
                .on_hover_text("Uncheck audio and subtitles missing from any episode. Other selections stay unchanged.")
                .clicked()
            {
                self.deselect_partial();
            }
            let remaining = self.rows.iter().filter(|r| r.keep && r.partial).count();
            if remaining == 0 {
                ui.weak("All checked tracks are present in every episode.");
            } else {
                ui.label(format!("Audio and subtitles with gaps · {remaining} selected"));
            }
        });
        if self.rows.iter().any(|r| r.audio) && !self.rows.iter().any(|r| r.audio && !r.partial) {
            ui.colored_label(look::pal(ui).warn, "No audio track covers every episode. Keep enough tracks to provide sound in each episode.");
        }
    }
    fn best(&mut self) {
        let mut seen = BTreeSet::new();
        for r in self.rows.iter_mut().filter(|r| r.audio) {
            r.keep = seen.insert(r.group);
        }
    }
    fn valid(&self) -> bool {
        let selected: BTreeSet<_> = self
            .rows
            .iter()
            .filter(|r| r.audio && r.keep)
            .map(|r| r.group)
            .collect();
        self.rows
            .iter()
            .all(|r| !r.audio || selected.contains(&r.group))
    }
    pub fn show(&mut self, ctx: &egui::Context) -> Option<Vec<Row>> {
        if !self.open {
            return None;
        }
        let mut close = false;
        let mut apply = false;
        egui::Modal::new(egui::Id::unique("track_languages")).frame(look::dialog_frame(ctx)).show(ctx, |ui| {
            ui.set_width(740f32.min((ctx.content_rect().width() - 54.).max(220.)));
            close = look::dialog_header(ui, "Audio & subtitles");
            ui.label(&self.hint);
            if self.season {
                self.season_filter(ui);
            }
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.subtitles, false, "Audio");
                ui.selectable_value(&mut self.subtitles, true, "Subtitles");
                ui.label(summary(&self.rows));
            });
            let audio = !self.subtitles;
            let reserved = if self.season { 290. } else { 225. };
            egui::ScrollArea::vertical().id_salt(("tracks", audio)).max_height((ctx.content_rect().height() - reserved).max(90.)).show(ui, |ui| {
                if audio {
                    ui.label("Recommended tracks appear first. Ranking favors full coverage, main audio, original tags, lossless sound and channel count.");
                    if !self.rows.iter().any(|r| r.audio && r.original) {
                        ui.weak("Original language unknown. A default flag alone cannot identify the original soundtrack.");
                    }
                }
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Select all").clicked() {
                        for r in &mut self.rows {
                            if r.audio == audio {
                                r.keep = true
                            }
                        }
                    }
                    if ui.button("Clear all").clicked() {
                        for r in &mut self.rows {
                            if r.audio == audio {
                                r.keep = false
                            }
                        }
                    }
                    if audio && ui.button("Recommended only").clicked() {
                        self.best()
                    }
                    if !audio && ui.button("Forced only").clicked() {
                        for r in &mut self.rows {
                            if !r.audio {
                                r.keep = r.forced
                            }
                        }
                    }
                });
                let languages: BTreeSet<_> = self.rows.iter().filter(|r| r.audio == audio).map(|r| r.language.clone()).collect();
                if languages.is_empty() {
                    ui.weak("No matching tracks available.");
                    return;
                }
                ui.separator();
                ui.strong("Languages");
                ui.horizontal_wrapped(|ui| {
                    for lang in languages {
                        let mut on = false;
                        let mut off = false;
                        for r in self.rows.iter().filter(|r| r.audio == audio && r.language == lang) {
                            on |= r.keep;
                            off |= !r.keep
                        }
                        let mixed = on && off;
                        let mut all = on && !off;
                        if ui.add(egui::Checkbox::new(&mut all, &lang).indeterminate(mixed)).changed() {
                            for r in &mut self.rows {
                                if r.audio == audio && r.language == lang {
                                    r.keep = all
                                }
                            }
                        }
                    }
                });
                ui.separator();
                ui.strong("Individual tracks");
                let mut last = None;
                for r in self.rows.iter_mut().filter(|r| r.audio == audio) {
                    let first = last != Some(r.group);
                    last = Some(r.group);
                    if first && r.group > 0 {
                        ui.strong(format!("Title {}", r.group));
                    }
                    let label = r.label();
                    ui.horizontal_wrapped(|ui| {
                        ui.checkbox(&mut r.keep, label);
                        if first && audio {
                            ui.colored_label(look::pal(ui).ok, "Recommended");
                        }
                    });
                }
            });
            ui.separator();
            let valid = self.valid();
            if !valid {
                let warning = if self.season { "Choose audio on the Audio tab before applying." } else { "Keep at least one audio track for each title with sound." };
                ui.colored_label(look::pal(ui).warn, warning);
            }
            ui.horizontal(|ui| {
                apply = look::primary_button(ui, "Apply selection", valid).clicked();
                close |= ui.button("Cancel").clicked();
            });
        });
        if close || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.open = false;
            return None;
        }
        if apply {
            self.open = false;
            return Some(std::mem::take(&mut self.rows));
        }
        None
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn season_filter_preserves_manual_choices_and_handles_both_tabs() {
        let main = Row::new(1, true, "eng", "A_TRUEHD");
        let mut extra = Row::new(14, true, "eng", "A_AC3");
        extra.partial = true;
        let mut missing = Row::new(15, false, "nor", "S_HDMV/PGS");
        missing.partial = true;
        missing.forced = true;
        let mut off = Row::new(16, false, "eng", "S_HDMV/PGS");
        off.keep = false;
        let sub = Row::new(17, false, "nor", "S_HDMV/PGS");
        let mut picker = Picker::default();
        picker.start_season(vec![main, extra, missing, off, sub]);
        picker.subtitles = true;
        picker.deselect_partial();
        picker.deselect_partial();
        assert!(picker.valid());
        assert_eq!(
            picker
                .rows
                .iter()
                .filter(|r| r.keep)
                .map(|r| r.id)
                .collect::<Vec<_>>(),
            [1, 17]
        );
        picker.start(Vec::new(), "");
        assert!(!picker.season);
    }
    #[test]
    fn filtering_cannot_apply_a_silent_season() {
        let mut only = Row::new(1, true, "eng", "A_AC3");
        only.partial = true;
        let mut picker = Picker::default();
        picker.start_season(vec![only]);
        picker.deselect_partial();
        assert!(!picker.valid());
    }
    #[test]
    fn disc_keeps_video_and_unselected_titles() {
        use crate::codecs::Codec;
        let track = |codec, kind, lang: &str| bd::Track {
            pid: 0,
            codec,
            kind,
            lang: lang.into(),
            format: 0,
            rate: 0,
            selected: true,
            weight: 0,
            detail: None,
        };
        let mut titles = [0, 1, 2].map(|index| bd::Title {
            index,
            source: String::new(),
            items: vec![],
            duration: 0,
            chapters: vec![],
            size: 0,
            tracks: vec![
                track(Codec::H264, Kind::Video, ""),
                track(Codec::Ac3, Kind::Audio, "eng"),
                track(Codec::TrueHd, Kind::Audio, "eng"),
                track(Codec::Pgs, Kind::Subtitle, "ger"),
            ],
            selected: index != 1,
            name: String::new(),
            file_name: String::new(),
            menu_episode: None,
            angles: 1,
        });
        let mut menu = Picker::default();
        menu.start(disc_rows(&titles), "");
        assert_eq!(menu.rows.len(), 6);
        menu.best();
        for r in &mut menu.rows {
            if !r.audio {
                r.keep = false
            }
        }
        assert!(menu.valid());
        apply_disc(&mut titles, menu.rows);
        for t in titles {
            assert_eq!(
                t.tracks.iter().map(|r| r.selected).collect::<Vec<_>>(),
                [true, !t.selected, true, !t.selected]
            );
        }
    }
    #[test]
    fn original_is_not_inferred_from_default() {
        let mut first = Row::new(1, true, "eng", "A_AC3");
        first.default = true;
        let mut hd = Row::new(2, true, "eng", "A_TRUEHD");
        hd.channels = 8;
        let mut menu = Picker::default();
        menu.start(vec![first, hd, Row::new(3, false, "nor", "S_HDMV/PGS")], "");
        menu.best();
        assert_eq!(menu.rows[0].id, 2);
        assert!(!menu.rows[0].original);
        assert!(!menu.rows[1].keep);
        assert!(menu.rows[2].keep);
        menu.rows[0].keep = false;
        assert!(!menu.valid());
    }
}
