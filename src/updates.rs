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

fn local_date(text: &str) -> Option<NaiveDateTime> {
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
        if self.pending.is_some() {
            ui.label("Checking the publisher’s date…");
        } else if let Some(r) = self.result.as_ref().filter(|_| self.checked == path) {
            match r {
                Ok(msg) => ui.label(msg),
                Err(e) => ui.colored_label(crate::look::pal(ui).warn, e),
            };
        } else {
            ui.small("Checks dates only. Downloads are manual. Your keys and disc details stay on this computer.");
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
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
