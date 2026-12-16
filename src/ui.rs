//! The window: source picker, title and track tree, info panel, progress view, log and
//! settings.

use crate::bd::{self, Disc, DiscKind, Title, Track};
use crate::codecs::Kind;
use crate::look::{self, pal, Icon};
use crate::rip::{self, Event};
use crate::settings::{DestinationType, Settings, ThemeChoice};
use crate::source::{self, Drive};
use eframe::egui::{self, Pos2, RichText, Sense, Stroke, Vec2};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::Instant;

#[path = "uitest.rs"]
mod uitest;
pub use uitest::Walk;

const LOG_LIMIT: usize = 5000;
/// How long a source may take to read before the window shows that it is busy.
const SCAN_GRACE: std::time::Duration = std::time::Duration::from_millis(200);
/// Frames drawn before the picture is taken in `--screenshot` mode.
const SCREENSHOT_FRAMES: u32 = 120;

#[derive(Clone, Copy, PartialEq)]
enum Node {
    Disc,
    Title(usize),
    Track(usize, usize),
}

enum ScanMsg {
    Log(String),
    Done(Result<Disc, String>),
}

struct Job {
    // Keep only the preview channel open. A disconnected real worker must still fail.
    _preview: Option<std::sync::mpsc::Sender<Event>>,
    meter: crate::benchmark::Meter,
    rx: Receiver<Event>,
    cancel: Arc<AtomicBool>,
    current: f32,
    total: f32,
    label: String,
    started: Instant,
    what: &'static str,
}

#[derive(Clone, Copy, PartialEq)]
enum SettingsTab {
    Video,
    General,
    Reading,
    Language,
    Selection,
    Keys,
    Ai,
}

enum Action {
    OpenFolder,
    OpenImage,
    OpenFiles,
    OpenDrive(usize),
    #[cfg(target_os = "macos")]
    OpenVolume(crate::macos::Volume),
    CloseDisc,
    Eject,
    CloseTray,
    RememberDrive,
    SaveDriveDetails,
    Save,
    Backup,
    Stop,
    Settings,
    About,
    Theme(ThemeChoice),
    Quit,
}

pub struct Screenshot {
    pub path: PathBuf,
    frames: u32,
    /// Frames to draw before the picture is taken.
    need: u32,
    requested: bool,
    done: Arc<Mutex<Option<Result<(), String>>>>,
}

impl Screenshot {
    pub fn new(path: PathBuf) -> Self {
        // A test can ask for another frame count, to compare one frame with the next.
        let need = std::env::var("DISC2MKV_SHOT_FRAMES")
            .ok()
            .and_then(|v| v.parse().ok())
            .filter(|n| *n >= 10)
            .unwrap_or(SCREENSHOT_FRAMES);
        Self {
            path,
            frames: 0,
            need,
            requested: false,
            done: Arc::new(Mutex::new(None)),
        }
    }
}

pub struct App {
    firmware_window: Option<Receiver<Result<(), String>>>,
    tools: crate::drive_tools::Tools,
    report: crate::drive_tools::Report,
    updates: crate::updates::Updates,
    cover: Option<egui::TextureHandle>,
    settings: Settings,
    drives: Vec<Drive>,
    drives_rx: Receiver<Vec<Drive>>,
    #[cfg(target_os = "macos")]
    volumes_rx: Receiver<Vec<crate::macos::Volume>>,
    #[cfg(target_os = "macos")]
    volumes: Vec<crate::macos::Volume>,
    drive_index: usize,
    track_picker: crate::track_menu::Picker,
    lookup: crate::lookup::Lookup,
    episodes: crate::episodes::Review,
    disc: Option<Disc>,
    source_text: String,
    scan_path: PathBuf,
    retry_database: bool,
    selection: Node,
    output_dir: String,
    log: Vec<String>,
    scan: Option<Receiver<ScanMsg>>,
    job: Option<Job>,
    show_settings: bool,
    resume_chat: bool,
    settings_tab: SettingsTab,
    draft: Settings,
    show_about: bool,
    notices: Notices,
    mcp_setup: crate::mcp_setup::Setup,
    benchmark: Arc<std::sync::Mutex<crate::benchmark_ui::Panel>>,
    chat: Arc<std::sync::Mutex<crate::ai_ui::Chat>>,
    message: Option<(String, String)>,
    confirm_overwrite: Option<Vec<PathBuf>>,
    screenshot: Option<Screenshot>,
    /// Output folder, when it was asked, and its free room.
    free_cache: Option<(String, Instant, Option<u64>)>,
    /// The window's self-test, when one is running.
    walk: Option<Walk>,
    /// Whether the frame being drawn uses the dark theme.
    drawn_dark: bool,
    /// The layout key of the frame drawn last.
    last_key: u64,
    /// When the source being read was started.
    scan_started: Option<Instant>,
    /// Height of the log and width of the side panel; both can be dragged.
    log_height: f32,
    side_width: f32,
    /// Since when the pointer has rested on each of the two draggable edges.
    sash_rest: [Option<Instant>; 2],
    /// Whether the drive remembered from the last run has already been chosen once.
    auto_drive_done: bool,
}

/// A stand-in job, so the saving screen can be looked at without a disc.
fn stand_in_job() -> Job {
    let (tx, rx) = channel();
    Job {
        _preview: Some(tx),
        meter: Default::default(),
        rx,
        cancel: Arc::new(AtomicBool::new(false)),
        current: 0.42,
        total: 0.17,
        label: "Saving title 1 (00800.mpls) to My Disc_t00.mkv".into(),
        started: Instant::now(),
        what: "save",
    }
}

fn snapshot(d: &Disc) -> Disc {
    Disc {
        menu_titles: d.menu_titles.clone(),
        embedded_title: d.embedded_title,
        cover: d.cover.clone(),
        fs: d.fs.clone(),
        kind: d.kind.clone(),
        label: d.label.clone(),
        protection: d.protection.clone(),
        titles: d.titles.clone(),
        skipped: d.skipped.clone(),
    }
}

