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

type ProbeResult = (Result<fw::Libre, String>, crate::disc_info::Details);
#[derive(Default)]
pub struct Report {
    drive: Option<Drive>,
    report: Option<Result<fw::Libre, String>>,
    media: Option<crate::disc_info::Details>,
    pending: Option<mpsc::Receiver<ProbeResult>>,
}
impl Report {
    pub fn poll(&mut self, ctx: &egui::Context, drive: Option<&Drive>, idle: bool) {
        if self.drive.as_ref() != drive && idle {
            self.drive = drive.cloned();
            self.report = None;
            self.media = None;
            self.pending = None;
            if let Some(d) = drive.cloned() {
                let (tx, rx) = mpsc::channel();
                self.pending = Some(rx);
                let wake = ctx.clone();
                std::thread::spawn(move || {
                    let mut media = Default::default();
                    let result = fw::DEVICE
                        .lock()
                        .map_err(|_| "Drive check unavailable.".to_string())
                        .and_then(|_lock| {
                            media = crate::disc_info::read(&d);
                            fw::libre(&d)
                        });
                    let _ = tx.send((result, media));
                    wake.request_repaint();
                });
            }
        }
        if let Some(rx) = &self.pending {
            let result = match rx.try_recv() {
                Ok((r, media)) => {
                    self.media = Some(media);
                    r
                }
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
    pub fn disc(&self, drive: &Drive) -> Option<&crate::disc_info::Details> {
        if self.drive.as_ref() != Some(drive) {
            return None;
        }
        self.media.as_ref()
    }
    pub fn draw_disc(&self, ui: &mut egui::Ui, d: &Drive) {
        let details = self.disc(d);
        if !details.is_some_and(|m| m.rows.iter().any(|(key, _)| *key == "Label"))
            && !d.label.is_empty()
        {
            look::row(ui, "Label", &d.label);
        }
        if let Some(details) = details {
            for (name, value) in &details.rows {
                look::row(ui, name, value);
            }
            if details.protection.is_empty() {
                look::row(ui, "Protection", "Not reported");
            }
        } else {
            ui.weak("Reading disc information…");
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
            ui.label("Live drive details are unavailable in this view.");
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
                let max_width = (ui.available_width() - 20.) * 0.5;
                egui::Grid::new("libre-drive")
                    .max_col_width(max_width)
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

pub fn launch(drive: Option<&Drive>, inspect_only: bool) -> mpsc::Receiver<Result<(), String>> {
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
                .args([
                    if inspect_only {
                        "--drivecraft-inspect"
                    } else {
                        "--drivecraft-window"
                    },
                    &token,
                ])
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
    inspect_only: bool,
    token: String,
    changes: mpsc::Receiver<Vec<Drive>>,
    current: Option<Drive>,
    tools: Tools,
    report: Report,
}
impl Window {
    pub fn new(cc: &eframe::CreationContext<'_>, token: String, inspect_only: bool) -> Self {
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
            inspect_only,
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
        self.report.poll(
            &ctx,
            self.current.as_ref(),
            !self.inspect_only && self.tools.pending.is_none(),
        );
        self.tools.show(
            ui,
            self.current.as_ref(),
            self.inspect_only,
            &mut self.report,
        );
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
    page: Page,
    attempted: bool,
    library: Option<PathBuf>,
    selected_drive: Option<Drive>,
    plan: Option<Box<fw::Plan>>,
    phrase: String,
    consent: bool,
    flash_warning: bool,
    manual_mains: bool,
    #[cfg(target_os = "linux")]
    power: Option<Result<crate::linux_drive::Mains, String>>,
    result: String,
    pending: Option<mpsc::Receiver<Response>>,
    writing: bool,
    write_outcome: Option<String>,
    activity: Option<DeviceProgress>,
    stop: Option<Arc<AtomicBool>>,
    progress: Option<mpsc::Receiver<(usize, usize)>>,
}
impl Tools {
    fn reset(&mut self) {
        self.plan = None;
        self.manual_mains = false;
        #[cfg(target_os = "linux")]
        {
            self.power = None;
        }
        self.consent = false;
        self.flash_warning = false;
        self.phrase.clear();
        self.result.clear();
    }
    fn run(&mut self, msg: &'static str, job: impl FnOnce() -> Response + Send + 'static) {
        if self.pending.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.pending = Some(rx);
        let (send, events) = mpsc::channel();
        self.activity = Some(DeviceProgress {
            events,
            start: std::time::Instant::now(),
            stage: msg,
            current: None,
        });
        self.result = msg.to_string();
        std::thread::spawn(move || {
            let _ = tx.send(drivecraft::progress::observe(send, job));
        });
    }
    fn poll(&mut self, ctx: &egui::Context) {
        if let Some(activity) = &mut self.activity {
            activity.poll();
        }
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
            self.activity = None;
            let was_writing = self.writing;
            self.writing = false;
            self.progress = None;
            self.stop = None;
            self.reset();
            match result {
                Ok(Done::Planned(plan)) => {
                    #[cfg(target_os = "linux")]
                    {
                        self.power = Some(crate::linux_drive::mains());
                    }
                    self.plan = Some(plan);
                }
                Ok(Done::Complete(msg)) => self.result = msg,
                Err(e) => self.result = format!("Stopped. {e}"),
            }
            if was_writing {
                self.write_outcome = Some(self.result.clone());
            }
        }
    }
    fn review(&mut self, drive: Option<&Drive>, report: &Report, offline: bool) {
        if self.writing {
            return;
        }
        if self.selected_drive.as_ref() != drive {
            self.selected_drive = drive.cloned();
            self.attempted = false;
            self.reset();
        }
        if self.plan.as_ref().is_some_and(|p| !p.valid(drive)) {
            self.reset();
            self.result = "Drive changed or preview expired. Refresh to check again.".into();
        }
        if self.pending.is_some() || self.attempted || offline {
            return;
        }
        let Some(d) = drive else { return };
        let Some(info) = report.current(d) else {
            return;
        };
        self.attempted = true;
        #[cfg(target_os = "linux")]
        if info.live_revision(d) != d.info.firmware {
            return;
        }
        if let Ok(image) = fw::automatic_target(d, info) {
            if fw::PERSONAL && embedded(image) {
                self.preview(d, fw::Selection::Embedded(image));
            }
        }
    }

    fn preview(&mut self, d: &Drive, selection: fw::Selection) {
        self.reset();
        self.attempted = true;
        let d = d.clone();
        self.run(
            "Checking the recommended package and drive identity…",
            move || fw::Plan::prepare(d, selection).map(|v| Done::Planned(Box::new(v))),
        );
    }

    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        drive: Option<&Drive>,
        offline: bool,
        report: &mut Report,
    ) {
        if !self.open {
            return;
        }
        let ctx = ui.ctx().clone();
        self.poll(&ctx);
        if self.writing && ctx.input(|i| i.viewport().close_requested()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        }
        self.review(drive, report, offline);
        let p = look::pal(ui);
        egui::Panel::top("firmware-header").show(ui, |ui| {
            ui.add_space(6.);
            ui.horizontal_wrapped(|ui| {
                ui.label(look::heading("Drive firmware", 21.).color(p.strong));
                if fw::PERSONAL {
                    look::pill(ui, "Personal", p.accent, 78.);
                }
                if self.writing {
                    look::pill(ui, "Writing", p.warn, 72.);
                }
            });
            ui.add_space(5.);
            ui.horizontal_wrapped(|ui| {
                ui.selectable_value(&mut self.page, Page::Drive, "My drive");
                ui.selectable_value(&mut self.page, Page::Library, "Library");
                ui.selectable_value(&mut self.page, Page::Tools, "Maintenance");
            });
            ui.add_space(5.);
            if let Some(activity) = &self.activity {
                if self.stop.is_none() {
                    ui.separator();
                    activity.draw(ui);
                    if self.writing {
                        ui.colored_label(
                            p.warn,
                            "Keep the drive connected and powered until the final result appears.",
                        );
                    }
                    ui.add_space(6.);
                }
            }
        });
        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical()
                .id_salt(("firmware-page", self.page))
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.add_space(4.);
                    if let Some(msg) = &self.write_outcome {
                        ui.label(msg);
                        return;
                    }
                    if self.pending.is_some() && self.stop.is_some() {
                        ui.horizontal_wrapped(|ui| {
                            ui.spinner();
                            ui.label(&self.result);
                            if let Some(flag) = &self.stop {
                                if ui.button("Stop downloads").clicked() {
                                    flag.store(true, Ordering::Relaxed)
                                }
                            }
                        });
                        if self.writing {
                            ui.colored_label(
                                p.warn,
                                "Keep power stable and leave the drive connected.",
                            );
                        }
                    } else if self.pending.is_none() && !self.result.is_empty() {
                        ui.label(&self.result);
                    }
                    ui.add_enabled_ui(self.pending.is_none(), |ui| match self.page {
                        Page::Drive => self.overview(ui, drive, offline, report),
                        Page::Library => self.library_view(ui, drive),
                        Page::Tools => self.maintenance(ui, drive, offline),
                    });
                });
        });
    }

    fn overview(
        &mut self,
        ui: &mut egui::Ui,
        drive: Option<&Drive>,
        offline: bool,
        report: &mut Report,
    ) {
        let p = look::pal(ui);
        let Some(d) = drive else {
            look::card(ui, "No drive selected", |ui| {
                ui.label("Select an optical drive in MKVCraft and open Firmware again.");
                ui.weak("You can browse the library or run offline checks without a drive.");
            });
            return;
        };
        look::card(ui, "", |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    look::heading(format!("{}   {}", d.letter, d.info.name()), 18.).color(p.strong),
                );
                if !offline && ui.button("Refresh").clicked() {
                    #[cfg(target_os = "linux")]
                    crate::linux_drive::refresh_revisions();
                    self.reset();
                    self.attempted = false;
                    *report = Report::default();
                    ui.ctx().request_repaint();
                }
            });
            ui.horizontal_wrapped(|ui| {
                ui.label(format!(
                    "Installed firmware   {}",
                    match report
                        .current(d)
                        .map(|r| r.live_revision(d))
                        .unwrap_or(&d.info.firmware)
                    {
                        "" => "Unknown",
                        version => version,
                    }
                ));
                if !d.info.bus.is_empty() {
                    ui.separator();
                    ui.label(&d.info.bus);
                }
                ui.separator();
                ui.label(d.media_text());
            });
        });
        ui.add_space(10.);
        if ui.available_width() >= 800. {
            ui.columns(2, |cols| {
                self.recommendation(&mut cols[0], d, report, offline);
                look::card(&mut cols[1], "", |ui| report.draw(ui, d));
            });
        } else {
            self.recommendation(ui, d, report, offline);
            ui.add_space(8.);
            look::card(ui, "", |ui| report.draw(ui, d));
        }
        if d.disc_present() {
            ui.add_space(8.);
            look::card(ui, "Disc information", |ui| report.draw_disc(ui, d));
        }
        if let Some(plan) = &self.plan {
            ui.add_space(8.);
            if !plan.can_confirm() {
                ui.collapsing("DriveCraft preview", |ui| {
                    ui.monospace(&plan.preview);
                });
                ui.weak(
                    "Verification only. No hardware write is qualified for this configuration.",
                );
                locked_warning(ui);
                return;
            }
            if offline {
                return;
            }
            ui.heading(plan.transition());
            ui.collapsing("Read-only preview details", |ui| {
                ui.add(egui::Label::new(egui::RichText::new(&plan.preview).monospace()).wrap());
            });
            ui.label("Preview passed. No firmware has been written. Confirmation expires in five minutes.");
            if ui.button("Cancel update").clicked() {
                self.reset();
                return;
            }
            #[cfg(target_os = "linux")]
            let power_ok = power_confirmation(ui, &self.power, &mut self.manual_mains);
            #[cfg(not(target_os = "linux"))]
            let power_ok = true;
            ui.checkbox(&mut self.consent,"I accept the risk of permanent drive damage. Power is stable and the tray is empty and closed.");
            ui.label(format!("Type {} to confirm this update.", plan.phrase()));
            ui.text_edit_singleline(&mut self.phrase);
            let enabled =
                power_ok && self.pending.is_none() && self.consent && self.phrase == plan.phrase();
            ui.colored_label(p.warn,"Flashing can permanently damage the drive or remove LibreDrive and UHD playback. A backup does not guarantee recovery.");
            if ui
                .add_enabled(enabled, egui::Button::new("Review firmware risks…"))
                .clicked()
            {
                self.flash_warning = true;
                ui.ctx().request_repaint();
                return;
            }
            if !enabled {
                self.flash_warning = false;
            }
            if !self.flash_warning || !enabled {
                return;
            }
            let mut commit = false;
            let mut cancel = false;
            egui::Modal::new(egui::Id::unique("final-flash-warning")).show(ui.ctx(),|ui|{
                ui.set_width(380.);
                ui.heading("Risk of permanent drive damage");
                ui.strong(plan.transition());
                ui.colored_label(p.warn,"LibreDrive is already enabled. No documented UHD gain. Recovery is untested and Pioneer warns against relying on rollback. Treat this update as irreversible.");
                ui.label("Close other optical drive software and prevent sleep. MKVCraft will back up and recheck the drive before writing.");
                ui.label("The drive may stop working or lose LibreDrive or UHD reading. A backup may not restore it. Never disconnect power or the drive during a write.");
                ui.label("Cancel to leave the installed firmware unchanged.");
                ui.horizontal_wrapped(|ui|{
                    cancel=ui.button("Cancel").clicked() || ui.input(|i|i.key_pressed(egui::Key::Escape));
                    commit=ui.button("Back up and flash firmware").clicked();
                });
            });
            if cancel {
                self.flash_warning = false;
                self.consent = false;
                self.manual_mains = false;
                self.phrase.clear();
                return;
            }
            if commit && plan.valid(Some(d)) && plan.can_confirm() {
                self.flash_warning = false;
                let plan = self.plan.take().unwrap();
                let phrase = std::mem::take(&mut self.phrase);
                let consent = self.consent;
                let manual = std::mem::take(&mut self.manual_mains);
                self.writing = true;
                self.run(
                    "Backing up and rechecking before installation…",
                    move || plan.execute(&phrase, consent, manual).map(Done::Complete),
                );
            }
        }
    }

    fn recommendation(&mut self, ui: &mut egui::Ui, d: &Drive, report: &Report, offline: bool) {
        let p = look::pal(ui);
        look::card(ui, "Automatic recommendation", |ui| {
            ui.add_space(6.);
            let info = report.current(d);
            #[cfg(target_os = "linux")]
            if let Some(live) = info.filter(|r| r.live_revision(d) != d.info.firmware) {
                ui.label(
                    look::heading(format!("Live firmware {}", live.live_revision(d)), 19.)
                        .color(p.strong),
                );
                ui.label(format!(
                    "Linux still lists {}. The drive and MakeMKV agree on the live version.",
                    d.info.firmware
                ));
                ui.colored_label(
                    p.warn,
                    "Do not flash again. Reconnect USB when the drive is idle to refresh Linux.",
                );
                return;
            }
            let reviewed = fw::catalog()
                .filter(|i| fw::matches_drive(*i, d))
                .collect::<Vec<_>>();
            let mut installed = reviewed.iter().filter(|i| i.revision == d.info.firmware);
            let matched = installed.next();
            let listed = matched.is_some();
            let advice = advice(d, info, offline);
            match advice {
                Advice::Enabled => {
                    ui.label(look::heading("LibreDrive enabled", 19.).color(p.ok));
                    ui.label(format!(
                        "Keep firmware {}. No update is needed.",
                        d.info.firmware
                    ));
                    if d.info.firmware == "1.05" && matched.is_some_and(|i| i.model == "BDR-S12JX")
                    {
                        ui.label("Pioneer lists audio CD care mode and stability improvements for 1.05. No specific UHD backup or HDR improvement is documented.");
                    }
                    let higher = fw::higher_revisions(d);
                    if higher.is_empty() {
                        ui.weak("No newer reviewed firmware is listed for this model.");
                    } else {
                        if let Some(live) = info {
                            let versions = higher
                                .iter()
                                .map(|i| i.revision)
                                .collect::<Vec<_>>()
                                .join(", ");
                            ui.push_id(selection_token(d), |ui| {
                                ui.collapsing(
                                    format!("Review compatibility and risks · {versions}"),
                                    |ui| {
                                        review_revisions(ui, d, live, &higher);
                                    },
                                );
                            });
                        }
                        ui.colored_label(p.warn, "Flash locked. This upgrade has no verified recovery or before-and-after UHD test on this connection.");
                        #[cfg(target_os = "linux")]
                        if ui.button("Check Linux connection and power").clicked() {
                            let adapter = crate::linux_drive::firmware_connection(d)
                                .unwrap_or_else(|| "Unverified drive connection".into());
                            self.manual_mains = false;
                            self.power = Some(crate::linux_drive::mains());
                            let tray = crate::linux_drive::verify_empty(&d.letter)
                                .err()
                                .unwrap_or_else(|| "Tray empty.".into());
                            self.result = format!(
                                "{adapter} · {tray} This check does not authorize writing."
                            );
                        }
                        #[cfg(target_os = "linux")]
                        if self.power.is_some() {
                            power_confirmation(ui, &self.power, &mut self.manual_mains);
                        }
                        locked_warning(ui);
                    }
                }
                Advice::Keep(reason) => {
                    ui.label(look::heading("Keep installed firmware", 18.).color(p.strong));
                    ui.label(reason);
                }
                Advice::Waiting => {
                    ui.label(if report.pending.is_some() {
                        "Checking LibreDrive…"
                    } else {
                        "Live status unavailable"
                    });
                    if listed {
                        ui.label("Keep the installed firmware. This model and revision are listed for LibreDrive UHD.");
                        if let (Some(image), None) = (matched, installed.next()) {
                            ui.weak("Catalogue reference for installed revision");
                            ui.add(egui::Label::new(RichText::new(image.name).monospace()).wrap());
                        }
                    } else {
                        ui.label("No verified change to recommend. Keep the installed firmware.");
                    }
                }
                Advice::Preview(image) => {
                    ui.label(
                        look::heading(format!("{}   →   {}", d.info.firmware, image.revision), 20.)
                            .color(p.accent),
                    );
                    if info.is_some_and(|r| r.values[0].eq_ignore_ascii_case("enabled")) {
                        ui.colored_label(p.warn,"LibreDrive is already enabled. Keeping your current firmware avoids the risk of losing it.");
                    } else {
                        ui.label("Closest reviewed higher revision for this drive.");
                    }
                    ui.add(egui::Label::new(egui::RichText::new(image.name).monospace()).wrap());
                    if let Some(live) = info.filter(|r| s12_review(d, r, image).is_some()) {
                        review_revisions(ui, d, live, &[image]);
                        if fw::observed_bridge(d) {
                            ui.colored_label(p.warn,"Experimental update. One successful transfer on this bridge version. Recovery and UHD reading after the update remain unverified.");
                        } else {
                            ui.label("Read-only preview. No write test on this connection.");
                        }
                        if !fw::PERSONAL {
                            ui.label("Place the reviewed 1.01 and 1.05 TAR files in the same folder. Select 1.05.");
                        }
                    }
                    let included = embedded(image);
                    if included {
                        ui.colored_label(p.ok, "Included in the offline library");
                    }
                    if self.plan.is_none() && self.pending.is_none() {
                        if included {
                            if ui.button("Preview matching package").clicked() {
                                self.preview(d, fw::Selection::Embedded(image));
                            }
                        } else if fw::PERSONAL {
                            ui.weak("Matching package missing. Check the offline library.");
                        } else {
                            if let Some(local) = fw::local_package(&self.package_dir(), image) {
                                if ui.button("Preview local match").clicked() {
                                    self.preview(d, fw::Selection::File(local, image));
                                }
                            }
                            if ui.button("Select matching package…").clicked() {
                                if let Some(path) = rfd::FileDialog::new()
                                    .add_filter("Reviewed OEM package", &["tar"])
                                    .pick_file()
                                {
                                    self.preview(d, fw::Selection::File(path, image));
                                }
                            }
                        }
                    }
                    ui.weak("A package match alone cannot authorize a firmware write.");
                }
            }
            ui.add_space(8.);
            ui.separator();
            ui.horizontal_wrapped(|ui| {
                if reviewed.is_empty() {
                    ui.weak("No reviewed packages for this model");
                } else {
                    ui.weak(format!("{} reviewed for this model", reviewed.len()));
                    if listed {
                        ui.weak("· Installed revision listed");
                    }
                }
            });
        });
    }

    fn package_dir(&self) -> PathBuf {
        self.library
            .clone()
            .unwrap_or_else(|| fw::library_folder().join("imported"))
    }

    fn library_view(&mut self, ui: &mut egui::Ui, drive: Option<&Drive>) {
        if let Some(d) = drive {
            look::card(ui, "Reviewed revisions for this model", |ui| {
                let mut rows = fw::catalog()
                    .filter(|i| fw::matches_drive(*i, d))
                    .peekable();
                if rows.peek().is_none() {
                    ui.weak("No exact model match.");
                }
                for image in rows {
                    ui.label(format!("{}   ·   {}", image.model, image.revision));
                }
                ui.weak("Model history only. Use My drive for the recommendation.");
            });
            ui.add_space(10.);
        }
        let library = fw::library_folder();
        let pack = self.package_dir();
        look::card(ui, "Package storage", |ui| {
            ui.label(format!("Library folder: {}", pack.display()));
            ui.label(format!(
                "{} reviewed packages included",
                fw::bundled().count()
            ));
            ui.horizontal_wrapped(|ui| {
                if ui.button("Choose library folder…").clicked() {
                    if let Some(path) = rfd::FileDialog::new().set_directory(&library).pick_folder()
                    {
                        self.reset();
                        self.library = Some(path);
                    }
                }
                if fw::bundled().next().is_some() && ui.button("Extract offline packages").clicked()
                {
                    self.reset();
                    self.run("Checking offline packages…", move || {
                        fw::unpack(&pack, &AtomicBool::new(false)).map(Done::Complete)
                    });
                }
            });
            ui.collapsing("Online library", |ui| {
                ui.small(
                    "Up to 1.5 GB transferred. Reviewed packages are saved by manufacturer and model, for example Pioneer/BDR-S12JX/.",
                );
                if ui
                    .add_enabled(
                        self.pending.is_none(),
                        egui::Button::new("Download UHD library…"),
                    )
                    .clicked()
                {
                    if let Some(path) = rfd::FileDialog::new()
                        .set_title("Choose a folder for the LibreDrive UHD library")
                        .set_directory(&library)
                        .pick_folder()
                    {
                        self.reset();
                        self.library = Some(path.clone());
                        let flag = Arc::new(AtomicBool::new(false));
                        self.stop = Some(flag.clone());
                        let (tx, rx) = mpsc::channel();
                        self.progress = Some(rx);
                        self.run("Verifying LibreDrive UHD packages…", move || {
                            fw::sync(&path, &flag, |a, b| {
                                let _ = tx.send((a, b));
                            })
                            .map(Done::Complete)
                        })
                    }
                }
            });
        });
    }

    fn maintenance(&mut self, ui: &mut egui::Ui, drive: Option<&Drive>, offline: bool) {
        look::card(ui, "Diagnostics", |ui| {
            ui.horizontal_wrapped(|ui| {
                if ui.button("Run offline safety tests").clicked() {
                    self.reset();
                    self.result =
                        fw::self_test().unwrap_or_else(|e| format!("Safety check failed. {e}"));
                }
                if ui.button("Inspect a package…").clicked() {
                    if let Some(path) = rfd::FileDialog::new()
                        .add_filter("Reviewed OEM package", &["tar"])
                        .pick_file()
                    {
                        self.reset();
                        self.run("Checking the selected package…", move || {
                            let image = fw::check_file(&path)?;
                            Ok(Done::Complete(format!(
                                "{} {} passed offline checks. No drive change authorized.",
                                image.model, image.revision
                            )))
                        });
                    }
                }
            });
            ui.weak("These checks use simulated hardware or a local file.");
        });
        ui.add_space(10.);
        look::card(ui, "Installed firmware", |ui| {
            let eligible = drive.filter(|d| !offline && fw::can_capture(d));
            if ui
                .add_enabled(
                    eligible.is_some() && self.pending.is_none(),
                    egui::Button::new("Back up installed firmware…"),
                )
                .clicked()
            {
                if let Some(parent) = rfd::FileDialog::new()
                    .set_title("Choose a private backup folder")
                    .pick_folder()
                {
                    self.reset();
                    let selected = eligible.unwrap().clone();
                    self.run(
                        "Reading installed firmware and checking the backup…",
                        move || fw::capture_current(&selected, &parent).map(Done::Complete),
                    );
                }
            }
            if eligible.is_none() {
                ui.weak(
                    "Requires a verified physical drive with the source closed and tray empty.",
                );
            }
        });
    }
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Page {
    #[default]
    Drive,
    Library,
    Tools,
}

