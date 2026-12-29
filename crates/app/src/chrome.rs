//! The window's chrome, all in one 40 px titlebar (the window has no other header): the MUTHUR mark (no name: the
//! window title "MUTHUR" names it for the taskbar and screen readers), MUTHUR's status, the Queue / Scheduled / Backlog / Integrations buttons, three meters of what is left (session, week, context) and the window controls.
//! The window is frameless, so the titlebar drags it and its edges resize it.
use crate::mu::Tone;
use crate::theme::{text_on_line, Pal, SMALL};
use eframe::egui::{self, Color32, CursorIcon, FontId, Id, Pos2, Rect, Response, Sense, Stroke, Ui, Vec2};
use mu_core::limits::Window;

pub const TITLE_H: f32 = 40.0;
/// A meter turns orange below this share left.
pub const LOW: f64 = 0.20;
const CONTROL_W: f32 = 46.0;
const CONTROL_H: f32 = 36.0;
/// The height of the resize edge at the window's top.
const TOP_EDGE: f32 = 3.0;
const TRACK_W: f32 = 56.0;
/// Width of the invisible resize edges of the frameless window.
const EDGE: f32 = 5.0;

/// A titlebar button that was clicked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Click {
    Queue,
    Scheduled,
    Backlog,
    Integrations,
    Warnings,
    Refresh,
    PasteImage,
}

/// One meter: label, share left 0..1 (None when unknown), the text after the bar and its tooltip.
#[derive(Clone, Debug, PartialEq)]
pub struct Meter {
    pub label: &'static str,
    pub left: Option<f64>,
    pub text: String,
    pub tip: String,
}

impl Meter {
    pub fn low(&self) -> bool {
        self.left.is_some_and(|l| l < LOW)
    }
}

/// "14k", "150k", "800".
fn k(n: u64) -> String {
    if n >= 1000 {
        format!("{}k", (n + 500) / 1000)
    } else {
        n.to_string()
    }
}

/// Session (5-hour) and Week (7-day) from the plan windows, Context from MUTHUR's own context window. All show what is
/// left; numbers are what the agent CLI reported to the statusline, nothing estimated.
pub fn meters(ctx_used: Option<u64>, ctx_limit: Option<u64>, limits: &[Window], now: i64) -> [Meter; 3] {
    let window = |label: &'static str, name: &str| match limits.iter().find(|w| w.name == name) {
        Some(w) => Meter { label, left: Some(w.left_pct() / 100.0), text: format!("{:.0}% left", w.left_pct()), tip: w.line(now) },
        None => Meter { label, left: None, text: "–".into(), tip: format!("{label}: no limit reported yet (it comes with MUTHUR's first answer, if the plan has one)") },
    };
    let context = match (ctx_used, ctx_limit.filter(|l| *l > 0)) {
        (Some(u), Some(l)) => {
            let left = l.saturating_sub(u);
            Meter { label: "Context", left: Some(left as f64 / l as f64), text: format!("{} left", k(left)), tip: format!("{} of {} used", k(u), k(l)) }
        }
        _ => Meter { label: "Context", left: None, text: "–".into(), tip: "MUTHUR's context: not reported yet".into() },
    };
    [window("Session", "Session"), window("Week", "Weekly"), context]
}

/// assets/logo.svg: the stroke's points and width, the dot's centre and radius, in units of its 128 x 128 box.
const LOGO: ([(f32, f32); 5], f32, (f32, f32), f32) = ([(24.0, 96.0), (24.0, 32.0), (64.0, 72.0), (104.0, 32.0), (104.0, 96.0)], 12.0, (64.0, 96.0), 6.0);
/// The app icon's tile (scripts/icons.py), in the same units: its margin and corner radius, the logo's size on it and
/// the width of its edge. Then its greys: the tile, the logo, the edge. The same in the light and the dark theme.
const TILE: (f32, f32, f32, f32) = (8.0, 32.0, 0.8, 4.0);
const TILE_GREYS: (u8, u8, u8) = (0x08, 0xF5, 0x8C);
/// The side of the tile in the titlebar.
const LOGO_W: f32 = 18.0;

