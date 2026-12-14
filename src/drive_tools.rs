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

enum Done {
    Planned(Box<fw::Plan>),
    Complete(String),
}
type Response = Result<Done, String>;
#[derive(Default)]
pub struct Tools {
    pub open: bool,
    input: Option<PathBuf>,
    library: Option<PathBuf>,
    selected_drive: Option<Drive>,
    archive: Option<PathBuf>,
    plan: Option<Box<fw::Plan>>,
    phrase: String,
    consent: bool,
    result: String,
    pending: Option<mpsc::Receiver<Response>>,
    writing: bool,
    stop: Option<Arc<AtomicBool>>,
    progress: Option<mpsc::Receiver<(usize, usize)>>,
}
fn file_label(file: &Option<PathBuf>) -> String {
    file.as_ref()
        .and_then(|p| p.file_name())
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "No file selected".into())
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
            self.input = None;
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
                        if ui.button("Refresh drive info").clicked(){*report=Report::default();}
                    });
                    ui.collapsing("LibreDrive capabilities",|ui|report.draw(ui,d));
                }else{ui.label("Connect a drive to check compatibility.");}
                ui.separator();
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Run offline safety tests").clicked() {
                        self.reset();
                        self.result=fw::self_test().unwrap_or_else(|e|format!("Safety check failed. {e}"));
                    }
                    ui.small("Uses simulated drives only.");
                });
                ui.separator();
                ui.label(look::heading("LibreDrive for Ultra HD Blu-ray",15.).color(p.strong));
                ui.small("Only documented LibreDrive revisions for native UHD drives are eligible. An update cannot add missing UHD hardware.");
                let Some(d)=drive else {return};
                let Some(info)=report.current(d) else {
                    ui.label("No current LibreDrive report. Firmware changes are blocked.");
                    return;
                };
                if let Err(reason)=fw::change_needed(d,info){
                    ui.colored_label(if info.values[0]=="Enabled"{p.ok}else{p.warn},reason);
                    ui.small("A working drive needs no firmware update. Check a UHD disc to confirm reading.");
                    return;
                }
                if d.disc_present() || !idle || testing {
                    ui.label("Close the source, remove the disc and close the empty tray before checking.");
                    return;
                }
                let targets:Vec<_>=fw::catalog().filter(|i|fw::compatible(d,*i,info).is_ok()).collect();
                if targets.is_empty(){
                    ui.label("No verified LibreDrive UHD change for this hardware. Keep the installed firmware.");
                    return;
                }
                let library=fw::library_folder();
                let pack=self.library.clone().unwrap_or_else(||library.join("imported"));
                ui.horizontal_wrapped(|ui|{
                    if ui.button("Choose library folder…").clicked(){
                        if let Some(path)=rfd::FileDialog::new().set_directory(&library).pick_folder(){
                            self.reset();
                            self.input=None;
                            self.library=Some(path);
                            return;
                        }
                    }
                    if fw::bundled().any(|b|targets.iter().any(|i|i.hash==b.hash)) && ui.button("Extract offline packages").clicked(){
                        self.reset();
                        let dest=pack.clone();
                        self.run("Checking offline packages…",move||fw::unpack(&dest,&AtomicBool::new(false)).map(Done::Complete));
                    }
                    if ui.button("Download UHD library…").clicked(){
                        if let Some(path)=rfd::FileDialog::new().set_title("Choose a folder for the LibreDrive UHD library").set_directory(&library).pick_folder(){
                            self.reset();
                            self.library=Some(path.clone());
                            self.input=None;
                            let flag=Arc::new(AtomicBool::new(false));self.stop=Some(flag.clone());
                            let (tx,rx)=mpsc::channel();self.progress=Some(rx);
                            self.run("Verifying LibreDrive UHD packages…",move||fw::sync(&path,&flag,|a,b|{let _=tx.send((a,b));}).map(Done::Complete))
                        }
                    }
                });
                ui.small("The full download transfers up to 1.5 GB. Only reviewed UHD packages are saved.");
                ui.separator();
                ui.colored_label(p.warn,"Firmware changes can permanently damage a drive. No package guarantees success.");
                for image in &targets{
                    let path=pack.join(image.name);
                    let exists=path.is_file();
                    let label=if exists {"Check package"} else {"Missing locally"};
                    ui.horizontal_wrapped(|ui|{
                        ui.label(format!("{}   ·   {}",image.model,image.revision));
                        if ui.add_enabled(exists,egui::Button::new(label)).clicked(){
                            self.reset();
                            self.input=None;
                            self.result=match fw::identify(&path){
                                Ok(found) if &found==image=>{
                                    self.input=Some(path);
                                    "Verified package. Live hardware checks still required.".into()
                                }
                                _=>"Package verification failed. Change blocked.".into()
                            };
                        }
                    });
                }
                ui.label(file_label(&self.input));
                if !cfg!(all(windows,target_arch="x86_64")){
                    if !self.result.is_empty(){ui.label(&self.result);}
                    ui.small("Linux supports file identification and offline tests. Writing firmware requires the verified Windows helper.");
                    return;
                }
                ui.horizontal_wrapped(|ui|{
                    if ui.button("Choose tool ZIP…").clicked(){
                        if let Some(path)=rfd::FileDialog::new().add_filter("Portable ZIP",&["zip"]).pick_file(){self.reset();self.archive=Some(path);}
                    }
                    ui.label(file_label(&self.archive));
                    ui.hyperlink_to("Get verified version 0.18.4 ↗",fw::TOOL_URL);
                });
                let ready=drive.is_some_and(|d|!d.disc_present())&&idle&&!testing;
                if !ready{ui.colored_label(p.warn,"Close any open source, remove the disc and close the empty tray before checking.");}
                if ui.add_enabled(ready && self.archive.is_some() && self.input.is_some(),egui::Button::new("Run compatibility checks")).clicked(){
                    self.reset();
                    if let (Some(d),Some(z),Some(i))=(drive.cloned(),self.archive.clone(),self.input.clone()){
                        self.run("Checking the exact drive, tool and firmware. Running a read-only preview…",move||fw::Plan::prepare(d,z,i).map(|v|Done::Planned(Box::new(v))))
                    }
                }
                if !self.result.is_empty(){ui.label(&self.result);}
                if let Some(plan)=&self.plan{
                    ui.separator();ui.label("Review the tool’s plan");
                    ui.monospace(&plan.preview);
                    ui.checkbox(&mut self.consent,"I accept the risk of permanent drive damage. Power is stable and the tray is empty and closed.");
                    ui.label(format!("Type {} to confirm this update.",plan.phrase()));
                    ui.text_edit_singleline(&mut self.phrase);
                    let enabled=ready&&self.consent&&self.phrase==plan.phrase();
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
