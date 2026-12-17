//! A separate native process, without a drive monitor or access to the main window state.
use crate::{
    look,
    mkv::intro::{
        self,
        season::{self, Selection},
    },
    optimizer::{self, Encoder, Job, Media, Result},
};
use eframe::egui;
use std::{
    path::PathBuf,
    process::{Command, Stdio},
    sync::{mpsc, Arc},
    time::Duration,
};

pub fn launch() -> std::io::Result<()> {
    let mut c = Command::new(std::env::current_exe()?);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        c.process_group(0);
    }
    let mut child = c
        .arg("--video-optimizer")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}
pub fn open() -> eframe::Result {
    let viewport = look::native_window()
        .with_title("MKVCraft · Video Optimizer")
        .with_icon(
            eframe::icon_data::from_png_bytes(include_bytes!("../packaging/mkvcraft.png"))
                .expect("icon"),
        )
        .with_inner_size([1040., 620.])
        .with_min_inner_size([380., 320.])
        .with_maximized(cfg!(windows));
    eframe::run_native(
        "MKVCraft Video Optimizer",
        eframe::NativeOptions {
            viewport,
            wgpu_options: crate::steady_graphics(),
            ..Default::default()
        },
        Box::new(|cc| {
            install_style(&cc.egui_ctx);
            look::set_theme(&cc.egui_ctx, crate::settings::Settings::load().theme);
            Ok(Box::new(Window::default()))
        }),
    )
}
fn install_style(ctx: &egui::Context) {
    look::install(ctx);
    for theme in [egui::Theme::Light, egui::Theme::Dark] {
        ctx.style_mut_of(theme, |style| {
            for kind in [egui::TextStyle::Body, egui::TextStyle::Button] {
                if let Some(font) = style.text_styles.get_mut(&kind) {
                    font.size = 15.;
                }
            }
        });
    }
}
enum Event {
    Season(Arc<season::Plan>),
    SeasonJoin(usize, tempfile::TempDir),
    Movie(PathBuf, u64),
    Playlist(PathBuf, u64),
    Intro(Arc<intro::Episode>),
    Join(tempfile::TempDir),
    Edited(PathBuf, u64),
    Detected(Vec<Encoder>),
    Analyzed(Arc<Media>),
    Estimated(optimizer::Estimate),
    Sample(optimizer::Sample),
    Saved(String),
}
#[derive(Default)]
struct Window {
    picker: crate::track_menu::Picker,
    tab: Tab,
    season: SeasonPane,
    intro: IntroPane,
    encoders: Vec<Encoder>,
    encoder: usize,
    quality: usize,
    gpu_decode: bool,
    source: PathBuf,
    output: PathBuf,
    media: Option<Arc<Media>>,
    task: Option<(Job, mpsc::Receiver<Result<Event>>)>,
    note: String,
    error: bool,
    estimate: Option<optimizer::Estimate>,
    allow_growth: bool,
    started: Option<std::time::Instant>,
    full: Option<Job>,
    saved: bool,
    sampling: bool,
    scene_start: String,
    scene_length: u32,
    sample: Option<optimizer::Sample>,
    scene_job: Option<Job>,
}
impl Window {
    fn start(&mut self, title: &str, f: impl FnOnce(&Job) -> Result<Event> + Send + 'static) {
        self.started = Some(std::time::Instant::now());
        let job = Job::default();
        job.progress.lock().unwrap().0 = title.into();
        self.note.clear();
        self.error = false;
        let (tx, rx) = mpsc::channel();
        self.task = Some((job.clone(), rx));
        std::thread::spawn(move || {
            let _ = tx.send(f(&job));
        });
    }
    fn detect(&mut self) {
        self.invalidate();
        self.start("Checking FFmpeg and hardware", |job| {
            optimizer::detect(job).map(Event::Detected)
        });
    }
    fn analyze(&mut self, path: PathBuf) {
        self.invalidate();
        self.media = None;
        self.source = path.clone();
        let mut name = path.file_stem().unwrap_or_default().to_owned();
        name.push(".optimized.mkv");
        self.output = path.with_file_name(name);
        self.start("Reading MKV metadata", move |job| {
            optimizer::analyze(job, &path)
                .map(Arc::new)
                .map(Event::Analyzed)
        });
    }
    fn poll(&mut self, ctx: &egui::Context) {
        let Some((_, rx)) = &self.task else { return };
        ctx.request_repaint_after(Duration::from_millis(120));
        if ctx.input(|i| i.viewport().close_requested()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.note =
                "Cancel the task before closing this window. You can minimize it while it works."
                    .into();
        }
        let result = match rx.try_recv() {
            Ok(v) => v,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(_) => Err("Worker stopped unexpectedly.".into()),
        };
        self.task = None;
        self.note.clear();
        match result {
            Ok(Event::Season(p)) => self.season.review(p),
            Ok(Event::SeasonJoin(i, d)) => {
                self.season.preview = Some((i, d));
                self.note = "Join ready. Use Play preview beside that episode.".into();
            }
            Ok(Event::Playlist(path, n)) => {
                self.season.saved = Some(path);
                self.note = format!("VLC playlist saved • {n} bytes • Original MKVs unchanged");
            }
            Ok(Event::Movie(path, n)) => {
                self.season.saved = Some(path);
                self.note = format!("Season saved and verified • {}", optimizer::size(n));
            }
            Ok(Event::Intro(ep)) => {
                (self.intro.left, self.intro.right) = ep.suggestion.unwrap_or((0, 1));
                self.intro.found = Some(ep);
            }
            Ok(Event::Join(dir)) => {
                self.intro.preview = Some(dir);
                self.note = "Preview ready. Play it before saving.".into();
            }
            Ok(Event::Edited(path, n)) => {
                self.intro.saved = Some(path);
                self.note = format!("Saved and verified {}", optimizer::size(n));
            }
            Ok(Event::Detected(list)) => {
                self.encoders = list;
                self.encoder = 0;
                self.quality = 1;
            }
            Ok(Event::Analyzed(m)) => {
                self.scene_start = "00:00:00".into();
                self.scene_length = (m.duration.floor() as u32).clamp(1, 15);
                self.media = Some(m);
                if self.encoders.is_empty() {
                    self.detect();
                }
            }
            Ok(Event::Sample(s)) => {
                self.estimate = Some(s.estimate.clone());
                self.sample = Some(s);
            }
            Ok(Event::Estimated(e)) => self.estimate = Some(e),
            Ok(Event::Saved(msg)) => {
                self.saved = true;
                self.note = format!(
                    "{}\nCompleted in {}",
                    msg,
                    optimizer::clock(self.started.unwrap().elapsed().as_secs_f64())
                )
            }
            Err(e) => {
                self.note = e;
                self.error = true;
            }
        }
    }
    fn invalidate(&mut self) {
        self.sample = None;
        self.scene_job = None;
        self.full = None;
        self.saved = false;
        self.sampling = false;
        self.estimate = None;
        self.allow_growth = false;
        self.note.clear();
        self.error = false;
    }
    fn choices(&mut self, ui: &mut egui::Ui) {
        let p = look::pal(ui);
        let old = (self.encoder, self.quality, self.gpu_decode);
        ui.horizontal_wrapped(|ui| {
            if let Some(enc) = self.encoders.get(self.encoder) {
                egui::ComboBox::from_id_salt("codec")
                    .width(ui.available_width().min(295.))
                    .selected_text(enc.label())
                    .show_ui(ui, |ui| {
                        for (i, e) in self.encoders.iter().enumerate() {
                            ui.selectable_value(&mut self.encoder, i, e.label())
                                .on_hover_text(e.codec);
                        }
                    });
            }
            if ui.button("Rescan encoders").clicked() {
                self.detect();
            }
        });
        if let Some(enc) = self.encoders.get(self.encoder) {
            let cpu = enc.codec.starts_with("lib");
            ui.label(if enc.format() == "AV1" {
                "AV1 targets smaller files. Check AV1 support on your TV or media player."
            } else {
                "HEVC works on many 4K TVs. An existing HEVC movie may shrink very little."
            });
            if cpu {
                ui.weak("Software encoding uses the CPU and can take much longer. Compare samples before choosing.");
            } else {
                ui.checkbox(&mut self.gpu_decode, "Also use the GPU to decode the source")
                    .on_hover_text("Video encoding already uses this GPU. Disable decoding if the driver rejects your file.");
            }
        }
        ui.add_space(4.);
        ui.horizontal_wrapped(|ui| {
            for (i, q) in ["Keep more detail", "Balanced", "Save more space"]
                .iter()
                .enumerate()
            {
                ui.selectable_value(&mut self.quality, i, *q);
            }
        });
        ui.colored_label(
            p.strong,
            [
                "Finer detail and grain. The output can be larger than the original.",
                "Recommended starting point. Moderate compression for everyday viewing.",
                "Higher compression. Look for softer grain and banding in dark scenes.",
            ][self.quality],
        );
        if old != (self.encoder, self.quality, self.gpu_decode) {
            self.invalidate();
        }
    }
    fn selected_scene(&self, duration: f64) -> Result<optimizer::Scene> {
        let scene = optimizer::Scene {
            start: optimizer::timestamp(&self.scene_start)?,
            length: self.scene_length,
        };
        scene.validate(duration)?;
        Ok(scene)
    }
    fn scene_controls(&mut self, ui: &mut egui::Ui) {
        let p = look::pal(ui);
        let Some(m) = self.media.clone() else {
            ui.weak("Open a movie to choose a scene and compare two playable clips.");
            return;
        };
        let old = (self.scene_start.clone(), self.scene_length);
        ui.horizontal_wrapped(|ui| {
            ui.label("Start");
            ui.add(
                egui::TextEdit::singleline(&mut self.scene_start)
                    .desired_width(88.)
                    .hint_text("HH:MM:SS"),
            );
            ui.label("Length");
            ui.add(
                egui::DragValue::new(&mut self.scene_length)
                    .range(1..=120)
                    .suffix(" s"),
            );
            for n in [10, 30, 60] {
                if ui.small_button(format!("{n}s")).clicked() {
                    self.scene_length = n;
                }
            }
        });
        let max = (m.duration - self.scene_length as f64).max(0.) as u64;
        let mut t = optimizer::timestamp(&self.scene_start)
            .unwrap_or_default()
            .min(max);
        ui.horizontal(|ui| {
            ui.label("00:00:00");
            ui.spacing_mut().slider_width = (ui.available_width() - 88.).max(90.);
            if ui
                .add(egui::Slider::new(&mut t, 0..=max).show_value(false))
                .changed()
            {
                self.scene_start = optimizer::timecode(t);
            }
            ui.label(optimizer::timecode(max));
        });
        if old.0 != self.scene_start || old.1 != self.scene_length {
            self.invalidate()
        }
        if let Err(reason) = self.selected_scene(m.duration) {
            ui.colored_label(p.warn, reason);
        }
        ui.weak("Create a sample to compare two clips beside the output file. Both start at the preceding keyframe.");
        if let Some(s) = &self.sample {
            ui.colored_label(
                p.ok,
                format!(
                    "Verified {} frames  ·  {:.2} s  ·  {}",
                    s.frames,
                    s.duration,
                    optimizer::delta(s.original, s.optimized)
                ),
            );
            ui.label(format!(
                "Actual start {}.{:03}  ·  {} → {}",
                optimizer::timecode(s.actual_start as u64),
                (s.actual_start.fract() * 1000.).round() as u32,
                optimizer::size(s.original),
                optimizer::size(s.optimized)
            ));
            ui.horizontal_wrapped(|ui| {
                for (label, file) in [
                    ("Play original", "Original.mkv"),
                    ("Play optimized", "Optimized.mkv"),
                    ("Open folder", ""),
                ] {
                    let target = if file.is_empty() {
                        s.folder.clone()
                    } else {
                        s.folder.join(file)
                    };
                    if ui
                        .button(label)
                        .on_hover_text(target.display().to_string())
                        .clicked()
                    {
                        let opener = if cfg!(windows) {
                            "explorer.exe"
                        } else if cfg!(target_os = "macos") {
                            "/usr/bin/open"
                        } else {
                            "xdg-open"
                        };
                        match Command::new(opener)
                            .arg(&target)
                            .stdin(Stdio::null())
                            .stdout(Stdio::null())
                            .stderr(Stdio::null())
                            .spawn()
                        {
                            Ok(mut child) => {
                                std::thread::spawn(move || {
                                    let _ = child.wait();
                                });
                            }
                            Err(_) => {
                                self.note =
                                    format!("Open the sample manually at {}", target.display())
                            }
                        }
                    }
                }
            });
            ui.add(
                egui::Label::new(format!(
                    "Saved in {}",
                    s.folder.file_name().unwrap_or_default().to_string_lossy()
                ))
                .truncate(),
            )
            .on_hover_text(s.folder.display().to_string());
        }
    }
    fn forecast(&mut self, ui: &mut egui::Ui) {
        use optimizer::{clock, delta, size};
        let p = look::pal(ui);
        let Some(m) = self.media.as_ref() else {
            ui.weak("Open an MKV to measure how much space you could save.");
            return;
        };
        let free = crate::rip::free_space(&self.output);
        if let Some(e) = &self.estimate {
            if self.sample.is_some() && e.scenes == 1 {
                ui.weak("Projected from your one scene. Use the three-scene estimate for a broader comparison.");
            }
            let growth = e.bytes >= m.len;
            ui.horizontal_wrapped(|ui| {
                ui.label(look::heading(delta(m.len, e.bytes), 21.).color(if growth {
                    p.warn
                } else {
                    p.ok
                }));
                ui.separator();
                ui.label(look::heading(format!("About {}", clock(e.seconds)), 18.).color(p.strong));
            });
            ui.label(format!(
                "{} original   →   {} estimated   ·   {} {}, {} sampled",
                size(m.len),
                size(e.bytes),
                e.scenes,
                if e.scenes == 1 { "scene" } else { "scenes" },
                clock(e.sampled)
            ));
            if e.scenes > 1 {
                ui.label(format!(
                    "Scene estimates span {} to {}. Actual size and time vary.",
                    size(e.low),
                    size(e.high)
                ));
            }
            if growth {
                ui.checkbox(
                    &mut self.allow_growth,
                    "Proceed even though the copy may not save space",
                );
            }
            if free.is_some_and(|f| f < e.high) {
                ui.colored_label(
                    p.warn,
                    "Free space is below the largest scene estimate. Choose a larger destination.",
                );
            }
        } else {
            ui.label("Test up to three scenes automatically. Temporary clips are removed after verification.");
        }
        if let Some(bytes) = free {
            ui.weak(format!("{} free at destination", size(bytes)));
        }
    }
    fn preservation(&self, ui: &mut egui::Ui) {
        let p = look::pal(ui);
        let Some(m) = &self.media else { return };
        look::card(ui, "What changes and what stays", |ui| {
            ui.colored_label(
                p.warn,
                "Video is lossy. Fine detail and film grain can change.",
            );
            ui.label(
                "The original stays untouched. Selected audio and subtitles are copied without re-encoding.",
            );
            ui.separator();
            let active = self.task.is_some();
            let blocked = m.blocked.is_some();
            let sampled = self.full.is_none() && self.estimate.is_some();
            let custom = self.full.is_none() && self.scene_job.is_some();
            let checks = self
                .full
                .as_ref()
                .or(self.scene_job.as_ref())
                .map(|j| j.checks.lock().unwrap().clone())
                .unwrap_or_default();
            ui.strong(if blocked {
                "Conversion blocked"
            } else if self.saved {
                "Finished file"
            } else if self.error {
                "Job stopped · no new file"
            } else if self.full.is_some() {
                "Full file checks"
            } else if custom && active {
                "Checking the selected scene"
            } else if custom {
                "Verified scene only"
            } else if sampled {
                "Automatic sample results"
            } else if active && self.sampling {
                "Testing short scenes"
            } else {
                "Before conversion"
            });
            if custom {
                ui.weak("Only packets present in this scene can be verified. Chapters, artwork and attachments are checked on the full copy.");
            } else if sampled {
                ui.weak("Sample checks cover video and audio. Subtitles, chapters and attachments need a full run.");
            }
            let width = (ui.available_width() - 156.).max(130.);
            egui::Grid::new("optimizer-preservation")
                .num_columns(2)
                .striped(true)
                .spacing([10., 3.])
                .max_col_width(width)
                .show(ui, |ui| {
                    ui.strong("Test");
                    ui.strong("Result");
                    ui.end_row();
                    let mut row = |label: &str, status: &str, color: egui::Color32| {
                        ui.add(egui::Label::new(label).wrap());
                        ui.colored_label(color, status);
                        ui.end_row();
                    };
                    row("Video detail", "Lossy", p.warn);
                    let check = |key: &str, plan: &'static str| -> (&'static str, egui::Color32) {
                        if blocked {
                            return ("Blocked", p.warn);
                        }
                        if custom && matches!(key, "layout" | "artwork") {
                            return ("Full copy only", p.muted);
                        }
                        if custom
                            && key == "subtitle"
                            && self.sample.as_ref().is_some_and(|s| s.subtitle_tracks == 0)
                        {
                            return ("None in scene", p.muted);
                        }
                        if let Some(ok) = checks.get(key) {
                            if custom && *ok {
                                return ("Sample passed", p.ok);
                            }
                            if !ok {
                                return ("Failed", p.warn);
                            }
                            return (
                                match key {
                                    "hardware" | "encode" => "Passed",
                                    "size" | "time" => "Preserved",
                                    _ => "Verified",
                                },
                                p.ok,
                            );
                        }
                        if self.error {
                            return ("Unchecked", p.muted);
                        }
                        if sampled && !matches!(key, "artwork" | "layout" | "subtitle") {
                            return ("Sample passed", p.ok);
                        }
                        if active {
                            return ("Pending", p.muted);
                        }
                        (plan, p.muted)
                    };
                    if let Some(enc) = self.encoders.get(self.encoder) {
                        if checks.contains_key("cpu_decode_fallback") {
                            row("Video decoding", "CPU fallback", p.muted);
                        } else if self.gpu_decode && !enc.codec.starts_with("lib") {
                            let (status, color) = if enc.device.is_some() {
                                check("hardware", "Requested")
                            } else {
                                ("Requested", p.muted)
                            };
                            row("Hardware decoding", status, color);
                        } else {
                            row("Video decoding", "CPU", p.muted);
                        }
                        let (status, color) = check("encode", "Selected");
                        row(&format!("{} encoding", enc.label()), status, color);
                    }
                    for (id, mut name) in m.checklist() {
                        if custom && id == "subtitle" {
                            if let Some(s) = &self.sample {
                                name = format!("{} · {} active", name, s.subtitle_tracks);
                            }
                        }
                        let (status, color) = check(
                            id,
                            match id {
                                "audio" | "subtitle" | "artwork" => "Copy unchanged",
                                "layout" => "Keep and check",
                                _ => "Verify match",
                            },
                        );
                        row(&name, status, color);
                    }
                    let (status, color) = if self.full.is_none() && (self.sampling || sampled) {
                        ("Not started", p.muted)
                    } else if blocked {
                        ("Blocked", p.warn)
                    } else if self.saved {
                        ("Completed", p.ok)
                    } else if active {
                        ("Running", p.text)
                    } else if self.error {
                        if self.note.starts_with("Cancelled") {
                            ("Cancelled", p.warn)
                        } else {
                            ("Failed", p.warn)
                        }
                    } else if sampled {
                        ("Samples only", p.muted)
                    } else {
                        ("Not started", p.muted)
                    };
                    row("Full conversion", status, color);
                });
            ui.separator();
            ui.weak("Watch both clips for detail, grain and playback compatibility. Detected Dolby Vision or HDR10+ blocks conversion.");
        });
    }
    fn section(ui: &mut egui::Ui, title: &str, body: impl FnOnce(&mut egui::Ui)) {
        look::card(ui, "", |ui| {
            ui.label(look::heading(title, 16.).color(look::pal(ui).strong));
            ui.add_space(3.);
            body(ui)
        });
    }
    fn controls(&mut self, ui: &mut egui::Ui) {
        let p = look::pal(ui);
        let busy = self.task.is_some();
        ui.add_enabled_ui(!busy, |ui| {
            Self::section(ui, "1. Choose a movie", |ui| {
                ui.horizontal_wrapped(|ui| {
                    if look::primary_button(ui, "Open MKV…", true).clicked() {
                        if let Some(path) = rfd::FileDialog::new()
                            .add_filter("Matroska", &["mkv"])
                            .pick_file()
                        {
                            self.analyze(path);
                        }
                    }
                    if let Some(name) = self.source.file_name() {
                        ui.add(egui::Label::new(egui::RichText::new(name.to_string_lossy()).strong()).truncate())
                            .on_hover_text(self.source.display().to_string());
                    } else {
                        ui.weak("Choose a local MKV. Your original stays untouched.");
                    }
                });
                if let Some(m) = &self.media {
                    ui.label(format!("Source · {}", m.summary));
                    ui.horizontal_wrapped(|ui| {
                        if ui.button("Audio & subtitles…").clicked() {
                            self.picker.start(m.tracks.clone(), "Keep checked tracks in the estimate, sample and finished MKV. Your source stays unchanged.");
                        }
                        ui.label(format!("Keeping {}", crate::track_menu::summary(&m.tracks)));
                    });
                    if let Some(reason) = &m.blocked {
                        ui.colored_label(p.warn, reason);
                    }
                    ui.horizontal_wrapped(|ui| {
                        if ui.button("Change output…").clicked() {
                            if let Some(path) = rfd::FileDialog::new()
                                .set_directory(self.output.parent().unwrap_or(&self.output))
                                .set_file_name(
                                    self.output
                                        .file_name()
                                        .unwrap_or_default()
                                        .to_string_lossy(),
                                )
                                .add_filter("Matroska", &["mkv"])
                                .save_file()
                            {
                                self.output = path;
                                self.invalidate();
                            }
                        }
                        if let Some(name) = self.output.file_name() {
                            ui.add(egui::Label::new(name.to_string_lossy()).truncate())
                                .on_hover_text(self.output.display().to_string());
                        }
                    });
                }
            });
            if self.media.is_none() {
                return;
            }
            ui.add_space(7.);
            Self::section(ui, "2. Choose format and quality", |ui| self.choices(ui));
            ui.add_space(7.);
            Self::section(ui, "3. Compare a scene (optional)", |ui| self.scene_controls(ui));
        });
    }
    fn review(&mut self, ui: &mut egui::Ui) {
        if self.media.is_none() {
            return;
        }
        Self::section(ui, "4. Review the output", |ui| {
            ui.add(egui::Label::new(self.output.display().to_string()).wrap());
            if !self.saved {
                self.forecast(ui);
            }
        });
        ui.add_space(7.);
        self.preservation(ui);
    }
    fn actions(&mut self, ui: &mut egui::Ui) {
        let p = look::pal(ui);
        if let Some((job, _)) = &self.task {
            let (stage, f) = job.progress.lock().unwrap().clone();
            look::bar(ui, &stage, f);
            let elapsed = self.started.map_or(0., |s| s.elapsed().as_secs_f64());
            ui.horizontal_wrapped(|ui| {
                if ui.button("Cancel task").clicked() {
                    job.cancel();
                }
                ui.label(format!("Elapsed {}", optimizer::clock(elapsed)));
                if let Some(e) = &self.estimate {
                    let remaining = e.seconds - elapsed;
                    if remaining > 0. {
                        ui.label(format!("About {} remaining", optimizer::clock(remaining)));
                    } else {
                        ui.weak("Taking longer than estimated");
                    }
                }
            });
        } else if let Some(movie) = self.media.clone() {
            let ready = movie.blocked.is_none() && self.encoders.get(self.encoder).is_some();
            let scene = self.selected_scene(movie.duration);
            let conflict = self.output.symlink_metadata().is_ok();
            let permitted = self.estimate.as_ref().is_none_or(|e| {
                (self.allow_growth || e.bytes < movie.len)
                    && crate::rip::free_space(&self.output).is_none_or(|free| free >= e.bytes)
            });
            if conflict && !self.saved {
                ui.colored_label(p.warn, "Output exists. Choose Change output… in step 1.");
            } else if !permitted {
                ui.colored_label(
                    p.warn,
                    "Check space and confirm any size increase in step 4.",
                );
            }
            let compact = ui.available_width() < 580.;
            ui.horizontal_wrapped(|ui| {
                let sample = look::primary_button(
                    ui,
                    if compact { "Sample" } else { "Create sample" },
                    ready && scene.is_ok(),
                )
                .on_hover_text("Save and verify just the scene in step 3.")
                .clicked();
                let measure = ui
                    .add_enabled(
                        ready,
                        egui::Button::new(if compact {
                            "Estimate"
                        } else {
                            "Estimate size & time"
                        })
                        .min_size(egui::vec2(0., 30.)),
                    )
                    .on_hover_text("Test up to three short scenes without saving a movie.")
                    .clicked();
                let save = ui
                    .add_enabled(
                        ready && !conflict && permitted,
                        egui::Button::new("Optimize full movie").min_size(egui::vec2(0., 30.)),
                    )
                    .on_hover_text("Encode the entire movie into a new MKV.")
                    .clicked();
                if sample || measure || save {
                    let m = movie;
                    let enc = self.encoders[self.encoder].clone();
                    let q = self.quality;
                    let gpu = self.gpu_decode;
                    if sample {
                        let Ok(scene) = scene else { return };
                        let out = self.output.clone();
                        self.invalidate();
                        self.sampling = true;
                        self.start("Preparing your scene", move |job| {
                            let folder = out.parent().ok_or("Choose an output folder.")?;
                            optimizer::sample(
                                job,
                                &m,
                                folder,
                                scene,
                                optimizer::Settings {
                                    encoder: &enc,
                                    quality: q,
                                    gpu,
                                },
                            )
                            .map(Event::Sample)
                        });
                        self.scene_job = self.task.as_ref().map(|(job, _)| job.clone());
                    } else if measure {
                        self.full = None;
                        self.saved = false;
                        self.estimate = None;
                        self.scene_job = None;
                        self.allow_growth = false;
                        self.sampling = true;
                        self.start("Preparing samples", move |job| {
                            optimizer::estimate(job, &m, &enc, q, gpu).map(Event::Estimated)
                        });
                    } else {
                        self.saved = false;
                        self.sampling = false;
                        let dest = self.output.clone();
                        self.start("Starting checks", move |job| {
                            optimizer::encode(job, &m, &dest, &enc, q, gpu).map(Event::Saved)
                        });
                        self.full = self.task.as_ref().map(|(job, _)| job.clone());
                    }
                }
            });
        }
        if !self.note.is_empty() {
            let color = if self.error { p.warn } else { p.ok };
            let summary = self.note.lines().next().unwrap_or_default();
            ui.add(egui::Label::new(egui::RichText::new(summary).color(color)).truncate())
                .on_hover_text(&self.note);
        }
    }
}
impl eframe::App for Window {
    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        self.render(ui);
    }
}
impl Window {
    fn render(&mut self, ui: &mut egui::Ui) {
        self.poll(ui.ctx());
        if let Some(rows) = self.picker.show(ui.ctx()) {
            match self.tab {
                Tab::Optimize => {
                    if let Some(m) = self.media.as_mut() {
                        Arc::make_mut(m).tracks = rows;
                        self.invalidate();
                    }
                }
                Tab::Season => {
                    if let Some(plan) = self.season.plan.as_mut() {
                        match Arc::make_mut(plan).select(rows) {
                            Ok(()) => {
                                self.season.invalidate();
                                self.note.clear();
                                self.error = false;
                            }
                            Err(e) => {
                                self.note = e.to_string();
                                self.error = true;
                            }
                        }
                    }
                }
                Tab::Intro => (),
            }
        }
        egui::Panel::top("optimizer_tabs").show(ui, |ui| {
            ui.add_enabled_ui(self.task.is_none(), |ui| {
                ui.horizontal_wrapped(|ui| {
                    let old = self.tab;
                    ui.selectable_value(&mut self.tab, Tab::Optimize, "Optimize");
                    ui.selectable_value(&mut self.tab, Tab::Intro, "Intro removal");
                    ui.selectable_value(&mut self.tab, Tab::Season, "Season Movie");
                    if old != self.tab {
                        self.note.clear();
                        self.error = false
                    }
                });
            });
        });
        if self.tab == Tab::Season {
            if self.task.is_some() || !self.note.is_empty() {
                egui::Panel::bottom("season_status").show(ui, |ui| {
                    if let Some((job, _)) = &self.task {
                        let (stage, f) = job.progress.lock().unwrap().clone();
                        look::bar(ui, &stage, f);
                        if ui.button("Cancel task").clicked() {
                            job.cancel();
                        }
                    }
                    if !self.note.is_empty() {
                        let p = look::pal(ui);
                        ui.colored_label(if self.error { p.warn } else { p.ok }, &self.note);
                    }
                });
            }
            egui::CentralPanel::default().show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("season")
                    .show(ui, |ui| self.season_panel(ui));
            });
            return;
        }
        if self.tab == Tab::Intro {
            egui::CentralPanel::default().show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("intro_tab")
                    .show(ui, |ui| self.intro_panel(ui));
            });
            return;
        }
        self.movie_panel(ui);
    }
    fn movie_panel(&mut self, ui: &mut egui::Ui) {
        if self.media.is_some() || self.task.is_some() || !self.note.is_empty() {
            egui::Panel::bottom("optimizer_actions")
                .resizable(false)
                .show(ui, |ui| {
                    ui.add_space(4.);
                    self.actions(ui);
                    ui.add_space(4.);
                });
        }
        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical()
                .id_salt("optimizer_workspace")
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    if self.media.is_none() {
                        ui.label(look::heading("Video Optimizer", 24.));
                        ui.label(
                            "Choose AV1 or HEVC, compare a short sample, then save a smaller copy.",
                        );
                        ui.add_space(10.);
                    }
                    if !self.note.is_empty() {
                        ui.colored_label(
                            if self.error {
                                look::pal(ui).warn
                            } else {
                                look::pal(ui).ok
                            },
                            &self.note,
                        );
                    }
                    if self.media.is_some() && ui.available_width() >= 940. {
                        ui.columns(2, |cols| {
                            self.controls(&mut cols[0]);
                            self.review(&mut cols[1]);
                        });
                    } else {
                        self.controls(ui);
                        ui.add_space(8.);
                        self.review(ui);
                    }
                });
        });
    }
}

