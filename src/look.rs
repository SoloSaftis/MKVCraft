//! The look of the window: colours for the light and the dark theme, fonts, and the drawn
//! parts (cards, rows, buttons, icons) every screen shares. Everything here is laid out with
//! fixed sizes, so nothing shifts from one frame to the next.

use crate::settings::ThemeChoice;
use eframe::egui::{
    self, Color32, CornerRadius, FontFamily, FontId, Pos2, Rect, RichText, Sense, Stroke,
    StrokeKind, Vec2,
};
use std::sync::Arc;

// A minimized Wayland parent can go indefinitely without another frame.
// Remove a closed tool from the native output on its own frame, and keep it
// removed until egui's next parent pass retires that viewport.
#[derive(Default)]
struct ClosedTools(std::collections::HashSet<egui::ViewportId>);

impl egui::Plugin for ClosedTools {
    fn debug_name(&self) -> &'static str {
        "Closed tool windows"
    }
    fn output_hook(&mut self, _: &egui::Context, output: &mut egui::FullOutput) {
        self.0
            .retain(|id| output.viewport_output.remove(id).is_some());
    }
}

pub fn close_tool(ctx: &egui::Context, id: egui::ViewportId) {
    if id != egui::ViewportId::ROOT {
        ctx.plugin::<ClosedTools>().lock().0.insert(id);
        ctx.request_repaint_of(egui::ViewportId::ROOT);
    }
}

pub fn reopen_tool(ctx: &egui::Context, id: egui::ViewportId) {
    ctx.plugin::<ClosedTools>().lock().0.remove(&id);
}

/// Keep the desktop in charge of placement, button order and supported actions.
/// The Wayland app ID must match this edition's desktop file and icon.
pub fn native_window() -> egui::ViewportBuilder {
    let builder = egui::ViewportBuilder::default();
    #[cfg(target_os = "linux")]
    let builder = builder
        .with_app_id("mkvcraft")
        .with_decorations(true)
        .with_resizable(true)
        .with_minimize_button(true)
        .with_maximize_button(true)
        .with_close_button(true);
    builder
}

/// The colours of one theme.
#[derive(Clone, Copy)]
pub struct Pal {
    /// Window background.
    pub bg: Color32,
    /// Background of cards and dialogs.
    pub card: Color32,
    pub border: Color32,
    /// Background of text boxes.
    pub field: Color32,
    /// Background of ordinary buttons.
    pub control: Color32,
    pub text: Color32,
    pub strong: Color32,
    pub muted: Color32,
    /// Text and shapes of things that are switched off.
    pub faint: Color32,
    pub accent: Color32,
    /// Text on top of the accent colour.
    pub on_accent: Color32,
    pub hover: Color32,
    pub hover_line: Color32,
    pub pressed: Color32,
    pub select: Color32,
    pub warn: Color32,
    pub warn_bg: Color32,
    pub ok: Color32,
    /// Icon outlines, page fill and soft fill.
    pub ink: Color32,
    pub paper: Color32,
    pub icon_fill: Color32,
    pub track: Color32,
}

const fn rgb(v: u32) -> Color32 {
    Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
}

pub fn pal_for(dark: bool) -> Pal {
    if dark {
        Pal {
            bg: rgb(0x1b1d21),
            card: rgb(0x24272c),
            border: rgb(0x383c44),
            field: rgb(0x1b1d21),
            control: rgb(0x30343b),
            text: rgb(0xdfe2e6),
            strong: rgb(0xffffff),
            muted: rgb(0x9aa1ac),
            faint: rgb(0x626872),
            accent: rgb(0x5aaef2),
            on_accent: rgb(0x08131d),
            hover: rgb(0x2b3a4b),
            hover_line: rgb(0x3f6c96),
            pressed: rgb(0x2f4a66),
            select: rgb(0x2c4a69),
            warn: rgb(0xff8f85),
            warn_bg: rgb(0x3a2422),
            ok: rgb(0x6fd49b),
            ink: rgb(0xc9ced6),
            paper: rgb(0x2e3238),
            icon_fill: rgb(0x33424f),
            track: rgb(0x33373e),
        }
    } else {
        Pal {
            bg: rgb(0xf3f4f6),
            card: rgb(0xffffff),
            border: rgb(0xdde0e5),
            field: rgb(0xffffff),
            control: rgb(0xeef0f3),
            text: rgb(0x20242a),
            strong: rgb(0x0f1216),
            muted: rgb(0x646b76),
            faint: rgb(0xa6acb5),
            accent: rgb(0x1f6fb5),
            on_accent: rgb(0xffffff),
            hover: rgb(0xe3eefa),
            hover_line: rgb(0x9cc2e6),
            pressed: rgb(0xcfe2f5),
            select: rgb(0xd3e6f8),
            warn: rgb(0xb3261e),
            warn_bg: rgb(0xfdecea),
            ok: rgb(0x1e7b46),
            ink: rgb(0x3a4450),
            paper: rgb(0xffffff),
            icon_fill: rgb(0xe6eef6),
            track: rgb(0xe4e7eb),
        }
    }
}

