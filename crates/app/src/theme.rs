//! Look of mu-app, following the redesign reference (chief-bmb): flat columns separated by 1 px lines, IBM Plex Sans
//! (Segoe UI when it is not installed), 13.5 px base text, 12-12.5 px small text, black primary buttons, orange only for
//! problems and green only for good news, 3 px corners on rows, chips and buttons. Also the few widgets the Queue and
//! Backlog panels use: section header, rows with text left and buttons right, pill, buttons, radio.
use eframe::egui::{self, Color32, CornerRadius, CursorIcon, FontData, FontDefinitions, FontFamily, FontId, Frame, Margin, Response, RichText, Sense, Stroke, TextStyle, Theme, Ui, Vec2, Visuals};
use std::collections::HashSet;
use std::sync::Arc;

/// Custom colours, chosen by the active theme (`Pal::of(ui)`). Names follow the mockup's CSS variables.
#[derive(Clone, Copy)]
pub struct Pal {
    /// --bg: window and panel background (the terminal uses the same).
    pub bg: Color32,
    /// --surf: cards, forms, popups.
    pub card: Color32,
    /// --line: borders and hairline dividers.
    pub stroke: Color32,
    /// --tx
    pub text: Color32,
    /// --mu: muted text and meta.
    pub weak: Color32,
    /// --ac: accent for links, radio marks and the primary button fill.
    pub accent: Color32,
    /// --acs: soft accent fill (pills).
    /// --am / --ams: amber text and its soft fill (waiting, needs you).
    pub warn: Color32,
    pub warn_soft: Color32,
    /// --gr / --grs: green text and its soft fill (working, done).
    pub ok: Color32,
    pub ok_soft: Color32,
    /// --chip: neutral chips and pills.
    pub subtle: Color32,
    /// Errors (not in the mockup).
    pub danger: Color32,
    /// The left column.
    pub side: Color32,
    /// A hovered row or button, and a selected row.
    pub hover: Color32,
    pub sel: Color32,
    /// Body text of paragraphs.
    pub body: Color32,
    /// Past steps of a history row, and empty meter tracks.
    pub neutral: Color32,
    pub track: Color32,
    /// Text on the accent fill (primary buttons).
    pub on_accent: Color32,
}

impl Pal {
    pub fn get(dark: bool) -> Pal {
        let c = |r, g, b| Color32::from_rgb(r, g, b);
        if dark {
            Pal {
                bg: c(0x16, 0x16, 0x16),
                card: c(0x1C, 0x1C, 0x1C),
                stroke: c(0x2C, 0x2C, 0x2C),
                text: c(0xEE, 0xEE, 0xEE),
                weak: c(0x9C, 0x9C, 0x9C),
                accent: c(0xEE, 0xEE, 0xEE),
                warn: c(0xE3, 0x8B, 0x52),
                warn_soft: c(0x3A, 0x25, 0x18),
                ok: c(0x74, 0xC2, 0x93),
                ok_soft: c(0x1B, 0x2E, 0x23),
                subtle: c(0x26, 0x26, 0x26),
                danger: c(0xF8, 0x71, 0x71),
                side: c(0x1B, 0x1B, 0x1B),
                hover: c(0x24, 0x24, 0x24),
                sel: c(0x29, 0x29, 0x29),
                body: c(0xDA, 0xDA, 0xDA),
                neutral: c(0x55, 0x55, 0x55),
                track: c(0x33, 0x33, 0x33),
                on_accent: c(0x11, 0x11, 0x11),
            }
        } else {
            Pal {
                bg: c(0xFF, 0xFF, 0xFF),
                card: c(0xFF, 0xFF, 0xFF),
                stroke: c(0xEC, 0xEC, 0xEC),
                text: c(0x11, 0x11, 0x11),
                weak: c(0x6A, 0x6A, 0x6A),
                accent: c(0x11, 0x11, 0x11),
                warn: c(0xB5, 0x47, 0x0B),
                warn_soft: c(0xFB, 0xEF, 0xE7),
                ok: c(0x3B, 0x7A, 0x57),
                ok_soft: c(0xEE, 0xF5, 0xF0),
                subtle: c(0xF2, 0xF2, 0xF2),
                danger: c(0xB9, 0x1C, 0x1C),
                side: c(0xFA, 0xFA, 0xFA),
                hover: c(0xF5, 0xF5, 0xF5),
                sel: c(0xF2, 0xF2, 0xF2),
                body: c(0x22, 0x22, 0x22),
                neutral: c(0xCF, 0xCF, 0xCF),
                track: c(0xEC, 0xEC, 0xEC),
                on_accent: c(0xFF, 0xFF, 0xFF),
            }
        }
    }