/// The app icon, with its left edge and its middle at `at`.
fn logo(painter: &egui::Painter, at: Pos2) {
    let (line, width, dot, r) = LOGO;
    let (margin, radius, scale, edge) = TILE;
    let (back, mark, light) = TILE_GREYS;
    let unit = LOGO_W / (128.0 - 2.0 * margin);
    let tile = Rect::from_min_size(at - Vec2::new(0.0, LOGO_W / 2.0), Vec2::splat(LOGO_W));
    let rim = Stroke::new((edge * unit).max(1.0 / painter.pixels_per_point()), Color32::from_gray(light));
    painter.rect(tile, radius * unit, Color32::from_gray(back), rim, egui::StrokeKind::Inside);
    let color = Color32::from_gray(mark);
    let s = scale * unit;
    let pos = |(x, y): (f32, f32)| tile.center() + Vec2::new(x - 64.0, y - 64.0) * s;
    for w in line.windows(2) {
        painter.line_segment([pos(w[0]), pos(w[1])], Stroke::new(width * s, color));
    }
    // round caps and joins
    for p in line {
        painter.circle_filled(pos(p), width / 2.0 * s, color);
    }
    painter.circle_filled(pos(dot), r * s, color);
}

/// What the titlebar shows.
pub struct Bar<'a> {
    pub status: &'a str,
    pub tone: Tone,
    pub status_tip: String,
    pub queue: usize,
    /// A waiting task could not be started.
    pub queue_failed: bool,
    /// Recurring duties that are due and not started.
    pub due: usize,
    pub backlog: usize,
    /// Some project could not be read: the counts are at least that many, and 0 is not known.
    pub unknown: bool,
    pub warnings: usize,
    pub meters: [Meter; 3],
    pub can_paste: bool,
}

fn text_w(ui: &Ui, text: &str, size: f32) -> f32 {
    ui.fonts_mut(|f| f.layout_no_wrap(text.to_string(), FontId::proportional(size), Color32::WHITE).size().x)
}

/// A 28 px text button of the titlebar ("Queue 0").
fn tb_link(ui: &mut Ui, p: &Pal, text: &str, color: Color32) -> Response {
    let w = text_w(ui, text, SMALL) + 16.0;
    // the full bar height, so it shares the titlebar's centre line wherever the layout puts it; the hover is 28 px
    let (full, r) = ui.allocate_exact_size(Vec2::new(w, TITLE_H), Sense::click());
    let rect = Rect::from_center_size(full.center(), Vec2::new(w, 28.0));
    let hovered = r.hovered() || (r.has_focus() && crate::theme::kb_focus(ui.ctx()));
    if hovered {
        ui.painter().rect_filled(rect, 3.0, p.hover);
    }
    let c = if hovered && color == p.weak { p.text } else { color };
    text_on_line(ui, rect.center().x, rect.center().y, egui::Align::Center, text, FontId::proportional(SMALL), c);
    if r.has_focus() && crate::theme::kb_focus(ui.ctx()) {
        ui.painter().rect_stroke(rect, 3.0, Stroke::new(2.0, p.accent), egui::StrokeKind::Inside);
    }
    r.on_hover_cursor(CursorIcon::PointingHand)
}

/// Centre the visible glyphs on the meter's centre line. A lone dash sits lower than
/// capitals and digits on their shared baseline, so a fixed optical offset cannot align both.
fn meter_text(ui: &Ui, x: f32, y: f32, text: &str, color: Color32) {
    let painter = ui.painter();
    let galley = painter.layout_no_wrap(text.to_string(), FontId::proportional(SMALL), color);
    let mid = if galley.mesh_bounds.is_positive() { galley.mesh_bounds.center().y } else { galley.rect.center().y };
    let at = Pos2::new(x, y - mid);
    painter.galley(egui::emath::GuiRounding::round_to_pixels(at, painter.pixels_per_point()), galley, color);
}

