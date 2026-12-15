use super::database_update::{target, Target, LANGS};
use chrono::NaiveDateTime;
use eframe::egui;
use std::{
    sync::mpsc,
    time::{Duration, Instant},
};
pub const DB_URL: &str = "https://fvonline-db.bplaced.net/";

pub fn fetch(url: &str, limit: u64) -> Result<Vec<u8>, String> {
    let agent = ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .https_only(true)
            .max_redirects(0)
            .timeout_global(Some(Duration::from_secs(35)))
            .build(),
    );
    let mut reply = agent
        .get(url)
        .call()
        .map_err(|e| format!("Download failed. {e}"))?;
    if reply.status().as_u16() != 200 {
        return Err(format!("The server returned {}.", reply.status()));
    }
    reply
        .body_mut()
        .with_config()
        .limit(limit)
        .read_to_vec()
        .map_err(|e| format!("Cannot read the download. {e}"))
}

pub(super) fn local_date(text: &str) -> Option<NaiveDateTime> {
    let header = text
        .lines()
        .take(8)
        .find(|s| s.starts_with(';') && s.contains("keydb.cfg file created on"))?;
    let stamp = header.split_once(", ")?.1.trim();
    NaiveDateTime::parse_from_str(stamp, "%d-%b-%y %H:%M:%S UTC").ok()
}
fn agent() -> ureq::Agent {
    ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .https_only(true)
            .max_redirects(0)
            .timeout_global(Some(Duration::from_secs(12)))
            .build(),
    )
}

pub(crate) fn check(path: &str) -> Result<String, String> {
    let list = target(path, 0)?.editions();
    let client = agent();
    let mut report = Vec::new();
    // Bound concurrency and request metadata only, including for available editions.
    for group in list.chunks(4) {
        std::thread::scope(|scope| {
            let jobs: Vec<_> = group
                .iter()
                .map(|t| {
                    scope.spawn(|| format!("{} • {}", t.language(), t.status(t.remote(&client))))
                })
                .collect();
            for job in jobs {
                report.push(job.join().unwrap_or_else(|_| "Check interrupted".into()));
            }
        });
    }
    Ok(report.join("\n"))
}

struct Plan {
    items: Vec<Target>,
    selected: Vec<bool>,
    active: usize,
}
impl Plan {
    fn new(t: Target) -> Self {
        let items = t.editions();
        let active = items
            .iter()
            .position(|item| item.code == t.code)
            .unwrap_or(0);
        let mut selected: Vec<bool> = items.iter().map(|item| item.file.is_file()).collect();
        selected[active] = true;
        Self {
            items,
            selected,
            active,
        }
    }
    fn run(self, tx: mpsc::Sender<Event>) {
        let client = agent();
        let total = self.selected.iter().filter(|x| **x).count();
        let mut updated = 0;
        let mut kept = 0;
        let mut errors = vec![];
        let mut active = None;
        // Serialize writes because every edition shares the same two manifests.
        for (i, t) in self
            .items
            .iter()
            .enumerate()
            .filter(|(i, _)| self.selected[*i])
        {
            let step = updated + kept + errors.len() + 1;
            if tx
                .send(Event::Progress(format!(
                    "{}  •  {step} of {total}",
                    t.language()
                )))
                .is_err()
            {
                return;
            }
            match t.download(&client) {
                Ok(changed) => {
                    if changed {
                        updated += 1
                    } else {
                        kept += 1
                    }
                    if i == self.active {
                        active = Some(t.file.to_string_lossy().into_owned());
                    }
                }
                Err(e) => errors.push(format!("{} — {e}", t.language())),
            }
        }
        let mut summary = format!(
            "{updated} installed or updated, {kept} current, {} failed.",
            errors.len()
        );
        if updated > 0 {
            summary.push_str(
                " A locked disc will be checked again when the active database is ready.",
            );
        }
        if !errors.is_empty() {
            summary.push('\n');
            summary.push_str(&errors.join("\n"));
        }
        let _ = tx.send(Event::Finished(active, summary));
    }
}
enum Event {
    Progress(String),
    Finished(Option<String>, String),
}

