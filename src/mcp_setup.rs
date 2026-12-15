//! Generate a client configuration locally. No background listener or client config changes.
use crate::{look, mcp_access::Access};
use eframe::egui;
use std::path::PathBuf;

#[derive(Default)]
pub struct Setup {
    pub open: bool,
    grants: Access,
    copied: bool,
    error: Option<String>,
}
fn choose(ui: &mut egui::Ui, label: &str, folder: &mut Option<PathBuf>) -> bool {
    let before = folder.clone();
    ui.horizontal(|ui| {
        if ui.button(label).clicked() {
            if let Some(dir) = rfd::FileDialog::new().set_title(label).pick_folder() {
                *folder = Some(dir);
            }
        }
        if let Some(path) = folder {
            if ui.small_button("Clear").clicked() {
                *folder = None;
            } else {
                ui.add(egui::Label::new(path.display().to_string()).truncate())
                    .on_hover_text(path.display().to_string());
            }
        } else {
            ui.weak("No access");
        }
    });
    before != *folder
}
impl Setup {
    fn config(&self) -> Result<String, String> {
        let exe = std::env::current_exe().map_err(|_| "Cannot locate MKVCraft.")?;
        let mut args = vec!["--mcp".to_string()];
        let a = &self.grants;
        for (flag, folder) in [("--input", &a.input), ("--output", &a.output)] {
            if let Some(path) = folder {
                args.push(flag.to_string());
                args.push(
                    path.to_str()
                        .ok_or("Choose a Unicode folder name.")?
                        .to_string(),
                );
            }
        }
        for (flag, enabled) in [
            ("--allow-optimizer", a.optimizer),
            ("--allow-drives", a.drives),
            ("--allow-tray", a.tray),
            ("--allow-ui", a.ui),
            ("--allow-network", a.network),
        ] {
            if enabled {
                args.push(flag.into());
            }
        }
        Access::parse(&args[1..])?;
        let config = serde_json::json!({"mcpServers":{"mkvcraft":{"command":exe,"args":args}}});
        serde_json::to_string_pretty(&config)
            .map_err(|_| "Cannot encode the launch configuration.".into())
    }
    pub fn show(&mut self, ctx: &egui::Context) {
        if !self.open {
            return;
        }
        let mut close = false;
        egui::Modal::new(egui::Id::unique("mcp-setup"))
            .frame(look::dialog_frame(ctx))
            .show(ctx, |ui| {
                ui.set_width(560_f32.min((ctx.content_rect().width() - 54.).max(220.)));
                close = look::dialog_header(ui, "Connect an AI client");
                egui::ScrollArea::vertical()
                    .max_height((ctx.content_rect().height() - 188.).max(100.))
                    .show(ui, |ui| self.permissions(ui));
                ui.add_space(8.);
                ui.separator();
                ui.label("Add this entry to your trusted client’s MCP settings. It includes your local paths.");
                ui.add_space(6.);
                if look::primary_button(ui, "Copy MCP configuration", true).clicked() {
                    match self.config() {
                        Ok(text) => {
                            ctx.copy_text(text);
                            self.copied = true;
                            self.error = None;
                        }
                        Err(e) => self.error = Some(e),
                    }
                }
                if let Some(e) = &self.error {
                    ui.colored_label(look::pal(ui).warn, e);
                }
                if self.copied {
                    ui.label("Configuration copied.");
                }
            });
        if close || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.open = false;
            self.copied = false;
        }
    }

    fn permissions(&mut self, ui: &mut egui::Ui) {
        ui.label("Your client starts MKVCraft locally over stdio. Grant only the access it needs.");
        ui.add_space(10.);
        ui.strong("Media folders");
        let a = &mut self.grants;
        let mut changed = choose(ui, "Read from…", &mut a.input);
        changed |= choose(ui, "Save into…", &mut a.output);
        ui.small(
            "Exports use a new subfolder each time. Keep sensitive files outside both folders.",
        );
        ui.add_space(10.);
        ui.strong("Optional permissions");
        changed |= ui
            .checkbox(
                &mut a.optimizer,
                "Video Optimizer • inspect MKVs, test a scene or convert a copy",
            )
            .changed();
        ui.small("Requires a read folder. Saving samples or full copies also requires a separate output folder.");
        changed |= ui
            .checkbox(&mut a.drives, "Read optical drives and disc information")
            .changed();
        if !a.drives {
            a.tray = false;
        }
        changed |= ui
            .add_enabled(
                a.drives,
                egui::Checkbox::new(&mut a.tray, "Eject discs and close trays"),
            )
            .changed();
        changed |= ui
            .checkbox(&mut a.ui, "Open windows, capture the app and run UI tests")
            .changed();
        changed |= ui
            .checkbox(
                &mut a.network,
                "Check update dates and download public firmware",
            )
            .changed();
        if changed {
            self.copied = false;
            self.error = None;
        }
    }
}