/// `bar`: with its bar; without, the label and the text say it.
fn meter_ui(ui: &mut Ui, p: &Pal, m: &Meter, bar: bool) {
    let low = m.low();
    let label_w = text_w(ui, m.label, SMALL);
    let val_w = text_w(ui, &m.text, SMALL).max(text_w(ui, "00% left", SMALL));
    let track_w = if bar { TRACK_W + 8.0 } else { 0.0 };
    let (rect, r) = ui.allocate_exact_size(Vec2::new(label_w + 8.0 + track_w + val_w, TITLE_H), Sense::hover());
    // label, bar and value share one centre line: the letters' middle, not their line box's
    let y = rect.center().y;
    meter_text(ui, rect.left(), y, m.label, p.weak);
    let track = Rect::from_center_size(Pos2::new(rect.left() + label_w + 8.0 + TRACK_W / 2.0, y), Vec2::new(TRACK_W, 4.0));
    if bar {
        ui.painter().rect_filled(track, 2.0, p.track);
    }
    if let Some(l) = m.left.filter(|_| bar) {
        let fill = Rect::from_min_size(track.min, Vec2::new(TRACK_W * l.clamp(0.0, 1.0) as f32, 4.0));
        ui.painter().rect_filled(fill, 2.0, if low { p.warn } else { p.text });
    }
    meter_text(ui, rect.left() + label_w + 8.0 + track_w, y, &m.text, if low { p.warn } else { p.weak });
    r.on_hover_text(&m.tip);
}

#[derive(Clone, Copy, PartialEq)]
enum Control {
    Minimize,
    Maximize,
    Restore,
    Close,
}

/// The family of Windows' own icon font, which has the glyphs of its window buttons (theme.rs loads it).
pub const CAPTION_FAMILY: &str = "caption";

/// The window buttons take the colours, not the palette: as in the user's think app, and Windows' own red on close.
/// (fill, glyph) of a button that is at rest, hovered or pressed.
fn control_colors(dark: bool, close: bool, hovered: bool, pressed: bool) -> (Option<Color32>, Color32) {
    let hot = hovered || pressed;
    // The dark washes are what think shows, not the numbers in its code (white at 22 and 14): its older egui blends
    // them much brighter. Over the bar they come out as grey 103 hovered and 87 pressed, there and here.
    let wash = |grey, alpha| if dark { Color32::from_rgba_premultiplied(grey, grey, grey, alpha) } else { Color32::from_black_alpha(alpha) };
    let fill = hot.then(|| match (close, pressed) {
        (true, false) => Color32::from_rgb(196, 43, 28),
        (true, true) => Color32::from_rgb(139, 29, 20),
        (false, false) => wash(83, 22),
        (false, true) => wash(66, 14),
    });
    let glyph = if close && (dark || hot) {
        Color32::WHITE
    } else if dark {
        Color32::from_gray(if hot { 255 } else { 200 })
    } else {
        Color32::from_gray(43)
    };
    (fill, glyph)
}