pub fn pal(ui: &egui::Ui) -> Pal {
    pal_for(ui.visuals().dark_mode)
}

/// The heavier font used for headings.
pub fn semibold() -> FontFamily {
    FontFamily::Name("semibold".into())
}

pub fn heading(text: impl Into<String>, size: f32) -> RichText {
    RichText::new(text).font(FontId::new(size, semibold()))
}

/// Uses the computer's own interface font when it is there (Segoe UI on Windows) and keeps
/// the built-in fonts behind it for any character it lacks.
fn install_fonts(ctx: &egui::Context) {
    let mut defs = egui::FontDefinitions::default();
    let dir = std::env::var_os("WINDIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| "C:\\Windows".into())
        .join("Fonts");
    let load = |defs: &mut egui::FontDefinitions, key: &str, file: &str| -> bool {
        match std::fs::read(dir.join(file)) {
            Ok(bytes) if bytes.len() > 1024 => {
                defs.font_data
                    .insert(key.to_string(), Arc::new(egui::FontData::from_owned(bytes)));
                true
            }
            _ => false,
        }
    };
    let regular = load(&mut defs, "ui-regular", "segoeui.ttf");
    let heavy = load(&mut defs, "ui-semibold", "seguisb.ttf")
        || load(&mut defs, "ui-semibold", "segoeuib.ttf");
    let list = defs.families.entry(FontFamily::Proportional).or_default();
    if regular {
        list.insert(0, "ui-regular".to_string());
    }
    let mut strong = list.clone();
    if heavy {
        strong.insert(0, "ui-semibold".to_string());
    }
    defs.families.insert(semibold(), strong);
    ctx.set_fonts(defs);
}

/// Sets fonts, sizes, spacing and the colours of both themes. Called once at the start.
pub fn install(ctx: &egui::Context) {
    ctx.add_plugin(ClosedTools::default());
    install_fonts(ctx);
    for (theme, dark) in [(egui::Theme::Light, false), (egui::Theme::Dark, true)] {
        let p = pal_for(dark);
        ctx.style_mut_of(theme, |s| {
            use egui::TextStyle::*;
            s.text_styles = [
                (Heading, FontId::new(16.0, semibold())),
                (Body, FontId::proportional(13.0)),
                (Button, FontId::proportional(13.0)),
                (Small, FontId::proportional(12.0)),
                (Monospace, FontId::monospace(13.0)),
            ]
            .into();
            // No fades or slides: every change of the screen lands complete in one frame. (The
            // library's animations made scroll bars and dialogs blink in and out for a few
            // frames when a screen first appeared.)
            s.animation_time = 0.0;
            s.spacing.item_spacing = Vec2::new(8.0, 6.0);
            s.spacing.button_padding = Vec2::new(12.0, 5.0);
            s.spacing.interact_size.y = 28.0;
            s.spacing.icon_width = 18.0;
            s.spacing.icon_width_inner = 10.0;
            s.spacing.window_margin = egui::Margin::same(14);
            s.spacing.menu_margin = egui::Margin::same(6);
            // Scroll bars are plain and steady: there when the content is longer than its box,
            // gone when it is not. The library's default ones fade in and out as the pointer
            // comes and goes, which reads as flicker at the edges of the panels.
            s.spacing.scroll = egui::style::ScrollStyle::solid();
            s.spacing.scroll.bar_width = 8.0;
            s.spacing.scroll.bar_inner_margin = 4.0;
            let v = &mut s.visuals;
            v.panel_fill = p.bg;
            v.window_fill = p.card;
            v.window_stroke = Stroke::new(1.0, p.border);
            v.window_corner_radius = CornerRadius::same(10);
            v.window_highlight_topmost = false;
            v.menu_corner_radius = CornerRadius::same(8);
            v.extreme_bg_color = p.field;
            v.text_edit_bg_color = Some(p.field);
            v.faint_bg_color = p.card;
            v.code_bg_color = p.field;
            v.hyperlink_color = p.accent;
            v.warn_fg_color = p.warn;
            v.error_fg_color = p.warn;
            v.selection.bg_fill = p.select;
            v.selection.stroke = Stroke::new(1.0, p.accent);
            let shade = if dark { 130 } else { 46 };
            v.window_shadow = egui::Shadow {
                offset: [0, 8],
                blur: 28,
                spread: 0,
                color: Color32::from_black_alpha(shade),
            };
            v.popup_shadow = egui::Shadow {
                offset: [0, 4],
                blur: 14,
                spread: 0,
                color: Color32::from_black_alpha(shade),
            };
            let r = CornerRadius::same(6);
            let w = &mut v.widgets;
            w.noninteractive.bg_fill = p.card;
            w.noninteractive.weak_bg_fill = p.card;
            w.noninteractive.bg_stroke = Stroke::new(1.0, p.border);
            w.noninteractive.fg_stroke = Stroke::new(1.0, p.text);
            w.noninteractive.corner_radius = r;
            w.inactive.bg_fill = p.control;
            w.inactive.weak_bg_fill = p.control;
            w.inactive.bg_stroke = Stroke::new(1.0, p.border);
            w.inactive.fg_stroke = Stroke::new(1.0, p.text);
            w.inactive.corner_radius = r;
            w.hovered.bg_fill = p.hover;
            w.hovered.weak_bg_fill = p.hover;
            w.hovered.bg_stroke = Stroke::new(1.0, p.hover_line);
            w.hovered.fg_stroke = Stroke::new(1.5, p.strong);
            w.hovered.corner_radius = r;
            w.active.bg_fill = p.pressed;
            w.active.weak_bg_fill = p.pressed;
            w.active.bg_stroke = Stroke::new(1.0, p.accent);
            w.active.fg_stroke = Stroke::new(2.0, p.strong);
            w.active.corner_radius = r;
            w.open.bg_fill = p.hover;
            w.open.weak_bg_fill = p.hover;
            w.open.bg_stroke = Stroke::new(1.0, p.hover_line);
            w.open.fg_stroke = Stroke::new(1.0, p.strong);
            w.open.corner_radius = r;
            // Widgets keep their size when the pointer is over them: growing by a pixel on
            // hover reads as flicker when the pointer moves across a row of buttons.
            w.hovered.expansion = 0.0;
            w.active.expansion = 0.0;
            w.open.expansion = 0.0;
            w.inactive.expansion = 0.0;
        });
    }
}

/// Switches between following the system, light and dark, title bar included.
pub fn set_theme(ctx: &egui::Context, choice: ThemeChoice) {
    let (pref, window) = match choice {
        ThemeChoice::Auto => (
            egui::ThemePreference::System,
            egui::SystemTheme::SystemDefault,
        ),
        ThemeChoice::Light => (egui::ThemePreference::Light, egui::SystemTheme::Light),
        ThemeChoice::Dark => (egui::ThemePreference::Dark, egui::SystemTheme::Dark),
    };
    ctx.set_theme(pref);
    ctx.send_viewport_cmd(egui::ViewportCommand::SetTheme(window));
}

// ---------------------------------------------------------------------------------------------
// Shared parts

/// A rounded panel with a heading.
pub fn card(ui: &mut egui::Ui, title: &str, add: impl FnOnce(&mut egui::Ui)) {
    let p = pal(ui);
    egui::Frame::new()
        .fill(p.card)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(10)
        .inner_margin(12)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            if !title.is_empty() {
                ui.label(heading(title, 14.0).color(p.strong));
                ui.add_space(2.0);
            }
            add(ui);
        });
}

