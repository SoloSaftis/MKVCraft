//! Native viewport for a single cancellable, read-only measurement.
use crate::{
    benchmark::{self, Input, Meter, Run},
    look,
    source::Drive,
};
use eframe::egui;
use std::{
    io::{Read, Write},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    time::Duration,
};

enum Update {
    Progress(Run),
    Done(Result<Run, String>),
}
#[derive(Default)]
pub struct Panel {
    open: bool,
    selected: Option<Drive>,
    full: bool,
    layers: String,
    meter: Meter,
    stop: Arc<AtomicBool>,
    worker: Option<mpsc::Receiver<Update>>,
    result: Run,
    history: Vec<Run>,
    message: String,
    success: bool,
    icon: Option<Arc<egui::IconData>>,
}

fn id() -> egui::ViewportId {
    egui::ViewportId::from_hash_of("drive-benchmark")
}

fn history(path: &std::path::Path) -> Result<Vec<Run>, String> {
    if !path.try_exists().map_err(|e| e.to_string())? {
        return Ok(vec![]);
    }
    let meta = path.symlink_metadata().map_err(|e| e.to_string())?;
    if !meta.is_file() || meta.len() > 65536 {
        return Err("Unexpected benchmark history file".into());
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .map_err(|e| e.to_string())?
        .take(65537)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    let runs: Vec<Run> = serde_json::from_slice(&bytes).map_err(|_| "Invalid benchmark history")?;
    if runs.len() > 10
        || runs.iter().any(|r| {
            r.sections.len() > 4
                || r.source.len() > 1024
                || r.firmware.len() > 256
                || r.stats.average <= 0.
        })
    {
        return Err("Invalid benchmark history".into());
    }
    Ok(runs)
}

fn remember(path: &std::path::Path, result: &Run) -> Result<Vec<Run>, String> {
    let mut runs = history(path)?;
    runs.insert(0, result.clone());
    runs.truncate(10);
    let dir = path.parent().ok_or("Missing settings directory")?;
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir).map_err(|e| e.to_string())?;
    serde_json::to_writer(&mut tmp, &runs).map_err(|e| e.to_string())?;
    tmp.flush().map_err(|e| e.to_string())?;
    tmp.persist(path).map_err(|e| e.to_string())?;
    Ok(runs)
}