impl App {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        open: Option<PathBuf>,
        screenshot: Option<Screenshot>,
        view: Option<String>,
        theme: Option<ThemeChoice>,
        walk: Option<Walk>,
    ) -> Self {
        let ctx = cc.egui_ctx.clone();
        look::install(&ctx);
        // Which graphics path draws the window; printed in test runs.
        if let Some(rs) = &cc.wgpu_render_state {
            if screenshot.is_some() || walk.is_some() {
                let i = rs.adapter.get_info();
                println!(
                    "graphics: {} | {:?} | {:?} | driver {} {}",
                    i.name, i.backend, i.device_type, i.driver, i.driver_info
                );
                for a in &rs.available_adapters {
                    let i = a.get_info();
                    println!(
                        "  available: {} | {:?} | {:?}",
                        i.name, i.backend, i.device_type
                    );
                }
            }
        }
        // Watch for discs going in and out, away from the window's own thread.
        let (tx, drives_rx) = channel();
        #[cfg(target_os = "macos")]
        let (volumes_tx, volumes_rx) = channel();
        let wake = ctx.clone();
        std::thread::spawn(move || {
            #[cfg(target_os = "macos")]
            let mut last_volumes = Vec::new();
            let mut last: Option<Vec<Drive>> = None;
            loop {
                #[cfg(target_os = "macos")]
                {
                    let volumes = crate::macos::mounted();
                    if volumes != last_volumes {
                        if volumes_tx.send(volumes.clone()).is_err() {
                            break;
                        }
                        last_volumes = volumes;
                        wake.request_repaint();
                    }
                }
                let now = {
                    let Ok(_guard) = crate::firmware::DEVICE.lock() else {
                        break;
                    };
                    source::optical_drives()
                };
                if last.as_ref() != Some(&now) {
                    if tx.send(now.clone()).is_err() {
                        break;
                    }
                    wake.request_repaint();
                    last = Some(now);
                }
                std::thread::sleep(std::time::Duration::from_secs(3));
            }
        });
        let mut settings = Settings::load();
        // A theme given on the command line is for this run only.
        if let Some(t) = theme {
            settings.theme = t;
        }
        look::set_theme(&ctx, settings.theme);
        let mut app = Self {
            firmware_window: None,
            tools: Default::default(),
            report: Default::default(),
            updates: Default::default(),
            cover: None,
            draft: settings.clone(),
            settings,
            drives: Vec::new(),
            drives_rx,
            #[cfg(target_os = "macos")]
            volumes_rx,
            #[cfg(target_os = "macos")]
            volumes: Vec::new(),
            drive_index: 0,
            track_picker: Default::default(),
            lookup: Default::default(),
            episodes: Default::default(),
            disc: None,
            source_text: String::new(),
            scan_path: PathBuf::new(),
            retry_database: false,
            selection: Node::Disc,
            output_dir: String::new(),
            log: vec![format!(
                "{} started. Open a disc, a disc folder, a disc image or video files to begin.",
                rip::APP_NAME
            )],
            scan: None,
            job: None,
            show_settings: false,
            resume_chat: false,
            settings_tab: SettingsTab::Video,
            show_about: false,
            notices: Notices::default(),
            mcp_setup: Default::default(),
            benchmark: Default::default(),
            chat: Default::default(),
            message: None,
            confirm_overwrite: None,
            screenshot,
            free_cache: None,
            walk,
            drawn_dark: false,
            last_key: 0,
            scan_started: None,
            log_height: 104.0,
            side_width: 350.0,
            sash_rest: [None, None],
            auto_drive_done: false,
        };
        if let Some(p) = open {
            app.start_scan(vec![p], &ctx);
        }
        // For test pictures: start with a dialog already open.
        match view.as_deref() {
            Some("settings") => app.show_settings = true,
            Some("ai") => {
                app.show_settings = true;
                app.settings_tab = SettingsTab::Ai;
            }
            Some("benchmark") => {
                app.benchmark
                    .lock()
                    .unwrap()
                    .launch(&ctx, None, app.screenshot.is_some())
            }
            Some("chat")
                if app.screenshot.is_none()
                    && !crate::ai_ui::Chat::configured(&app.settings.ai) =>
            {
                app.settings_tab = SettingsTab::Ai;
                app.act(Action::Settings, &ctx);
            }
            Some("chat") => app.chat.lock().unwrap().launch(&ctx),
            Some("firmware") => app.tools.open = true,
            Some("notices") => {
                app.show_about = true;
                app.notices.open = true;
            }
            Some("about") => app.show_about = true,
            Some("mcp") => app.mcp_setup.open = true,
            Some("progress") if app.screenshot.is_some() => app.job = Some(stand_in_job()),
            _ => {}
        }
        app
    }

    /// A test run must not change the person's saved settings.
    fn testing(&self) -> bool {
        self.screenshot.is_some() || self.walk.is_some()
    }

    /// A number that changes whenever the screen has to be laid out differently: another view,
    /// dialog, tab, tick or window size.
    fn layout_key(&self, ctx: &egui::Context) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        let size = ctx.content_rect().size();
        (size.x.to_bits(), size.y.to_bits()).hash(&mut h);
        match self.selection {
            Node::Disc => 0usize.hash(&mut h),
            Node::Title(t) => (1usize, t).hash(&mut h),
            Node::Track(t, k) => (2usize, t, k).hash(&mut h),
        }
        // A dialog that opens is measured in the frame that is thrown away and shown, at its
        // final size, in the one drawn straight after.
        (
            self.settings_tab as u8,
            self.show_settings,
            self.show_about,
            self.mcp_setup.open,
            self.message.is_some(),
            self.confirm_overwrite.is_some(),
        )
            .hash(&mut h);
        (
            self.disc.is_some(),
            self.scan_shown(),
            self.job.is_some(),
            self.settings.show_log,
            self.settings.theme as u8,
            self.drives.len(),
            self.drive_index,
        )
            .hash(&mut h);
        (
            self.draft.expert_mode,
            self.draft.destination_type.clone() as u8,
            self.draft.theme as u8,
            self.draft.read_buffer_mb == 0,
        )
            .hash(&mut h);
        // The key folder is checked when it is typed or chosen, so a change of path is a change
        // of layout.
        self.draft.keys_path.as_bytes().hash(&mut h);
        if let Some(d) = &self.disc {
            for t in &d.titles {
                t.selected.hash(&mut h);
                for tr in &t.tracks {
                    tr.selected.hash(&mut h);
                }
            }
        }
        h.finish()
    }

    fn busy(&self) -> bool {
        self.scan.is_some() || self.job.is_some() || self.benchmark.lock().unwrap().running()
    }

    /// Whether reading a source has gone on long enough to be shown. A folder on a fast drive
    /// is read in a few thousandths of a second; greying the buttons and showing "Reading…"
    /// for that long would only be a flash.
    fn scan_shown(&self) -> bool {
        self.scan.is_some()
            && self
                .scan_started
                .map(|t| t.elapsed() >= SCAN_GRACE)
                .unwrap_or(true)
    }

    /// The busy state as drawn (see `scan_shown`).
    fn busy_shown(&self) -> bool {
        self.job.is_some() || self.scan_shown() || self.benchmark.lock().unwrap().running()
    }

    fn log(&mut self, line: impl Into<String>) {
        self.log.push(line.into());
        if self.log.len() > LOG_LIMIT {
            let cut = self.log.len() - LOG_LIMIT;
            self.log.drain(..cut);
        }
    }

    fn start_scan(&mut self, paths: Vec<PathBuf>, ctx: &egui::Context) {
        if self.busy() || paths.is_empty() {
            return;
        }
        // A source that is already open stays on screen until the new one has been read, or
        // until reading has taken long enough to be worth showing (see `poll`).
        self.scan_started = Some(Instant::now());
        ctx.request_repaint_after(SCAN_GRACE + std::time::Duration::from_millis(10));
        self.scan_path = paths[0].clone();
        self.retry_database = false;
        self.source_text = paths[0].display().to_string();
        self.log(format!("Opening {}", self.source_text));
        let opts = self.settings.scan_options();
        let (tx, rx) = channel();
        let wake = ctx.clone();
        std::thread::spawn(move || {
            let log_tx = tx.clone();
            let log_wake = wake.clone();
            let mut log = move |s: String| {
                let _ = log_tx.send(ScanMsg::Log(s));
                log_wake.request_repaint();
            };
            let result = match source::open_files(&paths, &mut log) {
                Ok(src) => source::scan(src, &opts, &mut log),
                Err(e) => Err(e),
            };
            let _ = tx.send(ScanMsg::Done(result));
            wake.request_repaint();
        });
        self.scan = Some(rx);
    }

    fn poll(&mut self, ctx: &egui::Context) {
        #[cfg(target_os = "macos")]
        while let Ok(volumes) = self.volumes_rx.try_recv() {
            self.volumes = volumes;
        }
        while let Ok(d) = self.drives_rx.try_recv() {
            #[cfg(target_os = "macos")]
            if let Some(old) = self.drives.get(self.drive_index) {
                if let Some(index) = d.iter().position(|v| v.letter == old.letter) {
                    self.drive_index = index;
                }
            }
            self.drives = d;
            if self.drive_index >= self.drives.len() {
                self.drive_index = 0;
            }
            // Choose the drive saved last time, the first time the drive list arrives.
            if !self.auto_drive_done && !self.drives.is_empty() {
                self.auto_drive_done = true;
                if let Some(want) = letter_of(&self.settings.drive_letter) {
                    let found = self
                        .drives
                        .iter()
                        .position(|d| letter_of(&d.letter).as_ref() == Some(&want));
                    if let Some(i) = found {
                        if i != self.drive_index {
                            self.drive_index = i;
                            self.log(format!(
                                "Drive {} was chosen because it was saved last time.",
                                self.drives[i].list_text()
                            ));
                        }
                    }
                }
            }
            // A disc that was taken out of its drive cannot stay open.
            if !self.busy() {
                let gone = self.disc.as_ref().and_then(|disc| {
                    let from = disc.fs.describe();
                    self.drives
                        .iter()
                        .find(|d| {
                            (on_drive(&from, &d.letter) || on_drive(&self.source_text, &d.letter))
                                && !d.disc_present()
                        })
                        .map(|d| d.letter.clone())
                });
                if let Some(letter) = gone {
                    self.disc = None;
                    self.selection = Node::Disc;
                    self.log(format!("The disc was taken out of drive {letter}."));
                }
            }
        }
        #[cfg(target_os = "macos")]
        if !self.busy()
            && self.disc.as_ref().is_some_and(|disc| {
                let from = disc.fs.describe();
                let path = std::path::Path::new(&from);
                crate::mac_drive::source_id(path).is_some()
                    && !self.drives.iter().any(|d| d.root == path)
            })
        {
            self.disc = None;
            self.selection = Node::Disc;
            self.log("Optical media changed. Reopen the disc to scan it.");
        }
        if self.disc.is_some() && self.scan_shown() {
            self.disc = None;
            self.selection = Node::Disc;
        }
        if let Some(rx) = self.scan.take() {
            let mut finished = false;
            while let Ok(msg) = rx.try_recv() {
                match msg {
                    ScanMsg::Log(s) => self.log(s),
                    ScanMsg::Done(Ok(mut disc)) => {
                        finished = true;
                        self.log(format!(
                            "{}: {} {} found. Protection: {}.",
                            disc.kind.text(),
                            disc.titles.len(),
                            if disc.titles.len() == 1 {
                                "title"
                            } else {
                                "titles"
                            },
                            disc.protection.text()
                        ));
                        for s in &disc.skipped {
                            self.log.push(format!("Left out {s}"));
                        }
                        if disc.protection.locked {
                            self.log("Video could not be verified. Check the disc and drive, or choose a matching database in Settings › Disc keys.");
                        }
                        let name = if disc.label.is_empty() {
                            "Video"
                        } else {
                            &disc.label
                        };
                        self.output_dir = self.settings.output_dir_for(name);
                        self.selection =
                            bd::main_title(&disc.titles).map_or(Node::Disc, Node::Title);
                        self.cover = disc.cover.as_ref().map(|art| {
                            ctx.load_texture(
                                "movie-cover",
                                art.preview.clone(),
                                egui::TextureOptions::LINEAR,
                            )
                        });
                        self.track_picker = Default::default();
                        self.episodes.reset(
                            &disc.label,
                            &mut disc.titles,
                            &self.settings.name_template,
                        );
                        if let Some(p) = &self.episodes.plan {
                            self.selection = Node::Title(p.order[0]);
                        }
                        self.lookup.reset(
                            &disc,
                            self.episodes.plan.as_ref(),
                            self.settings.auto_titles && !self.testing(),
                            ctx,
                        );
                        self.disc = Some(disc);
                    }
                    ScanMsg::Done(Err(e)) => {
                        finished = true;
                        self.disc = None;
                        self.selection = Node::Disc;
                        self.log(format!("Could not open the source: {e}"));
                        self.message = Some(("Could not open".into(), e));
                    }
                }
            }
            if !finished {
                self.scan = Some(rx);
            }
        }
        if let Some(mut job) = self.job.take() {
            let mut finished = None;
            let mut lost = false;
            loop {
                match job.rx.try_recv() {
                    Ok(Event::Log(s)) => self.log(s),
                    Ok(Event::Progress {
                        current,
                        total,
                        label,
                    }) => {
                        // Bars only ever move forward: the overall one always, the other one
                        // within a step.
                        job.current = if label == job.label {
                            job.current.max(current)
                        } else {
                            current
                        };
                        job.total = job.total.max(total);
                        job.label = label;
                    }
                    Ok(Event::Finished {
                        saved,
                        failed,
                        cancelled,
                    }) => finished = Some((saved, failed, cancelled)),
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    // The worker ended without a result: it met something it could not handle.
                    // The window must leave the saving screen rather than wait for ever.
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        lost = true;
                        break;
                    }
                }
            }
            if finished.is_none() && lost {
                self.log(
                    "The job stopped unexpectedly. Check the destination for incomplete files.",
                );
                self.message = Some(("Job stopped".into(), "The job stopped before it finished. Check the log and the destination for incomplete files.".into()));
                return;
            }
            match finished {
                Some((saved, failed, cancelled)) => {
                    let noun = if job.what == "backup" {
                        if saved == 1 {
                            "file copied"
                        } else {
                            "files copied"
                        }
                    } else if saved == 1 {
                        "title saved"
                    } else {
                        "titles saved"
                    };
                    let text = if cancelled {
                        format!("Stopped. {saved} {noun}, {failed} failed.")
                    } else {
                        format!("{saved} {noun}, {failed} failed.")
                    };
                    self.log(job.meter.stats().summary());
                    self.log(text.clone());
                    let detail = if failed > 0 {
                        format!("{text}\n\nThe log below says what went wrong.")
                    } else if cancelled {
                        text
                    } else {
                        format!("{text}\n\nEvery saved file was read back and checked.")
                    };
                    self.message = Some((
                        if cancelled {
                            "Stopped".into()
                        } else if failed > 0 {
                            "Finished with problems".into()
                        } else {
                            "Finished".into()
                        },
                        detail,
                    ));
                }
                None => {
                    self.job = Some(job);
                    ctx.request_repaint_after_secs(0.25);
                }
            }
        }
    }

    fn start_save(&mut self, ctx: &egui::Context, approved: Vec<PathBuf>) {
        let Some(disc) = &self.disc else { return };
        if self.busy() {
            return;
        }
        if disc.protection.locked {
            self.message = Some(("Copy-protected disc".into(), "Video could not be verified. Check the disc and drive, or choose a matching database in Settings › Disc keys.".into()));
            return;
        }
        if self.output_dir.trim().is_empty() {
            self.message = Some((
                "No output folder".into(),
                "Choose the folder the MKV files should go to.".into(),
            ));
            return;
        }
        if !disc
            .titles
            .iter()
            .any(|t| t.selected && t.tracks.iter().any(|x| x.selected))
        {
            self.message = Some((
                "Nothing to save".into(),
                "Tick at least one title with at least one track.".into(),
            ));
            return;
        }
        let dir = PathBuf::from(self.output_dir.trim());
        let existing: Vec<_> = rip::output_names(&disc.titles)
            .into_iter()
            .map(|name| dir.join(name))
            .filter(|path| path.exists())
            .collect();
        if existing.iter().any(|path| !approved.contains(path)) {
            self.confirm_overwrite = Some(existing);
            return;
        }
        let snap = snapshot(disc);
        let mut opts = self.settings.rip_options();
        opts.replace = existing;
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = channel();
        let meter = opts.meter.clone();
        let (c2, wake) = (cancel.clone(), ctx.clone());
        std::thread::spawn(move || {
            rip::save_titles(&snap, &dir, &opts, &c2, &tx, &|| {
                wake.request_repaint_after(std::time::Duration::from_millis(33))
            })
        });
        self.job = Some(Job {
            _preview: None,
            meter,
            rx,
            cancel,
            current: 0.0,
            total: 0.0,
            label: "Starting…".into(),
            started: Instant::now(),
            what: "save",
        });
    }

    fn start_backup(&mut self, ctx: &egui::Context) {
        let Some(disc) = &self.disc else { return };
        if self.busy() {
            return;
        }
        if disc.kind == DiscKind::Files {
            self.message = Some((
                "Nothing to back up".into(),
                "A backup copies a whole disc. Open a disc, a disc folder or a disc image first."
                    .into(),
            ));
            return;
        }
        if disc.protection.locked {
            self.message = Some(("Copy-protected disc".into(), "Video could not be verified. Check the disc and drive, or choose a matching database in Settings › Disc keys.".into()));
            return;
        }
        let start = if self.output_dir.is_empty() {
            crate::settings::videos_dir()
        } else {
            PathBuf::from(&self.output_dir)
        };
        let Some(parent) = rfd::FileDialog::new()
            .set_title("Choose where the backup folder should go")
            .set_directory(start.parent().unwrap_or(&start))
            .pick_folder()
        else {
            return;
        };
        let name = if disc.label.is_empty() {
            "Disc backup".to_string()
        } else {
            format!("{} backup", crate::names::cleanse(&disc.label, 0))
        };
        let dir = parent.join(name);
        if dir.exists()
            && std::fs::read_dir(&dir)
                .map(|mut d| d.next().is_some())
                .unwrap_or(false)
        {
            self.message = Some(("Folder already in use".into(), format!("{} already exists and is not empty. Pick another place, or remove that folder first.", dir.display())));
            return;
        }
        let snap = snapshot(disc);
        let opts = self.settings.rip_options();
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = channel();
        let meter = opts.meter.clone();
        let (c2, wake) = (cancel.clone(), ctx.clone());
        std::thread::spawn(move || {
            rip::backup_disc(&snap, &dir, &opts, &c2, &tx, &|| {
                wake.request_repaint_after(std::time::Duration::from_millis(33))
            })
        });
        self.job = Some(Job {
            _preview: None,
            meter,
            rx,
            cancel,
            current: 0.0,
            total: 0.0,
            label: "Starting…".into(),
            started: Instant::now(),
            what: "backup",
        });
    }

    fn dialog_dir(&self) -> PathBuf {
        let p = PathBuf::from(&self.settings.last_open_dir);
        if !self.settings.last_open_dir.is_empty() && p.is_dir() {
            p
        } else {
            crate::settings::videos_dir()
        }
    }

    fn remember_dir(&mut self, p: &Path) {
        if let Some(parent) = p.parent() {
            self.settings.last_open_dir = parent.display().to_string();
            if !self.testing() {
                self.settings.save();
            }
        }
    }

    /// Writes what the chosen drive says about itself into the settings, so it is
    /// ticked at the next start and can still be shown after it is unplugged.
    fn remember_drive(&mut self) {
        let Some(d) = self.drives.get(self.drive_index) else {
            return;
        };
        // Copy everything out first: `self.settings` cannot be written while `d`
        // still borrows the drive list.
        let name = d.list_text();
        let (letter, maker, model, firmware, serial, bus, date) = (
            d.letter.clone(),
            d.info.maker.clone(),
            d.info.model.clone(),
            d.info.firmware.clone(),
            d.info.serial.clone(),
            d.info.bus.clone(),
            d.info.firmware_date.clone(),
        );
        self.settings.drive_letter = letter_of(&letter)
            .map(|c| c.to_string())
            .unwrap_or_default();
        self.settings.drive_maker = maker;
        self.settings.drive_model = model;
        self.settings.drive_firmware = firmware;
        self.settings.drive_serial = serial;
        self.settings.drive_bus = bus;
        self.settings.drive_firmware_date = date;
        if !self.testing() {
            self.settings.save();
        }
        self.log(format!(
            "Drive {} was saved and will be chosen again next time.",
            name
        ));
    }

    /// Writes the chosen drive's own details to a text file the person can keep.
    /// Nothing is guessed: a fact the drive did not state is written as unknown.
    fn save_drive_details(&mut self) {
        let Some(d) = self.drives.get(self.drive_index) else {
            self.message = Some(("Save drive details".into(), "No drive is chosen.".into()));
            return;
        };
        let empty = |s: &str| {
            if s.trim().is_empty() {
                "not stated by this drive".to_string()
            } else {
                s.to_string()
            }
        };
        let protection = match &d.info.protection {
            Some(pr) => pr.text(),
            None => "not stated by this drive".to_string(),
        };
        let rows: Vec<(&str, String)> = vec![
            ("Drive", d.letter.clone()),
            ("Manufacturer", empty(&d.info.maker)),
            ("Model", empty(&d.info.model)),
            ("Firmware", empty(&d.info.firmware)),
            ("Firmware date", empty(&d.info.firmware_date)),
            ("Serial number", empty(&d.info.serial)),
            ("Connection", empty(&d.info.bus)),
            ("Reads", empty(&d.info.reads_text())),
            ("Protection standard the drive states", protection),
            ("Volume label", empty(&d.label)),
            ("Disc", d.media_text()),
            ("File system", empty(&d.file_system)),
        ];
        let letter = rows[0].1.clone();
        let mut text = String::from("Drive details, as stated by the drive itself\n");
        text.push_str("======================================================\n\n");
        for (label, value) in &rows {
            text.push_str(&format!("{label}: {value}\n"));
        }
        if let Some(details) = self.report.disc(d) {
            if let Some(flags) = details.drive_flags {
                text.push_str(&format!("Drive bus flags: {flags:02X}\n"));
            }
            if !details.rows.is_empty() {
                text.push_str("\nDisc information\n");
                for (name, value) in &details.rows {
                    text.push_str(&format!("{name}: {value}\n"));
                }
            }
        }
        text.push_str("\nLibreDrive information\n");
        if let Some(report) = self.report.current(d) {
            for (field, value) in crate::firmware::LABELS.iter().zip(&report.values) {
                text.push_str(&format!("{field}: {}\n", empty(value)));
            }
        } else {
            text.push_str("Status unknown\n");
        }
        text.push_str(
            "\nSaving this report does not change the drive. Disc keys are read locally.\n",
        );
        let suggested = if letter.is_empty() {
            "drive-details.txt".to_string()
        } else {
            format!(
                "drive-{}.txt",
                letter.chars().next().unwrap_or('d').to_ascii_lowercase()
            )
        };
        let path = rfd::FileDialog::new()
            .set_title("Save the details of this drive")
            .set_file_name(&suggested)
            .set_directory(self.dialog_dir())
            .save_file();
        let Some(path) = path else {
            return;
        };
        match std::fs::write(&path, text) {
            Ok(()) => self.log(format!("Drive details were written to {}.", path.display())),
            Err(e) => {
                self.log(format!("The drive details could not be written: {e}"));
                self.message = Some(("Save drive details".into(), e.to_string()));
            }
        }
    }

    fn act(&mut self, action: Action, ctx: &egui::Context) {
        // While a source is being read the buttons are not greyed at once (see `scan_shown`);
        // a click in that moment does nothing.
        if self.tools.open || self.benchmark.lock().unwrap().running() {
            return;
        }
        if self.scan.is_some()
            && matches!(
                action,
                Action::OpenFolder
                    | Action::OpenImage
                    | Action::OpenFiles
                    | Action::OpenDrive(_)
                    | Action::Save
                    | Action::Backup
                    | Action::Eject
                    | Action::CloseTray
                    | Action::CloseDisc
            )
        {
            return;
        }
        match action {
            #[cfg(target_os = "macos")]
            Action::OpenVolume(volume) => {
                if self.busy() {
                    return;
                }
                if crate::macos::mounted().contains(&volume) {
                    self.start_scan(vec![volume.path], ctx);
                } else {
                    self.message = Some((
                        "Disc changed".into(),
                        "Select the mounted disc again.".into(),
                    ));
                }
            }
            Action::OpenFolder => {
                if let Some(p) = rfd::FileDialog::new()
                    .set_title("Open a disc folder")
                    .set_directory(self.dialog_dir())
                    .pick_folder()
                {
                    self.remember_dir(&p);
                    self.start_scan(vec![p], ctx);
                }
            }
            Action::OpenImage => {
                if let Some(p) = rfd::FileDialog::new()
                    .set_title("Open a disc image file")
                    .add_filter("Disc images", &["iso", "img", "udf"])
                    .add_filter("All files", &["*"])
                    .set_directory(self.dialog_dir())
                    .pick_file()
                {
                    self.remember_dir(&p);
                    self.start_scan(vec![p], ctx);
                }
            }
            Action::OpenFiles => {
                if let Some(p) = rfd::FileDialog::new()
                    .set_title("Open video files")
                    .add_filter("Blu-ray video files", &["m2ts", "mts", "ts", "m2t"])
                    .add_filter("Disc images", &["iso", "img", "udf"])
                    .set_directory(self.dialog_dir())
                    .pick_files()
                {
                    if let Some(first) = p.first() {
                        self.remember_dir(first);
                    }
                    self.start_scan(p, ctx);
                }
            }
            Action::OpenDrive(i) => {
                if let Some(d) = self.drives.get(i) {
                    if d.disc_present() {
                        let root = d.root.clone();
                        self.remember_drive();
                        self.start_scan(vec![root], ctx);
                    } else {
                        self.message = Some((
                            "No disc".into(),
                            format!("There is no disc in drive {}.", d.letter),
                        ));
                    }
                }
            }
            Action::CloseDisc => {
                if !self.busy() {
                    self.disc = None;
                    self.selection = Node::Disc;
                    self.log("Source closed.");
                }
            }
            Action::Eject => {
                if self.busy() {
                    return;
                }
                if let Some(d) = self.drives.get(self.drive_index) {
                    let letter = d.letter.clone();
                    // A disc that is about to leave the drive cannot stay open.
                    let from_this_drive = self
                        .disc
                        .as_ref()
                        .map(|disc| {
                            on_drive(&disc.fs.describe(), &letter)
                                || on_drive(&self.source_text, &letter)
                        })
                        .unwrap_or(false);
                    if from_this_drive {
                        self.disc = None;
                        self.selection = Node::Disc;
                    }
                    match source::eject(&letter) {
                        Ok(()) => self.log(format!("Drive {letter} was asked to eject.")),
                        Err(e) => {
                            self.log(e.clone());
                            self.message = Some(("Eject".into(), e));
                        }
                    }
                }
            }
            Action::CloseTray => {
                if self.busy() {
                    return;
                }
                if let Some(d) = self.drives.get(self.drive_index) {
                    let letter = d.letter.clone();
                    match source::close_tray(&letter) {
                        Ok(()) => self.log(format!("Drive {letter} was asked to close its tray.")),
                        Err(e) => {
                            self.log(e.clone());
                            self.message = Some(("Close tray".into(), e));
                        }
                    }
                }
            }
            Action::RememberDrive => {
                self.remember_drive();
            }
            Action::SaveDriveDetails => {
                self.save_drive_details();
            }
            Action::Save => self.start_save(ctx, Vec::new()),
            Action::Backup => self.start_backup(ctx),
            Action::Stop => {
                if let Some(j) = &self.job {
                    j.cancel.store(true, Ordering::Relaxed);
                    self.log("Stopping…");
                }
            }
            Action::Settings => {
                self.chat.lock().unwrap().begin_settings();
                self.draft = self.settings.clone();
                self.show_settings = true;
            }
            Action::About => self.show_about = true,
            Action::Theme(choice) => {
                self.settings.theme = choice;
                self.draft.theme = choice;
                look::set_theme(ctx, choice);
                if !self.testing() {
                    self.settings.save();
                }
            }
            Action::Quit => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
        }
    }

    // -----------------------------------------------------------------------------------------
    // Drawing

    fn menu(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        let busy = self.busy_shown();
        let has_disc = self.disc.is_some();
        egui::MenuBar::new().ui(ui, |ui| {
            let file = ui.menu_button("File", |ui| {
                if ui
                    .add_enabled(
                        !busy,
                        egui::Button::new(if cfg!(target_os = "macos") {
                            "Open video files…   ⌘O"
                        } else {
                            "Open video files…   Ctrl+O"
                        }),
                    )
                    .clicked()
                {
                    actions.push(Action::OpenFiles);
                    ui.close();
                }
                if ui
                    .add_enabled(!busy, egui::Button::new("Open disc folder…"))
                    .clicked()
                {
                    actions.push(Action::OpenFolder);
                    ui.close();
                }
                if ui
                    .add_enabled(!busy, egui::Button::new("Open disc image…"))
                    .clicked()
                {
                    actions.push(Action::OpenImage);
                    ui.close();
                }
                #[cfg(target_os = "macos")]
                ui.menu_button("Open mounted disc", |ui| self.mounted_buttons(ui, actions));
                ui.menu_button("Open disc in drive", |ui| {
                    if self.drives.is_empty() {
                        ui.label("No disc drive found");
                    }
                    for (i, d) in self.drives.iter().enumerate() {
                        if ui
                            .add_enabled(
                                !busy && d.disc_present(),
                                egui::Button::new(d.list_text()),
                            )
                            .clicked()
                        {
                            actions.push(Action::OpenDrive(i));
                            ui.close();
                        }
                    }
                });
                if ui
                    .add_enabled(has_disc && !busy, egui::Button::new("Close"))
                    .clicked()
                {
                    actions.push(Action::CloseDisc);
                    ui.close();
                }
                ui.separator();
                if ui
                    .add_enabled(
                        !busy && !self.drives.is_empty(),
                        egui::Button::new("Eject disc"),
                    )
                    .clicked()
                {
                    actions.push(Action::Eject);
                    ui.close();
                }
                if ui
                    .add_enabled(
                        !busy && !self.drives.is_empty(),
                        egui::Button::new("Close drive tray"),
                    )
                    .clicked()
                {
                    actions.push(Action::CloseTray);
                    ui.close();
                }
                ui.separator();
                if ui
                    .add_enabled(
                        !busy && !self.drives.is_empty(),
                        egui::Button::new("Remember this drive"),
                    )
                    .clicked()
                {
                    actions.push(Action::RememberDrive);
                    ui.close();
                }
                if ui
                    .add_enabled(
                        !busy && !self.drives.is_empty(),
                        egui::Button::new("Save drive details…"),
                    )
                    .clicked()
                {
                    actions.push(Action::SaveDriveDetails);
                    ui.close();
                }
                ui.separator();
                if ui
                    .add_enabled(
                        !busy && self.disc.as_ref().is_some_and(|d| !d.protection.locked),
                        egui::Button::new("Save ticked titles"),
                    )
                    .clicked()
                {
                    actions.push(Action::Save);
                    ui.close();
                }
                if ui
                    .add_enabled(
                        !busy
                            && self
                                .disc
                                .as_ref()
                                .is_some_and(|d| !d.protection.locked && d.kind != DiscKind::Files),
                        egui::Button::new("Back up whole disc…"),
                    )
                    .clicked()
                {
                    actions.push(Action::Backup);
                    ui.close();
                }
                ui.separator();
                if ui.button("Quit").clicked() {
                    actions.push(Action::Quit);
                    ui.close();
                }
            });
            uitest::mark(ui, "menu.file", file.response.rect);
            if ui
                .add_enabled(!busy, egui::Button::new("Firmware"))
                .clicked()
            {
                if self.testing() {
                    self.tools.open = true;
                } else {
                    self.firmware_window = Some(crate::drive_tools::launch(
                        self.drives.get(self.drive_index),
                        self.disc.is_some(),
                    ));
                }
            }
            if ui
                .button("Benchmark")
                .on_hover_text("Measure read speed in a separate window")
                .clicked()
            {
                self.benchmark.lock().unwrap().launch(
                    ui.ctx(),
                    self.drives.get(self.drive_index),
                    self.testing(),
                );
            }
            if ui
                .button("Video Optimizer")
                .on_hover_text("Create a smaller MKV in an independent process")
                .clicked()
            {
                if let Err(e) = crate::optimizer_ui::launch() {
                    self.message = Some(("Cannot open Video Optimizer".into(), e.to_string()));
                }
            }
            if ui.button("Disc keys").clicked() {
                self.settings_tab = SettingsTab::Keys;
                actions.push(Action::Settings);
            }
            let view = ui.menu_button("View", |ui| {
                if ui.checkbox(&mut self.settings.show_log, "Log").changed() && !self.testing() {
                    self.settings.save();
                }
                ui.menu_button("Appearance", |ui| {
                    for (choice, text) in [
                        (ThemeChoice::Auto, "Auto (follow the system)"),
                        (ThemeChoice::Light, "Light"),
                        (ThemeChoice::Dark, "Dark"),
                    ] {
                        if ui.radio(self.settings.theme == choice, text).clicked() {
                            actions.push(Action::Theme(choice));
                            ui.close();
                        }
                    }
                });
                ui.separator();
                if ui.button("Settings…").clicked() {
                    actions.push(Action::Settings);
                    ui.close();
                }
            });
            uitest::mark(ui, "menu.view", view.response.rect);
            if ui
                .button("AI chat")
                .on_hover_text("Open chat in a separate window")
                .clicked()
            {
                if crate::ai_ui::Chat::configured(&self.settings.ai) {
                    self.chat.lock().unwrap().launch(ui.ctx());
                } else {
                    self.settings_tab = SettingsTab::Ai;
                    actions.push(Action::Settings);
                }
            }
            let help = ui.menu_button("Help", |ui| {
                if ui.button("Connect an AI client…").clicked() {
                    self.mcp_setup.open = true;
                    ui.close();
                }
                if ui.button("About").clicked() {
                    actions.push(Action::About);
                    ui.close();
                }
            });
            uitest::mark(ui, "menu.help", help.response.rect);
        });
    }

    fn toolbar(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        let busy = self.busy_shown();
        let has_disc = self.disc.is_some();
        let can_save = !busy && self.disc.as_ref().is_some_and(|d| !d.protection.locked);
        let any_ticked = self
            .disc
            .as_ref()
            .map(|d| d.titles.iter().any(|t| t.selected))
            .unwrap_or(false);
        ui.add_space(3.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            let r = look::tool_button(ui, Icon::Files, "Open files", !busy);
            uitest::mark(ui, "tool.files", r.rect);
            if r.clicked() {
                actions.push(Action::OpenFiles);
            }
            let r = look::tool_button(ui, Icon::Folder, "Open folder", !busy);
            uitest::mark(ui, "tool.folder", r.rect);
            if r.clicked() {
                actions.push(Action::OpenFolder);
            }
            let r = look::tool_button(ui, Icon::Image, "Open image", !busy);
            uitest::mark(ui, "tool.image", r.rect);
            if r.clicked() {
                actions.push(Action::OpenImage);
            }
            ui.separator();
            let r = look::tool_button(
                ui,
                Icon::Backup,
                "Back up",
                can_save
                    && self
                        .disc
                        .as_ref()
                        .is_some_and(|d| d.kind != DiscKind::Files),
            );
            uitest::mark(ui, "tool.backup", r.rect);
            if r.clicked() {
                actions.push(Action::Backup);
            }
            let r = look::tool_button(ui, Icon::Save, "Save titles", can_save && any_ticked);
            uitest::mark(ui, "tool.save", r.rect);
            if r.clicked() {
                actions.push(Action::Save);
            }
            ui.separator();
            let r = look::tool_button(ui, Icon::Gear, "Settings", true);
            uitest::mark(ui, "tool.settings", r.rect);
            if r.clicked() {
                actions.push(Action::Settings);
            }
            let r = look::tool_button(ui, Icon::Eject, "Eject", !busy && !self.drives.is_empty());
            uitest::mark(ui, "tool.eject", r.rect);
            if r.clicked() {
                actions.push(Action::Eject);
            }
            let r = look::tool_button(
                ui,
                Icon::Load,
                "Close tray",
                !busy && !self.drives.is_empty(),
            );
            uitest::mark(ui, "tool.tray", r.rect);
            if r.clicked() {
                actions.push(Action::CloseTray);
            }
            let r = look::tool_button(ui, Icon::Close, "Close", has_disc && !busy);
            uitest::mark(ui, "tool.close", r.rect);
            if r.clicked() {
                actions.push(Action::CloseDisc);
            }
            let r = look::tool_button(ui, Icon::Stop, "Stop", self.job.is_some());
            uitest::mark(ui, "tool.stop", r.rect);
            if r.clicked() {
                actions.push(Action::Stop);
            }
        });
        ui.add_space(3.0);
    }

    fn status_bar(&self, ui: &mut egui::Ui) {
        let p = pal(ui);
        let text = if let Some(job) = &self.job {
            format!(
                "{} — {:.0} %",
                if job.what == "backup" {
                    "Backing up the disc"
                } else {
                    "Saving titles"
                },
                job.total.clamp(0.0, 1.0) * 100.0
            )
        } else if self.scan_shown() {
            "Reading the source…".to_string()
        } else if let Some(d) = &self.disc {
            format!(
                "{} {}, {} ticked",
                d.titles.len(),
                if d.titles.len() == 1 {
                    "title"
                } else {
                    "titles"
                },
                d.titles.iter().filter(|t| t.selected).count()
            )
        } else {
            "Ready".to_string()
        };
        let rect = ui.available_rect_before_wrap();
        let font = egui::FontId::proportional(12.0);
        ui.painter().text(
            rect.left_center(),
            egui::Align2::LEFT_CENTER,
            text,
            font.clone(),
            p.muted,
        );
        let bits = if cfg!(target_pointer_width = "64") {
            "64-bit"
        } else {
            "32-bit"
        };
        ui.painter().text(
            rect.right_center(),
            egui::Align2::RIGHT_CENTER,
            bits,
            font,
            p.faint,
        );
        ui.allocate_rect(rect, Sense::hover());
    }

    fn log_panel(&mut self, ui: &mut egui::Ui) {
        let p = pal(ui);
        const ROW: f32 = 16.0;
        ui.add_space(4.0);
        uitest::mark(ui, "log", ui.available_rect_before_wrap());
        ui.spacing_mut().item_spacing.y = 1.0;
        let font = egui::FontId::proportional(12.0);
        let mut copy: Option<String> = None;
        // Only the lines in view are laid out, so a long log costs nothing per frame.
        egui::ScrollArea::vertical()
            .id_salt("log")
            .auto_shrink([false, false])
            .stick_to_bottom(true)
            .show_rows(ui, ROW, self.log.len(), |ui, range| {
                for line in &self.log[range] {
                    let problem = line.starts_with("Warning")
                        || line.contains("failed")
                        || line.contains("Could not")
                        || line.contains("copy-protected");
                    let color = if problem { p.warn } else { p.text };
                    let (rect, resp) = ui
                        .allocate_exact_size(Vec2::new(ui.available_width(), ROW), Sense::click());
                    let galley = ui
                        .painter()
                        .layout_no_wrap(line.clone(), font.clone(), color);
                    let cut = galley.size().x > rect.width();
                    ui.painter()
                        .with_clip_rect(rect.intersect(ui.clip_rect()))
                        .galley(
                            Pos2::new(rect.left(), rect.center().y - galley.size().y / 2.0),
                            galley,
                            color,
                        );
                    let resp = if cut { resp.on_hover_text(line) } else { resp };
                    resp.context_menu(|ui| {
                        if ui.button("Copy this line").clicked() {
                            copy = Some(line.clone());
                            ui.close();
                        }
                        if ui.button("Copy the whole log").clicked() {
                            copy = Some(self.log.join("\n"));
                            ui.close();
                        }
                    });
                }
            });
        if let Some(text) = copy {
            ui.ctx().copy_text(text);
        }
    }

    #[cfg(target_os = "macos")]
    fn mounted_buttons(&self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        if self.volumes.is_empty() {
            ui.label("No read-only UDF or CD volume detected. Choose a disc folder or image to continue.");
        }
        for v in &self.volumes {
            let label = format!("Open {}   ·   {}", v.path.display(), v.format);
            if ui
                .add_enabled(!self.busy_shown(), egui::Button::new(label))
                .clicked()
            {
                actions.push(Action::OpenVolume(v.clone()));
            }
        }
    }

    fn home(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        let busy = self.busy_shown();
        let p = pal(ui);
        ui.spacing_mut().item_spacing.y = 3.;
        let gap = 12.0;
        let half = ((ui.available_width() - gap) / 2.0).floor().max(300.0);
        let height = ui.available_height();
        let bottom = ui.max_rect().bottom();
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            ui.allocate_ui_with_layout(Vec2::new(half, height), egui::Layout::top_down(egui::Align::Min), |ui| {
                ui.set_width(half);
                #[cfg(target_os="macos")]
                look::card(ui,"Mounted discs and images",|ui|{
                    self.mounted_buttons(ui,actions);
                    ui.weak("Mounted images are separate from physical drives.");
                });
                look::card(ui, "Source", |ui| {
                    look::field_row(ui, "Drive", |ui| {
                        let text = match self.drives.get(self.drive_index) {
                            Some(d) => d.list_text(),
                            None => "No disc drive found".to_string(),
                        };
                        let width = (ui.available_width() - 8.0).clamp(160.0, 420.0);
                        let combo = egui::ComboBox::from_id_salt("drive").selected_text(&text).width(width).truncate().show_ui(ui, |ui| {
                            for (i, d) in self.drives.iter().enumerate() {
                                ui.selectable_value(&mut self.drive_index, i, d.list_text());
                            }
                        });
                        uitest::mark(ui, "home.combo", combo.response.rect);
                        combo.response.on_hover_text(text);
                    });
                    let d = self.drives.get(self.drive_index);
                    look::row(ui, "Type", &d.map(|d| d.media_text()).unwrap_or_else(|| "—".into()));
                });
                // The large drive button sits under the Source group, in the middle of the
                // left half, as in the original's start screen.
                ui.add_space(12.0);
                if !cfg!(target_os = "macos") || !self.drives.is_empty() {
                    let ready = !busy && self.drives.get(self.drive_index).map(|d| d.disc_present()).unwrap_or(false);
                    ui.vertical_centered(|ui| {
                        let r = look::big_button(ui, Icon::Disc, if ready { "Open disc" } else { "No disc inserted" }, ready, true);
                        uitest::mark(ui, "home.big", r.rect);
                        if r.clicked() {
                            actions.push(Action::OpenDrive(self.drive_index));
                        }
                    });
                }
                ui.add_space(10.);
                look::card(ui, "Disc keys", |ui| {
                    ui.horizontal_wrapped(|ui| {
                        let configured = crate::aacs_pipeline::database(&self.settings.keys_path).is_some();
                        ui.colored_label(if configured { p.ok } else { p.muted }, if configured { "Database found" } else { "No database selected" });
                        if ui.add_enabled(!busy, egui::Button::new(if configured { "Check for database updates…" } else { "Choose a database…" })).clicked() {
                            if configured { self.updates.start(&self.settings.keys_path); }
                            self.settings_tab = SettingsTab::Keys;
                            actions.push(Action::Settings);
                        }
                    });
                });
            });
            ui.allocate_ui_with_layout(Vec2::new(half, height), egui::Layout::top_down(egui::Align::Min), |ui| {
                ui.set_width(half);
                look::card(ui, "", |ui| {
                    ui.horizontal(|ui| {
                        ui.label(look::heading("Info", 14.).color(p.strong));
                        if self.drives.get(self.drive_index).is_some()
                            && ui.add_enabled(!busy, egui::Button::new("Refresh")).clicked()
                        {
                            self.report = Default::default();
                            ui.ctx().request_repaint();
                        }
                    });
                    let room = (bottom - 18. - ui.cursor().top()).max(100.);
                    ui.spacing_mut().scroll = egui::style::ScrollStyle::solid();
                    egui::ScrollArea::vertical()
                        .id_salt(("drive_info", self.drive_index))
                        .auto_shrink([false, false])
                        .max_height(room)
                        .show(ui, |ui| {
                            if self.scan_shown() {
                                ui.horizontal(|ui| {
                                    ui.spinner();
                                    ui.add(egui::Label::new(format!("Reading {}…", self.source_text)).truncate());
                                });
                                return;
                            }
                            ui.spacing_mut().item_spacing.y = 1.;
                            match self.drives.get(self.drive_index) {
                                Some(d) => {
                                    let name = d.info.name();
                                    look::row(ui, "Drive", &format!("{} {}", d.letter, if name.is_empty() { "(the drive gave no name)" } else { &name }));
                                    if !d.info.firmware.is_empty() {
                                        look::row(ui, "Firmware", &d.info.firmware);
                                    }
                                    if !d.info.bus.is_empty() {
                                        look::row(ui, "Connection", &d.info.bus);
                                    }
                                    let reads = d.info.reads_text();
                                    if !reads.is_empty() {
                                        look::row(ui, "Reads", &reads);
                                    }
                                    if !self.testing() && !d.info.serial.is_empty() {
                                        look::row(ui, "Serial no.", &d.info.serial);
                                    }
                                    if !d.info.firmware_date.is_empty() {
                                        look::row(ui, "Firmware date", &d.info.firmware_date);
                                    }
                                    // What the drive itself states about the protection standard built
                                    // into it. Read from its feature list; nothing is tried on the drive.
                                    if let Some(pr) = d.info.protection {
                                        look::row(ui, "Drive states", &pr.text());
                                    }
                                    if let Some(flags)=self.report.disc(d).and_then(|m|m.drive_flags){
                                    look::row(ui,"Drive bus flags",&format!("{flags:02X}"));
                                    }
                                    look::row(ui, "Disc", &d.media_text());
                                    if d.lacks_bluray() {
                                        ui.add(egui::Label::new(RichText::new("This drive does not read Blu-ray discs. A Blu-ray or Ultra HD Blu-ray drive is needed for them.").color(p.warn)).wrap());
                                    }
                                }
                                None => {
                                    if cfg!(target_os="macos") {
                                        ui.label("No optical service detected. Check the drive connection or open a mounted disc folder.");
                                    } else {
                                        ui.label("This computer has no disc drive, or none is connected.");
                                    }
                                }
                            }
                            // The drive saved last time, shown even when it is unplugged: that is the
                            // whole point of remembering it. Every line is what the drive itself stated.
                            let want = letter_of(&self.settings.drive_letter);
                            let here = want.is_some() && self.drives.iter().any(|d| letter_of(&d.letter) == want);
                            if want.is_some() && !here {
                                let s = &self.settings;
                                let saved_letter = s.drive_letter.clone();
                                let saved_maker = s.drive_maker.clone();
                                let saved_model = s.drive_model.clone();
                                let saved_firmware = s.drive_firmware.clone();
                                let saved_serial = s.drive_serial.clone();
                                let saved_bus = s.drive_bus.clone();
                                let saved_date = s.drive_firmware_date.clone();
                                ui.add_space(10.0);
                                ui.label(look::heading("Saved drive", 13.0).color(p.strong));
                                for row in [("Drive", saved_letter), ("Manufacturer", saved_maker), ("Model", saved_model),
                                            ("Firmware", saved_firmware), ("Firmware date", saved_date),
                                            ("Serial number", if self.testing() { String::new() } else { saved_serial }), ("Connection", saved_bus)] {
                                    if !row.1.is_empty() {
                                        look::row(ui, row.0, &row.1);
                                    }
                                }
                                ui.add(egui::Label::new(RichText::new("This drive is not connected right now. These are the details it gave the app the last time it was chosen.").color(p.muted).size(12.0)).wrap());
                            }
                            if let Some(d) = self.drives.get(self.drive_index) {
                                ui.add_space(5.);
                                ui.separator();
                                self.report.draw(ui, d);
                                if d.disc_present() {
                                    ui.add_space(5.);
                                    ui.separator();
                                    ui.label(look::heading("Disc information", 14.).color(p.strong));
                                    self.report.draw_disc(ui, d);
                                }
                            }
                        });
                });
            });
        });
    }

    fn tree(&mut self, ui: &mut egui::Ui) {
        let busy = self.busy_shown();
        let p = pal(ui);
        let Some(disc) = self.disc.as_mut() else {
            return;
        };
        let mut selection = self.selection;
        let plan = self.episodes.plan.as_ref();
        let feature = plan
            .map(|p| p.order[0])
            .or_else(|| bd::main_title(&disc.titles));
        ui.horizontal(|ui| {
            let head = format!(
                "{} — {}",
                disc.kind.text(),
                if disc.label.is_empty() {
                    self.source_text.clone()
                } else {
                    disc.label.clone()
                }
            );
            if ui
                .add(egui::Button::selectable(
                    selection == Node::Disc,
                    look::heading(head, 14.0),
                ))
                .clicked()
            {
                selection = Node::Disc;
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add_enabled(!busy, egui::Button::new("Untick all"))
                    .clicked()
                {
                    disc.titles.iter_mut().for_each(|t| t.selected = false);
                }
                if disc.titles.len() > 1
                    && ui
                        .add_enabled(!busy, egui::Button::new(if plan.is_some(){"Episodes only"}else{"Main movie only"}))
                        .on_hover_text("Select the likely feature using video, runtime and distinct media size. Review the choice for alternate cuts or episodes.")
                        .clicked()
                {
                    if let Some(idx) = feature
                    {
                        if let Some(p)=plan {p.select(&mut disc.titles)}else{
                        for (i, title) in disc.titles.iter_mut().enumerate() {
                            title.selected = i == idx;
                        }}
                        selection = Node::Title(idx);
                    }
                }
                if ui
                    .add_enabled(!busy, egui::Button::new("Tick all"))
                    .clicked()
                {
                    disc.titles.iter_mut().for_each(|t| t.selected = true);
                }
            });
        });
        if busy {
            self.track_picker = Default::default();
        }
        if ui
            .add_enabled(
                !busy && disc.titles.iter().any(|t| t.selected),
                egui::Button::new("Audio & subtitles…"),
            )
            .on_hover_text("Choose tracks for selected MKV titles")
            .clicked()
        {
            self.track_picker.start(
                crate::track_menu::disc_rows(&disc.titles),
                "For selected MKV titles only. Whole-disc backups keep every track.",
            );
        }
        self.lookup.controls(ui, disc, plan, busy);
        let mut review = false;
        if let Some(p) = plan {
            ui.horizontal_wrapped(|ui| {
                review = ui
                    .add_enabled(!busy, egui::Button::new("Review episode order…"))
                    .clicked();
                let menu = p.order.iter().enumerate().all(|(n, &i)| {
                    disc.titles[i]
                        .menu_episode
                        .is_some_and(|num| p.code(n) == format!("S{:02}E{num:02}", p.season))
                });
                ui.label(if menu {
                    format!(
                        "{} episodes · disc menu numbers, playlist order",
                        p.order.len()
                    )
                } else {
                    format!("{} suggested episodes · check before saving", p.order.len())
                });
            });
        } else if matches!(
            disc.kind,
            DiscKind::BluRay | DiscKind::UltraHd | DiscKind::Avchd
        ) && !disc.titles.is_empty()
        {
            review=ui.add_enabled(!busy,egui::Button::new("Name TV episodes…")).on_hover_text("Review similar titles as episodes on a disc without a recognized season label.").clicked();
        }
        if let Some(rows) = self.track_picker.show(ui.ctx()) {
            crate::track_menu::apply_disc(&mut disc.titles, rows);
        }
        if disc.fs.decrypted() && !disc.protection.locked {
            ui.label(
                RichText::new(
                    "Video sample verified   ·   Back up copies the whole disc, including extras.",
                )
                .color(p.ok),
            );
        }
        if disc.protection.locked {
            egui::Frame::new().fill(p.warn_bg).stroke(Stroke::new(1.0, p.warn)).corner_radius(8).inner_margin(10).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.add(egui::Label::new(RichText::new("Video could not be verified. Check the disc and drive, or choose a matching database in Settings › Disc keys.").color(p.warn)).wrap());
            });
        }
        ui.add_space(2.0);
        egui::Frame::new().fill(p.card).stroke(Stroke::new(1.0, p.border)).corner_radius(10).inner_margin(egui::Margin::symmetric(10, 8)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            egui::ScrollArea::vertical().id_salt("tree").auto_shrink([false, false]).show(ui, |ui| {
                if disc.titles.is_empty() {
                    ui.add_space(6.0);
                    ui.label(RichText::new("No titles were found. The log below lists what was left out and why.").color(p.muted));
                }
                for (ti, t) in disc.titles.iter_mut().enumerate() {
                    let id = ui.make_persistent_id(("title", ti));
                    let (arrow, _, _) = egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, feature == Some(ti))
                        .show_header(ui, |ui| {
                            let tick = ui.add_enabled(!busy, egui::Checkbox::without_text(&mut t.selected));
                            let text = look::heading(format!("Title {}", t.index + 1), 13.5);
                            if let Some(p)=plan{
                                if let Some(n)=p.order.iter().position(|&i|i==ti){ui.label(RichText::new(p.code(n)).strong());}
                                else{ui.weak("Extra");}
                            }else if feature == Some(ti) && t.tracks.iter().any(|tr|tr.kind==Kind::Video) {
                                ui.label(RichText::new("Main").color(p.ok)).on_hover_text("Likely main movie");
                            }
                            let name = ui.add_sized([88.0, 24.0], egui::Button::selectable(selection == Node::Title(ti), text));
                            if uitest::on() {
                                uitest::mark(ui, &format!("tree.check{ti}"), tick.rect);
                                uitest::mark(ui, &format!("tree.title{ti}"), name.rect);
                            }
                            if name.clicked() {
                                selection = Node::Title(ti);
                            }
                            ui.add(egui::Label::new(RichText::new(title_description(t)).color(p.muted)).truncate());
                        })
                        .body(|ui| {
                            for (ki, tr) in t.tracks.iter_mut().enumerate() {
                                ui.horizontal(|ui| {
                                    let can = tr.codec.can_save();
                                    let tick = ui.add_enabled(!busy && can && t.selected, egui::Checkbox::without_text(&mut tr.selected));
                                    let (kind, tint) = match tr.kind {
                                        Kind::Video => ("Video", p.accent),
                                        Kind::Audio => ("Audio", p.ok),
                                        Kind::Subtitle => ("Subtitles", p.muted),
                                    };
                                    look::pill(ui, kind, if can { tint } else { p.faint }, 70.0);
                                    let mut text = RichText::new(rip::track_label(tr));
                                    if !can {
                                        text = text.color(p.faint).italics();
                                    }
                                    let name = ui.add(egui::Button::selectable(selection == Node::Track(ti, ki), text));
                                    if uitest::on() {
                                        uitest::mark(ui, &format!("tree.tcheck{ti}.{ki}"), tick.rect);
                                        uitest::mark(ui, &format!("tree.track{ti}.{ki}"), name.rect);
                                    }
                                    if name.clicked() {
                                        selection = Node::Track(ti, ki);
                                    }
                                    if !can {
                                        ui.label(RichText::new("cannot be saved in this version").color(p.muted).size(12.0));
                                    }
                                });
                            }
                            ui.add_space(4.0);
                        });
                    if uitest::on() {
                        uitest::mark(ui, &format!("tree.arrow{ti}"), arrow.rect);
                    }
                }
            });
        });
        // Choosing a title or track takes the writing cursor out of any text box, so no cursor
        // is left blinking in a box the person is no longer using.
        if selection != self.selection {
            ui.ctx().memory_mut(|m| m.stop_text_input());
        }
        if review {
            self.episodes.open(&disc.label, &disc.titles);
        }
        self.selection = selection;
    }

    /// The edge between two panels, which can be dragged to resize them. The line that marks it
    /// appears only while dragging or after the pointer has rested on it for a moment, so it
    /// does not flash when the pointer just crosses from one panel to the next. Returns how far
    /// it was dragged this frame.
    fn sash(&mut self, ui: &egui::Ui, which: usize, edge: egui::Rect, up_down: bool) -> f32 {
        const REST: std::time::Duration = std::time::Duration::from_millis(300);
        uitest::mark(ui, if which == 0 { "sash.log" } else { "sash.side" }, edge);
        let id = ui.scope_id().with(("sash", which));
        let resp = ui.interact(edge, id, Sense::drag());
        let dragged = resp.dragged();
        if resp.hovered() || dragged {
            ui.ctx().set_cursor_icon(if up_down {
                egui::CursorIcon::ResizeVertical
            } else {
                egui::CursorIcon::ResizeHorizontal
            });
        }
        let shown = if dragged {
            true
        } else if resp.hovered() {
            let waited = self.sash_rest[which]
                .get_or_insert_with(Instant::now)
                .elapsed();
            if waited < REST {
                ui.ctx().request_repaint_after(REST - waited);
            }
            waited >= REST
        } else {
            self.sash_rest[which] = None;
            false
        };
        if shown {
            let line = Stroke::new(2.0, pal(ui).accent);
            let painter = ui
                .ctx()
                .layer_painter(egui::LayerId::new(egui::Order::Middle, id));
            if up_down {
                painter.hline(edge.x_range(), edge.center().y, line);
            } else {
                painter.vline(edge.center().x, edge.y_range(), line);
            }
        }
        match (dragged, up_down) {
            (false, _) => 0.0,
            (true, true) => resp.drag_delta().y,
            (true, false) => resp.drag_delta().x,
        }
    }

    /// Free room in the output folder. Asked at most every two seconds, so a slow or sleeping
    /// drive cannot hold up drawing. The number shown only follows once the room has changed
    /// by a tenth of a gigabyte, so a last digit does not flip back and forth while other
    /// programs write small files.
    fn free_room(&mut self) -> Option<u64> {
        const STEP: u64 = 100 * 1024 * 1024;
        let same_dir = matches!(&self.free_cache, Some((dir, _, _)) if *dir == self.output_dir);
        let fresh = same_dir
            && matches!(&self.free_cache, Some((_, at, _)) if at.elapsed().as_secs_f32() < 2.0);
        if !fresh {
            let now = rip::free_space(Path::new(self.output_dir.trim()));
            let shown = self
                .free_cache
                .as_ref()
                .filter(|_| same_dir)
                .and_then(|(_, _, shown)| *shown);
            let keep = match (shown, now) {
                (Some(s), Some(n)) => s.abs_diff(n) < STEP,
                _ => false,
            };
            self.free_cache = Some((
                self.output_dir.clone(),
                Instant::now(),
                if keep { shown } else { now },
            ));
        }
        self.free_cache.as_ref().and_then(|(_, _, free)| *free)
    }

    fn side(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        let busy = self.busy_shown();
        let p = pal(ui);
        let free = self.free_room();
        if let Some(cover) = &self.cover {
            ui.horizontal(|ui| {
                ui.add(
                    egui::Image::new(cover)
                        .max_size(Vec2::new(110.0, 70.0))
                        .corner_radius(5),
                );
                ui.vertical(|ui| {
                    if let Some(d) = &self.disc {
                        ui.label(look::heading(&d.label, 15.0).color(p.strong));
                    }
                    ui.label(
                        RichText::new("Cover included in MKV")
                            .size(12.0)
                            .color(p.muted),
                    );
                });
            });
            ui.add_space(6.0);
        }
        look::card(ui, "Output folder", |ui| {
            ui.horizontal(|ui| {
                let w = ui.available_width() - 86.0;
                let field = ui.add_enabled(
                    !busy,
                    egui::TextEdit::singleline(&mut self.output_dir).desired_width(w.max(80.0)),
                );
                uitest::mark(ui, "side.output", field.rect);
                if ui
                    .add_enabled(!busy, egui::Button::new("Choose…"))
                    .clicked()
                {
                    let mut dlg = rfd::FileDialog::new().set_title("Choose the output folder");
                    let cur = PathBuf::from(&self.output_dir);
                    if let Some(existing) = cur.ancestors().find(|p| p.is_dir()) {
                        dlg = dlg.set_directory(existing);
                    }
                    if let Some(p) = dlg.pick_folder() {
                        self.output_dir = p.display().to_string();
                    }
                }
            });
            let need: u64 = self
                .disc
                .as_ref()
                .map(|d| d.titles.iter().filter(|t| t.selected).map(|t| t.size).sum())
                .unwrap_or(0);
            let text = match free {
                Some(free) => format!(
                    "Free: {}   ·   Ticked titles: up to {}",
                    bd::format_size(free),
                    bd::format_size(need)
                ),
                None => format!("Ticked titles: up to {}", bd::format_size(need)),
            };
            let short = free.map(|f| f < need).unwrap_or(false);
            ui.add(
                egui::Label::new(RichText::new(text).size(12.0).color(if short {
                    p.warn
                } else {
                    p.muted
                }))
                .truncate(),
            );
        });
        ui.add_space(3.0);
        look::card(ui, "Save as MKV", |ui| {
            ui.vertical_centered(|ui| {
                let ready = !busy
                    && self
                        .disc
                        .as_ref()
                        .map(|d| !d.protection.locked && d.titles.iter().any(|t| t.selected))
                        .unwrap_or(false);
                let r = look::big_button(ui, Icon::Save, "Save ticked titles", ready, true);
                uitest::mark(ui, "side.save", r.rect);
                if r.clicked() {
                    actions.push(Action::Save);
                }
            });
        });
        ui.add_space(3.0);
        look::card(ui, "Info", |ui| {
            ui.set_min_height(160.0);
            let Some(disc) = self.disc.as_mut() else {
                return;
            };
            match self.selection {
                Node::Disc => {
                    look::row(ui, "Type", disc.kind.text());
                    look::row(
                        ui,
                        "Label",
                        if disc.label.is_empty() {
                            "—"
                        } else {
                            &disc.label
                        },
                    );
                    look::row(ui, "Source", &disc.fs.describe());
                    look::row(ui, "Protection", &disc.protection.text());
                    look::row(ui, "Titles", &disc.titles.len().to_string());
                    look::row(ui, "Left out", &disc.skipped.len().to_string());
                }
                Node::Title(ti) => {
                    let Some(t) = disc.titles.get_mut(ti) else {
                        return;
                    };
                    look::row(ui, "Source", &t.source);
                    look::row(ui, "Length", &bd::format_duration(t.duration));
                    look::row(ui, "Chapters", &t.chapters.len().to_string());
                    look::row(ui, "Size", &bd::format_size(t.size));
                    look::row(ui, "Parts", &t.items.len().to_string());
                    if t.angles > 1 {
                        look::row(
                            ui,
                            "Angles",
                            &format!("{} (the first one is saved)", t.angles),
                        );
                    }
                    look::row(
                        ui,
                        "Tracks",
                        &format!(
                            "{} of {} ticked",
                            t.tracks.iter().filter(|x| x.selected).count(),
                            t.tracks.len()
                        ),
                    );
                    ui.add_space(2.0);
                    look::field_row(ui, "Name", |ui| {
                        ui.add_enabled(
                            !busy,
                            egui::TextEdit::singleline(&mut t.name)
                                .desired_width(ui.available_width() - 4.0),
                        );
                    });
                    look::field_row(ui, "File name", |ui| {
                        ui.add_enabled(
                            !busy,
                            egui::TextEdit::singleline(&mut t.file_name)
                                .desired_width(ui.available_width() - 4.0),
                        );
                    });
                }
                Node::Track(ti, ki) => {
                    let Some(tr) = disc.titles.get(ti).and_then(|t| t.tracks.get(ki)) else {
                        return;
                    };
                    for (k, v) in track_facts(tr) {
                        look::row(ui, k, &v);
                    }
                }
            }
        });
    }

    fn progress(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        let Some(job) = &self.job else { return };
        let p = pal(ui);
        // A column of fixed width in the middle: nothing moves when the text changes.
        let width = ui.available_width().min(640.0);
        let left = ((ui.available_width() - width) / 2.0).floor().max(0.0);
        ui.add_space(26.0);
        ui.horizontal_top(|ui| {
            ui.add_space(left);
            ui.allocate_ui_with_layout(
                Vec2::new(width, 355.0),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    ui.set_width(width);
                    look::card(ui, "", |ui| {
                        ui.label(
                            look::heading(
                                if job.what == "backup" {
                                    "Backing up the disc"
                                } else {
                                    "Saving titles as MKV"
                                },
                                20.0,
                            )
                            .color(p.strong),
                        );
                        ui.add_space(6.0);
                        ui.add(
                            egui::Label::new(RichText::new(&job.label).color(p.text)).truncate(),
                        );
                        ui.add_space(8.0);
                        look::bar(ui, "Current step", job.current);
                        ui.add_space(8.0);
                        look::bar(ui, "Everything", job.total);
                        ui.add_space(12.0);
                        let elapsed = job.started.elapsed().as_secs();
                        let remaining = if job.total > 0.02 {
                            Some((elapsed as f32 * (1.0 - job.total) / job.total) as u64)
                        } else {
                            None
                        };
                        let clock =
                            |s: u64| format!("{}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60);
                        ui.ctx()
                            .request_repaint_after(std::time::Duration::from_millis(250));
                        let stats = job.meter.stats();
                        look::row(
                            ui,
                            "Read speed",
                            &format!(
                                "{:.1} MB/s now   ·   {:.1} average   ·   {} peak",
                                stats.recent,
                                stats.average,
                                stats.peak_text()
                            ),
                        );
                        look::row(
                            ui,
                            "Source reads",
                            &format!(
                                "{:.1} MB   ·   {} errors   ·   {} retries",
                                stats.bytes as f64 / 1e6,
                                stats.errors,
                                stats.retries
                            ),
                        );
                        look::row(ui, "Elapsed", &clock(elapsed));
                        look::row(
                            ui,
                            "Remaining",
                            &remaining.map(clock).unwrap_or_else(|| "—".into()),
                        );
                        ui.add_space(10.0);
                        let stopping = job.cancel.load(Ordering::Relaxed);
                        if ui
                            .add_enabled(
                                !stopping,
                                egui::Button::new(if stopping { "Stopping…" } else { "Stop" })
                                    .min_size(Vec2::new(120.0, 32.0)),
                            )
                            .clicked()
                        {
                            actions.push(Action::Stop);
                        }
                    });
                },
            );
        });
    }

    /// Puts the settings being edited into use and stores them.
    // An in-place download leaves the path unchanged. Retry locked media without
    // losing title selections on a readable disc or interrupting active work.
    fn request_database_scan(&mut self, ctx: &egui::Context, changed: bool) -> bool {
        if self.scan.is_some() {
            self.retry_database = true;
            return false;
        }
        if !self
            .disc
            .as_ref()
            .is_some_and(|d| d.kind != DiscKind::Files && (changed || d.protection.locked))
        {
            return false;
        }
        if self.busy() {
            self.retry_database = true;
            return false;
        }
        self.log("Applying the disc database and checking video again…");
        self.start_scan(vec![self.scan_path.clone()], ctx);
        true
    }
    fn apply_settings(&mut self, ctx: &egui::Context) {
        let mut new = self.draft.clone();
        new.clamp();
        new.last_open_dir = self.settings.last_open_dir.clone();
        // The remembered drive is not edited here; it is kept exactly as saved so Apply never
        // loses it. The key folder IS edited here (Settings › Disc keys), so its path is kept as
        // the user left it — this used to be overwritten with the old saved value, which threw
        // away the chosen folder and left the disc looking locked even after Apply.
        new.drive_letter = self.settings.drive_letter.clone();
        new.drive_maker = self.settings.drive_maker.clone();
        new.drive_model = self.settings.drive_model.clone();
        new.drive_firmware = self.settings.drive_firmware.clone();
        new.drive_serial = self.settings.drive_serial.clone();
        new.drive_bus = self.settings.drive_bus.clone();
        new.drive_firmware_date = self.settings.drive_firmware_date.clone();
        let changed = new.keys_path != self.settings.keys_path;
        let reopen = changed || self.settings_tab == SettingsTab::Keys;
        let reselect = new.preferred_language != self.settings.preferred_language
            || new.selection_rule != self.settings.selection_rule;
        let rename = new.name_template != self.settings.name_template;
        if new.theme != self.settings.theme {
            look::set_theme(ctx, new.theme);
        }
        self.chat.lock().unwrap().apply(&self.settings.ai, &new.ai);
        self.settings = new.clone();
        self.draft = new;
        if !self.testing() {
            self.settings.save();
        }
        if reopen
            && !self.testing()
            && crate::settings::Settings::load().keys_path != self.settings.keys_path
        {
            self.message=Some(("Disc keys".into(),"The database selection is active for this session but could not be saved. Check the settings folder permissions.".into()));
        }
        if reopen && self.request_database_scan(ctx, changed) {
            return;
        }
        let Some(disc) = self.disc.as_mut() else {
            return;
        };
        if reselect {
            let mut problem = None;
            for t in disc.titles.iter_mut() {
                if let Err(e) = bd::apply_selection(
                    &mut t.tracks,
                    &self.settings.selection_rule,
                    &self.settings.preferred_language,
                ) {
                    problem = Some(e);
                }
            }
            match problem {
                Some(e) => self.message = Some(("Selection rule".into(), e)),
                None => self
                    .log
                    .push("Track ticks were set again from the new settings.".into()),
            }
            self.selection = Node::Disc;
        }
        // The file name pattern is live: an open disc gets its suggested names again.
        if rename && disc.kind != bd::DiscKind::Files {
            crate::movie::rename_with_plan(
                &mut disc.titles,
                &disc.label,
                &self.settings.name_template,
                self.episodes.plan.as_ref(),
            );
            self.log
                .push("Suggested file names were made again from the new pattern.".into());
        }
    }

    fn settings_window(&mut self, ctx: &egui::Context) {
        if !self.show_settings {
            return;
        }
        let mut close = false;
        let mut apply = false;
        let mut launch_chat = false;
        if let Some(path) = self.updates.poll_install(ctx) {
            let changed = self.settings.keys_path != path;
            self.settings.keys_path = path.clone();
            self.draft.keys_path = path;
            if !self.testing() {
                self.settings.save();
                if crate::settings::Settings::load().keys_path != self.settings.keys_path {
                    self.updates.save_failed();
                }
            }
            self.request_database_scan(ctx, changed);
        }
        // One size for every tab, so the window never jumps when the tab changes: a fixed
        // width, and a body of fixed height between the tabs and the buttons.
        egui::Modal::new(egui::Id::unique("settings")).frame(look::dialog_frame(ctx)).show(ctx, |ui| {
            let p = pal(ui);
            ui.set_width(560.0);
            if self.updates.busy(){
                self.updates.dialog(ui);
                return;
            }
            if look::dialog_header(ui, "Settings") {
                close = true;
            }
            let d = &mut self.draft;
            ui.horizontal_wrapped(|ui| {
                let r = ui.selectable_value(&mut self.settings_tab, SettingsTab::Video, "Video");
                uitest::mark(ui, "set.video", r.rect);
                let r = ui.selectable_value(&mut self.settings_tab, SettingsTab::General, "General");
                uitest::mark(ui, "set.general", r.rect);
                let r = ui.selectable_value(&mut self.settings_tab, SettingsTab::Reading, "Reading");
                uitest::mark(ui, "set.reading", r.rect);
                let r = ui.selectable_value(&mut self.settings_tab, SettingsTab::Language, "Language");
                uitest::mark(ui, "set.language", r.rect);
                if d.expert_mode {
                    ui.selectable_value(&mut self.settings_tab, SettingsTab::Selection, "Track selection");
                }
                let r = ui.selectable_value(&mut self.settings_tab, SettingsTab::Keys, "Disc keys");
                uitest::mark(ui, "set.keys", r.rect);
                let r = ui.selectable_value(&mut self.settings_tab, SettingsTab::Ai, "AI");
                uitest::mark(ui, "set.ai", r.rect);
            });
            ui.separator();
            let body = Vec2::new(ui.available_width(), 320.0);
            ui.allocate_ui_with_layout(body, egui::Layout::top_down(egui::Align::Min), |ui| {
                // The body keeps this size whatever the tab holds, also while the dialog is being
                // measured, so the dialog opens at its final size and place.
                ui.set_min_size(body);
                ui.set_max_size(body);
                egui::ScrollArea::vertical().id_salt("settings_body").auto_shrink([false, false]).show(ui, |ui| {
                ui.set_width(ui.available_width());
                match self.settings_tab {
                    SettingsTab::Video => {
                        ui.label(look::heading("Default destination", 13.5).color(p.strong));
                        ui.radio_value(&mut d.destination_type, DestinationType::None, "None: ask every time");
                        ui.radio_value(&mut d.destination_type, DestinationType::Auto, "Auto: my Videos folder, in a folder named after the disc");
                        ui.radio_value(&mut d.destination_type, DestinationType::SemiAuto, "Semi-auto: the folder below, in a folder named after the disc");
                        ui.radio_value(&mut d.destination_type, DestinationType::Custom, "Custom: exactly the folder below");
                        ui.horizontal(|ui| {
                            let enabled = matches!(d.destination_type, DestinationType::SemiAuto | DestinationType::Custom);
                            ui.add_enabled(enabled, egui::TextEdit::singleline(&mut d.destination_dir).desired_width(400.0));
                            if ui.add_enabled(enabled, egui::Button::new("Choose…")).clicked() {
                                if let Some(p) = rfd::FileDialog::new().pick_folder() {
                                    d.destination_dir = p.display().to_string();
                                }
                            }
                        });
                        ui.add_space(10.0);
                        ui.label(look::heading("Options", 13.5).color(p.strong));
                        ui.horizontal(|ui| {
                            ui.label("Minimum title length (seconds)");
                            ui.add(egui::DragValue::new(&mut d.min_title_seconds).range(0..=7200).speed(1));
                        });
                        ui.add(egui::Label::new(RichText::new("Shorter titles are usually menus, logos and warnings and are left out. Used the next time a disc is opened.").color(p.muted).size(12.0)).wrap());
                    }
                    SettingsTab::General => {
                        ui.label(look::heading("Appearance", 13.5).color(p.strong));
                        ui.horizontal(|ui| {
                            ui.selectable_value(&mut d.theme, ThemeChoice::Auto, "Auto");
                            ui.selectable_value(&mut d.theme, ThemeChoice::Light, "Light");
                            ui.selectable_value(&mut d.theme, ThemeChoice::Dark, "Dark");
                        });
                        ui.add(egui::Label::new(RichText::new("Auto follows the light or dark setting of the system and changes with it.").color(p.muted).size(12.0)).wrap());
                        ui.add_space(10.0);
                        ui.label(look::heading("Window", 13.5).color(p.strong));
                        ui.checkbox(&mut d.auto_titles,"Automatically look up missing titles online"); ui.small(crate::lookup::NOTICE);ui.checkbox(&mut d.show_log, "Show the log at the bottom of the window");
                        ui.checkbox(&mut d.expert_mode, "Expert mode (shows the track selection rule and the file name pattern)");
                        if d.expert_mode {
                            ui.add_space(10.0);
                            ui.label(look::heading("File name pattern", 13.5).color(p.strong));
                            ui.add(egui::TextEdit::singleline(&mut d.name_template).desired_width(ui.available_width() - 4.0));
                            let sample = crate::names::NameFacts { name: "My Disc", index: 1, source: "00800.mpls", ..Default::default() };
                            ui.horizontal(|ui| {
                                if ui.button("Back to the default pattern").clicked() {
                                    d.name_template = crate::settings::DEFAULT_NAME_TEMPLATE.into();
                                }
                                ui.add(egui::Label::new(RichText::new(format!("Example: {}.mkv", crate::names::suggest(&d.name_template, &sample))).size(12.5)).truncate());
                            });
                            ui.add(egui::Label::new(RichText::new("Words go in curly braces. {NAME1} is the disc name ({NAME} keeps more characters, {NAME2} also swaps spaces), {CMNT1} a comment from the disc, {DT} the recording time. {N} is the title number from 0, {M} from 1, {T} is empty for the first title; {SN} is the playlist number. A digit sets the width: {N2}. {text:WORD} writes text first when something came before it; {text:+DFLT} writes text only when the name is still empty.").color(p.muted).size(12.0)).wrap());
                        }
                    }
                    SettingsTab::Language => {
                        ui.label(look::heading("Preferred language", 13.5).color(p.strong));
                        let current = if d.preferred_language.is_empty() { "All languages".to_string() } else { crate::lang::name(&d.preferred_language) };
                        egui::ComboBox::from_id_salt("pref_lang").selected_text(current).width(240.0).show_ui(ui, |ui| {
                            ui.selectable_value(&mut d.preferred_language, String::new(), "All languages");
                            for (code, name) in crate::lang::all() {
                                ui.selectable_value(&mut d.preferred_language, code.to_string(), name);
                            }
                        });
                        ui.add(egui::Label::new(RichText::new("With a preferred language, only sound and subtitle tracks in that language (or with no language) start ticked, and they are saved first.").color(p.muted).size(12.0)).wrap());
                    }
                    SettingsTab::Reading => {
                        ui.label(look::heading("Reading the disc", 13.5).color(p.strong));
                        ui.horizontal(|ui| {
                            ui.label("Read retry count");
                            ui.add(egui::DragValue::new(&mut d.retry_count).range(1..=99));
                        });
                        ui.horizontal(|ui| {
                            ui.label("Read buffer size");
                            let mut auto = d.read_buffer_mb == 0;
                            if ui.checkbox(&mut auto, "automatic").changed() {
                                d.read_buffer_mb = if auto { 0 } else { 64 };
                            }
                            if !auto {
                                ui.add(egui::DragValue::new(&mut d.read_buffer_mb).range(16..=1024).suffix(" MB"));
                            }
                        });
                        ui.add(egui::Label::new(RichText::new("If a read still fails after the retries, the title is stopped and its unfinished file is removed, so a damaged file is never left behind.").color(p.muted).size(12.0)).wrap());
                    }
                    SettingsTab::Selection => {
                        ui.label(look::heading("Rule for which tracks start ticked", 13.5).color(p.strong));
                        ui.add(egui::TextEdit::multiline(&mut d.selection_rule).desired_rows(3).desired_width(ui.available_width() - 4.0));
                        if ui.button("Back to the default rule").clicked() {
                            d.selection_rule = crate::settings::DEFAULT_SELECTION_RULE.into();
                        }
                        ui.add(egui::Label::new(RichText::new("Steps are separated by commas: +sel:… ticks, -sel:… unticks, =N:… sets the order weight. Words: all, video, audio, subtitle, favlang, nolang, mono, stereo, multi, lossy, lossless, havecore, single, or a language code such as eng. The first video track of a title always stays ticked.").color(p.muted).size(12.0)).wrap());
                    }
                    SettingsTab::Ai => {
                        if self.chat.lock().unwrap().settings(ui,&mut d.ai) { launch_chat=true;apply=true;close=true; }
                    }
                    SettingsTab::Keys => {
                        ui.label(look::heading("Disc keys you add yourself", 13.5).color(p.strong));
                        ui.add(egui::Label::new(RichText::new("No keys are included. For protected discs, choose a database you are authorized to use. Download an edition below or select a local file.").color(p.muted).size(12.0)).wrap());
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            ui.add(egui::TextEdit::singleline(&mut d.keys_path).desired_width(360.0).hint_text("Database file or folder containing keydb.cfg"));
                            if ui.button("Choose…").clicked() {
                                if let Some(file) = rfd::FileDialog::new().set_title("Choose your keydb.cfg file").add_filter("Key database", &["cfg"]).pick_file() {
                                    d.keys_path = file.display().to_string();
                                }
                            }
                            if ui.button("Clear").clicked() {
                                d.keys_path = String::new();
                            }
                        });
                        ui.add_space(6.0);
                        let found = crate::aacs_pipeline::database(&d.keys_path).is_some();
                        let message = if found { "Database found. Apply retries a locked disc, even if the path is unchanged." }
                            else if d.keys_path.is_empty() { "No file selected. Unprotected discs work without a database." }
                            else { "Database missing. Choose a .cfg file or its folder." };
                        ui.add(egui::Label::new(RichText::new(message).color(if found { p.ok } else { p.muted })).wrap());
                        ui.add_space(8.0);
                        ui.separator();
                        self.updates.show(ui, &mut d.keys_path);
                    }
                }
            });
            });
            ui.separator();
            ui.horizontal(|ui| {
                if ui.button("Defaults").clicked() {
                    let keep = self.draft.clone();
                    self.draft = Settings::default();
                    self.chat.lock().unwrap().end_settings();
                    self.draft.last_open_dir = keep.last_open_dir;
                    self.draft.drive_letter = keep.drive_letter;
                    self.draft.drive_maker = keep.drive_maker;
                    self.draft.drive_model = keep.drive_model;
                    self.draft.drive_firmware = keep.drive_firmware;
                    self.draft.drive_serial = keep.drive_serial;
                    self.draft.drive_bus = keep.drive_bus;
                    self.draft.drive_firmware_date = keep.drive_firmware_date;
                    self.draft.keys_path = keep.keys_path;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add(egui::Button::new("Apply").min_size(Vec2::new(84.0, 30.0))).clicked() {
                        apply = true;
                    }
                    let r = ui.add(egui::Button::new("Cancel").min_size(Vec2::new(84.0, 30.0)));
                    uitest::mark(ui, "set.cancel", r.rect);
                    if r.clicked() {
                        close = true;
                    }
                    let r = look::primary_button(ui, "OK", true);
                    uitest::mark(ui, "set.ok", r.rect);
                    if r.clicked() {
                        apply = true;
                        close = true;
                    }
                });
            });
        });
        if apply {
            if self.draft.ai != self.settings.ai && self.draft.ai.validate().is_err() {
                self.settings_tab = SettingsTab::Ai;
                return;
            }
            self.apply_settings(ctx);
        }
        if self.updates.busy() {
            if dialog_escape(ctx) {
                self.updates.cancel_confirmation();
            }
            return;
        }
        if close || dialog_escape(ctx) {
            self.chat.lock().unwrap().end_settings();
            self.show_settings = false;
            let resume = std::mem::take(&mut self.resume_chat);
            if (resume || launch_chat) && crate::ai_ui::Chat::configured(&self.settings.ai) {
                self.chat.lock().unwrap().launch(ctx);
            }
        }
    }

    fn dialogs(&mut self, ctx: &egui::Context) {
        if !self.busy() {
            if let Some(disc) = &mut self.disc {
                self.episodes.show(ctx, disc);
                self.lookup
                    .dialog(ctx, disc, self.episodes.plan.as_ref(), &mut self.settings);
            }
        }
        self.mcp_setup.show(ctx);
        if self.show_about {
            let mut open = true;
            egui::Modal::new(egui::Id::unique("about")).frame(look::dialog_frame(ctx)).show(ctx, |ui| {
                let p = pal(ui);
                if self.notices.open {
                    ui.set_width((ctx.content_rect().width() - 72.).clamp(240., 760.));
                    if look::dialog_header(ui, "Third-party notices") {
                        open = false;
                    }
                    self.notices.show(ui);
                    return;
                }
                ui.set_width(440.0);
                if look::dialog_header(ui, "About") {
                    open = false;
                }
                ui.label(look::heading(rip::APP_NAME, 19.0).color(p.strong));
                ui.add(egui::Label::new("Back up Blu-ray and 4K discs, folders and images, or save titles as MKV without re-encoding. Protected discs need a matching database and compatible drive.").wrap());
                ui.add_space(4.0);
                ui.add(egui::Label::new(RichText::new("The app reads back and checks saved files before reporting success.").color(p.muted)).wrap());
                ui.add_space(4.0);
                let bits = if cfg!(target_pointer_width = "64") { "64-bit" } else { "32-bit" };
                ui.label(RichText::new(format!("{bits}  ·  Disc keys are supplied separately.")).color(p.muted).size(12.0));
                crate::lookup::credits(ui);
                if ui.button("Third-party notices").clicked() {
                    self.notices = Notices { open: true, ..Default::default() };
                }
            });
            self.show_about = open && !dialog_escape(ctx);
            self.notices.open &= self.show_about;
        }
        if let Some((title, body)) = self.message.clone() {
            let mut close = false;
            egui::Modal::new(egui::Id::unique("message"))
                .frame(look::dialog_frame(ctx))
                .show(ctx, |ui| {
                    let p = pal(ui);
                    ui.set_width(440.0);
                    ui.label(look::heading(title, 17.0).color(p.strong));
                    ui.add_space(4.0);
                    ui.add(egui::Label::new(body).wrap());
                    ui.add_space(10.0);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                        if look::primary_button(ui, "OK", true).clicked() {
                            close = true;
                        }
                    });
                });
            if close {
                self.message = None;
            }
        }
        if let Some(files) = self.confirm_overwrite.clone() {
            let mut answer = None;
            egui::Modal::new(egui::Id::unique("overwrite"))
                .frame(look::dialog_frame(ctx))
                .show(ctx, |ui| {
                    let p = pal(ui);
                    ui.set_width(500.0);
                    ui.label(look::heading("Replace existing files?", 17.0).color(p.strong));
                    ui.label(format!(
                        "{} file(s) with these names already exist in the output folder:",
                        files.len()
                    ));
                    for f in files.iter().take(6) {
                        ui.add(
                            egui::Label::new(
                                RichText::new(f.display().to_string())
                                    .size(12.0)
                                    .color(p.muted),
                            )
                            .truncate(),
                        );
                    }
                    if files.len() > 6 {
                        ui.label(
                            RichText::new(format!("…and {} more", files.len() - 6))
                                .size(12.0)
                                .color(p.muted),
                        );
                    }
                    ui.add_space(10.0);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                        if ui
                            .add(egui::Button::new("Cancel").min_size(Vec2::new(84.0, 30.0)))
                            .clicked()
                        {
                            answer = Some(false);
                        }
                        if look::primary_button(ui, "Replace", true).clicked() {
                            answer = Some(true);
                        }
                    });
                });
            match answer {
                Some(true) => {
                    self.confirm_overwrite = None;
                    self.start_save(ctx, files);
                }
                Some(false) => self.confirm_overwrite = None,
                None => {}
            }
        }
    }

    fn handle_screenshot(&mut self, ctx: &egui::Context) {
        let Some(shot) = self.screenshot.as_mut() else {
            return;
        };
        shot.frames += 1;
        ctx.request_repaint();
        if let Some(result) = shot.done.lock().unwrap().take() {
            if let Err(e) = result {
                eprintln!("screenshot failed: {e}");
                std::process::exit(1);
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        // Wait for the frame count, and for a disc that is still being read.
        if shot.frames >= shot.need
            && !shot.requested
            && (self.scan.is_none() || shot.frames > 3000)
        {
            shot.requested = true;
            let (path, done, wake) = (shot.path.clone(), shot.done.clone(), ctx.clone());
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(
                egui::ScreenshotCallback::new(move |image| {
                    *done.lock().unwrap() = Some(save_png(&path, &image));
                    wake.request_repaint();
                }),
            ));
        }
    }
}

