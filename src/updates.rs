use super::database_update::{target, Target, LANGS};
use chrono::NaiveDateTime;
use eframe::egui;
use std::{
    io::Read,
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
fn online_date(page: &str) -> Option<NaiveDateTime> {
    let s = page.split_once("LastUpdate:")?.1;
    let at = s.find(|c: char| c.is_ascii_digit())?;
    NaiveDateTime::parse_from_str(s.get(at..at + 19)?, "%Y-%m-%d %H:%M:%S").ok()
}
pub(crate) fn check(path: &str) -> Result<String, String> {
    let local = crate::aacs_pipeline::database(path).and_then(|db| {
        let mut bytes = Vec::new();
        std::fs::File::open(db)
            .ok()?
            .take(2048)
            .read_to_end(&mut bytes)
            .ok()?;
        local_date(&String::from_utf8_lossy(&bytes))
    });
    let bytes = fetch(DB_URL, 512 * 1024)?;
    let online = online_date(&String::from_utf8_lossy(&bytes))
        .ok_or("FindVUK did not report a recognizable update date.")?;
    let Some(local) = local else {
        return Ok(format!(
            "FindVUK updated {online}. Local creation date unavailable."
        ));
    };
    // The site gives a wall clock without naming a timezone. Do not equate it with UTC.
    let result = match online.date().cmp(&local.date()) {
        std::cmp::Ordering::Greater => "A later database date is available.",
        std::cmp::Ordering::Less => "Your database has a later date.",
        std::cmp::Ordering::Equal => {
            "Same date. The site gives no time zone for an exact comparison."
        }
    };
    Ok(format!("{result}\nLocal   {local} UTC\nFindVUK   {online}"))
}

#[derive(Default)]
pub struct Updates {
    pending: Option<mpsc::Receiver<Result<String, String>>>,
    installing: Option<mpsc::Receiver<Result<String, String>>>,
    confirm: Option<Target>,
    language: Option<usize>,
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
        let Some(t) = self.confirm.as_ref() else {
            ui.spinner();
            ui.label("Downloading and verifying the database. Please leave MKVCraft open.");
            return;
        };
        ui.heading("Download disc database?");
        ui.label("No keys ship with MKVCraft. Only download data you are authorized to use.");
        ui.label("FindVUK is a third-party provider. It receives your IP address and language request. MKVCraft sends no disc identifiers or local keys.");
        ui.label(format!("Source: {DB_URL}"));
        ui.label(format!("Language: {}", t.language()));
        ui.strong("Install and select");
        ui.label(t.file.display().to_string());
        if t.managed() {
            ui.label("The original ZIP and both collection manifests will also be updated.");
        } else {
            ui.label("Custom databases outside this folder stay unchanged.");
        }
        ui.label("Existing versions are backed up. Installation takes effect immediately, even if you later cancel Settings.");
        ui.separator();
        ui.horizontal(|ui| {
            if ui.button("Cancel").clicked() {
                self.confirm = None;
            } else if ui.button("Download and install").clicked() {
                let t = self.confirm.take().unwrap();
                self.result = None;
                let (tx, rx) = mpsc::channel();
                self.installing = Some(rx);
                std::thread::spawn(move || {
                    let _ = tx.send(t.download());
                });
                ui.ctx().request_repaint();
            }
        });
    }
    pub fn poll_install(&mut self, ctx: &egui::Context) -> Option<String> {
        let rx = self.installing.as_ref()?;
        let outcome = match rx.try_recv() {
            Ok(r) => r,
            Err(mpsc::TryRecvError::Disconnected) => {
                Err("Update interrupted. Check the database folder.".into())
            }
            Err(mpsc::TryRecvError::Empty) => {
                ctx.request_repaint_after(Duration::from_millis(150));
                return None;
            }
        };
        self.installing = None;
        match outcome {
            Ok(path) => {
                self.checked = path.clone();
                self.result = Some(Ok(
                    "Database installed and selected. Reopen any loaded disc to use the update."
                        .into(),
                ));
                Some(path)
            }
            Err(e) => {
                self.result = Some(Err(e));
                None
            }
        }
    }
    pub fn show(&mut self, ui: &mut egui::Ui, path: &str) {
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
                .add_enabled(ready, egui::Button::new("Check for updates"))
                .clicked()
            {
                self.start(path);
            }
            if !ready {
                ui.ctx().request_repaint_after(Duration::from_millis(400));
            }
            ui.hyperlink_to("FindVUK website ↗", DB_URL);
        });
        let choice = self.language.get_or_insert_with(|| {
            LANGS
                .iter()
                .position(|(_, name)| {
                    std::path::Path::new(path)
                        .ends_with(std::path::Path::new(name).join("keydb.cfg"))
                })
                .unwrap_or_default()
        });
        ui.horizontal_wrapped(|ui| {
            match target(path, *choice) {
                Ok(t) if t.managed() => {
                    ui.label(format!("Collection language: {}", t.language()));
                }
                Ok(_) => {
                    egui::ComboBox::from_id_salt("database-language")
                        .selected_text(LANGS[*choice].1)
                        .show_ui(ui, |ui| {
                            for (i, (_, name)) in LANGS.iter().enumerate() {
                                ui.selectable_value(choice, i, *name);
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
                    egui::Button::new("Download and install…"),
                )
                .clicked()
            {
                self.checked = path.to_owned();
                match target(path, *choice) {
                    Ok(t) => self.confirm = Some(t),
                    Err(e) => self.result = Some(Err(e)),
                }
            }
        });
        if self.pending.is_some() {
            ui.label("Checking the publisher’s date…");
        } else if let Some(r) = self.result.as_ref().filter(|_| self.checked == path) {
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
        let mut u = Updates::default();
        u.confirm = Some(target("", 0).unwrap());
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
    fn compare_headers() {
        let old =
            local_date("; # AACS keydb.cfg file created on Sunday, 13-Dec-26 22:29:42 UTC\r\n")
                .unwrap();
        let current = online_date("LastUpdate: <b>2026-12-14 15:49:05</b>").unwrap();
        assert!(current > old);
        assert!(online_date("2026-12-14").is_none());
        assert!(local_date("no header").is_none());
    }
}