    pub fn of(ui: &Ui) -> Pal {
        Pal::get(ui.visuals().dark_mode)
    }
}

/// The colour with a new alpha (for tinted backgrounds).
pub fn tint(c: Color32, alpha: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), alpha)
}

/// Linear blend from `a` to `b` (t = 0..1).
pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(l(a.r(), b.r()), l(a.g(), b.g()), l(a.b(), b.b()))
}

pub(crate) fn semibold_family() -> FontFamily {
    FontFamily::Name("semibold".into())
}

/// Semibold text (titles, section labels, buttons).
pub fn semi(text: impl Into<String>) -> RichText {
    RichText::new(text).family(semibold_family())
}

fn medium_family() -> FontFamily {
    FontFamily::Name("medium".into())
}

/// The text faces (`platform::fonts`). Without a medium one the semibold stands in for it.
#[derive(Default)]
pub struct Faces {
    pub regular: Option<Vec<u8>>,
    pub medium: Option<Vec<u8>>,
    pub semibold: Option<Vec<u8>>,
}

/// The faces in front, egui's defaults after them (symbols). Without the files everything falls back to egui's fonts.
fn font_definitions(faces: Faces, symbols: Option<Vec<u8>>) -> FontDefinitions {
    let mut fonts = FontDefinitions::default();
    // the symbols (Segoe UI Symbol on Windows) right behind the text faces: the text faces lack check marks, pencils and crosses
    if let Some(b) = symbols {
        fonts.font_data.insert("seguisym".into(), Arc::new(FontData::from_owned(b)));
        fonts.families.entry(FontFamily::Proportional).or_default().insert(0, "seguisym".into());
        // the terminal's fallback for Claude Code's spinner and mode glyphs (✻ ⏵ ⎿), behind the monospace face
        fonts.families.entry(FontFamily::Monospace).or_default().push("seguisym".into());
    }
    if let Some(b) = faces.regular {
        fonts.font_data.insert("text".into(), Arc::new(FontData::from_owned(b)));
        fonts.families.entry(FontFamily::Proportional).or_default().insert(0, "text".into());
    }
    let base = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    let (mut sb, mut md) = (base.clone(), base);
    if let Some(b) = faces.semibold {
        fonts.font_data.insert("text-semibold".into(), Arc::new(FontData::from_owned(b)));
        sb.insert(0, "text-semibold".into());
        if faces.medium.is_none() {
            md.insert(0, "text-semibold".into());
        }
    }
    if let Some(b) = faces.medium {
        fonts.font_data.insert("text-medium".into(), Arc::new(FontData::from_owned(b)));
        md.insert(0, "text-medium".into());
    }
    fonts.families.insert(semibold_family(), sb); // always defined, so "semibold" never panics
    fonts.families.insert(medium_family(), md);
    fonts
}

fn load_fonts(ctx: &egui::Context) {
    let found = crate::platform::fonts();
    let mut fonts = font_definitions(found.faces, found.symbols);
    if let Some(b) = found.caption {
        fonts.font_data.insert("caption".into(), Arc::new(FontData::from_owned(b)));
        fonts.families.insert(FontFamily::Name(crate::chrome::CAPTION_FAMILY.into()), vec!["caption".into()]);
    }
    ctx.set_fonts(fonts);
}