/// The glyph of Windows' caption font, or thin strokes where that font is missing.
fn glyph(painter: &egui::Painter, rect: Rect, kind: Control, color: Color32) {
    let family = egui::FontFamily::Name(CAPTION_FAMILY.into());
    if painter.ctx().fonts(|f| f.definitions().families.contains_key(&family)) {
        let c = match kind {
            Control::Minimize => '\u{e921}',
            Control::Maximize => '\u{e922}',
            Control::Restore => '\u{e923}',
            Control::Close => '\u{e8bb}',
        };
        let galley = painter.layout_no_wrap(c.to_string(), FontId::new(13.0, family), color);
        let at = rect.center() - galley.rect.center().to_vec2();
        painter.galley(egui::emath::GuiRounding::round_to_pixels(at, painter.pixels_per_point()), galley, color);
        return;
    }
    let (m, h) = (rect.center(), 5.0);
    let s = Stroke::new(1.0, color);
    let line = |a: (f32, f32), b: (f32, f32)| {
        painter.line_segment([m + Vec2::new(a.0, a.1), m + Vec2::new(b.0, b.1)], s);
    };
    match kind {
        Control::Minimize => line((-h, 0.0), (h, 0.0)),
        Control::Maximize => {
            painter.rect_stroke(Rect::from_center_size(m, Vec2::splat(2.0 * h)), 0.0, s, egui::StrokeKind::Middle);
        }
        Control::Restore => {
            painter.rect_stroke(Rect::from_min_max(m + Vec2::new(-h, 2.0 - h), m + Vec2::new(h - 2.0, h)), 0.0, s, egui::StrokeKind::Middle);
            line((2.0 - h, -h), (h, -h));
            line((h, -h), (h, h - 2.0));
        }
        Control::Close => {
            line((-h, -h), (h, h));
            line((h, -h), (-h, h));
        }
    }
}

/// A window button, 46 x 36, flush with the window's top like Windows' own (the bar is 4 px higher).
fn control(ui: &mut Ui, kind: Control) -> Response {
    let (full, _) = ui.allocate_exact_size(Vec2::new(CONTROL_W, TITLE_H), Sense::hover());
    let rect = Rect::from_min_size(full.min, Vec2::new(CONTROL_W, CONTROL_H));
    let r = ui.interact(rect, ui.scope_id().with(("window-button", kind as u8)), Sense::click());
    let (mut hovered, mut pressed) = (r.hovered(), r.is_pointer_button_down_on());
    if matches!(kind, Control::Maximize | Control::Restore) {
        // Windows has the mouse over this one (platform/caption.rs); below the top resize edge, unless there is none
        let top = if kind == Control::Restore { 0.0 } else { TOP_EDGE };
        let native = crate::platform::maximize_button(Rect::from_min_max(rect.min + Vec2::new(0.0, top), rect.max), ui.ctx().pixels_per_point());
        (hovered, pressed) = (hovered || native.0, pressed || native.1);
    }
    let (fill, color) = control_colors(ui.visuals().dark_mode, kind == Control::Close, hovered, pressed);
    if let Some(fill) = fill {
        ui.painter().rect_filled(rect, 0.0, fill);
    }
    glyph(ui.painter(), rect, kind, color);
    match kind {
        Control::Minimize => r.on_hover_text("Minimize"),
        Control::Close => r.on_hover_text("Close"),
        // no tooltip: Windows shows its snap layouts there
        Control::Maximize | Control::Restore => r,
    }
}

