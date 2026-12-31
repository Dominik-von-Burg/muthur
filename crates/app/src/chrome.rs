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
    Tasks,
    Refresh,
    PasteImage,
    Update,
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
/// left; numbers are what the agent CLI reported, nothing estimated.
pub fn meters(ctx_used: Option<u64>, ctx_limit: Option<u64>, limits: &[Window], now: i64) -> [Meter; 3] {
    let window = |label: &'static str, name: &str| match limits.iter().find(|w| w.name == name && w.active(now)) {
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

/// Keel / Mast in the 128-point viewBox of assets/logo.svg.
const LOGO: &[&[(u8, u8)]] = &[
    &[(7, 32), (48, 49), (48, 69), (7, 52)],
    &[(7, 62), (48, 79), (48, 99), (7, 82)],
    &[(121, 32), (121, 52), (80, 69), (80, 49)],
    &[(121, 62), (121, 82), (80, 99), (80, 79)],
    &[(56, 17), (72, 17), (72, 98), (64, 110), (56, 98)],
];
const LOGO_W: f32 = 18.0;

fn logo(ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(LOGO_W, TITLE_H), Sense::hover());
    let color = if ui.visuals().dark_mode { Color32::WHITE } else { Color32::BLACK };
    for polygon in LOGO {
        let points = polygon.iter().map(|&(x, y)| {
            rect.center() + Vec2::new(f32::from(x) - 64.0, f32::from(y) - 64.0) * (LOGO_W / 128.0)
        }).collect();
        ui.painter().add(egui::Shape::convex_polygon(points, color, Stroke::NONE));
    }
}

/// The text for tasks that are not up to date.
pub struct Mark {
    pub count: usize,
    /// It lasts, or nothing is known.
    pub warning: bool,
    pub tip: String,
}

impl Mark {
    /// The two differ in words, not only in colour. `short`: where there is no room for all of it.
    fn text(&self, short: bool) -> String {
        let projects = match (short, self.count) {
            (true, _) => "",
            (_, 1) => "project ",
            _ => "projects ",
        };
        format!("{} {projects}{}", self.count, if self.warning { "not updating" } else { "delayed" })
    }
}

fn mark(ui: &mut Ui, p: &Pal, m: &Mark, short: bool) -> Response {
    let r = tb_link(ui, p, &m.text(short), if m.warning { p.warn } else { p.weak });
    let name = format!("{}: {}", if m.warning { "Warning" } else { "Notice" }, m.tip);
    r.widget_info(|| egui::WidgetInfo::labeled(egui::accesskit::Role::Button, true, &name));
    r.on_hover_text(&m.tip)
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
    /// Projects whose tasks are not up to date (`notice`).
    pub tasks: Option<Mark>,
    pub meters: [Meter; 3],
    pub can_paste: bool,
    /// A newer version of MUTHUR can be installed: the button's text.
    pub update: Option<&'static str>,
}

fn text_w(ui: &Ui, text: &str, size: f32) -> f32 {
    ui.fonts_mut(|f| f.layout_no_wrap(text.to_string(), FontId::proportional(size), Color32::WHITE).size().x)
}

fn link_w(ui: &Ui, text: &str) -> f32 {
    text_w(ui, text, SMALL) + 16.0
}

