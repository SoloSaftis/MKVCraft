use crate::{firmware as fw, look, source::Drive};
use eframe::egui::{self, RichText};
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    time::Duration,
};

#[derive(Default)]
pub struct Report {
    drive: Option<Drive>,
    report: Option<Result<fw::Libre, String>>,
    pending: Option<mpsc::Receiver<Result<fw::Libre, String>>>,
}
impl Report {
    pub fn poll(&mut self, ctx: &egui::Context, drive: Option<&Drive>, idle: bool) {
        if self.drive.as_ref() != drive && idle {
            self.drive = drive.cloned();
            self.report = None;
            self.pending = None;
            if let Some(d) = drive.cloned() {
                let (tx, rx) = mpsc::channel();
                self.pending = Some(rx);
                let wake = ctx.clone();
                std::thread::spawn(move || {
                    let result = fw::DEVICE
                        .lock()
                        .map_err(|_| "Drive check unavailable.".to_string())
                        .and_then(|_lock| fw::libre(&d));
                    let _ = tx.send(result);
                    wake.request_repaint();
                });
            }
        }
        if let Some(rx) = &self.pending {
            let result = match rx.try_recv() {
                Ok(r) => r,
                Err(mpsc::TryRecvError::Empty) => {
                    ctx.request_repaint_after(Duration::from_millis(100));
                    return;
                }
                Err(_) => Err("Read interrupted.".into()),
            };
            self.pending = None;
            self.report = Some(result)
        }
    }
    pub fn current(&self, drive: &Drive) -> Option<&fw::Libre> {
        if self.drive.as_ref() != Some(drive) {
            return None;
        }
        self.report.as_ref()?.as_ref().ok()
    }

    pub fn draw(&self, ui: &mut egui::Ui, d: &Drive) {
        let p = look::pal(ui);
        ui.spacing_mut().interact_size.y = 18.;
        ui.label(look::heading("LibreDrive information", 14.0).color(p.strong));
        if self.drive.as_ref() != Some(d) {
            ui.label("Awaiting drive details…");
            return;
        }
        match &self.report {
            None => {
                ui.label("Reading drive capabilities…");
            }
            Some(Err(e)) => {
                ui.label("Status unknown");
                ui.small(e);
            }
            Some(Ok(info)) => {
                egui::Grid::new("libre-drive")
                    .num_columns(2)
                    .spacing([18., 3.])
                    .show(ui, |ui| {
                        for (field, value) in fw::LABELS.iter().zip(&info.values) {
                            ui.label(RichText::new(*field).color(p.muted));
                            let color = if matches!(value.as_str(), "Enabled" | "Yes") {
                                p.ok
                            } else {
                                p.text
                            };
                            ui.label(
                                RichText::new(if value.is_empty() { "Unknown" } else { value })
                                    .color(color),
                            );
                            ui.end_row();
                        }
                    });
            }
        }
    }
}

/// The desktop launches its own binary as a dedicated GUI process. Only a
/// non-reversible selection token crosses the process boundary. No command-line
/// option accepts an operation, confirmation, source file or override.
fn selection_token(d: &Drive) -> String {
    use sha2::{Digest, Sha256};
    let mut state = Sha256::new();
    for field in [
        &d.letter,
        &d.info.maker,
        &d.info.model,
        &d.info.serial,
        &d.info.firmware,
        &d.info.bus,
    ] {
        state.update((field.len() as u64).to_le_bytes());
        state.update(field.as_bytes());
    }
    hex::encode(state.finalize())
}

pub fn launch(drive: Option<&Drive>) -> mpsc::Receiver<Result<(), String>> {
    let token = drive
        .map(selection_token)
        .unwrap_or_else(|| "offline".into());
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let run = || -> Result<(), String> {
            // Pause the main process's monitor for the lifetime of the session.
            let _guard = fw::DEVICE.lock().map_err(|_| "Drive busy.")?;
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            let status = std::process::Command::new(exe)
                .args(["--drivecraft-window", &token])
                .stdin(std::process::Stdio::null())
                .status()
                .map_err(|e| e.to_string())?;
            if !status.success() {
                return Err("The DriveCraft window stopped unexpectedly. Check the drive before continuing.".into());
            }
            Ok(())
        };
        let _ = tx.send(run());
    });
    rx
}