fn visuals(p: &Pal, mut v: Visuals) -> Visuals {
    v.panel_fill = p.bg;
    v.window_fill = p.card;
    v.extreme_bg_color = p.subtle; // text inputs
    v.faint_bg_color = p.subtle;
    v.window_stroke = Stroke::new(1.0_f32, p.stroke);
    v.window_corner_radius = CornerRadius::same(4);
    v.hyperlink_color = p.accent;
    v.selection.bg_fill = tint(p.accent, 70);
    v.selection.stroke = Stroke::new(1.0_f32, p.accent);
    let w = &mut v.widgets;
    for x in [&mut w.noninteractive, &mut w.inactive, &mut w.hovered, &mut w.active, &mut w.open] {
        x.corner_radius = CornerRadius::same(3);
        x.fg_stroke.color = p.text;
    }
    w.noninteractive.bg_fill = p.card;
    w.noninteractive.weak_bg_fill = p.card;
    w.noninteractive.bg_stroke = Stroke::new(1.0_f32, p.stroke);
    // buttons are ghosts until hovered; inputs get their outline from the hover stroke
    w.inactive.bg_fill = p.subtle;
    w.inactive.weak_bg_fill = Color32::TRANSPARENT;
    // the same stroke width in every state, and no expansion: a button never changes size when hovered
    w.inactive.bg_stroke = Stroke::new(1.0_f32, Color32::TRANSPARENT);
    let hover = p.hover;
    (w.hovered.bg_fill, w.hovered.weak_bg_fill, w.hovered.bg_stroke) = (hover, hover, Stroke::new(1.0_f32, mix(p.stroke, p.text, 0.25)));
    let press = p.sel;
    (w.active.bg_fill, w.active.weak_bg_fill, w.active.bg_stroke) = (press, press, Stroke::new(1.0_f32, p.accent));
    (w.open.bg_fill, w.open.weak_bg_fill) = (hover, hover);
    for x in [&mut w.noninteractive, &mut w.inactive, &mut w.hovered, &mut w.active, &mut w.open] {
        x.expansion = 0.0;
    }
    v
}

/// Body text size; meta is `TextStyle::Small`.
pub const BODY: f32 = 13.5;
pub const META: f32 = 12.0;
/// Small text of headers, chips, buttons and meters.
pub const SMALL: f32 = 12.5;
/// A row's title.
pub const ROW_TITLE: f32 = 13.5;
/// The preview's question or title.
pub const PREVIEW_TITLE: f32 = 21.0;
/// Height of a button.
pub const BTN_H: f32 = 24.0;

/// Fonts, both palettes, text sizes and spacing. Call once at startup.
pub fn install(ctx: &egui::Context) {
    load_fonts(ctx);
    ctx.set_visuals_of(Theme::Dark, visuals(&Pal::get(true), Visuals::dark()));
    ctx.set_visuals_of(Theme::Light, visuals(&Pal::get(false), Visuals::light()));
    ctx.all_styles_mut(|s| {
        s.text_styles = [
            (TextStyle::Heading, FontId::proportional(15.0)),
            (TextStyle::Body, FontId::proportional(BODY)),
            (TextStyle::Button, FontId::proportional(SMALL)),
            (TextStyle::Small, FontId::proportional(META)),
            (TextStyle::Monospace, FontId::monospace(BODY)),
        ]
        .into_iter()
        .collect();
        s.spacing.item_spacing = Vec2::new(8.0, 4.0);
        s.spacing.button_padding = Vec2::new(14.0, 4.0);
        s.spacing.interact_size.y = BTN_H;
        s.spacing.indent = 16.0;
    });
}

/// A box of its own (a form, the "MUTHUR stopped" notice): surface fill, 1 px border, 4 px radius, 12 px padding.
pub fn card_frame(p: &Pal) -> Frame {
    Frame::new().fill(p.card).stroke(Stroke::new(1.0_f32, p.stroke)).corner_radius(4).inner_margin(Margin::same(12))
}