/// The titlebar in `rect`. Returns the buttons clicked and where Queue / Scheduled / Backlog / Integrations / Warnings sit (popups open under them).
pub fn titlebar(ui: &mut Ui, p: &Pal, rect: Rect, bar: &Bar) -> (Vec<Click>, [Rect; 5]) {
    let ctx = ui.ctx().clone();
    let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
    ui.painter().rect_filled(rect, 0.0, p.bg);
    ui.painter().hline(rect.x_range(), rect.bottom() - 0.5, Stroke::new(1.0, p.stroke));
    // the empty titlebar drags the window; a double click maximizes or restores it
    let drag = ui.interact(rect, Id::unique("titlebar-drag"), Sense::click_and_drag());
    if drag.drag_started_by(egui::PointerButton::Primary) {
        ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
    }
    if drag.double_clicked() {
        ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
    }
    let mut clicks = vec![];
    let mut anchors = [Rect::NOTHING; 5];
    // under about 1300 px the meters move closer and "Paste image" shortens to "Image"
    let narrow = rect.width() < 1300.0;
    // near the smallest window the meters drop their bars, so the buttons on the left have room with all of them shown
    let tight = rect.width() < 1200.0;
    ui.scope_builder(egui::UiBuilder::new().max_rect(rect).layout(egui::Layout::left_to_right(egui::Align::Center)), |ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.add_space(crate::columns::EDGE);
        let y = rect.center().y;
        let (mark, _) = ui.allocate_exact_size(Vec2::new(LOGO_W, TITLE_H), Sense::hover());
        logo(ui.painter(), Pos2::new(mark.left(), y));
        ui.add_space(10.0);
        let dot = match bar.tone {
            Tone::Ok => p.ok,
            Tone::Warn => p.warn,
            Tone::Off => p.weak,
        };
        let status_w = text_w(ui, bar.status, SMALL);
        let (st_rect, st) = ui.allocate_exact_size(Vec2::new(6.0 + 6.0 + status_w, TITLE_H), Sense::click());
        ui.painter().circle_filled(Pos2::new(st_rect.left() + 3.0, y), 3.0, dot);
        text_on_line(ui, st_rect.left() + 12.0, y, egui::Align::Min, bar.status, FontId::proportional(SMALL), if bar.tone == Tone::Warn { p.warn } else { p.weak });
        let st = if bar.status_tip.is_empty() { st.on_hover_text("Click to refresh now") } else { st.on_hover_text(format!("{}\nClick to refresh now", bar.status_tip)) };
        if st.clicked() {
            clicks.push(Click::Refresh);
        }
        ui.add_space(16.0);
        ui.spacing_mut().item_spacing.x = 2.0;
        let q = tb_link(ui, p, &format!("Queue {}", crate::columns::count_text(bar.queue, bar.unknown)), if bar.queue_failed { p.warn } else { p.weak }).on_hover_text(if bar.queue_failed {
            "A task could not be started: see why"
        } else {
            "Tasks that wait to be started: change their order, hold one, or queue one"
        });
        anchors[0] = q.rect;
        if q.clicked() {
            clicks.push(Click::Queue);
        }
        let (text, color, tip) = match bar.due {
            0 => ("Scheduled".to_string(), p.weak, "Recurring duties and when each is next"),
            n => (format!("Scheduled {n}"), p.danger, "Recurring duties are due (the number): start or skip them"),
        };
        let d = tb_link(ui, p, &text, color).on_hover_text(tip);
        anchors[1] = d.rect;
        if d.clicked() {
            clicks.push(Click::Scheduled);
        }
        let b = tb_link(ui, p, &format!("Backlog {}", crate::columns::count_text(bar.backlog, bar.unknown)), p.weak).on_hover_text("Open work MUTHUR did not start: adopt or drop it");
        anchors[2] = b.rect;
        if b.clicked() {
            clicks.push(Click::Backlog);
        }
        let s = tb_link(ui, p, "Integrations", p.weak).on_hover_text("What MUTHUR works with, and its settings: agents, tasks, code hosts");
        anchors[3] = s.rect;
        if s.clicked() {
            clicks.push(Click::Integrations);
        }
        if bar.warnings > 0 {
            let w = tb_link(ui, p, &format!("Warnings {}", bar.warnings), p.warn);
            anchors[4] = w.rect;
            if w.clicked() {
                clicks.push(Click::Warnings);
            }
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            if control(ui, Control::Close).clicked() {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            if control(ui, if maximized { Control::Restore } else { Control::Maximize }).clicked() {
                ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
            }
            if control(ui, Control::Minimize).clicked() {
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
            }
            ui.add_space(if narrow { 12.0 } else { 18.0 });
            for (i, m) in bar.meters.iter().rev().enumerate() {
                if i > 0 {
                    ui.add_space(if narrow { 14.0 } else { 22.0 });
                }
                meter_ui(ui, p, m, !tight);
            }
            ui.add_space(14.0);
            if bar.can_paste {
                let r = tb_link(ui, p, if narrow { "Image" } else { "Paste image" }, p.weak).on_hover_text("Saves the clipboard image as a PNG and types its path into MUTHUR's prompt");
                if r.clicked() {
                    clicks.push(Click::PasteImage);
                }
            }
        });
    });
    (clicks, anchors)
}