// Published compatibility reports describe the destination firmware only.
// This UI has no access to the flash plan, recovery records or consent.
fn s12_review(d: &Drive, report: &fw::Libre, image: fw::Image) -> Option<&'static str> {
    if !fw::matches_drive(image, d)
        || image.model != "BDR-S12JX"
        || !report.values[0].eq_ignore_ascii_case("enabled")
        || report.values[1] != "RS8F01"
        || report.values[3] != format!("{}/ID72", d.info.firmware)
        || image.revision <= d.info.firmware.as_str()
    {
        return None;
    }
    match image.hash {
        "019ba5f96d6820eb25a827101199278c812d78dc35b63caf8e34ce225f3a8e7c" => {
            Some("Pioneer reports playback improvements for some media. No specific UHD backup improvement is documented.")
        }
        "dc73129673f35bbc9f0e1be99d78a0405ebdb1d8a4bef60015b199dc6d76354d" => Some(
            "Pioneer lists better stability and a care mode for audio CDs. No specific improvement to UHD backup, HDR or LibreDrive is documented. A community report shows UHD detection with LibreDrive enabled.",
        ),
        _ => None,
    }
}

fn review_revisions(ui: &mut egui::Ui, d: &Drive, report: &fw::Libre, higher: &[fw::Image]) {
    for image in higher {
        if let Some(note) = s12_review(d, report, *image) {
            ui.label(egui::RichText::new(format!("Firmware {}", image.revision)).strong());
            ui.label(note);
            if image.revision == "1.05" {
                ui.hyperlink_to(
                    "Read the UHD disc report",
                    "https://forum.makemkv.com/forum/viewtopic.php?t=42660&start=15#p208093",
                );
            }
        } else {
            ui.label(format!(
                "Firmware {} · No verified benefit documented for this drive",
                image.revision
            ));
        }
    }
    if higher
        .iter()
        .any(|i| i.revision == "1.05" && s12_review(d, report, *i).is_some())
    {
        ui.hyperlink_to(
            "Pioneer firmware changes (Japanese)",
            "https://pioneer.jp/device/dev00001r_popup.html",
        );
        ui.hyperlink_to(
            "MakeMKV supported firmware list",
            "https://forum.makemkv.com/forum/viewtopic.php?p=79712#p79712",
        );
        ui.separator();
        ui.colored_label(
            look::pal(ui).warn,
            "Pioneer warns that you cannot revert to older firmware after this update.",
        );
        ui.label("An interrupted update or incorrect image can disable your drive. You could lose LibreDrive or UHD reading. Check the original hardware label. A software model name can change after flashing.");
        ui.label("Pioneer lists a Windows updater for the original BDR-S12J-X. This link only opens its support page.");
        ui.hyperlink_to(
            "Open Pioneer support (Japanese)",
            "https://jpn.pioneer/ja/support/pcperipherals/pc_software/bdr-s/",
        );
    }
}