/// A flat group of a section's rows (no card: the redesign has none). Rows draw their own dividers (`item_row`).
pub fn list_card<R>(ui: &mut Ui, _p: &Pal, add: impl FnOnce(&mut Ui) -> R) -> R {
    Frame::new()
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 0.0;
            add(ui)
        })
        .inner
}

/// A muted sentence (empty states, hints).
pub fn muted(ui: &mut Ui, p: &Pal, text: &str) {
    ui.horizontal(|ui| {
        ui.add_space(2.0);
        ui.label(RichText::new(text).small().color(p.weak));
    });
}

/// One row of a `list_card`: `left` (title, meta, notes) at the left, `right` (a pill, or Start and ✕) vertically centred
/// on the row at the right; `right_w` is the width `right` needs (0 for none). A hairline above unless `first`.
/// The row reaches both sides of its container; `pad_l` and `pad_r` keep its content off them.
pub fn item_row(ui: &mut Ui, p: &Pal, first: bool, (pad_l, pad_r): (i8, i8), right_w: f32, left: impl FnOnce(&mut Ui), right: impl FnOnce(&mut Ui)) {
    if !first {
        let r = ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), Sense::hover()).0;
        ui.painter().hline(r.x_range(), r.center().y, Stroke::new(1.0_f32, p.stroke));
    }
    Frame::new().inner_margin(Margin { left: pad_l, right: pad_r, top: 9, bottom: 9 }).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(10.0, 0.0);
            let left_w = (ui.available_width() - if right_w > 0.0 { right_w + 10.0 } else { 0.0 }).max(40.0);
            let h = ui
                .vertical(|ui| {
                    ui.set_width(left_w);
                    ui.spacing_mut().item_spacing.y = 2.0;
                    left(ui);
                })
                .response
                .rect
                .height();
            if right_w > 0.0 {
                // flush right and vertically centred; `right` adds its items from the right edge leftwards
                let width = ui.available_width().max(right_w);
                ui.allocate_ui_with_layout(Vec2::new(width, h.max(BTN_H)), egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    right(ui);
                });
            }
        });
    });
}

/// A row's title on one line: semibold, cut with "…" when it does not fit (the full title is the caller's tooltip, so egui's
/// own one for cut text is off: a row shows one tooltip, not two).
pub fn row_title(ui: &mut Ui, p: &Pal, text: &str) -> Response {
    ui.add(egui::Label::new(semi(text).size(ROW_TITLE).color(p.text)).truncate().show_tooltip_when_elided(false))
}

/// Where a task comes from (`GitHub #117`), small and muted. Nothing when all tasks are from one place.
pub fn source_mark(ui: &mut Ui, p: &Pal, s: Option<&mu_core::task_system::Source>) {
    if let Some(s) = s {
        ui.label(RichText::new(s.mark()).size(META).color(p.weak)).on_hover_text(format!("This task is from {}", s.name));
    }
}

/// `row_title` of a task, after the icon of the provider that holds it.
pub fn task_title(ui: &mut Ui, p: &Pal, system: Option<&str>, text: &str) -> Response {
    crate::icons::line(ui, ROW_TITLE, 6.0, |ui| {
        crate::icons::show(ui, p, system, crate::icons::SMALL, "Task in");
        row_title(ui, p, text)
    })
}

/// Width `text` needs on one line at `size` (semibold or regular).
pub fn text_w(ui: &Ui, text: &str, size: f32, bold: bool) -> f32 {
    let font = FontId::new(size, if bold { semibold_family() } else { FontFamily::Proportional });
    ui.fonts_mut(|f| f.layout_no_wrap(text.to_string(), font, Color32::WHITE).size().x)
}