/// The single letter that names a drive, whether it is stored as "E", "E:" or "\\.\E:".
#[cfg(target_os = "macos")]
fn letter_of(text: &str) -> Option<&str> {
    crate::mac_drive::selector(text).then_some(text)
}
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn letter_of(text: &str) -> Option<char> {
    text.chars()
        .find(|c| c.is_ascii_alphabetic())
        .map(|c| c.to_ascii_uppercase())
}

#[cfg(target_os = "linux")]
fn letter_of(text: &str) -> Option<&str> {
    crate::linux_drive::optical_name(text).then_some(text)
}

/// Whether a source description (`D:\` or `\\.\D:`) is the disc in the drive with this letter.
fn on_drive(described: &str, letter: &str) -> bool {
    #[cfg(target_os = "macos")]
    if crate::mac_drive::selector(letter) {
        return crate::mac_drive::source_id(std::path::Path::new(described)) == Some(letter);
    }
    #[cfg(target_os = "linux")]
    if crate::linux_drive::optical_name(letter) {
        return described == letter;
    }
    let d = described.strip_prefix(r"\\.\").unwrap_or(described);
    d.len() <= 3 && d.get(..2).is_some_and(|v| v.eq_ignore_ascii_case(letter))
}

/// Escape closes a dialog, unless it is meant for a list that is open inside it.
fn dialog_escape(ctx: &egui::Context) -> bool {
    !egui::Popup::is_any_open(ctx) && ctx.input(|i| i.key_pressed(egui::Key::Escape))
}

fn save_png(path: &Path, image: &egui::ColorImage) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        if !dir.as_os_str().is_empty() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
    }
    let file = std::fs::File::create(path).map_err(|e| e.to_string())?;
    let mut enc = png::Encoder::new(
        std::io::BufWriter::new(file),
        image.size[0] as u32,
        image.size[1] as u32,
    );
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut w = enc.write_header().map_err(|e| e.to_string())?;
    let mut bytes = Vec::with_capacity(image.pixels.len() * 4);
    for p in &image.pixels {
        let [r, g, b, _] = p.to_array();
        bytes.extend_from_slice(&[r, g, b, 255]);
    }
    w.write_image_data(&bytes).map_err(|e| e.to_string())?;
    w.finish().map_err(|e| e.to_string())
}