/// Shown while the window waits to close: true for "Close now".
pub fn finishing(ctx: &egui::Context, p: &Pal) -> bool {
    let frame = crate::theme::card_frame(p).inner_margin(egui::Margin::same(22));
    egui::Modal::new(Id::unique("finishing"))
        .frame(frame)
        .show(ctx, |ui| {
            ui.set_width(380.0);
            ui.spacing_mut().item_spacing.y = 10.0;
            ui.label(crate::theme::semi(FINISHING_TITLE).size(crate::theme::BODY).color(p.text));
            ui.label(egui::RichText::new(FINISHING_TEXT).size(SMALL).color(p.weak));
            ui.add_space(6.0);
            crate::theme::big_button(ui, p, "Close now", false, true).clicked()
        })
        .inner
}

const FINISHING_TITLE: &str = "Finishing";
const FINISHING_TEXT: &str = "MUTHUR is still doing something, for example starting a worker. The window closes by itself when that is done. If you close it now, that may stay half done.";

/// Invisible edges and corners that resize the frameless window (not while maximized).
pub fn resize_edges(ctx: &egui::Context) {
    use egui::{viewport::ResizeDirection as D, ViewportCommand};
    if ctx.input(|i| i.viewport().maximized.unwrap_or(false)) {
        return;
    }
    let r = ctx.content_rect();
    let e = EDGE;
    let zones = [
        (Rect::from_min_max(r.left_top(), Pos2::new(r.left() + e, r.top() + e)), D::NorthWest, CursorIcon::ResizeNorthWest),
        (Rect::from_min_max(Pos2::new(r.right() - e, r.top()), Pos2::new(r.right(), r.top() + e)), D::NorthEast, CursorIcon::ResizeNorthEast),
        (Rect::from_min_max(Pos2::new(r.left(), r.bottom() - e), Pos2::new(r.left() + e, r.bottom())), D::SouthWest, CursorIcon::ResizeSouthWest),
        (Rect::from_min_max(Pos2::new(r.right() - e, r.bottom() - e), r.right_bottom()), D::SouthEast, CursorIcon::ResizeSouthEast),
        (Rect::from_min_max(Pos2::new(r.left() + e, r.top()), Pos2::new(r.right() - e, r.top() + TOP_EDGE)), D::North, CursorIcon::ResizeVertical),
        (Rect::from_min_max(Pos2::new(r.left() + e, r.bottom() - e), Pos2::new(r.right() - e, r.bottom())), D::South, CursorIcon::ResizeVertical),
        (Rect::from_min_max(Pos2::new(r.left(), r.top() + e), Pos2::new(r.left() + e, r.bottom() - e)), D::West, CursorIcon::ResizeHorizontal),
        (Rect::from_min_max(Pos2::new(r.right() - e, r.top() + e), Pos2::new(r.right(), r.bottom() - e)), D::East, CursorIcon::ResizeHorizontal),
    ];
    egui::Area::new(Id::unique("resize-edges")).order(egui::Order::Foreground).fixed_pos(r.min).interactable(true).show(ctx, |ui| {
        for (i, (zone, dir, cursor)) in zones.into_iter().enumerate() {
            let resp = ui.interact(zone, Id::unique(("resize", i)), Sense::drag()).on_hover_cursor(cursor);
            if resp.drag_started() {
                ctx.send_viewport_cmd(ViewportCommand::BeginResize(dir));
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_titlebar_draws_the_logo_of_the_svg() {
        let svg = include_str!("../../../assets/logo.svg");
        let (l, width, dot, r) = LOGO;
        // V, L and H are the segments between these points
        let path = format!("M{} {}V{}L{} {}L{} {}V{}", l[0].0, l[0].1, l[1].1, l[2].0, l[2].1, l[3].0, l[3].1, l[4].1);
        for part in [format!("d=\"{path}\""), format!("stroke-width=\"{width}\""), format!("cx=\"{}\"", dot.0), format!("cy=\"{}\"", dot.1), format!(" r=\"{r}\"")] {
            assert!(svg.contains(&part), "{part}");
        }
        assert!((l[1].0, l[4].0) == (l[0].0, l[3].0));
    }

    #[test]
    fn the_titlebar_draws_the_tile_of_the_app_icon() {
        let script = include_str!("../../../scripts/icons.py");
        let (margin, radius, scale, edge) = TILE;
        let (back, mark, light) = TILE_GREYS;
        for part in [format!("MARGIN, RADIUS, SCALE, EDGE = {margin}, {radius}, {scale}, {edge}"), format!("BLACK, WHITE, LIGHT = 0x{back:02X}, 0x{mark:02X}, 0x{light:02X}")] {
            assert!(script.contains(&part), "{part}");
        }
    }

    #[test]
    fn the_window_buttons_wash_on_hover_and_close_turns_red() {
        for dark in [true, false] {
            assert_eq!(control_colors(dark, false, false, false).0, None);
            assert_eq!(control_colors(dark, true, true, false), (Some(Color32::from_rgb(196, 43, 28)), Color32::WHITE));
            assert_eq!(control_colors(dark, true, true, true), (Some(Color32::from_rgb(139, 29, 20)), Color32::WHITE));
            let (hover, pressed) = (control_colors(dark, false, true, false).0, control_colors(dark, false, true, true).0);
            assert!(hover.unwrap().a() > pressed.unwrap().a());
        }
        assert_eq!((control_colors(true, false, false, false).1, control_colors(false, true, false, false).1), (Color32::from_gray(200), Color32::from_gray(43)));
    }

    #[test]
    fn meters_show_what_is_left_and_turn_orange_below_a_fifth() {
        let now = 1_000_000;
        let w = |name: &'static str, used: f64| Window { name, used_pct: used, resets_at: now + 3600, len_secs: 5 * 3600 };
        let [s, wk, c] = meters(Some(136_000), Some(150_000), &[w("Session", 18.4), w("Weekly", 84.1)], now);
        assert_eq!((s.label, s.text.as_str(), s.low()), ("Session", "82% left", false));
        assert_eq!((wk.label, wk.text.as_str(), wk.low()), ("Week", "16% left", true));
        assert_eq!((c.label, c.text.as_str(), c.tip.as_str(), c.low()), ("Context", "14k left", "136k of 150k used", true));
        let [s, _, c] = meters(None, None, &[], now);
        assert_eq!((s.text.as_str(), s.left, c.text.as_str()), ("–", None, "–"));
        assert!(!s.low() && !c.low(), "unknown is not low");
    }

    #[test]
    fn meters_align_visible_text_and_track_when_known_or_unknown() {
        fn bounds(shape: &egui::Shape, track: Color32, texts: &mut Vec<Rect>, tracks: &mut Vec<Rect>) {
            match shape {
                egui::Shape::Text(t) => texts.push(t.visual_bounding_rect()),
                egui::Shape::Rect(r) if r.fill == track => tracks.push(r.rect),
                egui::Shape::Vec(v) => v.iter().for_each(|s| bounds(s, track, texts, tracks)),
                _ => {}
            }
        }
        let p = Pal::get(true);
        for scale in [1.0, 1.25, 1.5, 2.0] {
            let ctx = egui::Context::default();
            crate::theme::install(&ctx);
            for bar in [true, false] {
                for (label, value, left) in [("Session", "–", None), ("Session", "82% left", Some(0.82)), ("Week", "–", None), ("Context", "–", None), ("Context", "14k left", Some(0.14))] {
                    let m = Meter { label, left, text: value.into(), tip: String::new() };
                    let mut input = egui::RawInput::default();
                    input.viewports.get_mut(&input.viewport_id).unwrap().native_pixels_per_point = Some(scale);
                    let mut y = 0.0;
                    let out = ctx.run_ui(input, |ui| {
                        // A small horizontal UI, as in the titlebar, gives the meter its entire height.
                        ui.allocate_ui_with_layout(Vec2::new(280.0, TITLE_H), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            y = ui.max_rect().center().y;
                            meter_ui(ui, &p, &m, bar);
                        });
                    });
                    let (mut texts, mut tracks) = (vec![], vec![]);
                    out.shapes.iter().for_each(|s| bounds(&s.shape, p.track, &mut texts, &mut tracks));
                    assert_eq!(texts.len(), 2);
                    assert_eq!(tracks.len(), if bar { 1 } else { 0 });
                    let centre = tracks.first().map_or(y, |r| r.center().y);
                    for r in texts {
                        assert!((r.center().y - centre).abs() <= 1.0 / scale, "{label} {value} at {scale}: {r:?} vs {centre}");
                    }
                }
            }
        }
    }

    /// Draw the titlebar headlessly (no window) and return what it reports.
    fn draw(bar: &Bar, width: f32) -> (Vec<Click>, [Rect; 5]) {
        let ctx = egui::Context::default();
        let mut out = (vec![], [Rect::NOTHING; 5]);
        let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(width, 900.0))), ..Default::default() };
        let _ = ctx.run_ui(input, |ui| {
            let p = Pal::get(false);
            out = titlebar(ui, &p, Rect::from_min_size(Pos2::ZERO, Vec2::new(width, TITLE_H)), bar);
        });
        out
    }

    fn bar(warnings: usize) -> Bar<'static> {
        Bar {
            unknown: false,
            status: "Busy",
            tone: Tone::Ok,
            status_tip: String::new(),
            queue: 2,
            queue_failed: false,
            due: 0,
            backlog: 5,
            warnings,
            meters: meters(Some(1), Some(10), &[], 0),
            can_paste: true,
        }
    }

    #[test]
    fn titlebar_buttons_sit_on_the_bars_centre_line_and_warnings_show_only_when_there_are_some() {
        for width in [1440.0, 1100.0] {
            let (clicks, [q, d, b, s, w]) = draw(&bar(0), width);
            assert!(clicks.is_empty());
            assert_eq!((q.center().y, b.center().y), (TITLE_H / 2.0, TITLE_H / 2.0), "Queue and Backlog share the titlebar's centre ({width})");
            assert!(q.right() <= d.left() && d.right() <= b.left() && b.right() <= s.left() && [d, s].iter().all(|r| r.center().y == TITLE_H / 2.0), "Queue, Scheduled, Backlog, Integrations");
            assert_eq!(w, Rect::NOTHING, "no Warnings button without warnings");
        }
        let (_, [_, quiet, ..]) = draw(&bar(0), 1100.0);
        let (_, [_, d, _, s, w]) = draw(&Bar { due: 1, ..bar(3) }, 1100.0);
        assert!(d.width() > quiet.width(), "it says how many are due, not only in red");
        assert!(w.left() >= s.right() && w.center().y == TITLE_H / 2.0);
    }

    #[test]
    fn text_is_placed_by_its_letters_not_its_line_box() {
        let ctx = egui::Context::default();
        let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
            let font = FontId::proportional(12.5);
            let r = text_on_line(ui, 10.0, 20.0, egui::Align::Min, "82% left", font.clone(), Color32::BLACK);
            let base = r.top() + crate::theme::baseline(ui, &font);
            // the letters' middle (baseline minus the optical share of the size) is on the line, to the pixel
            assert!((base - 12.5 * crate::theme::OPTICAL_MID - 20.0).abs() <= 0.5, "{base}");
            let right = text_on_line(ui, 100.0, 20.0, egui::Align::Max, "14k", font, Color32::BLACK);
            assert!((right.right() - 100.0).abs() < 0.01 && right.top() == r.top());
        });
    }
}