/// A chip: 12.5 px text on a tinted fill, 3 px corners (green good news, orange problems, grey neutral).
pub fn chip(ui: &mut Ui, text: &str, fg: Color32, bg: Color32) -> Response {
    // a chip never breaks: in a wrapping row it moves to the next line when the rest of this one is too short
    let need = ui.fonts_mut(|f| f.layout_no_wrap(text.to_string(), FontId::proportional(SMALL), fg).size().x) + 16.0 + ui.spacing().item_spacing.x;
    if ui.layout().main_wrap() && ui.available_size_before_wrap().x < need {
        ui.end_row();
    }
    Frame::new()
        .fill(bg)
        .corner_radius(3)
        .inner_margin(Margin::symmetric(8, 2))
        .show(ui, |ui| ui.add(egui::Label::new(RichText::new(text).size(SMALL).color(fg)).wrap_mode(egui::TextWrapMode::Extend)))
        .response
}

fn button(text: RichText, fill: Color32, stroke: Stroke) -> egui::Button<'static> {
    egui::Button::new(text).fill(fill).stroke(stroke).corner_radius(3).min_size(Vec2::new(0.0, BTN_H))
}

/// Height of a preview footer button.
pub const BIG_BTN_H: f32 = 34.0;

/// `big_button` with the icon of a provider before its text.
pub fn provider_button(ui: &mut Ui, p: &Pal, provider: Option<&str>, text: &str) -> Response {
    let icon = crate::icons::in_button(ui.ctx(), provider, p.text);
    big(ui, p, icon, text, false, true)
}

/// A preview footer button: 34 px high, 14 px padding, 3 px corners; `primary` is the black decisive one.
pub fn big_button(ui: &mut Ui, p: &Pal, text: &str, primary: bool, enabled: bool) -> Response {
    big(ui, p, None, text, primary, enabled)
}

fn big(ui: &mut Ui, p: &Pal, icon: Option<egui::Image<'static>>, text: &str, primary: bool, enabled: bool) -> Response {
    let (fill, fg, stroke) = if primary {
        let fill = if enabled { p.accent } else { mix(p.accent, p.bg, 0.55) };
        (fill, p.on_accent, Stroke::new(1.0_f32, fill))
    } else {
        (p.card, p.text, Stroke::new(1.0_f32, mix(p.stroke, p.text, 0.12)))
    };
    let label = if primary { semi(text).size(BODY).color(fg) } else { RichText::new(text).size(BODY).color(fg) };
    ui.add_enabled(enabled, egui::Button::opt_image_and_text(icon, Some(label.into())).fill(fill).stroke(stroke).corner_radius(3).min_size(Vec2::new(0.0, BIG_BTN_H)))
        .on_hover_cursor(CursorIcon::PointingHand)
}

/// Something is running: a turning arc on a faint ring, centred in `width` (the width of the button it stands in for; 0
/// for just the ring) on the line of the text beside it. egui's own spinner shrinks to a dot twice per cycle.
pub fn spinner(ui: &mut Ui, p: &Pal, width: f32) -> Response {
    const R: f32 = 6.0;
    let (rect, r) = ui.allocate_exact_size(Vec2::new(width.max(2.0 * R + 4.0), BTN_H), Sense::hover());
    r.widget_info(|| egui::WidgetInfo::new(egui::accesskit::Role::ProgressIndicator));
    if ui.is_rect_visible(rect) {
        ui.ctx().request_repaint();
        let c = rect.center() + Vec2::new(0.0, optical_drop(ui, &FontId::proportional(META)));
        ui.painter().circle_stroke(c, R, Stroke::new(2.0_f32, mix(p.card, p.text, 0.18)));
        let start = ui.input(|i| i.time % 1.0) as f32 * std::f32::consts::TAU;
        let arc = (0..=16).map(|i| c + R * Vec2::angled(start + i as f32 / 16.0 * 0.3 * std::f32::consts::TAU)).collect();
        ui.painter().add(egui::Shape::line(arc, Stroke::new(2.0_f32, p.text)));
    }
    r
}

/// The one main action: the accent fill with white semibold text.
pub fn primary_button(ui: &mut Ui, p: &Pal, text: &str, enabled: bool) -> Response {
    let fill = if enabled { p.accent } else { mix(p.accent, p.bg, 0.55) };
    ui.add_enabled(enabled, button(semi(text).size(META).color(p.on_accent), fill, Stroke::new(1.0_f32, fill))).on_hover_cursor(CursorIcon::PointingHand)
}