fn title_description(t: &Title) -> String {
    let mut s = format!(
        "{}  —  {} chapters, {}",
        bd::format_duration(t.duration),
        t.chapters.len(),
        bd::format_size(t.size)
    );
    if !t.source.is_empty() {
        s.push_str(&format!("  ({})", t.source));
    }
    s
}

fn track_facts(tr: &Track) -> Vec<(&'static str, String)> {
    let mut v = vec![
        (
            "Type",
            match tr.kind {
                Kind::Video => "Video".to_string(),
                Kind::Audio => "Audio".to_string(),
                Kind::Subtitle => "Subtitles".to_string(),
            },
        ),
        ("Format", tr.codec.short_name().to_string()),
    ];
    if tr.kind != Kind::Video {
        v.push((
            "Language",
            if tr.lang.is_empty() {
                "Not given".into()
            } else {
                format!("{} ({})", crate::lang::name(&tr.lang), tr.lang)
            },
        ));
    }
    match (&tr.kind, &tr.detail) {
        (Kind::Video, Some(d)) => {
            if let Some(i) = &d.video {
                v.push((
                    "Picture",
                    format!(
                        "{} x {}{}",
                        i.width,
                        i.height,
                        if i.interlaced { " interlaced" } else { "" }
                    ),
                ));
                if i.display_width != i.width {
                    v.push((
                        "Shown as",
                        format!("{} x {}", i.display_width, i.display_height),
                    ));
                }
            }
        }
        (Kind::Audio, Some(d)) => {
            if let Some(a) = &d.audio {
                v.push(("Channels", rip::channel_text(a.channels)));
                v.push(("Sample rate", format!("{} Hz", a.sample_rate)));
                if a.bits > 0 {
                    v.push(("Sample size", format!("{} bit", a.bits)));
                }
            }
        }
        _ => {}
    }
    if tr.kind == Kind::Video {
        if let Some((n, d)) = bd::video_rate(tr.rate).or_else(|| {
            tr.detail
                .as_ref()
                .and_then(|x| x.video.as_ref())
                .filter(|x| x.fps_num > 0)
                .map(|x| (x.fps_num, x.fps_den))
        }) {
            v.push((
                "Frame rate",
                format!("{:.3} per second", n as f64 / d as f64),
            ));
        }
        if !bd::video_format_text(tr.format).is_empty() {
            v.push(("Disc format", bd::video_format_text(tr.format).to_string()));
        }
    }
    if tr.kind == Kind::Audio && !bd::audio_format_text(tr.format).is_empty() && tr.detail.is_none()
    {
        v.push(("Layout", bd::audio_format_text(tr.format).to_string()));
    }
    v.push(("Stream id", format!("{:#06x}", tr.pid)));
    match (&tr.detail, tr.codec.can_save()) {
        (_, false) => v.push(("Saving", "Not possible in this version".into())),
        (Some(d), true) => v.push(("Saved as", format!("{} (copied as is)", d.codec_id))),
        (None, true) => v.push(("Saving", "No data seen at the start of the title".into())),
    }
    v
}