#[derive(Default)]
struct IntroPane {
    episode: PathBuf,
    other: PathBuf,
    found: Option<Arc<intro::Episode>>,
    left: usize,
    right: usize,
    preview: Option<tempfile::TempDir>,
    reviewed: bool,
    saved: Option<PathBuf>,
}
impl IntroPane {
    fn reset(&mut self) {
        self.preview = None;
        self.reviewed = false;
        self.saved = None;
    }
    fn pick(ui: &mut egui::Ui, title: &str, file: &mut PathBuf) -> bool {
        let mut changed = false;
        ui.horizontal_wrapped(|ui| {
            if ui.button(title).clicked() {
                if let Some(p) = rfd::FileDialog::new()
                    .add_filter("Matroska", &["mkv"])
                    .pick_file()
                {
                    *file = p;
                    changed = true
                }
            }
            if let Some(name) = file.file_name() {
                ui.strong(name.to_string_lossy())
                    .on_hover_text(file.display().to_string());
            } else {
                ui.weak("No episode selected");
            }
        });
        changed
    }
    fn chapter_buttons(ui: &mut egui::Ui, ep: &intro::Episode) -> Option<(usize, usize)> {
        let mut chosen = None;
        let stamp = |ms: u64| format!("{}.{:03}", optimizer::timecode(ms / 1000), ms % 1000);
        for &(l, r) in &ep.chapter_cuts {
            let start = ep.keys[l];
            let end = ep.keys[r];
            ui.horizontal_wrapped(|ui|{
                if ui.button(format!("Select chapter {} – {}",stamp(start),stamp(end))).on_hover_text("Set this removal range and keep the preceding footage. Preview before saving.").clicked(){
                    chosen=Some((l,r));
                }
                if l>0&&start<=15000&&ep.keys[0]==0&&ui.button(format!("Include first {:.3} s too",start as f64/1000.)).on_hover_text(format!("Select the entire opening from zero to {}",stamp(end))).clicked(){
                    chosen=Some((0,r));
                }
            });
        }
        chosen
    }
    fn point(
        ui: &mut egui::Ui,
        title: &str,
        pos: &mut usize,
        range: std::ops::RangeInclusive<usize>,
        keys: &[u64],
    ) {
        ui.horizontal_wrapped(|ui| {
            ui.label(title);
            if ui
                .add_enabled(*pos > *range.start(), egui::Button::new("−"))
                .clicked()
            {
                *pos -= 1
            }
            if ui
                .add_enabled(*pos < *range.end(), egui::Button::new("+"))
                .clicked()
            {
                *pos += 1
            }
            let ms = keys[*pos];
            ui.strong(format!(
                "{}.{:03}",
                optimizer::timecode(ms / 1000),
                ms % 1000
            ));
            ui.add(egui::Slider::new(pos, range).show_value(false));
        });
    }
}
impl Window {
    fn intro_panel(&mut self, ui: &mut egui::Ui) {
        let p = look::pal(ui);
        ui.label(look::heading("Remove a repeated intro", 23.).color(p.strong));
        ui.label("Open a finished episode. Add another episode for comparison if available. Originals stay untouched.");
        ui.add_space(10.);
        let busy = self.task.is_some();
        ui.add_enabled_ui(!busy, |ui| {
            Self::section(ui, "1. Choose episodes", |ui| {
                let mut changed = IntroPane::pick(ui, "Episode to edit…", &mut self.intro.episode);
                if !self.source.as_os_str().is_empty() && self.intro.episode != self.source && ui.button("Use the movie open in Video Optimizer").clicked() {
                    self.intro.episode = self.source.clone();
                    changed = true;
                }
                changed |= IntroPane::pick(ui, "Compare with…", &mut self.intro.other);
                if !self.intro.other.as_os_str().is_empty() && ui.small_button("Clear comparison").clicked() {
                    self.intro.other.clear();
                    changed = true
                }
                if changed {
                    self.intro.found = None;
                    self.intro.reset();
                    self.note.clear()
                }
                ui.label("Compares video patterns, chapter boundaries and Dolby Digital audio in the first 10 minutes. Preview the suggested cut.");
                ui.weak("With one episode, chapter names and video transitions can suggest a range. A second episode helps distinguish recaps from credits.");
                let reference = (!self.intro.other.as_os_str().is_empty()).then(|| self.intro.other.clone());
                if ui
                    .add_enabled(
                        !self.intro.episode.as_os_str().is_empty(),
                        egui::Button::new(if reference.is_some() { "Find shared intro" } else { "Find possible intro" }).min_size(egui::vec2(180., 32.)),
                    )
                    .clicked()
                {
                    self.intro.found = None;
                    self.intro.reset();
                    let path = self.intro.episode.clone();
                    self.start("Reading episodes", move |job| intro::detect(job, &path, reference.as_deref()).map(|v| Event::Intro(Arc::new(v))).map_err(|e| e.to_string()));
                }
            });
            ui.add_space(10.);
            Self::section(ui, "2. Review the cut", |ui| {
                let Some(ep) = self.intro.found.clone() else {
                    ui.weak("After scanning, adjust the first and last keyframes and preview the join.");
                    return;
                };
                ui.label(&ep.note);
                let old = (self.intro.left, self.intro.right);
                if let Some(pair) = IntroPane::chapter_buttons(ui, &ep) {
                    (self.intro.left, self.intro.right) = pair;
                }
                IntroPane::point(ui, "Stop here", &mut self.intro.left, 0..=self.intro.right - 1, &ep.keys);
                IntroPane::point(ui, "Resume here", &mut self.intro.right, self.intro.left + 1..=ep.keys.len() - 1, &ep.keys);
                if let Some(pair) = ep.suggestion {
                    if ui.small_button("Restore suggested range").clicked() {
                        (self.intro.left, self.intro.right) = pair
                    }
                }
                let (l, r) = (self.intro.left, self.intro.right);
                if old != (l, r) {
                    self.intro.reset();
                    self.note.clear()
                }
                let (a, b) = (ep.keys[l], ep.keys[r]);
                ui.strong(format!("Remove {:.2} seconds   ·   Estimated savings {} at average bitrate", (b - a) as f64 / 1000., optimizer::size(ep.estimate(a, b))));
                ui.label("Cuts follow video keyframes. Check dialogue and subtitles at the join.");
                if ep.has_truehd() {
                    ui.weak("TrueHD resumes at its next sync point. You may hear a brief gap.");
                }
                if ui.add(egui::Button::new("Create temporary preview").min_size(egui::vec2(185., 32.))).clicked() {
                    self.intro.reset();
                    self.start("Preparing preview", move |job| {
                        let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
                        intro::save(job, &ep, l, r, &dir.path().join("Join.mkv"), intro::Export::Preview).map_err(|e| e.to_string())?;
                        Ok(Event::Join(dir))
                    });
                }
                if let Some(dir) = &self.intro.preview {
                    let path = dir.path().join("Join.mkv");
                    if ui.button("Play in default player").on_hover_text(path.display().to_string()).clicked() {
                        let opener = if cfg!(windows) {
                            "explorer.exe"
                        } else if cfg!(target_os = "macos") {
                            "/usr/bin/open"
                        } else {
                            "xdg-open"
                        };
                        match Command::new(opener).arg(&path).spawn() {
                            Ok(mut child) => {
                                std::thread::spawn(move || {
                                    let _ = child.wait();
                                });
                            }
                            Err(_) => {
                                self.note = format!("Open {}", path.display());
                            }
                        }
                    }
                    if ui.button("Discard preview").clicked() {
                        self.intro.preview = None;
                        self.note.clear();
                    }
                } else {
                    ui.weak("Preview is optional. Saving directly creates only the file you choose.");
                }
                ui.checkbox(&mut self.intro.reviewed, "I reviewed the cut points and want to save this selection.");
            });
            ui.add_space(10.);
            Self::section(ui, "3. Save the intro or the edited episode", |ui| {
                ui.label("Copies the retained video, audio and subtitle packets without re-encoding. Rebuilds chapters and the seek index.");
                ui.weak("Custom container tags are omitted. Packet verification cannot guarantee playback on every device.");
                ui.label("Save the intro once for your season, then save each edited episode separately. Episodes can have different opening credits.");
                ui.horizontal_wrapped(|ui| {
                    for (label, suffix, mode) in [("Save intro only…", "intro", intro::Export::Intro), ("Save episode without intro…", "no-intro", intro::Export::Episode)] {
                        if ui.add_enabled(self.intro.reviewed, egui::Button::new(label).min_size(egui::vec2(180., 32.))).clicked() {
                            let ep = self.intro.found.clone().unwrap();
                            let (l, r) = (self.intro.left, self.intro.right);
                            let name = format!("{}.{suffix}.mkv", self.intro.episode.file_stem().unwrap_or_default().to_string_lossy());
                            if let Some(path) = rfd::FileDialog::new().set_file_name(name).set_directory(self.intro.episode.parent().unwrap()).add_filter("Matroska", &["mkv"]).save_file() {
                                self.intro.saved = None;
                                self.start("Saving MKV", move |job| intro::save(job, &ep, l, r, &path, mode).map(|n| Event::Edited(path, n)).map_err(|e| e.to_string()));
                            }
                        }
                    }
                });
                if let Some(path) = &self.intro.saved {
                    ui.label(path.display().to_string());
                }
            });
        });
        if let Some((job, _)) = &self.task {
            let (stage, f) = job.progress.lock().unwrap().clone();
            look::bar(ui, &stage, f);
            if ui.button("Cancel task").clicked() {
                job.cancel();
            }
        }
        if !self.note.is_empty() {
            ui.colored_label(if self.error { p.warn } else { p.ok }, &self.note);
        }
    }
}
#[derive(Default, PartialEq, Clone, Copy)]
enum Tab {
    #[default]
    Optimize,
    Intro,
    Season,
}
#[derive(Default)]
struct SeasonPane {
    playlist: bool,
    paths: Vec<PathBuf>,
    names: Vec<String>,
    plan: Option<Arc<season::Plan>>,
    choices: Vec<Selection>,
    reviewed: bool,
    preview: Option<(usize, tempfile::TempDir)>,
    saved: Option<PathBuf>,
}
fn natural_key(path: &std::path::Path) -> String {
    let mut key = String::new();
    let mut digits = String::new();
    for c in path
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase()
        .chars()
        .chain(['\0'])
    {
        if c.is_ascii_digit() {
            digits.push(c)
        } else {
            if !digits.is_empty() {
                key.push_str(&format!("{:0>20}", digits.trim_start_matches('0')));
                digits.clear();
            }
            key.push(c);
        }
    }
    key
}
impl SeasonPane {
    fn invalidate(&mut self) {
        self.preview = None;
        self.saved = None;
        self.reviewed = false
    }
    fn reset(&mut self) {
        self.plan = None;
        self.choices.clear();
        self.invalidate()
    }
    fn add(&mut self, mut files: Vec<PathBuf>) {
        files.sort_by_key(|p| natural_key(p));
        for path in files {
            if self.paths.contains(&path) {
                continue;
            }
            let label = path
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            self.names.push(label);
            self.paths.push(path);
        }
        self.reset();
    }
    fn review(&mut self, plan: Arc<season::Plan>) {
        self.choices = plan.initial();
        self.plan = Some(plan);
        self.invalidate()
    }
}
impl Window {
    fn season_panel(&mut self, ui: &mut egui::Ui) {
        let p = look::pal(ui);
        let busy = self.task.is_some();
        let state = &mut self.season;
        let mut scan = false;
        let mut preview = None;
        let mut save = false;
        ui.label(look::heading("Season Movie", 23.).color(p.strong));
        ui.add_enabled_ui(!busy, |ui| {
            ui.horizontal_wrapped(|ui| {
                let old = state.playlist;
                ui.selectable_value(&mut state.playlist, false, "Single MKV");
                ui.selectable_value(
                    &mut state.playlist,
                    true,
                    "VLC playlist · skip repeated intros",
                );
                if old != state.playlist {
                    state.reset();
                    self.note.clear();
                }
            });
        });
        if state.playlist {
            ui.label("Keep episode 1 intact. VLC skips the reviewed intros in later episodes and plays any scenes before them. Only a small playlist is written. All tracks stay in the MKVs.");
        } else {
            ui.label("Make one MKV with a chapter for each episode. The first episode keeps its intro. All originals stay in place.");
        }
        ui.add_space(10.);
        ui.add_enabled_ui(!busy, |ui| {
            Self::section(ui, "1. Choose episodes in playback order", |ui| {
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Add MKVs…").clicked() {
                        if let Some(paths) = rfd::FileDialog::new().add_filter("Matroska", &["mkv"]).pick_files() {
                            state.add(paths);
                            self.note.clear();
                        }
                    }
                    if ui.add_enabled(!state.paths.is_empty(), egui::Button::new("Clear list")).clicked() {
                        *state = SeasonPane{playlist:state.playlist,..Default::default()};
                        self.note.clear();
                    }
                    ui.label(format!("{} episodes", state.paths.len()));
                    scan = ui.add_enabled((2..=64).contains(&state.paths.len()), egui::Button::new(if state.playlist{"Find repeated intros"}else{"Check tracks & find intros"}).min_size(egui::vec2(205., 32.))).clicked();
                });
                if let Some(plan) = state.plan.as_ref().filter(|_| !state.playlist) {
                    ui.horizontal_wrapped(|ui| {
                        if ui.button("Audio & subtitles…").clicked() {
                            self.picker.start_season(plan.rows.clone());
                        }
                        ui.label(format!("Keeping {}", crate::track_menu::summary(&plan.rows)));
                    });
                }
                ui.weak("Select 2–64 finished MKVs. Files are added in number order. Move the episode with the opening you want to the top before scanning.");
                if state.playlist {ui.weak("Choose all episodes from one season folder. Playback keeps each file’s own audio and subtitles.");}
            });
            ui.add_space(10.);
            let plan = state.plan.clone();
            Self::section(ui, if state.playlist{"2. Review playlist names and skips"}else{"2. Review chapter names and intro cuts"}, |ui| {
                if state.paths.is_empty() {
                    ui.weak("The episode list, chapter times and cut points will appear here.");
                    return;
                }
                let timeline = plan.as_ref().and_then(|p| p.timeline(&state.choices).ok());
                let mut change = None;
                for i in 0..state.paths.len() {
                    ui.push_id(i, |ui| {
                        if i > 0 {
                            ui.separator();
                        }
                        ui.horizontal_wrapped(|ui| {
                            ui.strong(format!("{:02}", i + 1));
                            if ui.add_enabled(i > 0, egui::Button::new("↑")).on_hover_text("Move earlier").clicked() {
                                change = Some((i, Some(i - 1)))
                            }
                            if ui.add_enabled(i + 1 < state.paths.len(), egui::Button::new("↓")).on_hover_text("Move later").clicked() {
                                change = Some((i, Some(i + 1)))
                            }
                            if ui.small_button("Remove").on_hover_text("Remove from the list only").clicked() {
                                change = Some((i, None))
                            }
                            if let Some((starts, _, _)) = &timeline {
                                ui.monospace(optimizer::timecode(starts[i] / 1000));
                            }
                            if ui.add(egui::TextEdit::singleline(&mut state.names[i]).desired_width(320.).hint_text("Chapter name")).changed() {
                                state.reviewed = false;
                            }
                            ui.weak(state.paths[i].file_name().unwrap_or_default().to_string_lossy()).on_hover_text(state.paths[i].display().to_string());
                        });
                        if let Some(plan) = &plan {
                            if !plan.gaps[i].is_empty() {
                                ui.colored_label(p.warn, format!("Missing here · {}. Use Audio & subtitles → Deselect tracks with gaps.", plan.gaps[i]));
                            }
                            if i == 0 {
                                ui.colored_label(p.ok, "Keep the complete episode and opening");
                                return;
                            }
                            let ep = &plan.items[i];
                            let old = state.choices[i - 1];
                            if matches!(old,Selection::Unresolved) || matches!(old,Selection::Remove(l,r) if ep.suggestion==Some((l,r))) {
                                ui.weak(if state.playlist {ep.note.trim_end_matches(" Preview the join before saving.")} else {&ep.note});
                            }
                            let mut choice = old;
                            ui.horizontal_wrapped(|ui| {
                                match old {
                                    Selection::Remove(l, r) => {
                                        ui.label(format!(
                                            "{} {}.{:03} – {}.{:03}   ·   {:.1} s", if state.playlist{"Skip"}else{"Remove"},
                                            optimizer::timecode(ep.keys[l] / 1000), ep.keys[l] % 1000,
                                            optimizer::timecode(ep.keys[r] / 1000), ep.keys[r] % 1000,
                                            (ep.keys[r] - ep.keys[l]) as f64 / 1000.
                                        ));
                                        if !state.playlist && ui.button("Create temporary preview").clicked() {
                                            preview = Some((i, l, r))
                                        }
                                        if let Some((index, dir)) = &state.preview {
                                            if i == *index && ui.button("Play preview").clicked() {
                                                let file = dir.path().join("Join.mkv");
                                                let app = if cfg!(windows) {
                                                    "explorer.exe"
                                                } else if cfg!(target_os = "macos") {
                                                    "/usr/bin/open"
                                                } else {
                                                    "xdg-open"
                                                };
                                                match Command::new(app).arg(&file).spawn() {
                                                    Ok(mut child) => {
                                                        std::thread::spawn(move || {
                                                            let _ = child.wait();
                                                        });
                                                    }
                                                    Err(_) => self.note = format!("Open {}", file.display()),
                                                }
                                            }
                                            if i == *index && ui.button("Discard preview").clicked() {
                                                state.preview = None;
                                                self.note.clear();
                                            }
                                        }
                                    }
                                    Selection::Unresolved => {
                                        ui.colored_label(p.warn, "No confirmed opening. Set a range or choose No intro to keep this episode intact.");
                                    }
                                    Selection::NoIntro => {
                                        ui.label("No intro • keep episode intact");
                                    }
                                }
                                if !matches!(choice, Selection::Remove(..)) && ui.button("Set range").clicked() {
                                    choice = Selection::Remove(0, 1)
                                }
                                if ui.small_button("No intro").clicked() {
                                    choice = Selection::NoIntro
                                }
                                if let Some((l, r)) = ep.suggestion {
                                    if ui.small_button("Use detected range").clicked() {
                                        choice = Selection::Remove(l, r)
                                    }
                                }
                            });
                            if let Some((l, r)) = IntroPane::chapter_buttons(ui, ep) {
                                choice = Selection::Remove(l, r);
                            }
                            if let Selection::Remove(mut l, mut r) = choice {
                                ui.collapsing("Adjust cut by keyframe", |ui| {
                                    IntroPane::point(ui, "Stop here", &mut l, 0..=r - 1, &ep.keys);
                                    IntroPane::point(ui, "Resume here", &mut r, l + 1..=ep.keys.len() - 1, &ep.keys);
                                });
                                choice = Selection::Remove(l, r);
                            }
                            if old != choice {
                                state.choices[i - 1] = choice;
                                state.invalidate();
                                self.note.clear();
                            }
                        } else if i == 0 {
                            ui.weak("Opening retained");
                        }
                    });
                }
                if let Some((i, dest)) = change {
                    if let Some(j) = dest {
                        state.paths.swap(i, j);
                        state.names.swap(i, j);
                    } else {
                        state.paths.remove(i);
                        state.names.remove(i);
                    }
                    state.reset();
                    self.note.clear();
                    scan = false;
                    preview = None;
                }
            });
            ui.add_space(10.);
            Self::section(ui, "3. Save the season", |ui| {
                let Some(plan) = &state.plan else {
                    ui.weak(if state.playlist {"Find and review intros before saving."} else {"Check tracks and intros before saving."});
                    return;
                };
                let (starts, duration, saved) = match plan.timeline(&state.choices) {
                    Ok(v) => v,
                    Err(e) => {
                        ui.colored_label(p.warn, e.to_string());
                        return;
                    }
                };
                if state.playlist {
                    let skipped = state.choices.iter().filter(|c| matches!(c, Selection::Remove(..))).count();
                    ui.strong(format!("{} episodes · {} playback · {} intros skipped", starts.len(), optimizer::timecode(duration/1000), skipped));
                    ui.label("Save beside the episodes. Keep the playlist and MKVs together when moving the folder. VLC may pause briefly at a skip. Opening an MKV directly still plays the original intro.");
                    ui.checkbox(&mut state.reviewed, "I checked the order and the intro ranges.");
                    save = ui.add_enabled(
                        state.reviewed && state.names.iter().all(|n| !n.trim().is_empty()),
                        egui::Button::new("Save VLC playlist…").min_size(egui::vec2(210.,34.))
                    ).clicked();
                    if let Some(file) = &state.saved {
                        ui.label(file.display().to_string());
                    }
                    return;
                }
                ui.strong(format!(
                    "{} chapters   ·   {}   ·   About {} output   ·   Save about {}",
                    starts.len(),
                    optimizer::timecode(duration / 1000),
                    optimizer::size(plan.total() - saved),
                    optimizer::size(saved)
                ));
                if plan.rows.iter().any(|r| !r.keep) {
                    ui.weak("This estimate counts intro cuts only. Removing tracks saves additional space.");
                }
                ui.label("Video and selected tracks are copied without encoding. Uses the first cover and replaces existing chapters and container tags. TrueHD can have a brief gap at a cut.");
                if plan.missing() {
                    ui.colored_label(p.warn, "Some selected tracks have gaps. Use Audio & subtitles → Deselect tracks with gaps to remove them.");
                }
                ui.checkbox(&mut state.reviewed, "I checked the order, chapter names and cuts. Keep only the first opening.");
                save = ui
                    .add_enabled(state.reviewed && state.names.iter().all(|n| !n.trim().is_empty()), egui::Button::new("Save Season Movie…").min_size(egui::vec2(210., 34.)))
                    .clicked();
                if let Some(file) = &state.saved {
                    ui.label(file.display().to_string());
                }
            });
        });
        if scan {
            let paths = state.paths.clone();
            state.reset();
            let playlist = state.playlist;
            self.start("Reading season", move |job| {
                if playlist {
                    season::prepare_playlist(job, &paths)
                } else {
                    season::prepare(job, &paths)
                }
                .map(|p| Event::Season(Arc::new(p)))
                .map_err(|e| e.to_string())
            });
        } else if let Some((i, l, r)) = preview {
            let map = state.plan.as_ref().unwrap().selected_map(i, true);
            let ep = state.plan.as_ref().unwrap().items[i].clone();
            state.preview = None;
            self.start("Creating join preview", move |job| {
                let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
                intro::save_filtered(
                    job,
                    &ep,
                    l,
                    r,
                    &dir.path().join("Join.mkv"),
                    intro::Export::Preview,
                    Some(&map),
                )
                .map_err(|e| e.to_string())?;
                Ok(Event::SeasonJoin(i, dir))
            });
        } else if save && state.playlist {
            let folder = state.paths[0].parent().unwrap();
            let title = folder
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("Season");
            if let Some(path) = rfd::FileDialog::new()
                .set_directory(folder)
                .set_file_name(format!("{title}.m3u8"))
                .add_filter("VLC playlist", &["m3u8"])
                .save_file()
            {
                let plan = state.plan.clone().unwrap();
                let choices = state.choices.clone();
                let names = state.names.clone();
                state.saved = None;
                self.start("Saving playlist", move |job| {
                    season::save_playlist(job, &plan, &choices, &names, &path)
                        .map(|n| Event::Playlist(path, n))
                        .map_err(|e| e.to_string())
                });
            }
        } else if save {
            if let Some(path) = rfd::FileDialog::new()
                .set_directory(state.paths[0].parent().unwrap())
                .set_file_name("Season Movie.mkv")
                .add_filter("Matroska", &["mkv"])
                .save_file()
            {
                let plan = state.plan.clone().unwrap();
                let choices = state.choices.clone();
                let names = state.names.clone();
                state.saved = None;
                self.start("Preparing chapters", move |job| {
                    season::save_movie(job, &plan, &choices, &names, &path)
                        .map(|n| Event::Movie(path, n))
                        .map_err(|e| e.to_string())
                });
            }
        }
    }
}