/// Any other action: surface fill, thin border.
pub fn secondary_button(ui: &mut Ui, p: &Pal, text: &str, enabled: bool) -> Response {
    ui.add_enabled(enabled, button(semi(text).size(META).color(p.text), p.card, Stroke::new(1.0_f32, p.stroke))).on_hover_cursor(CursorIcon::PointingHand)
}

/// A text button: accent text, no chrome ("Keep").
pub fn text_button(ui: &mut Ui, p: &Pal, text: &str, enabled: bool) -> Response {
    ui.add_enabled(enabled, egui::Button::new(semi(text).size(META).color(p.accent)).frame(false).min_size(Vec2::new(0.0, BTN_H))).on_hover_cursor(CursorIcon::PointingHand)
}

/// A text button that warns ("Drop").
pub fn danger_text(ui: &mut Ui, p: &Pal, text: &str) -> Response {
    ui.add(egui::Button::new(semi(text).size(META).color(p.danger)).frame(false).min_size(Vec2::new(0.0, BTN_H))).on_hover_cursor(CursorIcon::PointingHand)
}

/// A clickable small text without button chrome.
pub fn link(ui: &mut Ui, text: &str, color: Color32) -> Response {
    ui.add(egui::Label::new(RichText::new(text).small().color(color)).sense(Sense::click())).on_hover_cursor(CursorIcon::PointingHand)
}

