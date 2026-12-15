//! A self-test of the window, started with `--ui-test <report.txt>`. It walks through every
//! screen with a made-up pointer, takes a picture of every single frame and compares each one
//! with the frame before. Flicker shows up as a part of the picture that changes and changes
//! straight back ("blip"), or as a screen that keeps changing after it should have come to rest.

use super::{Action, App, Node, SettingsTab};
use crate::settings::ThemeChoice;
use eframe::egui::{self, Pos2, Rect, Vec2};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

static ON: AtomicBool = AtomicBool::new(false);

pub fn on() -> bool {
    ON.load(Ordering::Relaxed)
}

/// Remembers where a part of the window was drawn, so the test pointer can find it.
pub fn mark(ui: &egui::Ui, name: &str, rect: Rect) {
    if on() {
        ui.ctx()
            .data_mut(|d| d.insert_temp(egui::Id::unique(("spot", name)), rect));
    }
}

fn spot(ctx: &egui::Context, name: &str) -> Option<Rect> {
    ctx.data(|d| d.get_temp(egui::Id::unique(("spot", name))))
}

#[derive(Clone, Copy)]
enum Do {
    Wait,
    /// Pointer to the middle of a marked part.
    Hover(&'static str),
    /// Pointer to a place measured from the lower left corner of a marked part.
    Offset(&'static str, f32, f32),
    Click,
    Key(egui::Key),
    Wheel(f32),
    Away,
    Call(fn(&mut App, &egui::Context)),
    Size(f32, f32),
    /// Opens the source given on the command line and waits until it has been read.
    Open,
    /// Saves the ticked titles for real and waits until that is over.
    Save,
}

struct Step {
    name: &'static str,
    what: Do,
    frames: u32,
    /// The picture is meant to keep changing during this step (a spinner, a clock, a caret).
    moving: bool,
}

struct Note {
    step: usize,
    changed: u64,
    blips: u32,
    resized: bool,
}

#[derive(Default)]
struct Rec {
    prev: Option<Arc<egui::ColorImage>>,
    prev2: Option<Arc<egui::ColorImage>>,
    blip_places: Vec<String>,
    tiles1: Vec<u64>,
    tiles2: Vec<u64>,
    notes: Vec<Note>,
    pictures: Option<PathBuf>,
    saved: u32,
}

pub struct Walk {
    report: PathBuf,
    source: Option<PathBuf>,
    save_dir: Option<PathBuf>,
    still: bool,
    steps: Vec<Step>,
    step: usize,
    left: u32,
    frame: u32,
    asked: u32,
    pointer: Pos2,
    queue: VecDeque<Vec<egui::Event>>,
    missing: Vec<String>,
    rec: Arc<Mutex<Rec>>,
}

const TILE: usize = 16;

fn tile_hashes(img: &egui::ColorImage) -> Vec<u64> {
    let [w, h] = img.size;
    let tw = w.div_ceil(TILE);
    let mut out = vec![0xcbf2_9ce4_8422_2325u64; tw * h.div_ceil(TILE)];
    for y in 0..h {
        let row = &img.pixels[y * w..(y + 1) * w];
        let base = (y / TILE) * tw;
        for (x, p) in row.iter().enumerate() {
            let t = &mut out[base + x / TILE];
            *t = (*t ^ u32::from_le_bytes(p.to_array()) as u64).wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    out
}

/// The biggest difference in any colour channel between two pictures inside one tile.
fn tile_step(a: &egui::ColorImage, b: &egui::ColorImage, tile: usize, tiles_wide: usize) -> u8 {
    if a.size != b.size {
        return 255;
    }
    let [w, h] = a.size;
    let (x0, y0) = ((tile % tiles_wide) * TILE, (tile / tiles_wide) * TILE);
    let mut worst = 0u8;
    for y in y0..(y0 + TILE).min(h) {
        for x in x0..(x0 + TILE).min(w) {
            let (p, q) = (
                a.pixels[y * w + x].to_array(),
                b.pixels[y * w + x].to_array(),
            );
            for k in 0..3 {
                worst = worst.max(p[k].abs_diff(q[k]));
            }
        }
    }
    worst
}

fn steps(has_source: bool, can_save: bool) -> Vec<Step> {
    let mut v = Vec::new();
    let mut s = |name: &'static str, what: Do, frames: u32| {
        v.push(Step {
            name,
            what,
            frames,
            moving: false,
        })
    };
    s("start", Do::Wait, 60);
    s("pointer on Open files", Do::Hover("tool.files"), 30);
    s("pointer on Open folder", Do::Hover("tool.folder"), 24);
    s("pointer on Settings", Do::Hover("tool.settings"), 24);
    s(
        "pointer on Eject (switched off)",
        Do::Hover("tool.eject"),
        24,
    );
    s("pointer on File", Do::Hover("menu.file"), 24);
    s("click File", Do::Click, 40);
    s(
        "down the File menu 1",
        Do::Offset("menu.file", 30.0, 22.0),
        24,
    );
    s(
        "down the File menu 2",
        Do::Offset("menu.file", 30.0, 50.0),
        24,
    );
    s(
        "down the File menu 3",
        Do::Offset("menu.file", 30.0, 78.0),
        24,
    );
    s(
        "down the File menu 4 (drive list)",
        Do::Offset("menu.file", 30.0, 106.0),
        50,
    );
    s("across to View", Do::Hover("menu.view"), 40);
    s(
        "View menu, Appearance",
        Do::Offset("menu.view", 30.0, 50.0),
        50,
    );
    s("across to Help", Do::Hover("menu.help"), 40);
    s("Escape", Do::Key(egui::Key::Escape), 30);
    s("Escape again", Do::Key(egui::Key::Escape), 30);
    s("pointer on the drive list", Do::Hover("home.combo"), 24);
    s("click the drive list", Do::Click, 40);
    s("Escape closes the list", Do::Key(egui::Key::Escape), 30);
    s("pointer on the big button", Do::Hover("home.big"), 30);
    s("pointer on Open disc folder", Do::Hover("tool.folder"), 60);
    s("pointer on the log", Do::Hover("log"), 70);
    s(
        "pointer crosses the edge of the log",
        Do::Hover("sash.log"),
        8,
    );
    s("pointer back on the log", Do::Hover("log"), 20);
    v.push(Step {
        name: "pointer rests on the edge of the log",
        what: Do::Hover("sash.log"),
        frames: 50,
        moving: true,
    });
    let mut s = |name: &'static str, what: Do, frames: u32| {
        v.push(Step {
            name,
            what,
            frames,
            moving: false,
        })
    };
    s("pointer leaves the window", Do::Away, 30);
    s(
        "Settings opens",
        Do::Call(|a, c| a.act(Action::Settings, c)),
        40,
    );
    s("pointer on General", Do::Hover("set.general"), 20);
    s("click General", Do::Click, 36);
    s("pointer on Reading", Do::Hover("set.reading"), 20);
    s("click Reading", Do::Click, 36);
    s("pointer on Language", Do::Hover("set.language"), 20);
    s("click Language", Do::Click, 36);
    s("pointer on AI", Do::Hover("set.ai"), 20);
    s("click AI", Do::Click, 36);
    s(
        "expert mode on, General tab",
        Do::Call(|a, _| {
            a.draft.expert_mode = true;
            a.settings_tab = SettingsTab::General;
        }),
        36,
    );
    s(
        "Track selection tab",
        Do::Call(|a, _| a.settings_tab = SettingsTab::Selection),
        36,
    );
    s(
        "Video tab",
        Do::Call(|a, _| a.settings_tab = SettingsTab::Video),
        36,
    );
    s("pointer on OK", Do::Hover("set.ok"), 24);
    s("pointer on Cancel", Do::Hover("set.cancel"), 24);
    s("click Cancel", Do::Click, 12);
    s("pointer leaves the window", Do::Away, 20);
    s("About opens", Do::Call(|a, _| a.show_about = true), 40);
    s("About closes", Do::Call(|a, _| a.show_about = false), 40);
    s(
        "message box opens",
        Do::Call(|a, _| {
            a.message = Some((
                "Finished".into(),
                "1 title saved, 0 failed.\n\nEvery saved file was read back and checked.".into(),
            ))
        }),
        40,
    );
    s("message box closes", Do::Call(|a, _| a.message = None), 40);
    s(
        "replace-files box opens",
        Do::Call(|a, _| {
            a.confirm_overwrite = Some(vec!["C:\\Videos\\My Disc\\My Disc_t00.mkv".into()])
        }),
        40,
    );
    s(
        "replace-files box closes",
        Do::Call(|a, _| a.confirm_overwrite = None),
        40,
    );
    s("other theme", Do::Call(other_theme), 40);
    s("first theme again", Do::Call(other_theme), 40);
    s(
        "log hidden",
        Do::Call(|a, _| a.settings.show_log = false),
        36,
    );
    s("log shown", Do::Call(|a, _| a.settings.show_log = true), 36);
    s("window 900 x 600", Do::Size(900.0, 600.0), 40);
    s("window 1300 x 820", Do::Size(1300.0, 820.0), 40);
    s("window 760 x 480", Do::Size(760.0, 480.0), 40);
    s("window 1040 x 700", Do::Size(1040.0, 700.0), 40);
    if has_source {
        v.push(Step {
            name: "source is being read",
            what: Do::Open,
            frames: 6,
            moving: true,
        });
        let mut s = |name: &'static str, what: Do, frames: u32| {
            v.push(Step {
                name,
                what,
                frames,
                moving: false,
            })
        };
        s("titles shown", Do::Wait, 50);
        s("pointer on title 1", Do::Hover("tree.title0"), 24);
        s("click title 1", Do::Click, 36);
        s("pointer on the first track", Do::Hover("tree.track0.0"), 24);
        s("click the first track", Do::Click, 36);
        s("pointer on a track tick", Do::Hover("tree.tcheck0.1"), 24);
        s("untick the track", Do::Click, 36);
        s("tick the track", Do::Click, 36);
        s("pointer on the title tick", Do::Hover("tree.check0"), 24);
        s("untick the title", Do::Click, 36);
        s("tick the title", Do::Click, 36);
        s("pointer on the fold arrow", Do::Hover("tree.arrow0"), 24);
        s("fold title 1", Do::Click, 50);
        s("unfold title 1", Do::Click, 50);
        s("pointer on title 1 again", Do::Hover("tree.title0"), 24);
        s("wheel down", Do::Wheel(-3.0), 40);
        s("wheel down more", Do::Wheel(-3.0), 40);
        s("wheel up", Do::Wheel(3.0), 40);
        s("wheel up more", Do::Wheel(3.0), 40);
        s(
            "disc line chosen",
            Do::Call(|a, _| a.selection = Node::Disc),
            36,
        );
        s("pointer on the save button", Do::Hover("side.save"), 30);
        s(
            "pointer on the output folder box",
            Do::Hover("side.output"),
            24,
        );
        v.push(Step {
            name: "click into the output folder box (caret blinks)",
            what: Do::Click,
            frames: 80,
            moving: true,
        });
        v.push(Step {
            name: "pointer back on title 1 (caret still blinks)",
            what: Do::Hover("tree.title0"),
            frames: 24,
            moving: true,
        });
        let mut s = |name: &'static str, what: Do, frames: u32| {
            v.push(Step {
                name,
                what,
                frames,
                moving: false,
            })
        };
        s("click title 1 (box loses the caret)", Do::Click, 40);
        s("window 800 x 520 with titles", Do::Size(800.0, 520.0), 40);
        s("window 1040 x 700 with titles", Do::Size(1040.0, 700.0), 40);
        s(
            "Settings over the titles",
            Do::Call(|a, c| a.act(Action::Settings, c)),
            40,
        );
        s(
            "Settings closes",
            Do::Call(|a, _| a.show_settings = false),
            40,
        );
        s("pointer leaves the window", Do::Away, 24);
        if can_save {
            v.push(Step {
                name: "saving for real",
                what: Do::Save,
                frames: 6,
                moving: true,
            });
            let mut s = |name: &'static str, what: Do, frames: u32| {
                v.push(Step {
                    name,
                    what,
                    frames,
                    moving: false,
                })
            };
            s("Finished box shown", Do::Wait, 50);
            s("Finished box closes", Do::Call(|a, _| a.message = None), 40);
        }
        v.push(Step {
            name: "saving screen (stand-in, clock runs)",
            what: Do::Call(|a, _| a.job = Some(super::stand_in_job())),
            frames: 130,
            moving: true,
        });
        let mut s = |name: &'static str, what: Do, frames: u32| {
            v.push(Step {
                name,
                what,
                frames,
                moving: false,
            })
        };
        s("saving screen closes", Do::Call(|a, _| a.job = None), 40);
        s(
            "source closed",
            Do::Call(|a, c| a.act(Action::CloseDisc, c)),
            40,
        );
    }
    v.push(Step {
        name: "end",
        what: Do::Wait,
        frames: 20,
        moving: false,
    });
    v
}

