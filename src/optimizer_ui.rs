//! A separate native process, without a drive monitor or access to the main window state.
use crate::{
    look,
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
        .with_inner_size([1180., 940.])
        .with_min_inner_size([490., 410.]);
    eframe::run_native(
        "MKVCraft Video Optimizer",
        eframe::NativeOptions {
            viewport,
            wgpu_options: crate::steady_graphics(),
            ..Default::default()
        },
        Box::new(|cc| {
            look::install(&cc.egui_ctx);
            for theme in [egui::Theme::Light, egui::Theme::Dark] {
                cc.egui_ctx.style_mut_of(theme, |s| {
                    for kind in [egui::TextStyle::Body, egui::TextStyle::Button] {
                        if let Some(font) = s.text_styles.get_mut(&kind) {
                            font.size = 15.;
                        }
                    }
                });
            }
            look::set_theme(&cc.egui_ctx, crate::settings::Settings::load().theme);
            let mut window = Window::default();
            window.detect();
            Ok(Box::new(window))
        }),
    )
}
enum Event {
    Detected(Vec<Encoder>),
    Analyzed(Arc<Media>),
    Estimated(optimizer::Estimate),
    Sample(optimizer::Sample),
    Saved(String),
}
#[derive(Default)]
struct Window {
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
            Ok(Event::Detected(list)) => {
                self.encoders = list;
                self.encoder = 0;
                self.quality = 1;
            }
            Ok(Event::Analyzed(m)) => {
                self.scene_start = "00:00:00".into();
                self.scene_length = (m.duration.floor() as u32).clamp(1, 15);
                self.media = Some(m)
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
                    .width(295.)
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
                ui.checkbox(&mut self.gpu_decode,"Also use the GPU to decode the source")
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
        let scene = optimizer::timestamp(&self.scene_start).and_then(|start| {
            let s = optimizer::Scene {
                start,
                length: self.scene_length,
            };
            s.validate(m.duration)?;
            Ok(s)
        });
        if let Err(reason) = &scene {
            ui.colored_label(p.warn, reason);
        }
        ui.weak("Both clips start at the preceding keyframe. Look for a new sample folder beside your output.");
        if look::primary_button(
            ui,
            "Create & verify sample",
            scene.is_ok() && m.blocked.is_none() && !self.encoders.is_empty(),
        )
        .clicked()
        {
            let scene = scene.unwrap();
            let enc = self.encoders[self.encoder].clone();
            let quality = self.quality;
            let gpu = self.gpu_decode;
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
                        quality,
                        gpu,
                    },
                )
                .map(Event::Sample)
            });
            self.scene_job = self.task.as_ref().map(|(job, _)| job.clone());
        }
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
                "The original stays untouched. Audio and subtitles are copied without re-encoding.",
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
                        if self.gpu_decode && !enc.codec.starts_with("lib") {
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
            Self::section(ui, "1. Movie and output location", |ui| {
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Open MKV…").clicked() {
                        if let Some(path) = rfd::FileDialog::new()
                            .add_filter("Matroska", &["mkv"])
                            .pick_file()
                        {
                            self.analyze(path);
                        }
                    }
                    if let Some(name) = self.source.file_name() {
                        ui.strong(name.to_string_lossy())
                            .on_hover_text(self.source.display().to_string());
                    } else {
                        ui.weak("Your original is always kept.");
                    }
                });
                if let Some(m) = &self.media {
                    ui.label(&m.summary);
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
                            ui.label(name.to_string_lossy())
                                .on_hover_text(self.output.display().to_string());
                        }
                    });
                }
            });
            ui.add_space(7.);
            Self::section(ui, "2. Video format and quality", |ui| self.choices(ui));
            ui.add_space(7.);
            Self::section(ui, "3. Compare a scene", |ui| self.scene_controls(ui));
        });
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
        } else {
            ui.label(look::heading("4. Full movie", 16.).color(p.strong));
            if !self.saved {
                self.forecast(ui);
            }
            let ready = self.media.as_ref().is_some_and(|m| m.blocked.is_none())
                && !self.encoders.is_empty();
            let conflict = self.media.is_some()
                && self.output.symlink_metadata().is_ok()
                && (self.error || !self.note.starts_with("Saved "));
            if conflict {
                ui.colored_label(
                    p.warn,
                    "Destination exists. Use Change output… to choose a new file.",
                );
            }
            let permitted = self.estimate.as_ref().is_none_or(|e| {
                (self.allow_growth || self.media.as_ref().is_some_and(|m| e.bytes < m.len))
                    && crate::rip::free_space(&self.output).is_none_or(|free| free >= e.bytes)
            });
            ui.horizontal_wrapped(|ui| {
                let measure = ui
                    .add_enabled(
                        ready,
                        egui::Button::new("Estimate full movie size & time")
                            .min_size(egui::vec2(190., 30.)),
                    )
                    .clicked();
                let save = ui
                    .add_enabled(
                        ready && self.output.symlink_metadata().is_err() && permitted,
                        egui::Button::new("Optimize full movie").min_size(egui::vec2(126., 30.)),
                    )
                    .clicked();
                if measure || save {
                    let m = self.media.clone().unwrap();
                    let enc = self.encoders[self.encoder].clone();
                    let q = self.quality;
                    let gpu = self.gpu_decode;
                    if measure {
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
            ui.colored_label(if self.error { p.warn } else { p.ok }, &self.note);
        }
    }
}
impl eframe::App for Window {
    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        self.poll(ui.ctx());
        egui::Panel::bottom("movie_actions")
            .min_size(168.)
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("movie_footer")
                    .max_height((ui.ctx().content_rect().height() * 0.36).max(120.))
                    .show(ui, |ui| self.actions(ui));
            });
        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.label(look::heading("Video Optimizer", 24.));
                ui.label("Compare a scene first, then decide whether to optimize the full movie. The original is always kept.");
                ui.add_space(12.);
                if self.media.is_some() && ui.available_width() >= 1040. {
                    ui.columns(2, |cols| {
                        self.controls(&mut cols[0]);
                        self.preservation(&mut cols[1]);
                    });
                } else {
                    self.controls(ui);
                    ui.add_space(8.);
                    self.preservation(ui);
                }
            });
        });
    }
}