/// The icon of a deliverable.
#[derive(Clone, Copy, PartialEq)]
pub enum FileIcon {
    File,
    Web,
    /// A page of this provider: its own icon.
    Of(&'static str),
}

/// Stroke of the drawn icons (the same as the window's cross).
const ICON_STROKE: f32 = 1.3;

/// A 14 px outline icon centred on `c`: an attached file (a paper clip) or a web page (an arrow leaving a box).
pub fn file_icon(ui: &Ui, c: egui::Pos2, icon: FileIcon, color: Color32) {
    let painter = ui.painter();
    let s = Stroke::new(ICON_STROKE, color);
    let c = egui::pos2(painter.round_to_pixel_center(c.x), painter.round_to_pixel_center(c.y));
    let at = |x: f32, y: f32| c + Vec2::new(x, y);
    let line = |pts: Vec<egui::Pos2>| painter.add(egui::Shape::line(pts, s));
    match icon {
        FileIcon::File => {
            // one wire: three upright legs joined by half circles, turned 45 degrees
            let turn = |x: f32, y: f32| at((x - y) * std::f32::consts::FRAC_1_SQRT_2, (x + y) * std::f32::consts::FRAC_1_SQRT_2);
            let arc = |cx: f32, cy: f32, r: f32, from: f32| (0..=10).map(move |i| (from + std::f32::consts::PI * i as f32 / 10.0).sin_cos()).map(move |(sin, cos)| (cx + r * cos, cy + r * sin));
            let mut wire = vec![(3.4, -2.6)];
            wire.extend(arc(0.0, 3.0, 3.4, 0.0));
            wire.extend(arc(-1.0, -4.0, 2.4, std::f32::consts::PI));
            wire.extend(arc(0.1, 2.4, 1.3, 0.0));
            wire.push((-1.2, -2.2));
            line(wire.into_iter().map(|(x, y)| turn(x, y)).collect());
        }
        FileIcon::Of(id) => crate::icons::paint(ui, egui::Rect::from_center_size(c, Vec2::splat(crate::icons::NORMAL)), id, crate::icons::NORMAL, color),
        FileIcon::Web => {
            line(vec![at(-1.0, -4.0), at(-5.0, -4.0), at(-5.0, 5.0), at(4.0, 5.0), at(4.0, 1.0)]);
            line(vec![at(1.0, -5.0), at(5.0, -5.0), at(5.0, -1.0)]);
            line(vec![at(5.0, -5.0), at(-0.5, 0.5)]);
        }
    }
}

/// A file or web page of a task: its icon and name on one line, one click target. `reserve` is kept free on the right for
/// what follows; a longer name is cut with "…". Not `enabled`: grey and not clickable (the file is missing).
pub fn file_link(ui: &mut Ui, p: &Pal, icon: FileIcon, name: &str, enabled: bool, reserve: f32) -> Response {
    const ICON_W: f32 = 14.0 + 6.0;
    let font = FontId::proportional(BODY);
    let mut job = egui::text::LayoutJob::simple_singleline(name.to_string(), font.clone(), Color32::PLACEHOLDER);
    job.wrap = egui::text::TextWrapping::truncate_at_width((ui.available_width() - reserve - ICON_W).max(80.0));
    let g = ui.fonts_mut(|f| f.layout_job(job));
    let elided = g.elided;
    let (rect, r) = ui.allocate_exact_size(Vec2::new(ICON_W + g.size().x, BTN_H), if enabled { Sense::click() } else { Sense::hover() });
    r.widget_info(|| egui::WidgetInfo::labeled(egui::accesskit::Role::Link, enabled, name));
    let hot = enabled && r.hovered();
    let mid = rect.center().y + optical_drop(ui, &font);
    file_icon(ui, egui::pos2(rect.left() + 7.0, mid), icon, if hot { p.text } else { p.weak });
    let at = egui::pos2(rect.left() + ICON_W, rect.center().y - g.size().y / 2.0);
    let end = at + g.size();
    ui.painter().galley(at, g, if enabled { p.text } else { p.weak });
    if hot {
        ui.painter().hline(at.x..=end.x, end.y, Stroke::new(1.0_f32, p.text));
    }
    if r.has_focus() && kb_focus(ui.ctx()) {
        ui.painter().rect_stroke(rect.expand(2.0), 3.0, Stroke::new(2.0_f32, p.accent), egui::StrokeKind::Outside);
    }
    let r = if enabled { r.on_hover_cursor(CursorIcon::PointingHand) } else { r };
    if elided {
        r.on_hover_text(name)
    } else {
        r
    }
}

/// A frameless button (text carries its own style).
pub fn quiet_button(ui: &mut Ui, enabled: bool, text: RichText) -> Response {
    ui.add_enabled(enabled, egui::Button::new(text).frame(false))
}

/// Flip membership of `key` (expanded/collapsed state).
pub fn toggle(set: &mut HashSet<String>, key: &str) {
    if !set.remove(key) {
        set.insert(key.to_string());
    }
}

/// Where the visual middle of a line of text sits above its baseline, as a share of the font size: about half the
/// height of capitals and digits as they render (calibrated on screenshots of the titlebar). Text, bars, dots and chevrons on one row are centred on this line, not on the text's
/// line box (which also holds room for descenders, so centring on it puts the letters visibly low).
pub const OPTICAL_MID: f32 = 0.39;

/// The baseline of one line of `font`, measured from the top of its line box.
pub fn baseline(fonts_ui: &Ui, font: &egui::FontId) -> f32 {
    let g = fonts_ui.painter().layout_no_wrap("Hx0".into(), font.clone(), Color32::WHITE);
    g.rows.first().and_then(|r| r.row.glyphs.first().map(|gl| r.pos.y + gl.pos.y)).unwrap_or(g.size().y * 0.78)
}

/// How far below its line box's centre a line of `font` looks centred: add it to a shape that should line up with
/// text laid out by egui (labels, buttons), which centres the line box.
pub fn optical_drop(ui: &Ui, font: &egui::FontId) -> f32 {
    let h = ui.fonts_mut(|f| f.row_height(font));
    baseline(ui, font) - font.size * OPTICAL_MID - h / 2.0
}

/// Paint one line of text with its letters (not its line box) centred on `y`; `x` is its left, centre or right edge
/// per `align`. Returns the text's rect.
pub fn text_on_line(ui: &Ui, x: f32, y: f32, align: egui::Align, text: &str, font: egui::FontId, color: Color32) -> egui::Rect {
    let galley = ui.painter().layout_no_wrap(text.to_string(), font.clone(), color);
    let base = galley.rows.first().and_then(|r| r.row.glyphs.first().map(|gl| r.pos.y + gl.pos.y)).unwrap_or(galley.size().y * 0.78);
    let top = (y - (base - font.size * OPTICAL_MID)).round();
    let w = galley.size().x;
    let left = match align {
        egui::Align::Min => x,
        egui::Align::Center => x - w / 2.0,
        egui::Align::Max => x - w,
    };
    let rect = egui::Rect::from_min_size(egui::pos2(left, top), galley.size());
    ui.painter().galley(rect.min, galley, color);
    rect
}

/// Focus rings show only while the user moves with the keyboard (after Tab), not after a click.
pub fn kb_focus(ctx: &egui::Context) -> bool {
    ctx.data(|d| d.get_temp::<bool>(egui::Id::unique("kb-focus"))).unwrap_or(false)
}

/// Call once per frame: Tab turns focus rings on, a pointer press turns them off.
pub fn track_kb_focus(ctx: &egui::Context) {
    let (tab, press) = ctx.input(|i| (i.key_pressed(egui::Key::Tab), i.pointer.any_pressed()));
    if tab || press {
        ctx.data_mut(|d| d.insert_temp(egui::Id::unique("kb-focus"), tab));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toggle_flips() {
        let mut s = HashSet::new();
        toggle(&mut s, "a");
        assert!(s.contains("a"));
        toggle(&mut s, "a");
        assert!(s.is_empty());
    }

    #[test]
    fn mix_and_tint() {
        assert_eq!(mix(Color32::BLACK, Color32::WHITE, 0.0), Color32::BLACK);
        assert_eq!(mix(Color32::BLACK, Color32::WHITE, 1.0), Color32::WHITE);
        assert_eq!(tint(Color32::from_rgb(10, 20, 30), 255), Color32::from_rgb(10, 20, 30));
    }

    #[test]
    fn semibold_and_medium_always_defined() {
        let none = || Faces { regular: None, medium: None, semibold: None };
        let f = font_definitions(none(), None);
        assert!(!f.families[&semibold_family()].is_empty() && !f.families[&medium_family()].is_empty());
        // Segoe UI: the semibold face stands in for medium
        let f = font_definitions(Faces { regular: Some(vec![0]), medium: None, semibold: Some(vec![0]) }, None);
        assert_eq!(f.families[&FontFamily::Proportional][0], "text");
        assert_eq!(f.families[&semibold_family()][0], "text-semibold");
        assert_eq!(f.families[&medium_family()][0], "text-semibold");
        let f = font_definitions(Faces { regular: Some(vec![0]), medium: Some(vec![0]), semibold: Some(vec![0]) }, None);
        assert_eq!(f.families[&medium_family()][0], "text-medium");
    }

    #[test]
    fn the_light_palette_follows_the_brief() {
        let c = Color32::from_rgb;
        let l = Pal::get(false);
        assert_eq!((l.text, l.body, l.weak), (c(0x11, 0x11, 0x11), c(0x22, 0x22, 0x22), c(0x6A, 0x6A, 0x6A)));
        assert_eq!((l.stroke, l.hover, l.sel, l.side, l.bg), (c(0xEC, 0xEC, 0xEC), c(0xF5, 0xF5, 0xF5), c(0xF2, 0xF2, 0xF2), c(0xFA, 0xFA, 0xFA), Color32::WHITE));
        assert_eq!((l.accent, l.warn, l.warn_soft, l.ok, l.ok_soft), (c(0x11, 0x11, 0x11), c(0xB5, 0x47, 0x0B), c(0xFB, 0xEF, 0xE7), c(0x3B, 0x7A, 0x57), c(0xEE, 0xF5, 0xF0)));
        let d = Pal::get(true);
        assert_ne!(d.on_accent, d.accent, "primary buttons stay readable in dark mode");
    }
}