impl eframe::App for App {
    /// What shows through while the window is being resized, and under the thin lines between
    /// the panels: the same colour as the panels, so no strip of another colour flashes. It is
    /// the colour of the theme this frame was drawn in, so a theme change lands in one frame.
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        look::pal_for(self.drawn_dark).bg.to_normalized_gamma_f32()
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.drawn_dark = ui.visuals().dark_mode;
        if let Some(rx) = &self.firmware_window {
            let result = match rx.try_recv() {
                Ok(v) => v,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    Err("DriveCraft session interrupted. Check the drive.".into())
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    ctx.request_repaint_after(std::time::Duration::from_millis(180));
                    egui::CentralPanel::default().show(ui, |ui| {
                        ui.vertical_centered(|ui| {
                            ui.add_space(ui.available_height() * 0.35);
                            ui.heading("DriveCraft is open");
                            ui.label("Close the firmware window to return to MKVCraft.");
                        });
                    });
                    return;
                }
            };
            #[cfg(target_os = "linux")]
            crate::linux_drive::refresh_revisions();
            self.firmware_window = None;
            self.report = Default::default();
            if let Err(reason) = result {
                self.message = Some(("DriveCraft".into(), reason));
            }
        }
        // Exercise the same full-window layout without issuing device operations.
        if self.tools.open {
            self.tools.show(ui, None, true, &mut self.report);
            self.handle_screenshot(&ctx);
            return;
        }
        // eframe captures the root surface. Render the same chat layout directly
        // for --view chat --screenshot, without opening a second native window.
        if self.screenshot.is_some() && self.benchmark.lock().unwrap().capture(ui) {
            self.handle_screenshot(&ctx);
            return;
        }
        if self.screenshot.is_some() && self.chat.lock().unwrap().capture(ui, &self.settings.ai) {
            self.handle_screenshot(&ctx);
            return;
        }
        self.poll(&ctx);
        if self.retry_database && !self.busy() {
            self.retry_database = false;
            self.request_database_scan(&ctx, true);
        }
        #[cfg(target_os = "macos")]
        if !self.busy() && self.message.is_none() && !self.tools.open {
            let paths = ctx.input(|i| {
                i.raw
                    .dropped_files
                    .iter()
                    .take(257)
                    .map(|file| file.path().to_path_buf())
                    .collect::<Vec<_>>()
            });
            if !paths.is_empty() {
                if paths.len() <= 256
                    && paths
                        .iter()
                        .all(|p| p.is_absolute() && !p.starts_with("/dev"))
                {
                    self.start_scan(paths, &ctx);
                } else {
                    self.message = Some((
                        "Unsupported drop".into(),
                        "Choose a folder, disc image or up to 256 local video files.".into(),
                    ));
                }
            }
        }
        let idle = !self.busy();
        self.report.poll(
            &ctx,
            self.drives.get(self.drive_index),
            idle && self.disc.is_none(),
        );
        let mut actions = Vec::new();
        if !self.busy() && ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::O))
        {
            actions.push(Action::OpenFiles);
        }
        egui::Panel::top("menu").show(ui, |ui| self.menu(ui, &mut actions));
        egui::Panel::top("toolbar").show(ui, |ui| self.toolbar(ui, &mut actions));
        egui::Panel::bottom("status")
            .exact_size(24.0)
            .show(ui, |ui| self.status_bar(ui));
        if self.settings.show_log {
            self.log_height = self
                .log_height
                .clamp(48.0, (ctx.content_rect().height() * 0.6).max(60.0));
            let r = egui::Panel::bottom("log")
                .exact_size(self.log_height)
                .show(ui, |ui| self.log_panel(ui))
                .response
                .rect;
            let edge = egui::Rect::from_min_max(
                Pos2::new(r.left(), r.top() - 3.0),
                Pos2::new(r.right(), r.top() + 3.0),
            );
            self.log_height -= self.sash(ui, 0, edge, true);
        }
        let working = self.job.is_some();
        if self.disc.is_some() && !working {
            self.side_width = self.side_width.clamp(290.0, 560.0);
            let r = egui::Panel::right("side")
                .exact_size(self.side_width)
                .show(ui, |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("side_scroll")
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            ui.add_space(6.0);
                            self.side(ui, &mut actions);
                        });
                })
                .response
                .rect;
            let edge = egui::Rect::from_min_max(
                Pos2::new(r.left() - 3.0, r.top()),
                Pos2::new(r.left() + 3.0, r.bottom()),
            );
            self.side_width -= self.sash(ui, 1, edge, false);
        }
        egui::CentralPanel::default().show(ui, |ui| {
            ui.add_space(4.0);
            if working {
                self.progress(ui, &mut actions);
            } else if self.disc.is_some() {
                self.tree(ui);
            } else {
                egui::ScrollArea::vertical()
                    .id_salt("home_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        self.home(ui, &mut actions);
                    });
            }
        });
        if crate::ai_ui::Chat::show(&self.chat, &ctx, &self.settings.ai) {
            self.resume_chat = true;
            self.settings_tab = SettingsTab::Ai;
            if !self.show_settings {
                self.act(Action::Settings, &ctx);
            }
        }
        self.settings_window(&ctx);
        self.dialogs(&ctx);
        for a in actions {
            self.act(a, &ctx);
        }
        let available = !self.tools.open
            && self.firmware_window.is_none()
            && self.scan.is_none()
            && self.job.is_none()
            && !self.testing();
        crate::benchmark_ui::Panel::show(&self.benchmark, &ctx, &self.drives, available);
        // When the screen has just changed (a click took effect, a dialog opened, the window got
        // another size) this frame was laid out from stale measurements. It is thrown away and
        // drawn again at once, so a half-updated picture is never shown.
        let key = self.layout_key(&ctx);
        if key != self.last_key {
            self.last_key = key;
            ctx.request_discard("the screen changed");
        }
        self.handle_screenshot(&ctx);
        self.walk_tick(&ctx);
    }

    fn raw_input_hook(&mut self, _ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        self.walk_input(raw_input);
    }
}