#[cfg(test)]
mod optimizer_layout_tests {
    use super::*;

    #[test]
    fn actions_stay_on_screen_when_resizing_and_scaling() {
        let ctx = egui::Context::default();
        install_style(&ctx);
        let dir = tempfile::tempdir().unwrap();
        let mut window = Window {
            source: PathBuf::from(format!("{}.mkv", "Movie".repeat(30))),
            output: dir.path().join("movie.optimized.mkv"),
            media: Some(Arc::new(Media::layout_fixture())),
            encoders: vec![Encoder {
                codec: "hevc_qsv",
                device: None,
            }],
            quality: 1,
            scene_start: "00:00:05".into(),
            scene_length: 5,
            estimate: Some(optimizer::Estimate {
                bytes: 1 << 29,
                seconds: 1200.,
                scenes: 3,
                sampled: 18.,
                low: 1 << 28,
                high: 1 << 30,
            }),
            ..Default::default()
        };
        for (width, height, scale) in [
            (1180., 620., 1.),
            (768., 460., 1.5),
            (380., 320., 2.),
            (980., 540., 1.25),
        ] {
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, height));
            for busy in [false, true] {
                let (_sender, receiver) = mpsc::channel();
                window.task = busy.then(|| (Job::default(), receiver));
                window.note = "Long status message ".repeat(12);
                let mut labels = Vec::new();
                for _ in 0..3 {
                    let mut input = egui::RawInput {
                        screen_rect: Some(screen),
                        ..Default::default()
                    };
                    input
                        .viewports
                        .get_mut(&egui::ViewportId::ROOT)
                        .unwrap()
                        .native_pixels_per_point = Some(scale);
                    let mut output = ctx.run_ui(input, |ui| window.render(ui));
                    output.textures_delta.clear();
                    labels.clear();
                    for clipped in output.shapes {
                        if let egui::Shape::Text(text) = clipped.shape {
                            let bounds = text.visual_bounding_rect();
                            if screen.contains_rect(bounds)
                                && clipped.clip_rect.contains_rect(bounds)
                            {
                                labels.push(text.galley.text().to_owned());
                            }
                        }
                    }
                }
                let expected: &[&str] = if busy {
                    &["Cancel task"]
                } else if width < 580. {
                    &["Sample", "Estimate", "Optimize full movie"]
                } else {
                    &[
                        "Create sample",
                        "Estimate size & time",
                        "Optimize full movie",
                    ]
                };
                for label in expected {
                    assert!(
                        labels.iter().any(|visible| visible == label),
                        "{width}x{height} at {scale}: missing {label}, visible {labels:?}"
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod season_ui_tests {
    use super::*;
    #[test]
    fn order_and_duplicates() {
        let mut s = SeasonPane::default();
        s.add(
            [
                "Episode 10.mkv",
                "Episode 2.mkv",
                "Episode 2.mkv",
                "Episode 1.mkv",
            ]
            .map(PathBuf::from)
            .to_vec(),
        );
        assert_eq!(s.names, ["Episode 1", "Episode 2", "Episode 10"]);
    }
}