pub struct Window {
    token: String,
    changes: mpsc::Receiver<Vec<Drive>>,
    current: Option<Drive>,
    tools: Tools,
    report: Report,
}
impl Window {
    pub fn new(cc: &eframe::CreationContext<'_>, token: String) -> Self {
        look::install(&cc.egui_ctx);
        look::set_theme(&cc.egui_ctx, crate::settings::Settings::load().theme);
        let (tx, changes) = mpsc::sync_channel(1);
        if token != "offline" {
            let wake = cc.egui_ctx.clone();
            std::thread::spawn(move || loop {
                let drives = {
                    let Ok(_guard) = fw::DEVICE.lock() else { break };
                    crate::source::optical_drives()
                };
                if tx.send(drives).is_err() {
                    break;
                }
                wake.request_repaint();
                std::thread::sleep(Duration::from_secs(3));
            });
        }
        Self {
            token,
            changes,
            current: None,
            tools: Tools {
                open: true,
                ..Default::default()
            },
            report: Report::default(),
        }
    }
}
impl eframe::App for Window {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        while let Ok(drives) = self.changes.try_recv() {
            let mut matches = drives
                .into_iter()
                .filter(|d| selection_token(d) == self.token);
            self.current = matches.next().filter(|_| matches.next().is_none());
        }
        self.report
            .poll(&ctx, self.current.as_ref(), self.tools.pending.is_none());
        self.tools
            .show(&ctx, self.current.as_ref(), true, false, &mut self.report);
        if !self.tools.open {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }
}