/// The box every dialog is drawn in.
pub fn dialog_frame(ctx: &egui::Context) -> egui::Frame {
    let style = ctx.style_of(ctx.theme());
    let p = pal_for(style.visuals.dark_mode);
    egui::Frame::new()
        .fill(p.card)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(10)
        .inner_margin(16)
        .shadow(style.visuals.window_shadow)
}

/// The top line of a dialog: its name, and a close button on the right. Returns `true` when
/// the close button was clicked. (The library's own title bar changes colour when the pointer
/// crosses it, so the dialogs draw their own.)
pub fn dialog_header(ui: &mut egui::Ui, title: &str) -> bool {
    let p = pal(ui);
    // Everything here has a set size and place, so the dialog measures the same in its first
    // frame as in every later one.
    let (row, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 28.0), Sense::hover());
    ui.painter().text(
        row.left_center(),
        egui::Align2::LEFT_CENTER,
        title,
        FontId::new(16.0, semibold()),
        p.strong,
    );
    let button = Rect::from_center_size(
        Pos2::new(row.right() - 13.0, row.center().y),
        Vec2::splat(26.0),
    );
    let resp = ui.interact(button, ui.scope_id().with("close dialog"), Sense::click());
    if resp.is_pointer_button_down_on() {
        ui.painter().rect_filled(button, 6, p.pressed);
    } else if resp.hovered() {
        ui.painter().rect_filled(button, 6, p.hover);
    }
    paint_icon(ui.painter(), Icon::Close, button.shrink(6.0), true, &p);
    let (line, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 5.0), Sense::hover());
    ui.painter()
        .hline(line.x_range(), line.center().y, Stroke::new(1.0, p.border));
    resp.clicked()
}