fn other_theme(a: &mut App, ctx: &egui::Context) {
    let dark = ctx.theme() == egui::Theme::Dark;
    a.settings.theme = if dark {
        ThemeChoice::Light
    } else {
        ThemeChoice::Dark
    };
    crate::look::set_theme(ctx, a.settings.theme);
}

impl Walk {
    pub fn new(
        report: PathBuf,
        pictures: Option<PathBuf>,
        source: Option<PathBuf>,
        save_dir: Option<PathBuf>,
    ) -> Self {
        // The app has no animations, so every screen must be at rest almost at once.
        let still = true;
        ON.store(true, Ordering::Relaxed);
        let steps = steps(source.is_some(), save_dir.is_some());
        let left = steps[0].frames;
        let rec = Rec {
            pictures,
            ..Default::default()
        };
        Self {
            report,
            source,
            save_dir,
            still,
            steps,
            step: 0,
            left,
            frame: 0,
            asked: 0,
            pointer: Pos2::new(-10.0, -10.0),
            queue: VecDeque::new(),
            missing: Vec::new(),
            rec: Arc::new(Mutex::new(rec)),
        }
    }

    fn point_at(&mut self, pos: Pos2) {
        self.pointer = pos;
        self.queue.push_back(vec![egui::Event::PointerMoved(pos)]);
    }

