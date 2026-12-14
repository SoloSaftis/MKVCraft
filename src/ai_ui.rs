//! Native chat viewport. No transcripts, keys or provider responses go to disk.
use crate::{
    ai::{self, Config, Event, Secret, Task},
    look,
};
use eframe::egui::{self, RichText};
use std::{sync::mpsc::TryRecvError, time::Duration};

#[derive(Default)]
pub struct Chat {
    open: bool,
    requested_settings: bool,
    key: Secret,
    draft: Secret,
    key_edit: u64,
    models: Vec<String>,
    model_task: Option<Task>,
    model_status: String,
    turns: Vec<(String, String)>,
    prompt: String,
    task: Option<Task>,
    error: Option<&'static str>,
    focus: bool,
    conversation_id: u64,
    icon: Option<std::sync::Arc<egui::IconData>>,
}
fn id() -> egui::ViewportId {
    egui::ViewportId::from_hash_of("mkvcraft-ai-chat")
}

impl Chat {
    pub fn configured(c: &Config) -> bool {
        c.validate().is_ok() && !c.model.trim().is_empty()
    }
    pub fn capture(&mut self, ui: &mut egui::Ui, c: &Config) -> bool {
        if self.open {
            self.draw(ui, c, &mut false, true);
        }
        self.open
    }
    pub fn launch(&mut self, ctx: &egui::Context) {
        if self.open {
            ctx.send_viewport_cmd_to(id(), egui::ViewportCommand::Focus);
        }
        look::reopen_tool(ctx, id());
        self.open = true;
        self.focus = true;
        ctx.request_repaint();
    }
    pub fn begin_settings(&mut self) {
        self.end_settings();
        self.draft = self.key.clone();
    }
    pub fn end_settings(&mut self) {
        self.draft = Secret::default();
        self.key_edit = self.key_edit.wrapping_add(1);
        self.models.clear();
        self.model_status.clear();
        if let Some(t) = &self.model_task {
            t.cancel();
        }
    }
    pub fn apply(&mut self, old: &Config, new: &Config) {
        if old != new || self.key != self.draft {
            self.reset();
            self.key = self.draft.clone();
        }
    }
    fn reset(&mut self) {
        if let Some(t) = &self.task {
            t.cancel();
        }
        self.conversation_id = self.conversation_id.wrapping_add(1);
        self.turns.clear();
        self.prompt.clear();
        self.error = None;
    }
    fn invalidate(&mut self) {
        self.models.clear();
        self.model_status.clear();
        if let Some(t) = &self.model_task {
            t.cancel();
        }
    }
    pub fn settings(&mut self, ui: &mut egui::Ui, c: &mut Config) -> bool {
        let p = look::pal(ui);
        let original = c.base.clone();
        ui.label(look::heading("Chat provider", 16.).color(p.strong));
        ui.horizontal(|ui| {
            egui::ComboBox::from_id_salt("ai-provider")
                .width(152.)
                .selected_text(c.provider().0)
                .show_ui(ui, |ui| {
                    for (name, url, _) in ai::PROVIDERS {
                        ui.selectable_value(&mut c.base, url.to_string(), *name);
                    }
                    if ui
                        .selectable_label(c.provider().0 == "Custom", "Custom")
                        .clicked()
                    {
                        c.base.clear();
                    }
                });
            ui.add(
                egui::TextEdit::singleline(&mut c.base)
                    .desired_width(ui.available_width())
                    .char_limit(512)
                    .hint_text("API base URL including /v1"),
            );
        });
        if original != c.base {
            self.end_settings();
            c.model.clear();
        }
        ui.add_space(4.);
        let env = c.provider().1;
        ui.label(if env.is_empty() {
            "API key  ·  optional for local servers".to_string()
        } else {
            format!("API key  ·  uses {env} when blank")
        });
        ui.horizontal(|ui| {
            let changed = ui
                .add(
                    egui::TextEdit::singleline(&mut *self.draft)
                        .id_salt(("ai-key", self.key_edit))
                        .password(true)
                        .char_limit(4096)
                        .desired_width(ui.available_width() - 65.)
                        .hint_text("Session only"),
                )
                .changed();
            if changed {
                self.invalidate();
            }
            if ui.button("Clear").clicked() {
                self.end_settings();
            }
        });
        ui.add_space(4.);
        ui.label("Model ID");
        ui.horizontal(|ui| {
            let extra = if self.models.is_empty() { 0. } else { 98. };
            ui.add(
                egui::TextEdit::singleline(&mut c.model)
                    .desired_width((ui.available_width() - 138. - extra).max(80.))
                    .char_limit(200)
                    .hint_text("Type a model ID or load models"),
            );
            if !self.models.is_empty() {
                egui::ComboBox::from_id_salt("ai-models")
                    .selected_text("Choose")
                    .width(85.)
                    .show_ui(ui, |ui| {
                        for model in &self.models {
                            ui.selectable_value(&mut c.model, model.clone(), model);
                        }
                    });
            }
            if ui
                .add_enabled(self.model_task.is_none(), egui::Button::new("Load models"))
                .clicked()
            {
                self.invalidate();
                match ai::start(c.clone(), self.draft.clone(), None) {
                    Ok(t) => {
                        self.model_task = Some(t);
                        self.model_status = "Connecting…".into();
                    }
                    Err(e) => self.model_status = e.into(),
                }
            }
        });
        if let Err(e) = c.validate() {
            ui.colored_label(p.warn, e);
        } else if !self.model_status.is_empty() {
            ui.colored_label(
                if self.models.is_empty() { p.warn } else { p.ok },
                &self.model_status,
            );
        }
        ui.add_space(5.);
        ui.small("Use an OpenAI-compatible server. Load models contacts the address above. Your API key stays in memory. Changing the connection clears the chat.");
        ui.small(
            "Only messages you send and prior turns go to the provider. Usage charges may apply.",
        );
        ui.add_space(6.);
        look::primary_button(ui, "Save and open chat", Self::configured(c)).clicked()
    }
    fn poll(&mut self, ctx: &egui::Context) {
        for listing in [false, true] {
            let slot = if listing {
                &mut self.model_task
            } else {
                &mut self.task
            };
            let Some(task) = slot.as_ref() else { continue };
            ctx.request_repaint_after(Duration::from_millis(40));
            for _ in 0..128 {
                let event = match task.events.try_recv() {
                    Ok(e) => e,
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        Event::Finished(Err("Connection interrupted."))
                    }
                };
                let cancelled = task.cancelled();
                match event {
                    Event::Finished(result) => {
                        if !cancelled {
                            if let Err(message) = result {
                                if listing {
                                    self.model_status = message.into();
                                } else {
                                    self.error = Some(message);
                                    if let Some((q, _)) = self.turns.pop() {
                                        self.prompt = q;
                                    }
                                }
                            }
                        }
                        *slot = None;
                        break;
                    }
                    _ if cancelled => continue,
                    Event::Models(ids) => {
                        self.model_status = format!("Connected  ·  {} models available", ids.len());
                        self.models = ids;
                    }
                    Event::Delta(s) => {
                        if let Some((_, reply)) = self.turns.last_mut() {
                            reply.push_str(&s);
                        }
                    }
                }
            }
        }
    }
    fn send(&mut self, c: &Config) {
        if self.task.is_some() || self.prompt.trim().is_empty() {
            return;
        }
        let mut turns = self.turns.clone();
        turns.push((self.prompt.trim().to_owned(), String::new()));
        while turns.len() > 20
            || turns.iter().map(|(a, b)| a.len() + b.len()).sum::<usize>() > 128 * 1024
        {
            turns.remove(0);
        }
        // Firmware guidance comes from the local, reviewed policy. Do not ask a
        // remote model to choose an image or reveal drive details.
        let query = self.prompt.to_lowercase();
        if [
            "firmware",
            "libredrive",
            "libre drive",
            "flashing",
            "flash my",
            "crossflash",
        ]
        .iter()
        .any(|word| query.contains(word))
        {
            self.prompt.clear();
            self.error=Some("Local guidance · Keep working LibreDrive firmware. Open the Firmware menu to check for documented support on matching UHD drives. This question stayed on your device.");
            return;
        }
        match ai::start(c.clone(), self.key.clone(), Some(turns.clone())) {
            Ok(t) => {
                self.task = Some(t);
                self.turns = turns;
                self.prompt.clear();
                self.error = None;
                self.focus = true;
            }
            Err(e) => self.error = Some(e),
        }
    }
    pub fn show(
        shared: &std::sync::Arc<std::sync::Mutex<Self>>,
        ctx: &egui::Context,
        c: &Config,
    ) -> bool {
        let mut state = shared.lock().unwrap();
        state.poll(ctx);
        if std::mem::take(&mut state.requested_settings) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            return true;
        }
        if !state.open {
            return false;
        }
        let mut builder = crate::look::native_window()
            .with_title("MKVCraft • AI chat")
            .with_inner_size([660., 700.])
            .with_min_inner_size([440., 460.]);
        if state.icon.is_none() {
            state.icon =
                eframe::icon_data::from_png_bytes(include_bytes!("../packaging/mkvcraft.png"))
                    .ok()
                    .map(std::sync::Arc::new);
        }
        if let Some(icon) = &state.icon {
            builder = builder.with_icon(icon.clone());
        }
        // Wayland can suspend the main surface when minimized. This window
        // must process its own input, worker results and close requests.
        drop(state);
        let shared = shared.clone();
        let config = c.clone();
        ctx.show_viewport_deferred(id(), builder, move |ui, _| {
            let mut state = shared.lock().unwrap();
            if ui.input(|i| i.viewport().close_requested()) {
                state.open = false;
                state.reset();
                look::close_tool(ui.ctx(), id());
                return;
            }
            if !state.open {
                return;
            }
            state.poll(ui.ctx());
            let mut settings = false;
            state.draw(ui, &config, &mut settings, false);
            if settings {
                // Retire the child before opening the parent modal, even when
                // the compositor declines a focus request. Keep chat state intact.
                state.open = false;
                state.requested_settings = true;
                look::close_tool(ui.ctx(), id());
                ui.ctx().send_viewport_cmd_to(
                    egui::ViewportId::ROOT,
                    egui::ViewportCommand::Minimized(false),
                );
                ui.ctx().request_repaint_of(egui::ViewportId::ROOT);
                ui.ctx()
                    .send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::Focus);
            }
        });
        false
    }
    fn draw(&mut self, ui: &mut egui::Ui, c: &Config, settings: &mut bool, capture: bool) {
        let p = look::pal(ui);
        let configured = Self::configured(c);
        egui::Panel::top("chat-header").show(ui, |ui| {
            ui.add_space(8.);
            ui.horizontal(|ui| {
                ui.label(look::heading("AI chat", 21.).color(p.strong));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("AI settings").clicked() {
                        *settings = true;
                    }
                    if ui.button("New chat").clicked() {
                        self.reset();
                    }
                });
            });
            let label = if configured {
                format!("{}   /   {}", c.provider().0, c.model)
            } else {
                "Choose a provider and a model in Settings → AI".into()
            };
            ui.add(egui::Label::new(RichText::new(label).color(p.muted)).truncate())
                .on_hover_text(&c.base);
            ui.add_space(8.);
        });
        egui::Panel::bottom("chat-compose").show(ui, |ui| {
            ui.add_space(8.);
            if let Some(e) = self.error {
                ui.colored_label(p.warn, e);
            }
            let idle = self.task.is_none();
            let edit = ui.add_enabled(
                configured && idle,
                egui::TextEdit::multiline(&mut self.prompt)
                    .id_salt(("chat", self.conversation_id))
                    .char_limit(8000)
                    .desired_width(f32::INFINITY)
                    .desired_rows(3)
                    .hint_text("Ask about MKVCraft…"),
            );
            if self.focus && idle && configured {
                edit.request_focus();
                self.focus = false;
            }
            let shortcut = edit.has_focus()
                && ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::Enter));
            ui.horizontal(|ui| {
                if let Some(t) = &self.task {
                    ui.spinner();
                    ui.label(if t.cancelled() {
                        "Stopping…"
                    } else {
                        "Waiting for reply…"
                    });
                    if ui
                        .add_enabled(!t.cancelled(), egui::Button::new("Stop"))
                        .clicked()
                    {
                        t.cancel();
                        if let Some((q, _)) = self.turns.pop() {
                            self.prompt = q;
                        }
                    }
                } else {
                    let ready = configured && !self.prompt.trim().is_empty();
                    if (look::primary_button(ui, "Send", ready).clicked() || (ready && shortcut))
                        && !capture
                    {
                        self.send(c);
                        ui.ctx().request_repaint_of(egui::ViewportId::ROOT);
                    }
                    ui.small("Ctrl+Enter to send   ·   Up to 20 turns in memory");
                }
            });
            ui.small(
                "Your provider receives the conversation. Never paste keys or serial numbers.",
            );
            ui.add_space(6.);
        });
        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical()
                .stick_to_bottom(true)
                .auto_shrink([false, false])
                .show(ui, |ui| self.history(ui, configured, settings));
        });
    }
    fn history(&mut self, ui: &mut egui::Ui, configured: bool, settings: &mut bool) {
        let p = look::pal(ui);

        ui.set_width(ui.available_width());
        if self.turns.is_empty() {
            ui.add_space(28.);
            ui.label(look::heading("What would you like to do?", 22.).color(p.strong));
            ui.label("Ask about backups, track selection or playback. Chat has no access to your drives or files.");
            ui.add_space(12.);
            if !configured {
                if look::primary_button(ui, "Set up AI", true).clicked() {
                    *settings = true;
                }
            } else {
                for q in [
                    "How do I save a title without re-encoding?",
                    "Which audio and subtitle tracks should I keep?",
                    "How can I check a backup before storing it?",
                ] {
                    if ui.button(q).clicked() {
                        self.prompt = q.into();
                        self.focus = true;
                    }
                }
            }
        }
        for (q, a) in &self.turns {
            for (role, body, color) in [("You", q, p.select), ("Assistant", a, p.card)] {
                if body.is_empty() {
                    continue;
                }
                egui::Frame::new()
                    .fill(color)
                    .inner_margin(12)
                    .corner_radius(8)
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.strong(role);
                            if ui.small_button("Copy").clicked() {
                                ui.ctx().copy_text(body.clone());
                            }
                        });
                        ui.add(egui::Label::new(body).wrap().selectable(true));
                    });
                ui.add_space(8.);
            }
        }
    }
}

#[cfg(test)]
mod setup_tests {
    use super::*;
    #[test]
    fn empty_chat_routes_to_setup() {
        let mut c = Config::default();
        assert!(!Chat::configured(&c));
        c.model = "local-model".into();
        assert!(Chat::configured(&c));
        c.base = "invalid".into();
        assert!(!Chat::configured(&c));
    }
}