impl Drop for Panel {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Panel {
    pub fn running(&self) -> bool {
        self.worker.is_some()
    }
    pub fn launch(&mut self, ctx: &egui::Context, drive: Option<&Drive>, testing: bool) {
        if self.open {
            ctx.send_viewport_cmd_to(id(), egui::ViewportCommand::Focus);
            return;
        }
        look::reopen_tool(ctx, id());
        self.open = true;
        if !self.running() {
            self.selected = drive.cloned();
        }
        if !testing {
            match crate::settings::benchmark_path()
                .ok_or_else(|| "No settings directory".to_string())
                .and_then(|p| history(&p))
            {
                Ok(h) => self.history = h,
                Err(e) => self.message = e,
            }
        }
    }
    fn start(&mut self, input: Input) {
        self.stop = Default::default();
        self.meter = Default::default();
        self.result = Default::default();
        self.message.clear();
        self.success = false;
        let stop = self.stop.clone();
        let meter = self.meter.clone();
        let layers = self.layers.clone();
        let full = self.full;
        // Initial plan, at most four ranges and one terminal message.
        let (tx, rx) = mpsc::sync_channel(6);
        match std::thread::Builder::new()
            .name("read-benchmark".into())
            .spawn(move || {
                let result = benchmark::run(input, full, &layers, meter, &stop, |r| {
                    let _ = tx.send(Update::Progress(r.clone()));
                });
                let _ = tx.send(Update::Done(result));
            }) {
            Ok(_) => self.worker = Some(rx),
            Err(e) => self.message = e.to_string(),
        }
    }
    fn poll(&mut self, ctx: &egui::Context) {
        let Some(rx) = &self.worker else {
            return;
        };
        loop {
            let result = match rx.try_recv() {
                Ok(Update::Progress(r)) => {
                    self.result = r;
                    continue;
                }
                Ok(Update::Done(out)) => out,
                Err(mpsc::TryRecvError::Empty) => {
                    ctx.request_repaint_after(Duration::from_millis(200));
                    return;
                }
                Err(_) => Err("Benchmark worker stopped unexpectedly.".into()),
            };
            self.worker = None;
            self.result.stats = self.meter.stats();
            if self.stop.load(Ordering::Relaxed) {
                self.message = "Stopped. Partial results were excluded from history.".into();
            } else {
                match result {
                    Ok(run) => {
                        self.result = run;
                        self.success = true;
                        match crate::settings::benchmark_path()
                            .ok_or_else(|| "No settings directory".to_string())
                            .and_then(|p| remember(&p, &self.result))
                        {
                            Ok(h) => self.history = h,
                            Err(e) => {
                                self.message = format!("Finished. Could not save history. {e}")
                            }
                        }
                    }
                    Err(e) => self.message = e,
                }
            }
            return;
        }
    }
    pub fn capture(&mut self, ui: &mut egui::Ui) -> bool {
        if !self.open {
            return false;
        }
        self.draw(ui, &[], true);
        true
    }
    pub fn show(
        shared: &std::sync::Arc<std::sync::Mutex<Self>>,
        ctx: &egui::Context,
        drives: &[Drive],
        available: bool,
    ) {
        let mut state = shared.lock().unwrap();
        state.poll(ctx);
        if !state.open {
            return;
        }
        let mut builder = crate::look::native_window()
            .with_title("MKVCraft • Drive benchmark")
            .with_inner_size([760., 680.])
            .with_min_inner_size([540., 460.]);
        if state.icon.is_none() {
            state.icon =
                eframe::icon_data::from_png_bytes(include_bytes!("../packaging/mkvcraft.png"))
                    .ok()
                    .map(Arc::new);
        }
        if let Some(icon) = &state.icon {
            builder = builder.with_icon(icon.clone());
        }
        // Wayland can suspend the main surface when minimized. This window
        // must process its own input, worker results and close requests.
        drop(state);
        let shared = shared.clone();
        let drives = drives.to_vec();
        ctx.show_viewport_deferred(id(), builder, move |ui, _| {
            let mut state = shared.lock().unwrap();
            if ui.input(|i| i.viewport().close_requested()) {
                state.open = false;
                state.stop.store(true, Ordering::Relaxed);
                look::close_tool(ui.ctx(), id());
                return;
            }
            if !state.open {
                return;
            }
            let running = state.running();
            state.poll(ui.ctx());
            state.draw(ui, &drives, available);
            if running != state.running() {
                ui.ctx().request_repaint_of(egui::ViewportId::ROOT);
                ui.ctx().request_repaint();
            }
        });
    }
    fn draw(&mut self, ui: &mut egui::Ui, drives: &[Drive], available: bool) {
        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    self.controls(ui, drives, available);
                    self.performance(ui);
                    self.recent(ui);
                });
        });
    }
    fn performance(&self, ui: &mut egui::Ui) {
        let pal = look::pal(ui);
        let running = self.running();
        let stats = if running {
            self.meter.stats()
        } else {
            self.result.stats
        };
        look::card(ui, "Read performance", |ui| {
            if self.result.capacity > 0 {
                ui.label(format!(
                    "{}   {}   ·   {:.2} GB   ·   {}",
                    self.result.source,
                    self.result.firmware,
                    self.result.capacity as f64 / 1e9,
                    if self.result.full {
                        "Full read"
                    } else {
                        "Quick sample"
                    }
                ));
            }
            let total = self.result.total();
            let active = running || stats.bytes > 0;
            let rate = |v: f64| {
                if v > 0. {
                    format!("{v:.1}")
                } else {
                    "—".into()
                }
            };
            ui.columns(4, |cols| {
                for (col, (title, value)) in cols.iter_mut().zip([
                    ("Average MB/s", rate(stats.average)),
                    ("Peak MB/s", stats.peak_text()),
                    (
                        "Errors / retries",
                        if active {
                            format!("{} / {}", stats.errors, stats.retries)
                        } else {
                            "—".into()
                        },
                    ),
                    (
                        "Elapsed",
                        if active {
                            format!("{:.1} s", stats.seconds)
                        } else {
                            "—".into()
                        },
                    ),
                ]) {
                    col.weak(title);
                    col.label(look::heading(value, 20.).color(pal.strong));
                }
            });
            ui.add_space(5.);
            let samples = self.meter.samples();
            let (rect, _) =
                ui.allocate_exact_size(egui::vec2(ui.available_width(), 80.), egui::Sense::hover());
            let painter = ui.painter();
            painter.rect_filled(rect, 6, pal.field);
            if samples.len() >= 2 {
                let r = rect.shrink(6.);
                let top = samples.iter().copied().fold(0.01_f64, f64::max);
                for k in 1..4 {
                    painter.hline(
                        r.x_range(),
                        r.top() + r.height() * k as f32 / 4.,
                        egui::Stroke::new(1., pal.border),
                    );
                }
                let points = samples
                    .iter()
                    .enumerate()
                    .map(|(i, s)| {
                        egui::pos2(
                            r.left() + r.width() * i as f32 / (samples.len() - 1) as f32,
                            r.bottom() - r.height() * (s / top) as f32,
                        )
                    })
                    .collect();
                painter.add(egui::Shape::line(points, egui::Stroke::new(2., pal.accent)));
            } else {
                painter.text(
                    rect.center(),
                    egui::Align2::CENTER_CENTER,
                    "Speed chart needs two one-second samples",
                    egui::FontId::proportional(13.),
                    pal.muted,
                );
            }
            let status = if running {
                format!("{:.1} MB/s now", stats.recent)
            } else if self.success {
                "Complete".into()
            } else if stats.bytes > 0 {
                "Partial".into()
            } else {
                "Ready".into()
            };
            look::bar(
                ui,
                &format!("{status}   ·   {:.1} MB read", stats.bytes as f64 / 1e6),
                stats.bytes as f32 / total.max(1) as f32,
            );
            if total > 0 {
                ui.horizontal_wrapped(|ui| {
                    for (i, s) in self.result.sections.iter().enumerate() {
                        let name = if self.result.layers {
                            format!("Layer {}", i + 1)
                        } else {
                            ["Start", "Middle", "End"][i].into()
                        };
                        ui.label(format!("{name}   {} MB/s   ", rate(s.speed)));
                    }
                });
            }
            if let Some(speed) = self.result.usb_mbps {
                ui.label(format!(
                    "USB {speed} Mbit/s   ·   Average {:.0}% of raw link rate",
                    stats.average * 800. / speed as f64
                ));
            }
            ui.weak("Caching can raise results. Use the same disc, mode and port for comparisons.");
        });
        ui.add_space(8.);
    }
    fn controls(&mut self, ui: &mut egui::Ui, drives: &[Drive], available: bool) {
        let pal = look::pal(ui);
        let running = self.running();
        ui.add_space(6.);
        ui.horizontal(|ui| {
            ui.label(look::heading("Drive benchmark", 23.).color(pal.strong));
            look::pill(ui, "Read only", pal.ok, 84.);
        });
        ui.add_space(8.);
        look::card(ui, "", |ui| {
            ui.add_enabled_ui(!running && available,|ui|{
                        if !running {
                            if let Some(old)=&self.selected{
                                self.selected=drives.iter().find(|d|d.letter==old.letter).cloned();
                            } else {self.selected=drives.first().cloned();}
                        }
                        egui::ComboBox::from_id_salt("drive-source").width(ui.available_width())
                            .selected_text(self.selected.as_ref().map_or_else(||"No optical drive detected".into(),|d|d.list_text()))
                            .show_ui(ui,|ui|{for d in drives {ui.selectable_value(&mut self.selected,Some(d.clone()),d.list_text());}});
                        if let Some(d)=&self.selected{
                            ui.label(format!("{}   ·   Firmware {}   ·   {}",d.media_text(),d.info.firmware,d.info.bus));
                        }
                        ui.add_space(6.);
                        ui.horizontal_wrapped(|ui|{
                            ui.selectable_value(&mut self.full,false,"Quick sample");
                            ui.selectable_value(&mut self.full,true,"Full read");
                            ui.weak(if self.full{"Read every byte in order"}else{"Up to 128 MiB per region"});
                        });
                        ui.collapsing("Optional layer boundaries",|ui|{
                            ui.label("Enter the start sectors of subsequent layers in 2,048-byte units. Leave blank for equal regions.");
                            ui.add(egui::TextEdit::singleline(&mut self.layers).char_limit(64).hint_text("Comma-separated sectors"));
                        });
                    });
            ui.add_space(5.);
            ui.horizontal_wrapped(|ui| {
                if running {
                    let stopping = self.stop.load(Ordering::Relaxed);
                    if ui
                        .add_enabled(
                            !stopping,
                            egui::Button::new(if stopping { "Stopping…" } else { "Stop" }),
                        )
                        .clicked()
                    {
                        self.stop.store(true, Ordering::Relaxed);
                    }
                    if stopping {
                        ui.label("Waiting for the current read…");
                    } else {
                        ui.label("Reading…");
                    }
                } else if available {
                    let ready = self.selected.as_ref().is_some_and(Drive::disc_present);
                    if look::primary_button(ui, "Run disc test", ready).clicked() {
                        if let Some(d) = self.selected.clone() {
                            self.start(Input::Disc(Box::new(d)));
                        }
                    }
                    if ui.button("Test a file…").clicked() {
                        if let Some(path) = rfd::FileDialog::new()
                            .set_title("Select a large data file")
                            .pick_file()
                        {
                            self.start(Input::File(path));
                        }
                    }
                    if !ready {
                        ui.weak("Insert a data disc or select a file.");
                    }
                } else {
                    ui.label("Finish the active task before starting a test.");
                }
            });
        });
        if !self.message.is_empty() {
            ui.colored_label(pal.warn, &self.message);
        }
        ui.add_space(8.);
    }
    fn recent(&self, ui: &mut egui::Ui) {
        look::card(ui, "Recent tests", |ui| {
            if self.history.is_empty() {
                ui.weak("The last 10 completed tests stay on this computer. File names and disc titles are omitted.");
            }
            for (i, r) in self.history.iter().enumerate() {
                let date = chrono::DateTime::from_timestamp(r.timestamp as i64, 0)
                    .map(|t| t.format("%d %b %H:%M UTC").to_string())
                    .unwrap_or_default();
                let delta = self.history[i + 1..]
                    .iter()
                    .find(|prev| r.comparable(prev))
                    .map(|p| {
                        format!(
                            "   {:+.1}% vs prior match",
                            100. * (r.stats.average / p.stats.average - 1.)
                        )
                    })
                    .unwrap_or_default();
                ui.push_id(i, |ui| {
                    ui.collapsing(
                        format!(
                            "{date}   ·   {} {}   ·   {}   ·   {:.1} MB/s{delta}",
                            r.source,
                            r.firmware,
                            if r.full { "Full" } else { "Quick" },
                            r.stats.average
                        ),
                        |ui| {
                            ui.label(r.stats.summary());
                            for s in &r.sections {
                                ui.label(format!(
                                    "From byte {}   ·   {:.1} MB/s",
                                    s.offset, s.speed
                                ));
                            }
                        },
                    )
                });
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn history_is_bounded_and_preserves_invalid_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("benchmarks.json");
        let mut r = Run::default();
        r.stats.average = 12.;
        for i in 1..=11 {
            r.timestamp = i;
            remember(&path, &r).unwrap();
        }
        let all = history(&path).unwrap();
        assert_eq!((all.len(), all[0].timestamp, all[9].timestamp), (10, 11, 2));
        std::fs::write(&path, "bad data").unwrap();
        assert!(remember(&path, &r).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "bad data");
    }
}