/// Width of the name column in name-and-value rows.
pub const KEY_WIDTH: f32 = 88.0;
/// Height of one name-and-value row.
pub const ROW_HEIGHT: f32 = 20.0;

/// One row with a name on the left in a column of fixed width, and anything on the right.
pub fn field_row(ui: &mut egui::Ui, key: &str, add: impl FnOnce(&mut egui::Ui)) {
    let p = pal(ui);
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(Vec2::new(KEY_WIDTH, ROW_HEIGHT), Sense::hover());
        ui.painter().text(
            rect.left_center(),
            egui::Align2::LEFT_CENTER,
            key,
            FontId::proportional(13.0),
            p.muted,
        );
        add(ui);
    });
}

/// A name and its value; a long value wraps under itself.
pub fn row(ui: &mut egui::Ui, key: &str, value: &str) {
    let p = pal(ui);
    ui.horizontal_top(|ui| {
        let (rect, _) = ui.allocate_exact_size(Vec2::new(KEY_WIDTH, ROW_HEIGHT), Sense::hover());
        ui.painter().text(
            rect.left_center(),
            egui::Align2::LEFT_CENTER,
            key,
            FontId::proportional(13.0),
            p.muted,
        );
        ui.vertical(|ui| {
            ui.add_space(1.0);
            ui.add(egui::Label::new(RichText::new(value).color(p.text)).wrap());
        });
    });
}

/// A small coloured label, used for the kind of a track.
pub fn pill(ui: &mut egui::Ui, text: &str, color: Color32, width: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 20.0), Sense::hover());
    let p = ui.painter();
    p.rect_filled(
        rect.shrink2(Vec2::new(0.0, 1.0)),
        10,
        color.gamma_multiply(0.16),
    );
    p.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        text,
        FontId::proportional(11.5),
        color,
    );
}

/// A button in the accent colour, for the main action of a dialog.
pub fn primary_button(ui: &mut egui::Ui, text: &str, enabled: bool) -> egui::Response {
    let p = pal(ui);
    let button =
        egui::Button::new(RichText::new(text).color(if enabled { p.on_accent } else { p.faint }))
            .fill(if enabled { p.accent } else { p.control })
            .stroke(Stroke::NONE)
            .min_size(Vec2::new(84.0, 30.0));
    ui.add_enabled(enabled, button)
}

/// A thin progress bar of the full width, with its name on the left and the share on the right.
pub fn bar(ui: &mut egui::Ui, name: &str, fraction: f32) {
    let p = pal(ui);
    let f = fraction.clamp(0.0, 1.0);
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 20.0), Sense::hover());
    ui.painter().text(
        rect.left_center(),
        egui::Align2::LEFT_CENTER,
        name,
        FontId::proportional(12.5),
        p.muted,
    );
    ui.painter().text(
        rect.right_center(),
        egui::Align2::RIGHT_CENTER,
        format!("{:.0} %", f * 100.0),
        FontId::proportional(12.5),
        p.text,
    );
    let (track, _) = ui.allocate_exact_size(Vec2::new(width, 8.0), Sense::hover());
    ui.painter().rect_filled(track, 4, p.track);
    if f > 0.0 {
        let mut done = track;
        done.set_width((track.width() * f).max(8.0));
        ui.painter().rect_filled(done, 4, p.accent);
    }
}