enum Done {
    Planned(Box<fw::Plan>),
    Complete(String),
}
type Response = Result<Done, String>;
#[derive(Default)]
pub struct Tools {
    pub open: bool,
    attempted: bool,
    library: Option<PathBuf>,
    selected_drive: Option<Drive>,
    plan: Option<Box<fw::Plan>>,
    phrase: String,
    consent: bool,
    result: String,
    pending: Option<mpsc::Receiver<Response>>,
    writing: bool,
    stop: Option<Arc<AtomicBool>>,
    progress: Option<mpsc::Receiver<(usize, usize)>>,
}
impl Tools {
    fn reset(&mut self) {
        self.plan = None;
        self.consent = false;
        self.phrase.clear();
        self.result.clear();
    }
    fn run(&mut self, msg: &str, job: impl FnOnce() -> Response + Send + 'static) {
        let (tx, rx) = mpsc::channel();
        self.pending = Some(rx);
        self.result = msg.to_string();
        std::thread::spawn(move || {
            let _ = tx.send(job());
        });
    }
    fn poll(&mut self, ctx: &egui::Context) {
        if let Some(ch) = &self.progress {
            if let Some((done, total)) = ch.try_iter().last() {
                self.result = format!("Verified {done} of {total} packages…");
            }
        }
        if let Some(rx) = &self.pending {
            let result = match rx.try_recv() {
                Ok(r) => r,
                Err(mpsc::TryRecvError::Empty) => {
                    ctx.request_repaint_after(Duration::from_millis(150));
                    return;
                }
                Err(_) => Err(
                    "The operation stopped unexpectedly. Check the drive before continuing.".into(),
                ),
            };
            self.pending = None;
            self.writing = false;
            self.progress = None;
            self.stop = None;
            self.reset();
            match result {
                Ok(Done::Planned(plan)) => {
                    self.plan = Some(plan);
                }
                Ok(Done::Complete(msg)) => self.result = msg,
                Err(e) => self.result = format!("Stopped. {e}"),
            }
        }
    }
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        drive: Option<&Drive>,
        idle: bool,
        testing: bool,
        report: &mut Report,
    ) {
        if !self.open {
            return;
        }
        self.poll(ctx);
        if self.writing && ctx.input(|i| i.viewport().close_requested()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        }
        if self.selected_drive.as_ref() != drive {
            self.selected_drive = drive.cloned();
            self.attempted = false;
            self.reset();
        }
        if self.plan.as_ref().is_some_and(|p| !p.valid(drive)) {
            self.reset();
            self.result = "Drive changed or the check expired. Check again.".into();
        }
        egui::Modal::new(egui::Id::unique("drive-tools")).frame(look::dialog_frame(ctx)).show(ctx,|ui|{
            let p=look::pal(ui);
            ui.set_width((ctx.content_rect().width()-70.).clamp(360.,660.));
            if look::dialog_header(ui,"Drive firmware")&&self.pending.is_none(){self.open=false;self.reset();return}
            egui::ScrollArea::vertical().max_height((ctx.content_rect().height()-135.).clamp(220.,610.)).show(ui,|ui|{
                ui.set_width(ui.available_width());
                if self.pending.is_some(){
                    ui.horizontal_wrapped(|ui|{ui.spinner();ui.label(&self.result);});
                    if let Some(flag)=&self.stop{
                        if ui.button("Stop downloads").clicked(){flag.store(true,Ordering::Relaxed)}
                    }else{ui.label("Keep the app open and the drive connected. Do not interrupt power.");}
                    return
                }
                if let Some(d)=drive{
                    ui.label(look::heading(format!("{}  {}   ·   {}",d.letter,d.info.name(),d.info.firmware),16.).color(p.strong));
                    ui.horizontal(|ui|{
                        ui.label(d.media_text());
                        if ui.button("Refresh drive info").clicked(){self.reset();self.attempted=false;*report=Report::default();}
                    });
                    ui.collapsing("LibreDrive capabilities",|ui|report.draw(ui,d));
                    if !testing && idle && fw::can_capture(d) && ui.button("Back up installed firmware…").clicked(){
                        if let Some(parent)=rfd::FileDialog::new().set_title("Choose a private backup folder").pick_folder(){
                            self.reset();
                            self.attempted=true;
                            let selected=d.clone();
                            self.run("Reading installed firmware and checking the backup…",move||
                                fw::capture_current(&selected,&parent).map(Done::Complete));
                            return;
                        }
                    }
                }else{ui.label("Connect a drive to check compatibility.");}
                ui.separator();
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Run offline safety tests").clicked() {
                        self.reset();self.attempted=true;
                        self.result=fw::self_test().unwrap_or_else(|e|format!("Safety check failed. {e}"));
                    }
                    ui.small("Uses simulated drives only.");
                });
                ui.separator();
ui.label(look::heading("DriveCraft  ·  Native firmware checks",16.).color(p.strong));
                ui.small("The Rust engine checks the package, hardware and recovery plan. No separate flasher is needed.");
                ui.colored_label(p.warn,"Hardware qualification pending. This build supports verification and preview only.");
                let current = drive.and_then(|d|report.current(d).map(|r|(d,r)));
                let eligible = current.filter(|(d,r)| idle && !testing && !d.disc_present() && fw::change_needed(d,r).is_ok());
                if ui.button("Choose firmware…").clicked(){
                    if let Some(path)=rfd::FileDialog::new().add_filter("Reviewed OEM package",&["tar"]).pick_file(){
                        self.reset();
                        self.attempted=true;
                        let selected=eligible.map(|(d,_)|d.clone());
                        self.run("Checking the selected package…",move||{
                            if let Some(d)=selected{
                                fw::Plan::prepare(d,fw::Selection::File(path)).map(|v|Done::Planned(Box::new(v)))
                            }else{
                                let image=fw::check_file(&path)?;
                                Ok(Done::Complete(format!("{} {} passed offline checks. No drive change authorized.",image.model,image.revision)))
                            }
                        });
                    }
                }
                if !self.result.is_empty(){ui.label(&self.result);}
                let Some(d)=drive else {
                    ui.small("You can check a file without connecting a drive.");
                    return;
                };
                let Some(info)=report.current(d) else {
                    ui.label("No verified LibreDrive report. Device changes are blocked.");
                    return;
                };
                if let Err(reason)=fw::change_needed(d,info){
                    ui.colored_label(if info.values[0]=="Enabled"{p.ok}else{p.warn},reason);
                    return;
                }
                if d.disc_present() || !idle || testing {
                    ui.label("Offline checks only. Close the source and empty the tray before device checks.");
                    return;
                }
                let targets:Vec<_>=fw::catalog().filter(|i|fw::compatible(d,*i,info).is_ok()).collect();
                if targets.is_empty(){
                    ui.label("No verified LibreDrive UHD change for this hardware. Keep the installed firmware.");
                    return;
                }
                if self.plan.is_none() && !self.attempted && fw::PERSONAL && self.pending.is_none(){
                    self.attempted=true;
                    match fw::automatic_target(d,info){
                        Ok(image)=>{
                            let selected=d.clone();
                            self.run("Checking the closest reviewed revision and preparing a read-only preview…",move||
                                fw::Plan::prepare(selected,fw::Selection::Embedded(image)).map(|v|Done::Planned(Box::new(v))));
                            return;
                        }
                        Err(reason)=>self.result=reason,
                    }
                }
                if self.pending.is_some(){return}
                if self.plan.is_none(){
                    let library=fw::library_folder();
                    let pack=self.library.clone().unwrap_or_else(||library.join("imported"));
                    ui.label(look::heading("Reviewed LibreDrive UHD packages",15.).color(p.strong));
                    for image in targets {
                        let path=pack.join(image.name);
                        let included=fw::bundled().any(|b|b.hash==image.hash);
                        ui.horizontal_wrapped(|ui|{
                            ui.label(format!("{}   ·   {}",image.model,image.revision));
                            let available=included||path.is_file();
                            if ui.add_enabled(available && self.pending.is_none(),egui::Button::new(if available {"Preview"}else{"Missing locally"})).clicked(){
                                self.reset();
                                self.attempted=true;
                                let selected=d.clone();
                                let selection=if included{fw::Selection::Embedded(image)}else{fw::Selection::File(path)};
                                self.run("Checking firmware and preparing a read-only preview…",move||
                                    fw::Plan::prepare(selected,selection).map(|v|Done::Planned(Box::new(v))));
                            }
                        });
                    }
                    if self.pending.is_some(){return}
                    ui.collapsing("Library options",|ui|{
                        if ui.button("Choose library folder…").clicked(){
                            if let Some(path)=rfd::FileDialog::new().set_directory(&library).pick_folder(){
                                self.reset();self.library=Some(path);
                            }
                        }
                        if fw::bundled().next().is_some() && ui.button("Extract offline packages").clicked(){
                            self.reset();
                            self.run("Checking offline packages…",move||fw::unpack(&pack,&AtomicBool::new(false)).map(Done::Complete));
                        }
                        ui.small("Downloading can transfer up to 1.5 GB. Only reviewed packages are saved.");
                        if ui.button("Download UHD library…").clicked(){
                            if let Some(path)=rfd::FileDialog::new().set_title("Choose a folder for the LibreDrive UHD library").set_directory(&library).pick_folder(){
                                self.reset();self.library=Some(path.clone());
                                let flag=Arc::new(AtomicBool::new(false));self.stop=Some(flag.clone());
                                let (tx,rx)=mpsc::channel();self.progress=Some(rx);
                                self.run("Verifying LibreDrive UHD packages…",move||fw::sync(&path,&flag,|a,b|{let _=tx.send((a,b));}).map(Done::Complete))
                            }
                        }
                    });
                }
                if let Some(plan)=&self.plan{
                    ui.separator();ui.label("DriveCraft preview");
                    ui.monospace(&plan.preview);
                    if !plan.qualified(){
                        ui.colored_label(p.warn,"Preview complete. Writes are locked for this hardware.");
                        return;
                    }
                    ui.checkbox(&mut self.consent,"I accept the risk of permanent drive damage. Power is stable and the tray is empty and closed.");
                    ui.label(format!("Type {} to confirm this update.",plan.phrase()));
                    ui.text_edit_singleline(&mut self.phrase);
                    let enabled=self.consent&&self.phrase==plan.phrase();
                    if ui.add_enabled(enabled,egui::Button::new("Back up and flash firmware")).clicked(){
                        let plan=self.plan.take().unwrap();let phrase=std::mem::take(&mut self.phrase);let consent=self.consent;
                        self.writing=true;
                        self.run("Backing up and rechecking before installation…",move||plan.execute(&phrase,consent).map(Done::Complete));
                    }
                }
            });
        });
    }
}