#[derive(Default)]
struct Notices {
    open: bool,
    query: String,
    selected: Option<usize>,
}

impl Notices {
    fn sections() -> &'static Vec<(&'static str, &'static str)> {
        static SECTIONS: std::sync::OnceLock<Vec<(&str, &str)>> = std::sync::OnceLock::new();
        SECTIONS.get_or_init(|| {
            let mut entries = vec![(
                "Firmware catalogue · MIT License",
                include_str!("../firmware/LICENSE.txt"),
            )];
            static SOURCE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
            let normalized =
                SOURCE.get_or_init(|| include_str!("../THIRD-PARTY.txt").replace("\r\n", "\n"));
            let mut licenses = normalized
                .split("\n---------------------------------------------------------------\n");
            let intro = licenses.next().unwrap();
            let (credits, inventory) =
                intro.split_at(intro.find("\n\nab_glyph ").unwrap_or(intro.len()));
            entries.insert(
                0,
                ("Project credits · Craft Anything and contributors", credits),
            );
            if !inventory.is_empty() {
                entries.push(("Dependency inventory · Versions and licenses", inventory));
            }
            for text in licenses {
                let names = text.split_once("\n\n").map_or(text, |(names, _)| names);
                entries.push((names, text));
            }
            entries
        })
    }

    fn show(&mut self, ui: &mut egui::Ui) {
        let sections = Self::sections();
        let height = (ui.ctx().content_rect().height() - 200.0).clamp(100.0, 550.0);
        if let Some(i) = self.selected {
            if ui.button("Back to notices").clicked() {
                self.selected = None;
            }
            ui.separator();
            egui::ScrollArea::vertical()
                .id_salt(("license", i))
                .max_height(height)
                .min_scrolled_height(height)
                .show(ui, |ui| {
                    let (title, text) = sections[i];
                    ui.add(egui::Label::new(RichText::new(title).strong().size(16.0)).wrap());
                    ui.add_space(8.);
                    let body = text.strip_prefix(title).unwrap_or(text).trim_start();
                    for paragraph in body.split("\n\n") {
                        ui.add(
                            egui::Label::new(RichText::new(paragraph).size(15.0))
                                .wrap()
                                .selectable(true),
                        );
                        ui.add_space(6.);
                    }
                });
        } else {
            let changed = ui
                .horizontal(|ui| {
                    if ui.button("Back to About").clicked() {
                        self.open = false;
                    }
                    ui.add(
                        egui::TextEdit::singleline(&mut self.query)
                            .hint_text("Find a component or license")
                            .desired_width(f32::INFINITY),
                    )
                    .changed()
                })
                .inner;
            ui.separator();
            let query = self.query.trim().to_lowercase();
            let mut scroll = egui::ScrollArea::vertical()
                .id_salt("notices")
                .max_height(height)
                .min_scrolled_height(height);
            if changed {
                scroll = scroll.vertical_scroll_offset(0.0);
            }
            scroll.show(ui, |ui| {
                let mut found = false;
                for (i, (names, _)) in sections.iter().enumerate() {
                    for name in names
                        .lines()
                        .filter(|name| name.to_lowercase().contains(&query))
                    {
                        found = true;
                        if ui
                            .add(
                                egui::Button::new(RichText::new(name).size(15.))
                                    .wrap()
                                    .frame(false),
                            )
                            .clicked()
                        {
                            self.selected = Some(i);
                        }
                        ui.separator();
                    }
                }
                if !found {
                    ui.label("No matches. Try a shorter name or clear the search.");
                }
            });
        }
    }
}

#[test]
fn notice_reader_retains_all_license_sections() {
    let sections = Notices::sections();
    let source = include_str!("../THIRD-PARTY.txt").replace("\r\n", "\n");
    let mut original =
        source.split("\n---------------------------------------------------------------\n");
    assert_eq!(
        sections[0].1.to_owned() + sections[2].1,
        original.next().unwrap()
    );
    assert_eq!(sections[1].1, include_str!("../firmware/LICENSE.txt"));
    assert!(sections[3..].iter().all(|(names, _)| !names.is_empty()));
    assert!(sections[3..].iter().map(|(_, body)| *body).eq(original));
}