/// A 28 px text button of the titlebar ("Queue 0").
fn tb_link(ui: &mut Ui, p: &Pal, text: &str, color: Color32) -> Response {
    let w = link_w(ui, text);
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

fn meter_w(ui: &Ui, m: &Meter, bar: bool) -> f32 {
    let val_w = text_w(ui, &m.text, SMALL).max(text_w(ui, "00% left", SMALL));
    text_w(ui, m.label, SMALL) + 8.0 + if bar { TRACK_W + 8.0 } else { 0.0 } + val_w
}

/// `bar`: with its bar; without, the label and the text say it.
fn meter_ui(ui: &mut Ui, p: &Pal, m: &Meter, bar: bool) {
    let low = m.low();
    let label_w = text_w(ui, m.label, SMALL);
    let track_w = if bar { TRACK_W + 8.0 } else { 0.0 };
    let (rect, r) = ui.allocate_exact_size(Vec2::new(meter_w(ui, m, bar), TITLE_H), Sense::hover());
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

/// The titlebar in `rect`. Returns the buttons clicked and where Queue / Scheduled / Backlog / Integrations / Warnings / the late projects sit (popups open under them).
pub fn titlebar(ui: &mut Ui, p: &Pal, rect: Rect, bar: &Bar) -> (Vec<Click>, [Rect; 6]) {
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
    let mut anchors = [Rect::NOTHING; 6];
    ui.scope_builder(egui::UiBuilder::new().max_rect(rect).layout(egui::Layout::left_to_right(egui::Align::Center)), |ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.add_space(crate::columns::EDGE);
        logo(ui);
        ui.add_space(10.0);
        let y = rect.center().y;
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
        // what the buttons on the left leave, and what the right side needs of it
        let room_beside = |ui: &Ui, short| ui.available_width() - bar.tasks.as_ref().map_or(0.0, |m| link_w(ui, &m.text(short)));
        let mut room = room_beside(ui, false);
        let paste = |narrow| if narrow { "Image" } else { "Paste image" };
        let gaps = |narrow| if narrow { (12.0, 14.0) } else { (18.0, 22.0) };
        let need = |ui: &Ui, meters: &[&Meter], narrow: bool, bars: bool| {
            let (first, between) = gaps(narrow);
            let shown = meters.iter().map(|m| meter_w(ui, m, bars)).sum::<f32>() + between * meters.len().saturating_sub(1) as f32;
            let links = bar.can_paste.then_some(paste(narrow)).into_iter().chain(bar.update).map(|t| link_w(ui, t)).sum::<f32>();
            3.0 * CONTROL_W + first + shown + 14.0 + links
        };
        let mut meters: Vec<&Meter> = bar.meters.iter().collect();
        // under about 1300 px, or without room, the meters move closer and "Paste image" shortens to "Image"
        let narrow = rect.width() < 1300.0 || need(ui, &meters, false, true) > room;
        // then the meters drop their bars, the late projects shorten, and last the meter with the most left goes
        let bars = rect.width() >= 1200.0 && need(ui, &meters, narrow, true) <= room;
        let short = need(ui, &meters, narrow, bars) > room;
        if short {
            room = room_beside(ui, true);
        }
        while need(ui, &meters, narrow, bars) > room {
            let left = |m: &Meter| m.left.unwrap_or(f64::INFINITY);
            let Some(most) = (0..meters.len()).max_by(|a, b| left(meters[*a]).total_cmp(&left(meters[*b]))) else { break };
            meters.remove(most);
        }
        if let Some(m) = &bar.tasks {
            let t = mark(ui, p, m, short);
            anchors[5] = t.rect;
            if t.clicked() {
                clicks.push(Click::Tasks);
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
            let (first, between) = gaps(narrow);
            ui.add_space(first);
            for (i, m) in meters.into_iter().rev().enumerate() {
                if i > 0 {
                    ui.add_space(between);
                }
                meter_ui(ui, p, m, bars);
            }
            ui.add_space(14.0);
            if bar.can_paste {
                let r = tb_link(ui, p, paste(narrow), p.weak).on_hover_text("Saves the clipboard image as a PNG and types its path into MUTHUR's prompt");
                if r.clicked() {
                    clicks.push(Click::PasteImage);
                }
            }
            if let Some(text) = bar.update {
                if tb_link(ui, p, text, p.accent).on_hover_text("A newer version of MUTHUR is available").clicked() {
                    clicks.push(Click::Update);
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
        assert_eq!(svg.matches("<polygon ").count(), LOGO.len());
        for polygon in LOGO {
            let points = polygon.iter().map(|(x, y)| format!("{x},{y}")).collect::<Vec<_>>().join(" ");
            assert!(svg.contains(&format!("points=\"{points}\"")));
        }
    }

    #[test]
    fn meters_show_what_is_left_and_turn_orange_below_a_fifth() {
        let now = 1_000_000;
        let w = |name: &'static str, used: f64| Window { name, used_pct: used, resets_at: Some(now + 3600), len_secs: 5 * 3600 };
        let [s, wk, c] = meters(Some(136_000), Some(150_000), &[w("Session", 18.4), w("Weekly", 84.1)], now);
        assert_eq!((s.label, s.text.as_str(), s.low()), ("Session", "82% left", false));
        assert_eq!((wk.label, wk.text.as_str(), wk.low()), ("Week", "16% left", true));
        assert_eq!((c.label, c.text.as_str(), c.tip.as_str(), c.low()), ("Context", "14k left", "136k of 150k used", true));
        let [s, _, c] = meters(None, None, &[], now);
        assert_eq!((s.text.as_str(), s.left, c.text.as_str()), ("–", None, "–"));
        assert!(!s.low() && !c.low(), "unknown is not low");
    }

    #[test]
    fn plan_meters_follow_updates_and_independent_missing_values() {
        let session = Window { name: "Session", used_pct: 62.0, resets_at: Some(8200), len_secs: 18_000 };
        let week = Window { name: "Weekly", used_pct: 25.0, resets_at: Some(173_800), len_secs: 604_800 };
        let [s, w, _] = meters(None, None, &[session.clone(), week], 1000);
        assert_eq!((s.text.as_str(), w.text.as_str()), ("38% left", "75% left"));
        assert!(s.tip.ends_with("resets in 2h 0m") && w.tip.ends_with("resets in 2d 0h"));

        let [s, w, _] = meters(None, None, &[session.clone()], 8200);
        assert_eq!((s.left, w.left), (None, None));
        let [s, w, _] = meters(None, None, &[Window { used_pct: 80.0, resets_at: None, ..session }], 8200);
        assert_eq!((s.text.as_str(), s.tip.as_str(), w.text.as_str()), ("20% left", "Session: 20% left", "–"));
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
    fn draw(bar: &Bar, width: f32) -> (Vec<Click>, [Rect; 6]) {
        let ctx = egui::Context::default();
        let mut out = (vec![], [Rect::NOTHING; 6]);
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
            tasks: None,
            meters: meters(Some(1), Some(10), &[], 0),
            can_paste: true,
            update: None,
        }
    }

    #[test]
    fn titlebar_buttons_sit_on_the_bars_centre_line_and_warnings_show_only_when_there_are_some() {
        for width in [1440.0, 1100.0] {
            let (clicks, [q, d, b, s, w, t]) = draw(&bar(0), width);
            assert!(clicks.is_empty());
            assert_eq!((q.center().y, b.center().y), (TITLE_H / 2.0, TITLE_H / 2.0), "Queue and Backlog share the titlebar's centre ({width})");
            assert!(q.right() <= d.left() && d.right() <= b.left() && b.right() <= s.left() && [d, s].iter().all(|r| r.center().y == TITLE_H / 2.0), "Queue, Scheduled, Backlog, Integrations");
            assert_eq!(w, Rect::NOTHING, "no Warnings button without warnings");
            assert_eq!(t, Rect::NOTHING, "no text while everything is up to date");
        }
        let (_, [_, quiet, ..]) = draw(&bar(0), 1100.0);
        let mark = Mark { count: 5, warning: true, tip: "Tasks of 5 projects last updated 14:32.".into() };
        let (_, [_, d, _, s, w, t]) = draw(&Bar { due: 1, tasks: Some(mark), ..bar(3) }, 1100.0);
        assert!(t.left() >= w.right() && t.center().y == TITLE_H / 2.0);
        assert!(d.width() > quiet.width(), "it says how many are due, not only in red");
        assert!(w.left() >= s.right() && w.center().y == TITLE_H / 2.0);
    }

    /// The painted texts of the titlebar, left to right.
    fn texts(bar: &Bar, width: f32, scale: f32) -> Vec<(String, Rect)> {
        fn add(shape: &egui::Shape, out: &mut Vec<(String, Rect)>) {
            match shape {
                egui::Shape::Text(t) => out.push((t.galley.text().to_string(), t.visual_bounding_rect())),
                egui::Shape::Vec(v) => v.iter().for_each(|s| add(s, out)),
                _ => {}
            }
        }
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let mut input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(width, 900.0))), ..Default::default() };
        input.viewports.get_mut(&input.viewport_id).unwrap().native_pixels_per_point = Some(scale);
        let out = ctx.run_ui(input, |ui| {
            titlebar(ui, &Pal::get(false), Rect::from_min_size(Pos2::ZERO, Vec2::new(width, TITLE_H)), bar);
        });
        let mut found = vec![];
        out.shapes.iter().for_each(|s| add(&s.shape, &mut found));
        found.sort_by(|a, b| a.1.left().total_cmp(&b.1.left()));
        found
    }

    #[test]
    fn waiting_and_warning_say_different_words() {
        let text = |count, warning| Mark { count, warning, tip: String::new() }.text(false);
        assert_eq!([text(1, false), text(5, false)], ["1 project delayed", "5 projects delayed"]);
        assert_eq!([text(1, true), text(5, true)], ["1 project not updating", "5 projects not updating"]);
        assert_eq!([false, true].map(|warning| Mark { count: 5, warning, tip: String::new() }.text(true)), ["5 delayed", "5 not updating"]);
    }

    #[test]
    fn nothing_overlaps_with_every_item_shown() {
        for width in [1080.0, 1199.0, 1299.0, 1440.0, 1920.0] {
            for scale in [1.0, 1.25, 1.5, 2.0] {
                for (warning, update) in [(false, "Update"), (true, "Update"), (true, "Downloading\u{2026}")] {
                    let found = texts(&Bar { update: Some(update), ..full(warning) }, width, scale);
                    for (a, b) in found.iter().zip(&found[1..]) {
                        assert!(a.1.right() + 6.0 <= b.1.left(), "{} over {} at {width} x{scale}: {found:?}", a.0, b.0);
                    }
                    assert!(found.last().unwrap().1.right() <= width);
                }
            }
        }
    }

    #[test]
    fn meters_stay_while_there_is_room_and_the_lowest_longest() {
        let labels = |bar: &Bar, width| texts(bar, width, 1.0).into_iter().map(|t| t.0).filter(|t| ["Session", "Week", "Context"].contains(&t.as_str())).collect::<Vec<_>>();
        let late = || Some(Mark { count: 5, warning: true, tip: String::new() });
        assert_eq!(labels(&Bar { tasks: late(), ..bar(0) }, 1200.0), ["Session", "Week", "Context"]);
        let mut full = Bar { tasks: late(), update: Some("Update"), ..bar(3) };
        full.meters[1].left = Some(0.1);
        let left = labels(&full, 1080.0);
        assert!(left.len() < 3 && left.contains(&"Week".to_string()), "{left:?}");
    }

    /// Everything at once, with long texts.
    fn full(warning: bool) -> Bar<'static> {
        let w = |name: &'static str| Window { name, used_pct: 0.0, resets_at: Some(3600), len_secs: 5 * 3600 };
        Bar {
            unknown: true,
            status: "Waiting",
            queue: 12,
            due: 12,
            backlog: 123,
            tasks: Some(Mark { count: 12, warning, tip: String::new() }),
            meters: meters(Some(1000), Some(200_000), &[w("Session"), w("Weekly")], 0),
            update: Some("Update"),
            ..bar(12)
        }
    }
}