    /// Asks for the picture of the frame that is drawn next; it is compared with the one
    /// before when it arrives. (A picture asked for in one frame shows the following frame.)
    fn ask_picture(&mut self, ctx: &egui::Context) {
        let w = self;
        let (rec, step, moving, in_step, last) = (
            w.rec.clone(),
            w.step,
            w.steps[w.step].moving,
            (w.steps[w.step].frames + 1).saturating_sub(w.left),
            w.left == 1,
        );
        let frame = w.frame + 1;
        // With animations off every changed frame is kept, to see what moved.
        let rest_by = if w.still { 0 } else { 14 };
        w.asked += 1;
        ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(
            egui::ScreenshotCallback::new(move |image| {
                let mut r = rec.lock().unwrap();
                let tiles = tile_hashes(&image);
                let same_size = r
                    .prev
                    .as_ref()
                    .map(|p| p.size == image.size)
                    .unwrap_or(false);
                let mut changed = 0u64;
                let mut blips = 0u32;
                if same_size {
                    let prev = r.prev.as_ref().unwrap();
                    changed = prev
                        .pixels
                        .iter()
                        .zip(image.pixels.iter())
                        .filter(|(a, b)| a != b)
                        .count() as u64;
                    if r.tiles2.len() == tiles.len() && r.tiles1.len() == tiles.len() {
                        // A blip: a part of the picture that changed clearly from the frame before and is
                        // back to what it was two frames ago. Steps of a level or two at the end of a
                        // fade are rounding, not something an eye can see, and are not counted.
                        let tw = image.size[0].div_ceil(TILE);
                        let before2 = r.prev2.clone();
                        let hit: Vec<usize> = (0..tiles.len())
                            .filter(|&i| tiles[i] != r.tiles1[i])
                            .filter(|&i| {
                                let Some(p2) = &before2 else { return false };
                                tile_step(&image, prev, i, tw) > 8
                                    && tile_step(&image, p2, i, tw) <= 3
                            })
                            .collect();
                        blips = hit.len() as u32;
                        if blips > 0 {
                            let places: Vec<String> = hit
                                .iter()
                                .take(6)
                                .map(|i| format!("({},{})", (i % tw) * TILE, (i / tw) * TILE))
                                .collect();
                            r.blip_places.push(format!(
                                "step {:02} frame +{in_step}: {} tiles, first at {}",
                                step + 1,
                                blips,
                                places.join(" ")
                            ));
                        }
                    }
                }
                let resized = r.prev.is_some() && !same_size;
                let odd = blips > 0 || (!moving && in_step > rest_by && changed > 0);
                if let Some(dir) = r.pictures.clone() {
                    if (odd || last || frame <= 3) && r.saved < 600 {
                        r.saved += 1;
                        let tag = if blips > 0 {
                            "blip"
                        } else if odd {
                            "late"
                        } else {
                            "end"
                        };
                        let _ = super::save_png(
                            &dir.join(format!("s{:02}_f{frame:05}_{tag}.png", step + 1)),
                            &image,
                        );
                        if odd {
                            if let Some(p) = &r.prev {
                                let _ = super::save_png(
                                    &dir.join(format!(
                                        "s{:02}_f{:05}_before1.png",
                                        step + 1,
                                        frame - 1
                                    )),
                                    p,
                                );
                            }
                            if let Some(p) = &r.prev2 {
                                let _ = super::save_png(
                                    &dir.join(format!(
                                        "s{:02}_f{:05}_before2.png",
                                        step + 1,
                                        frame - 2
                                    )),
                                    p,
                                );
                            }
                        }
                    }
                }
                r.tiles2 = if same_size {
                    std::mem::take(&mut r.tiles1)
                } else {
                    Vec::new()
                };
                r.tiles1 = tiles;
                r.prev2 = r.prev.take();
                r.prev = Some(image);
                r.notes.push(Note {
                    step,
                    changed,
                    blips,
                    resized,
                });
            }),
        ));
    }

    fn write_report(&self) -> std::io::Result<()> {
        let rec = self.rec.lock().unwrap();
        let mut out = String::new();
        let (mut all_blips, mut late_steps, mut frames) = (0u64, 0u32, 0u32);
        let mut lines = Vec::new();
        for (i, step) in self.steps.iter().enumerate() {
            let notes: Vec<&Note> = rec.notes.iter().filter(|n| n.step == i).collect();
            frames += notes.len() as u32;
            let blips: u64 = notes.iter().map(|n| n.blips as u64).sum();
            let changes: Vec<(usize, u64)> = notes
                .iter()
                .enumerate()
                .filter(|(_, n)| n.changed > 0 || n.resized)
                .map(|(k, n)| (k + 1, n.changed))
                .collect();
            let last = changes.last().map(|c| c.0).unwrap_or(0);
            // With animations off a screen must be at rest by its fourth frame; with them on,
            // well before the step is over.
            let limit = if self.still {
                9
            } else {
                notes.len().saturating_sub(8)
            };
            let late = !step.moving && last > limit;
            let mut text = String::new();
            for (k, px) in changes.iter().take(14) {
                text.push_str(&format!(" +{k}:{px}"));
            }
            if changes.len() > 14 {
                text.push_str(&format!(" … ({} frames changed)", changes.len()));
            }
            let mut flags = String::new();
            if step.moving {
                flags.push_str(" [moving by design]");
            } else if late {
                flags.push_str(" [LATE]");
                late_steps += 1;
            }
            if blips > 0 && !step.moving {
                flags.push_str(&format!(" [BLIPS {blips}]"));
                all_blips += blips;
            } else if blips > 0 {
                flags.push_str(&format!(" [blips while moving {blips}]"));
            }
            lines.push(format!(
                "{:02} {:<48} frames {:>3}  at rest after +{:<3}{}  changes:{}",
                i + 1,
                step.name,
                notes.len(),
                last,
                flags,
                if text.is_empty() {
                    " none".to_string()
                } else {
                    text
                }
            ));
        }
        out.push_str("Window walk-through\n");
        out.push_str(&format!(
            "steps {}  frames compared {}  blips {}  steps that came to rest late {}\n",
            self.steps.len(),
            frames,
            all_blips,
            late_steps
        ));
        if !self.missing.is_empty() {
            out.push_str(&format!(
                "parts the pointer could not find: {}\n",
                self.missing.join(", ")
            ));
        }
        out.push_str("(+k:n = n pixels differ from the frame before, k frames into the step)\n\n");
        out.push_str(&lines.join("\n"));
        out.push('\n');
        for b in &rec.blip_places {
            out.push_str(&format!("blip: {b}\n"));
        }
        if let Some(dir) = self.report.parent() {
            if !dir.as_os_str().is_empty() {
                std::fs::create_dir_all(dir)?;
            }
        }
        std::fs::write(&self.report, out)
    }
}