#[derive(Default)]
pub struct Updates {
    pending: Option<mpsc::Receiver<Result<String, String>>>,
    installing: Option<mpsc::Receiver<Event>>,
    progress: String,
    confirm: Option<Plan>,
    last: Option<Instant>,
    checked: String,
    result: Option<Result<String, String>>,
}
impl Updates {
    pub fn start(&mut self, path: &str) {
        if self.pending.is_some()
            || self
                .last
                .is_some_and(|t| t.elapsed() < Duration::from_secs(5))
        {
            return;
        }
        self.checked = path.to_owned();
        self.result = None;
        let input = self.checked.clone();
        let (tx, rx) = mpsc::channel();
        self.pending = Some(rx);
        self.last = Some(Instant::now());
        std::thread::spawn(move || {
            let _ = tx.send(check(&input));
        });
    }
    pub fn busy(&self) -> bool {
        self.confirm.is_some() || self.installing.is_some()
    }
    pub fn cancel_confirmation(&mut self) {
        self.confirm = None;
    }
    pub fn save_failed(&mut self) {
        self.result=Some(Err("Installed for this session. Could not save the database path. Check settings permissions.".into()));
    }
    pub fn dialog(&mut self, ui: &mut egui::Ui) {
        let Some(plan) = self.confirm.as_mut() else {
            ui.spinner();
            ui.strong(&self.progress);
            ui.label("Please leave MKVCraft open while it verifies and saves each language.");
            return;
        };
        ui.heading("Update databases and add languages");
        ui.label("Installed languages are included automatically. Select any others to add. You can return here later.");
        egui::Grid::new("language_choices")
            .num_columns(4)
            .show(ui, |ui| {
                for (i, t) in plan.items.iter().enumerate() {
                    let installed = t.file.is_file();
                    if installed || plan.active == i {
                        plan.selected[i] = true;
                    }
                    ui.add_enabled(
                        !installed && plan.active != i,
                        egui::Checkbox::new(&mut plan.selected[i], t.language()),
                    );
                    if i % 4 == 3 {
                        ui.end_row();
                    }
                }
            });
        ui.horizontal(|ui| {
            ui.label("Active language");
            egui::ComboBox::from_id_salt("active_lang")
                .selected_text(plan.items[plan.active].language())
                .show_ui(ui, |ui| {
                    for (i, t) in plan.items.iter().enumerate() {
                        if plan.selected[i] {
                            ui.selectable_value(&mut plan.active, i, t.language());
                        }
                    }
                });
        });
        ui.label(format!(
            "Destination: {}",
            plan.items[0].collection().display()
        ));
        ui.label("No keys ship with MKVCraft. Only download data you are authorized to use.");
        ui.label(format!("FindVUK ({DB_URL}) receives your IP address and language requests. No disc identifiers or local keys are sent."));
        ui.label("Each language may download about 24 MB. Temporary backups are cleared after verification. Failed updates keep recovery files.");
        if plan.items[0].managed() {
            ui.label("Matching ZIPs and both inventory files will also be updated.");
        }
        ui.separator();
        ui.horizontal(|ui| {
            if ui.button("Cancel").clicked() {
                self.confirm = None;
            } else if ui.button("Download and install").clicked() {
                let plan = self.confirm.take().unwrap();
                self.result = None;
                self.progress = "Preparing downloads…".into();
                let (tx, rx) = mpsc::channel();
                self.installing = Some(rx);
                std::thread::spawn(move || plan.run(tx));
                ui.ctx().request_repaint();
            }
        });
    }
    pub fn poll_install(&mut self, ctx: &egui::Context) -> Option<String> {
        let rx = self.installing.as_ref()?;
        loop {
            match rx.try_recv() {
                Ok(Event::Progress(status)) => self.progress = status,
                Ok(Event::Finished(path, report)) => {
                    self.installing = None;
                    if let Some(p) = &path {
                        self.checked = p.clone();
                    }
                    self.result = Some(Ok(report));
                    return path;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.installing = None;
                    self.result =
                        Some(Err("Update interrupted. Check the database folder.".into()));
                    return None;
                }
                Err(mpsc::TryRecvError::Empty) => {
                    ctx.request_repaint_after(Duration::from_millis(150));
                    return None;
                }
            }
        }
    }
    pub fn show(&mut self, ui: &mut egui::Ui, path: &mut String) {
        if let Some(rx) = &self.pending {
            match rx.try_recv() {
                Ok(r) => {
                    self.result = Some(r);
                    self.pending = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.result = Some(Err("Check interrupted.".into()));
                    self.pending = None;
                }
                Err(_) => ui.ctx().request_repaint_after(Duration::from_millis(150)),
            }
        }
        ui.horizontal(|ui| {
            let ready = self.pending.is_none()
                && self
                    .last
                    .is_none_or(|t| t.elapsed() >= Duration::from_secs(5));
            if ui
                .add_enabled(ready, egui::Button::new("Check all languages"))
                .clicked()
            {
                self.start(path);
            }
            if !ready {
                ui.ctx().request_repaint_after(Duration::from_millis(400));
            }
            ui.hyperlink_to("FindVUK website ↗", DB_URL);
        });
        let choice = LANGS
            .iter()
            .position(|(_, name)| {
                std::path::Path::new(path).ends_with(std::path::Path::new(name).join("keydb.cfg"))
            })
            .unwrap_or_default();
        ui.horizontal_wrapped(|ui| {
            match target(path, choice) {
                Ok(t) => {
                    let selected = if crate::aacs_pipeline::database(path).as_ref() == Some(&t.file)
                    {
                        t.language()
                    } else {
                        "Select installed"
                    };
                    egui::ComboBox::from_id_salt("installed-language")
                        .selected_text(selected)
                        .show_ui(ui, |ui| {
                            let mut found = false;
                            for item in t.editions().into_iter().filter(|item| item.file.is_file())
                            {
                                found = true;
                                if ui
                                    .selectable_label(selected == item.language(), item.language())
                                    .clicked()
                                {
                                    *path = item.file.to_string_lossy().into_owned();
                                }
                            }
                            if !found {
                                ui.label("No managed languages installed yet.");
                            }
                        });
                }
                Err(e) => {
                    ui.colored_label(crate::look::pal(ui).warn, e);
                    return;
                }
            }
            if ui
                .add_enabled(
                    self.pending.is_none(),
                    egui::Button::new("Download and manage languages…"),
                )
                .clicked()
            {
                self.checked = path.to_owned();
                match target(path, choice) {
                    Ok(t) => self.confirm = Some(Plan::new(t)),
                    Err(e) => self.result = Some(Err(e)),
                }
            }
        });
        if self.pending.is_some() {
            ui.label("Checking all language archives…");
        } else if let Some(r) = self.result.as_ref().filter(|_| self.checked == *path) {
            match r {
                Ok(msg) => ui.label(msg),
                Err(e) => ui.colored_label(crate::look::pal(ui).warn, e),
            };
        } else {
            ui.small("Checking dates does not download a database.");
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cancel_and_interruption_keep_settings() {
        let mut u = Updates {
            confirm: Some(Plan::new(target("", 0).unwrap())),
            ..Default::default()
        };
        assert!(u.busy());
        u.cancel_confirmation();
        assert!(!u.busy());
        let (tx, rx) = mpsc::channel();
        u.installing = Some(rx);
        drop(tx);
        assert!(u.poll_install(&egui::Context::default()).is_none());
        assert!(!u.busy());
        assert!(u.result.unwrap().is_err());
    }
    #[test]
    fn plan_keeps_installed_languages_and_active_choice() {
        let temp = tempfile::tempdir().unwrap();
        let mut t = target("", 1).unwrap();
        t.file = temp.path().join("Norwegian/keydb.cfg");
        let editions = t.editions();
        for i in [0, 1, 4] {
            std::fs::create_dir_all(editions[i].file.parent().unwrap()).unwrap();
            std::fs::write(&editions[i].file, b"fixture").unwrap();
        }
        let plan = Plan::new(t);
        assert_eq!(plan.active, 1);
        assert_eq!(plan.selected.iter().filter(|v| **v).count(), 3);
        assert!(plan.selected[0] && plan.selected[1] && plan.selected[4]);
    }
    #[test]
    fn compare_headers() {
        let old =
            local_date("; # AACS keydb.cfg file created on Sunday, 13-Dec-26 22:29:42 UTC\r\n")
                .unwrap();
        let current = chrono::DateTime::parse_from_rfc2822("Mon, 14 Dec 2026 23:05:40 GMT")
            .unwrap()
            .naive_utc();
        assert!(current > old);
        assert!(local_date("no header").is_none());
    }
}