#[cfg(target_os = "linux")]
fn power_confirmation(
    ui: &mut egui::Ui,
    power: &Option<Result<crate::linux_drive::Mains, String>>,
    confirmed: &mut bool,
) -> bool {
    use crate::linux_drive::Mains;
    match power {
        Some(Ok(Mains::Online)) => {
            ui.label("System mains power detected.");
            true
        }
        Some(Ok(Mains::DesktopConfirmation)) => {
            ui.label("This desktop reports no mains sensor.");
            ui.checkbox(
                confirmed,
                "I confirm the desktop and optical drive have stable mains power.",
            );
            if *confirmed {
                ui.weak("Power confirmed manually for this check only.");
            }
            *confirmed
        }
        Some(Err(reason)) => {
            ui.colored_label(look::pal(ui).warn, reason);
            false
        }
        None => false,
    }
}

fn locked_warning(ui: &mut egui::Ui) {
    ui.collapsing("Why is flashing locked?",|ui|{
        ui.label("Flashing can permanently damage the drive or remove LibreDrive or UHD reading. A backup may not restore it.");
        ui.label("A newer catalogue entry does not establish safe recovery or continued UHD access. No update is qualified for this configuration.");
    });
    ui.add_enabled(false, egui::Button::new("Flash firmware"));
}