impl App {
    /// Swaps the real pointer and keyboard for the test's own while a walk-through runs.
    pub(super) fn walk_input(&mut self, raw: &mut egui::RawInput) {
        let Some(w) = self.walk.as_mut() else { return };
        use egui::Event::*;
        raw.events.retain(|e| {
            !matches!(
                e,
                PointerMoved(_)
                    | MouseMoved(_)
                    | PointerButton { .. }
                    | PointerGone
                    | MouseWheel { .. }
                    | Key { .. }
                    | Text(_)
                    | Touch { .. }
                    | WindowFocused(_)
            )
        });
        raw.focused = true;
        if let Some(batch) = w.queue.pop_front() {
            raw.events.extend(batch);
        }
    }

    /// Called at the end of every frame: asks for the frame's picture and moves the walk on.
    pub(super) fn walk_tick(&mut self, ctx: &egui::Context) {
        let Some(mut w) = self.walk.take() else {
            return;
        };
        ctx.request_repaint();
        w.frame += 1;
        if w.step >= w.steps.len() {
            // Every picture has come back: write the report and leave.
            if w.rec.lock().unwrap().notes.len() as u32 >= w.asked {
                if let Err(e) = w.write_report() {
                    eprintln!("the walk-through report could not be written: {e}");
                }
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            self.walk = Some(w);
            return;
        }
        // A step that waits for work to end stays until the work is over.
        let waiting = match w.steps[w.step].what {
            Do::Open => self.scan.is_some(),
            Do::Save => self.job.is_some(),
            _ => false,
        };
        if waiting {
            w.left = 2;
        } else {
            w.left = w.left.saturating_sub(1);
        }
        if w.left == 0 {
            w.step += 1;
            if let Some(next) = w.steps.get(w.step) {
                w.left = next.frames;
                let pointer = w.pointer;
                match next.what {
                    Do::Wait => {}
                    Do::Hover(name) => match spot(ctx, name) {
                        Some(r) => w.point_at(r.center()),
                        None => w.missing.push(name.to_string()),
                    },
                    Do::Offset(name, dx, dy) => match spot(ctx, name) {
                        Some(r) => w.point_at(r.left_bottom() + Vec2::new(dx, dy)),
                        None => w.missing.push(name.to_string()),
                    },
                    Do::Click => {
                        let press = |pressed| egui::Event::PointerButton {
                            pos: pointer,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: egui::Modifiers::NONE,
                        };
                        // Held for a few frames, as a real click is.
                        w.queue.push_back(vec![press(true)]);
                        for _ in 0..5 {
                            w.queue.push_back(Vec::new());
                        }
                        w.queue.push_back(vec![press(false)]);
                    }
                    Do::Key(key) => {
                        let press = |pressed| egui::Event::Key {
                            key,
                            physical_key: None,
                            pressed,
                            repeat: false,
                            modifiers: egui::Modifiers::NONE,
                        };
                        w.queue.push_back(vec![press(true)]);
                        w.queue.push_back(vec![press(false)]);
                    }
                    Do::Wheel(lines) => w.queue.push_back(vec![egui::Event::MouseWheel {
                        unit: egui::MouseWheelUnit::Line,
                        delta: Vec2::new(0.0, lines),
                        phase: egui::TouchPhase::Move,
                        source: egui::MouseWheelSource::Wheel,
                        modifiers: egui::Modifiers::NONE,
                    }]),
                    Do::Away => {
                        w.pointer = Pos2::new(-10.0, -10.0);
                        w.queue.push_back(vec![egui::Event::PointerGone]);
                    }
                    Do::Call(f) => f(self, ctx),
                    Do::Size(x, y) => {
                        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(Vec2::new(x, y)))
                    }
                    Do::Open => {
                        if let Some(p) = w.source.clone() {
                            self.start_scan(vec![p], ctx);
                        }
                    }
                    Do::Save => {
                        if let Some(dir) = &w.save_dir {
                            self.output_dir = dir.display().to_string();
                            self.start_save(ctx, Vec::new());
                        }
                    }
                }
            }
        }
        if w.step < w.steps.len() {
            w.ask_picture(ctx);
        }
        self.walk = Some(w);
    }
}