#[derive(Clone, Copy)]
pub enum Icon {
    Files,
    Folder,
    Image,
    Disc,
    Save,
    Backup,
    Gear,
    Eject,
    /// Close the tray: the eject sign turned upside down.
    Load,
    Close,
    Stop,
}

/// A toolbar button: a drawn icon over a short label.
pub fn tool_button(ui: &mut egui::Ui, icon: Icon, text: &str, enabled: bool) -> egui::Response {
    let pl = pal(ui);
    let font = FontId::proportional(12.0);
    let text_width = ui
        .painter()
        .layout_no_wrap(text.to_string(), font.clone(), Color32::BLACK)
        .size()
        .x;
    let size = Vec2::new((text_width + 20.0).max(64.0).ceil(), 54.0);
    let (rect, resp) = ui.allocate_exact_size(
        size,
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    let p = ui.painter();
    if enabled && resp.is_pointer_button_down_on() {
        p.rect_filled(rect, 8, pl.pressed);
    } else if enabled && resp.hovered() {
        p.rect_filled(rect, 8, pl.hover);
    }
    let icon_rect = Rect::from_center_size(
        Pos2::new(rect.center().x, rect.top() + 20.0),
        Vec2::splat(24.0),
    );
    paint_icon(p, icon, icon_rect, enabled, &pl);
    p.text(
        Pos2::new(rect.center().x, rect.bottom() - 11.0),
        egui::Align2::CENTER_CENTER,
        text,
        font,
        if enabled { pl.text } else { pl.faint },
    );
    resp
}

/// A large button with an icon. `primary` fills it with the accent colour.
pub fn big_button(
    ui: &mut egui::Ui,
    icon: Icon,
    text: &str,
    enabled: bool,
    primary: bool,
) -> egui::Response {
    let pl = pal(ui);
    let size = Vec2::new(ui.available_width().clamp(180.0, 240.0), 78.0);
    let (rect, resp) = ui.allocate_exact_size(
        size,
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    let p = ui.painter();
    let down = enabled && resp.is_pointer_button_down_on();
    let over = enabled && resp.hovered();
    let (fill, line, label) = if !enabled {
        (pl.control, pl.border, pl.faint)
    } else if primary {
        let base = pl.accent;
        let fill = if down {
            base.gamma_multiply(0.8)
        } else if over {
            base.gamma_multiply(0.9)
        } else {
            base
        };
        (fill, fill, pl.on_accent)
    } else {
        (
            if down {
                pl.pressed
            } else if over {
                pl.hover
            } else {
                pl.card
            },
            if over { pl.accent } else { pl.hover_line },
            pl.strong,
        )
    };
    p.rect_filled(rect, 10, fill);
    p.rect_stroke(rect, 10, Stroke::new(1.0, line), StrokeKind::Inside);
    let icon_rect = Rect::from_center_size(
        Pos2::new(rect.center().x, rect.top() + 29.0),
        Vec2::splat(36.0),
    );
    if primary && enabled {
        // On the accent colour the icon is drawn in the text colour of that surface.
        let mut on = pl;
        on.ink = pl.on_accent;
        on.accent = pl.on_accent;
        on.paper = fill;
        on.icon_fill = fill;
        paint_icon(p, icon, icon_rect, true, &on);
    } else {
        paint_icon(p, icon, icon_rect, enabled, &pl);
    }
    p.text(
        Pos2::new(rect.center().x, rect.bottom() - 14.0),
        egui::Align2::CENTER_CENTER,
        text,
        FontId::new(13.5, semibold()),
        label,
    );
    resp
}

/// Simple drawn pictures for the buttons: plain shapes, no artwork from anywhere else.
pub fn paint_icon(p: &egui::Painter, icon: Icon, r: Rect, enabled: bool, pl: &Pal) {
    let ink = if enabled { pl.ink } else { pl.faint };
    let blue = if enabled { pl.accent } else { pl.faint };
    let light = if enabled { pl.icon_fill } else { pl.control };
    let paper = if enabled { pl.paper } else { pl.control };
    let s = r.width();
    let line = Stroke::new((s / 18.0).max(1.3), ink);
    let at = |x: f32, y: f32| Pos2::new(r.left() + x * s, r.top() + y * s);
    let disc = |c: Pos2, radius: f32| {
        p.circle_filled(c, radius, light);
        p.circle_stroke(c, radius, line);
        p.circle_filled(c, radius * 0.28, blue);
        p.circle_filled(c, radius * 0.1, paper);
    };
    let page = |rect: Rect| {
        p.rect_filled(rect, 2, paper);
        p.rect_stroke(rect, 2, line, StrokeKind::Inside);
    };
    match icon {
        Icon::Disc => disc(r.center(), s * 0.46),
        Icon::Folder => {
            p.rect_filled(Rect::from_min_max(at(0.08, 0.2), at(0.45, 0.4)), 2, blue);
            let body = Rect::from_min_max(at(0.08, 0.3), at(0.92, 0.82));
            p.rect_filled(body, 2, light);
            p.rect_stroke(body, 2, line, StrokeKind::Inside);
        }
        Icon::Files => {
            page(Rect::from_min_max(at(0.3, 0.08), at(0.84, 0.78)));
            let front = Rect::from_min_max(at(0.16, 0.22), at(0.7, 0.92));
            page(front);
            for y in [0.42, 0.56, 0.7] {
                p.line_segment([at(0.26, y), at(0.6, y)], Stroke::new(line.width, blue));
            }
        }
        Icon::Image => {
            page(Rect::from_min_max(at(0.14, 0.08), at(0.86, 0.92)));
            disc(at(0.5, 0.56), s * 0.24);
        }
        Icon::Save => {
            disc(at(0.3, 0.36), s * 0.24);
            let file = Rect::from_min_max(at(0.52, 0.42), at(0.94, 0.94));
            page(file);
            p.line_segment([at(0.6, 0.6), at(0.86, 0.6)], Stroke::new(line.width, blue));
            p.line_segment(
                [at(0.6, 0.76), at(0.86, 0.76)],
                Stroke::new(line.width, blue),
            );
            let arrow = Stroke::new(line.width * 1.4, blue);
            p.line_segment([at(0.2, 0.74), at(0.42, 0.74)], arrow);
            p.line_segment([at(0.34, 0.66), at(0.42, 0.74)], arrow);
            p.line_segment([at(0.34, 0.82), at(0.42, 0.74)], arrow);
        }
        Icon::Backup => {
            disc(at(0.36, 0.38), s * 0.3);
            disc(at(0.64, 0.64), s * 0.3);
        }
        Icon::Gear => {
            let c = r.center();
            for k in 0..8 {
                let a = k as f32 * std::f32::consts::TAU / 8.0;
                let d = Vec2::new(a.cos(), a.sin());
                p.line_segment(
                    [c + d * s * 0.26, c + d * s * 0.44],
                    Stroke::new(s / 7.0, ink),
                );
            }
            p.circle_filled(c, s * 0.3, ink);
            p.circle_filled(c, s * 0.13, pl.bg);
        }
        Icon::Eject => {
            let tri = vec![at(0.5, 0.14), at(0.86, 0.6), at(0.14, 0.6)];
            p.add(egui::Shape::convex_polygon(tri, blue, Stroke::NONE));
            p.rect_filled(Rect::from_min_max(at(0.14, 0.7), at(0.86, 0.86)), 1, ink);
        }
        Icon::Load => {
            p.rect_filled(Rect::from_min_max(at(0.14, 0.14), at(0.86, 0.3)), 1, ink);
            let tri = vec![at(0.14, 0.4), at(0.86, 0.4), at(0.5, 0.86)];
            p.add(egui::Shape::convex_polygon(tri, blue, Stroke::NONE));
        }
        Icon::Close => {
            let cross = Stroke::new((s / 9.0).max(2.0), ink);
            p.line_segment([at(0.24, 0.24), at(0.76, 0.76)], cross);
            p.line_segment([at(0.76, 0.24), at(0.24, 0.76)], cross);
        }
        Icon::Stop => {
            let red = if enabled { pl.warn } else { pl.faint };
            p.rect_filled(
                Rect::from_min_max(at(0.2, 0.2), at(0.8, 0.8)),
                CornerRadius::same(3),
                red,
            );
        }
    }
}