fn embedded(image: fw::Image) -> bool {
    fw::bundled().any(|b| b.hash == image.hash && b.name == image.name)
}

#[derive(Debug, PartialEq)]
enum Advice {
    Enabled,
    Waiting,
    Keep(String),
    Preview(fw::Image),
}

fn advice(d: &Drive, info: Option<&fw::Libre>, offline: bool) -> Advice {
    if offline {
        return Advice::Keep("Close the source to check the physical drive.".into());
    }
    let Some(info) = info else {
        return Advice::Waiting;
    };
    if info.values[0].eq_ignore_ascii_case("enabled") {
        // Never automatically prepare an update to a working drive.
        if let Some(image) = fw::trial_target(d, info).or_else(|| fw::manual_upgrade(d, info)) {
            return Advice::Preview(image);
        }
        return Advice::Enabled;
    }
    if let Err(reason) = fw::change_needed(d, info) {
        return Advice::Keep(reason);
    }
    if d.disc_present() {
        return Advice::Keep(
            "An inserted disc blocks firmware checks. Empty the tray and refresh.".into(),
        );
    }
    match fw::automatic_target(d, info) {
        Ok(i) => Advice::Preview(i),
        Err(reason) => Advice::Keep(reason),
    }
}

struct DeviceProgress {
    events: mpsc::Receiver<drivecraft::progress::Event>,
    start: std::time::Instant,
    stage: &'static str,
    current: Option<drivecraft::progress::Progress>,
}
impl DeviceProgress {
    fn poll(&mut self) {
        use drivecraft::progress::Event;
        for e in self.events.try_iter() {
            match e {
                Event::Stage(title) => {
                    self.stage = title;
                    self.current = None;
                }
                Event::Bytes(p) => self.current = Some(p),
            }
        }
    }
    fn draw(&self, ui: &mut egui::Ui) {
        use drivecraft::progress::{Component, Phase};
        let elapsed = self.start.elapsed().as_secs();
        ui.horizontal_wrapped(|ui| {
            ui.strong(self.stage);
            ui.weak(format!("Elapsed {}:{:02}", elapsed / 60, elapsed % 60));
        });
        let Some(p) = self.current else {
            ui.spinner();
            return;
        };
        let action = match p.phase {
            Phase::Reading => "Reading",
            Phase::Preparing => "Preparing transfer",
            Phase::Writing => "Sending",
            Phase::Restarting => "Waiting for drive restart",
            Phase::Verifying => "Verifying readback",
        };
        let component = match p.component {
            Component::Firmware => "firmware",
            Component::Kernel => "kernel",
            Component::Normal => "application",
        };
        if let (Some(n), Some(total)) = (p.done, p.total) {
            if total > 0 && n <= total {
                let percent = n.saturating_mul(100) / total;
                ui.label(format!("{action} {component} · {n} of {total} bytes"));
                ui.add(
                    egui::ProgressBar::new(n as f32 / total as f32)
                        .text(format!("{percent}% of {component}")),
                );
                return;
            }
        }
        ui.horizontal_wrapped(|ui| {
            ui.spinner();
            ui.label(action);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn manual_power_does_not_survive_reset() {
        let mut tools = Tools {
            manual_mains: true,
            power: Some(Ok(crate::linux_drive::Mains::DesktopConfirmation)),
            ..Default::default()
        };
        tools.reset();
        assert!(!tools.manual_mains && tools.power.is_none());
    }

    #[test]
    fn progress_changes_stages_and_clears_old_counts() {
        use drivecraft::progress::{Component, Event, Phase, Progress};
        let (tx, events) = mpsc::channel();
        let mut view = DeviceProgress {
            events,
            start: std::time::Instant::now(),
            stage: "Preview",
            current: None,
        };
        tx.send(Event::Bytes(Progress::bytes(
            Phase::Reading,
            Component::Normal,
            12,
            24,
        )))
        .unwrap();
        view.poll();
        assert_eq!(view.current.unwrap().done, Some(12));
        tx.send(Event::Stage("Restart")).unwrap();
        view.poll();
        assert_eq!(view.stage, "Restart");
        assert!(view.current.is_none());
    }

    #[test]
    fn published_reports_do_not_authorize_writes() {
        let (mut d, _, mut r) = fw::example().unwrap();
        d.info.firmware = "1.01".into();
        r.values[0] = "Enabled".into();
        r.values[3] = "1.01/ID72".into();
        let targets = fw::higher_revisions(&d);
        assert_eq!(targets.len(), 2);
        for image in targets {
            assert!(s12_review(&d, &r, image).is_some());
            assert!(fw::compatible(&d, image, &r).is_err());
            let mut changed = image;
            changed.hash = "unreviewed";
            assert!(s12_review(&d, &r, changed).is_none());
            for (index, value) in [
                (0, "Unknown"),
                (1, "RS9"),
                (3, "1.01/ID73"),
                (3, "1.03/ID72"),
            ] {
                let old = std::mem::replace(&mut r.values[index], value.into());
                assert!(s12_review(&d, &r, image).is_none());
                r.values[index] = old;
            }
        }
        assert!(fw::manual_upgrade(&d, &r).is_none());
    }

    #[test]
    fn only_offer_an_exact_verified_forward_match() {
        let (mut d, image, mut r) = fw::example().unwrap();
        assert_eq!(advice(&d, None, false), Advice::Waiting);
        assert!(matches!(advice(&d, Some(&r), true), Advice::Keep(_)));
        assert_eq!(advice(&d, Some(&r), false), Advice::Preview(image));
        d.has_disc = true;
        assert!(matches!(advice(&d, Some(&r), false), Advice::Keep(_)));
        d.has_disc = false;
        r.values[0] = "Possible".into();
        assert!(matches!(advice(&d, Some(&r), false), Advice::Keep(_)));
        r.values[0] = "Unsupported".into();
        d.info.firmware = "1.01".into();
        r.values[3] = "1.01/ID72".into();
        assert!(matches!(advice(&d, Some(&r), false), Advice::Keep(_)));
        r.values[0] = "Enabled".into();
        assert_eq!(advice(&d, Some(&r), false), Advice::Enabled);
    }

    #[test]
    fn changing_drive_invalidates_live_evidence_and_selection() {
        let (mut d, _, r) = fw::example().unwrap();
        let report = Report {
            drive: Some(d.clone()),
            report: Some(Ok(r)),
            media: None,
            pending: None,
        };
        let token = selection_token(&d);
        assert!(report.current(&d).is_some());
        d.info.serial.push('2');
        assert_ne!(selection_token(&d), token);
        assert!(report.current(&d).is_none());
        assert_eq!(advice(&d, report.current(&d), false), Advice::Waiting);
    }

    #[test]
    fn recommendation_fits_the_window_on_desktop_and_wraps_on_small_screens() {
        let (mut d, _, _) = fw::example().unwrap();
        d.info.firmware = "1.01".into();
        let mut report = Report {
            drive: Some(d.clone()),
            report: None,
            media: None,
            pending: None,
        };
        let mut tools = Tools::default();
        let ctx = egui::Context::default();
        look::install(&ctx);
        for width in [980., 460.] {
            for unavailable in [false, true] {
                if unavailable {
                    report.report = Some(Err("Live report unavailable".into()));
                } else {
                    let (_, _, mut live) = fw::example().unwrap();
                    live.values[0] = "Enabled".into();
                    live.values[3] = "1.01/ID72".into();
                    report.report = Some(Ok(live));
                }
                let mut extent = egui::Vec2::ZERO;
                for _ in 0..3 {
                    let input = egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(width, 590.),
                        )),
                        ..Default::default()
                    };
                    let mut output = ctx.run_ui(input, |ui| {
                        egui::CentralPanel::default().show(ui, |ui| {
                            extent = egui::ScrollArea::vertical()
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    tools.overview(ui, Some(&d), false, &mut report);
                                })
                                .content_size;
                        });
                    });
                    output.textures_delta.clear();
                }
                assert!(
                    extent.x <= width,
                    "horizontal clipping at {width}: {extent:?}"
                );
                if width == 980. {
                    assert!(extent.y < 490., "overview needs scrolling: {extent:?}");
                }
            }
        }
    }
}
