//! The two side columns: collapsible sections (title left, count right, a chevron that turns when open) with compact
//! three-line rows. Rows only select: every action is in the preview window they open.
use crate::board::{Entry, Group};
use crate::icons;
use crate::live::{self, TaskLive};
use crate::motion;
use crate::theme::{semi, text_on_line, tint, Pal, META, ROW_TITLE, SMALL};
use eframe::egui::{self, Color32, FontId, Id, Pos2, Rect, Response, Sense, Shape, Stroke, Ui, Vec2};

pub const SECTION_H: f32 = 40.0;
/// The left edge every element of the left column shares: 20 px from the window's side.
pub const EDGE: f32 = 20.0;
/// Rows' hover and selection background sits 6 px in from the column's sides; their text starts at `EDGE`.
pub const LIST_PAD: f32 = 6.0;
/// A row's inner padding: `EDGE` less the background's inset.
pub const ROW_PAD: f32 = EDGE - LIST_PAD;

/// A section header: 40 px, the title (12.5 px semibold), the count on the right and a chevron. `flash` (0..1) tints it
/// (the Answered header right after a decision). Returns true when clicked.
pub fn section_head(ui: &mut Ui, p: &Pal, id: Id, title: &str, count: &str, open: bool, flash: f32) -> bool {
    let (rect, r) = ui.allocate_exact_size(Vec2::new(ui.available_width(), SECTION_H), Sense::click());
    if flash > 0.0 {
        ui.painter().rect_filled(rect, 0.0, tint(p.sel, (255.0 * flash) as u8));
    }
    if r.hovered() {
        ui.painter().rect_filled(rect, 0.0, tint(p.hover, 160));
    }
    let y = rect.center().y;
    // title, count and chevron share the letters' centre line
    text_on_line(ui, rect.left() + EDGE, y, egui::Align::Min, title, FontId::new(SMALL, egui::FontFamily::Name("semibold".into())), p.text);
    let chev = Pos2::new(rect.right() - EDGE - 6.0, y);
    chevron(ui, chev, Turn::of(open), p.weak);
    text_on_line(ui, chev.x - 6.0 - 8.0, y, egui::Align::Max, count, FontId::proportional(SMALL), p.weak);
    if r.has_focus() && crate::theme::kb_focus(ui.ctx()) {
        ui.painter().rect_stroke(rect.shrink(1.0), 3.0, Stroke::new(2.0, p.accent), egui::StrokeKind::Inside);
    }
    let _ = id;
    r.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}

/// Where a chevron points.
#[derive(Clone, Copy, PartialEq)]
pub enum Turn {
    Right,
    Down,
    Left,
}

impl Turn {
    /// Right, or down when open.
    fn of(open: bool) -> Turn {
        if open {
            Turn::Down
        } else {
            Turn::Right
        }
    }
}

/// A 12 px chevron.
pub fn chevron(ui: &Ui, c: Pos2, turn: Turn, color: Color32) {
    let s = Stroke::new(1.4, color);
    let pts = match turn {
        Turn::Down => vec![Pos2::new(c.x - 3.5, c.y - 1.5), Pos2::new(c.x, c.y + 2.0), Pos2::new(c.x + 3.5, c.y - 1.5)],
        Turn::Right => vec![Pos2::new(c.x - 1.5, c.y - 3.5), Pos2::new(c.x + 2.0, c.y), Pos2::new(c.x - 1.5, c.y + 3.5)],
        Turn::Left => vec![Pos2::new(c.x + 1.5, c.y - 3.5), Pos2::new(c.x - 2.0, c.y), Pos2::new(c.x + 1.5, c.y + 3.5)],
    };
    ui.painter().add(Shape::line(pts, s));
}

/// The same chevron as `CollapsingHeader`'s open/close indicator (`.icon(chevron_icon)`).
pub fn chevron_icon(ui: &mut Ui, openness: f32, r: &Response) {
    let p = Pal::of(ui);
    chevron(ui, r.rect.center(), Turn::of(openness > 0.5), p.weak);
}

/// What a row draws on its third line.
pub enum Third<'a> {
    Text(&'a str),
    Live { live: Option<&'a TaskLive>, dot: Color32, idle_word: &'a str, reduced: bool, now: f32 },
}

/// One compact row: repo and tag (12 px grey; the tag orange when `warn`), the title (500 weight, at most two lines) and
/// the third line. Hover and selection tint it light grey. Clickable and focusable (Tab, Enter).
pub fn row(ui: &mut Ui, p: &Pal, e: &Entry, selected: bool, flash: f32, third: Third) -> Response {
    let width = ui.available_width();
    let bg = ui.painter().add(Shape::Noop);
    // Even equally sized meta lines have asymmetric visible ink: their line boxes
    // leave space for ascenders and descenders. Compensate optically inside the
    // highlight, without changing its total height or the spacing between rows.
    // Two points is half the ~3 px imbalance measured on the default font.
    let inner = egui::Frame::new().inner_margin(egui::Margin { left: ROW_PAD as i8, right: ROW_PAD as i8, top: 9, bottom: 13 }).show(ui, |ui| {
        ui.set_width(width - 2.0 * ROW_PAD);
        ui.spacing_mut().item_spacing.y = 2.0;
        // Use a text-height line here as on the third line. A plain horizontal reserves
        // a button's height, leaving extra space above the title inside the highlight.
        icons::line(ui, META, 6.0, |ui| {
            icons::show(ui, p, e.system, icons::SMALL, "Task in");
            let from = if e.source.is_empty() { e.repo.clone() } else { format!("{} \u{b7} {}", e.repo, e.source) };
            ui.add(egui::Label::new(egui::RichText::new(from).size(META).color(p.weak)).truncate());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(egui::RichText::new(&e.tag).size(META).color(if e.warn { p.warn } else { p.weak }));
            });
        });
        let mut job =
            egui::text::LayoutJob::single_section(e.title.clone(), egui::TextFormat { font_id: FontId::new(ROW_TITLE, egui::FontFamily::Name("medium".into())), color: p.text, ..Default::default() });
        job.wrap.max_width = ui.available_width();
        job.wrap.max_rows = 2;
        let galley = ui.fonts_mut(|f| f.layout_job(job));
        ui.label(galley);
        match third {
            Third::Text(t) => {
                icons::line(ui, META, 6.0, |ui| {
                    icons::show(ui, p, e.by, icons::SMALL, "");
                    ui.add(egui::Label::new(egui::RichText::new(t).size(META).color(p.weak)).truncate());
                });
            }
            Third::Live { live, dot, idle_word, reduced, now } => {
                // no provider icon: every worker runs on the same one
                icons::line(ui, META, 0.0, |ui| {
                    live_line(ui, p, live, dot, idle_word, reduced, now);
                });
            }
        }
    });
    let rect = inner.response.rect;
    let r = ui.interact(rect, Id::unique(("row", e.group as u8, &e.key)), Sense::click());
    let fill = if selected {
        p.sel
    } else if r.hovered() {
        p.hover
    } else if flash > 0.0 {
        tint(p.sel, (255.0 * flash) as u8)
    } else {
        Color32::TRANSPARENT
    };
    ui.painter().set(bg, Shape::rect_filled(rect, 3.0, fill));
    if r.has_focus() && crate::theme::kb_focus(ui.ctx()) {
        ui.painter().rect_stroke(rect, 3.0, Stroke::new(2.0, p.accent), egui::StrokeKind::Inside);
    }
    r.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Running rows' third line: status dot (pulsing while tokens arrive), the rate, a 20-bar graph of the last seconds and the count.
fn live_line(ui: &mut Ui, p: &Pal, live: Option<&TaskLive>, dot: Color32, idle_word: &str, reduced: bool, now: f32) {
    let rate = live.map_or(0.0, TaskLive::rate);
    let rate_text = if rate > 0.0 { format!("+{} a min", live::fmt_k(rate)) } else { idle_word.to_string() };
    // The surrounding icons::line sets a text-height slot, just like the row's first line.
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), ui.spacing().interact_size.y), Sense::hover());
    let y = rect.center().y;
    let d = Pos2::new(rect.left() + 3.0, y);
    if live.is_some_and(TaskLive::live) && !reduced {
        let (grow, alpha) = motion::pulse(now);
        ui.painter().circle_filled(d, 3.0 + grow, tint(p.ok, (255.0 * alpha) as u8));
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(33));
    }
    ui.painter().circle_filled(d, 3.0, dot);
    // dot, rate, graph and count share the letters' centre line; the graph's bars stand on the text's baseline
    text_on_line(ui, rect.left() + 14.0, y, egui::Align::Min, &rate_text, FontId::proportional(META), p.weak);
    let tokens = live.map_or("0".to_string(), TaskLive::total_text);
    text_on_line(ui, rect.right(), y, egui::Align::Max, &tokens, FontId::proportional(META), p.text);
    let base = (y + META * crate::theme::OPTICAL_MID).round();
    let painter = ui.painter();
    // 20 bars of 2 px with 1 px gaps, right-aligned before the 44 px count
    let hist: Vec<u64> = live.map(|l| l.hist.iter().copied().collect()).unwrap_or_default();
    let pad = live::BUCKETS.saturating_sub(hist.len());
    let max = hist.iter().copied().max().unwrap_or(0).max(1400) as f32;
    let right = rect.right() - 44.0 - 8.0;
    let left = right - live::BUCKETS as f32 * 3.0;
    for i in 0..live::BUCKETS {
        let v = if i < pad { 0 } else { hist[i - pad] };
        let h = (v as f32 / max * 11.0).round().max(2.0);
        let x = left + i as f32 * 3.0;
        let bar = Rect::from_min_max(Pos2::new(x, base - h), Pos2::new(x + 2.0, base));
        painter.rect_filled(bar, 1.0, if v > 0 { p.text } else { p.neutral.gamma_multiply(0.8) });
    }
}

/// The empty sentence of a group.
pub fn empty_text(g: Group) -> &'static str {
    match g {
        Group::Need => "You\u{2019}re caught up.",
        Group::Answered => "No answered requests.",
        Group::Earlier => "Nothing yet.",
        Group::Verify => "Nothing to check.",
        Group::Running => "No open tasks.",
        Group::Due => "Nothing is due.",
    }
}

/// In place of a group's empty sentence, and above its rows, while a project's tasks could not be read: the list is not
/// known to be whole. None: the group does not come from the projects' tasks, or everything was read.
/// `old`: its last tasks are shown, only not as they are now.
pub fn unknown_text(g: Group, unknown: Option<&str>, old: bool) -> Option<String> {
    let what = match g {
        // MUTHUR's own record of what you answered: always known
        Group::Answered | Group::Earlier => return None,
        _ if old => "Changes since then are missing.",
        Group::Need => "Something may wait for you there.",
        Group::Verify => "Something may be there to check.",
        Group::Running => "Its tasks are not shown.",
        Group::Due => "Something may be due there.",
    };
    unknown.map(|u| format!("{u} {what}"))
}

/// A titlebar count: `0` only when it is known to be none.
pub fn count_text(n: usize, unknown: bool) -> String {
    match (n, unknown) {
        (n, false) => n.to_string(),
        (0, true) => "?".into(),
        (n, true) => format!("{n}+"),
    }
}

/// The line that says a list is not known to be whole. `failed`: a project could not be read, which is a warning.
pub fn unknown(ui: &mut Ui, p: &Pal, text: &str, failed: bool) {
    egui::Frame::new().inner_margin(egui::Margin::symmetric(EDGE as i8, 10)).show(ui, |ui| {
        ui.add(egui::Label::new(egui::RichText::new(text).size(crate::theme::BODY).color(if failed { p.warn } else { p.weak })).wrap());
    });
}

pub fn empty(ui: &mut Ui, p: &Pal, g: Group) {
    egui::Frame::new().inner_margin(egui::Margin::symmetric(EDGE as i8, 10)).show(ui, |ui| {
        ui.label(egui::RichText::new(empty_text(g)).size(crate::theme::BODY).color(p.weak));
    });
}

/// Text in a titlebar popup starts this far from its sides; rows, dividers and the scrollbar reach them.
pub const POPUP_PAD: i8 = 16;
/// Where a popup group's name and its rows' text start: right of the group's chevron.
pub const GROUP_TEXT: i8 = POPUP_PAD + 18;

/// Popup content that is not a row: kept off the popup's sides.
pub fn padded<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    egui::Frame::new()
        .inner_margin(egui::Margin::symmetric(POPUP_PAD, 0))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
        .inner
}

/// A titlebar popup at `pos`: the header stays, the body scrolls below it with its scrollbar on the popup's edge.
/// `state` is handed to both. Returns the popup's rect and the scrolling part's.
#[allow(clippy::too_many_arguments)]
pub fn popup_window<S>(
    ctx: &egui::Context,
    p: &Pal,
    pos: Pos2,
    width: f32,
    max_h: f32,
    salt: &str,
    state: &mut S,
    header: impl FnOnce(&mut S, &mut Ui),
    body: impl FnOnce(&mut S, &mut Ui),
) -> (Rect, Rect) {
    let area = egui::Area::new(Id::unique("titlebar-popup")).order(egui::Order::Foreground).fixed_pos(pos).show(ctx, |ui| {
        egui::Frame::new()
            .fill(p.card)
            .stroke(Stroke::new(1.0, crate::theme::mix(p.stroke, p.text, 0.12)))
            .corner_radius(4)
            .shadow(egui::Shadow { offset: [0, 8], blur: 24, spread: 0, color: Color32::from_black_alpha(22) })
            .show(ui, |ui| {
                ui.set_width(width);
                ui.set_max_height(max_h);
                header(state, ui);
                egui::ScrollArea::vertical()
                    .id_salt(("popup", salt))
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        body(state, ui);
                        ui.add_space(8.0);
                    })
                    .inner_rect
            })
            .inner
    });
    (area.response.rect, area.inner)
}

/// A collapsible group's header inside a popup (open at first): chevron and muted name, as wide as the popup. Draw the
/// group's body with the returned state.
pub fn group_head(ui: &mut Ui, p: &Pal, id: Id, text: &str) -> egui::collapsing_header::CollapsingState {
    let mut state = egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, true);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 28.0), Sense::hover());
    let r = ui.interact(rect, id.with("head"), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
    r.widget_info(|| egui::WidgetInfo::labeled(egui::accesskit::Role::DisclosureTriangle, ui.is_enabled(), text));
    if r.clicked() {
        state.toggle(ui);
    }
    if r.hovered() {
        ui.painter().rect_filled(rect, 0.0, tint(p.hover, 160));
    }
    let y = rect.center().y;
    chevron(ui, Pos2::new(rect.left() + POPUP_PAD as f32 + 6.0, y), Turn::of(state.is_open()), p.weak);
    text_on_line(ui, rect.left() + GROUP_TEXT as f32, y, egui::Align::Min, text, FontId::new(META, egui::FontFamily::Name("semibold".into())), p.weak);
    if r.has_focus() && crate::theme::kb_focus(ui.ctx()) {
        ui.painter().rect_stroke(rect.shrink(1.0), 3.0, Stroke::new(2.0, p.accent), egui::StrokeKind::Inside);
    }
    state
}

/// Title of the popups without a header of their own (Backlog, Warnings).
pub fn popup_title(ui: &mut Ui, p: &Pal, title: &str) {
    ui.add_space(14.0);
    padded(ui, |ui| ui.label(semi(title).size(SMALL).color(p.text)));
    ui.add_space(6.0);
}

/// The Running header's count: the combined rate, or "idle".
pub fn running_count(rates: impl Iterator<Item = f64>) -> String {
    let total: f64 = rates.sum();
    if total > 0.0 {
        format!("{} a minute", live::fmt_k(total))
    } else {
        "idle".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// chief-ap6: a project that could not be read is never shown as "nothing".
    #[test]
    fn an_unread_project_is_unknown_not_caught_up() {
        let snap = |unread: Vec<(String, String)>| mu_core::snapshot::Snapshot { data: serde_json::json!({"projects": {}}), inbox: mu_core::inbox::Inbox { unread, ..Default::default() } };
        let board = |s| crate::board::build(&s, &crate::board::Input::default());
        let read = board(snap(vec![]));
        assert_eq!((read.unknown.clone(), unknown_text(Group::Need, read.unknown.as_deref(), false)), (None, None));
        assert_eq!((count_text(0, false), count_text(3, false)), ("0".to_string(), "3".to_string()));
        let b = board(snap(vec![("shop".into(), "bd timed out".into()), ("reports".into(), "bd failed".into())]));
        let need = unknown_text(Group::Need, b.unknown.as_deref(), false).unwrap();
        assert_eq!(need, "Could not read the tasks of shop, reports. What waits there is unknown. Something may wait for you there.");
        for g in [Group::Need, Group::Verify, Group::Running, Group::Due] {
            let t = unknown_text(g, b.unknown.as_deref(), false).unwrap();
            assert!(t.contains("unknown") && !t.contains(empty_text(g)), "{t}");
        }
        // what you answered is MUTHUR's own record
        assert_eq!(unknown_text(Group::Answered, b.unknown.as_deref(), false), None);
        assert!(unknown_text(Group::Running, Some("The tasks of web are as of 10:00:00."), true).unwrap().ends_with("Changes since then are missing."), "they are shown");
        assert_eq!((count_text(0, true), count_text(3, true)), ("?".to_string(), "3+".to_string()));
    }

    fn entry() -> Entry {
        let t = mu_core::tasks::MuTask { id: "p-1".into(), project: "p".into(), title: "Clear the open issue backlog".into(), ..Default::default() };
        Entry {
            key: "task:p/p-1".into(),
            group: Group::Running,
            repo: "p".into(),
            source: String::new(),
            system: None,
            by: None,
            reference: "p-1".into(),
            tag: "In progress".into(),
            warn: false,
            title: t.title.clone(),
            detail: "Working".into(),
            what: crate::board::What::Task(t),
        }
    }

    /// Run one frame with a row in it and the given input events; returns (row rect, clicked).
    fn frame(events: Vec<egui::Event>, ctx: &egui::Context) -> (Rect, bool) {
        let mut out = (Rect::NOTHING, false);
        let input = egui::RawInput { events, screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(290.0, 400.0))), ..Default::default() };
        let _ = ctx.run_ui(input, |ui| {
            let p = Pal::get(false);
            let live = TaskLive { total: 45_900, hist: [0, 300, 0, 1200].into_iter().collect(), unknown: false };
            let r = row(ui, &p, &entry(), false, 0.0, Third::Live { live: Some(&live), dot: p.ok, idle_word: "Idle", reduced: true, now: 0.0 });
            out = (r.rect, r.clicked());
        });
        out
    }

    #[test]
    fn a_row_is_three_lines_and_a_click_selects_it() {
        let ctx = egui::Context::default();
        let (rect, clicked) = frame(vec![], &ctx);
        assert!(!clicked);
        // repo + tag, title, live line: about 11 + 16 + 2 + 18 + 2 + 16 + 11 px
        assert!(rect.height() > 60.0 && rect.height() < 90.0, "{rect:?}");
        let at = rect.center();
        let press = |pressed| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
        let _ = frame(vec![egui::Event::PointerMoved(at), press(true)], &ctx);
        let (_, clicked) = frame(vec![press(false)], &ctx);
        assert!(clicked, "a click on the row opens its preview");
    }

    #[test]
    fn row_highlight_has_balanced_vertical_padding() {
        fn collect(s: &Shape, p: &Pal, highlight: &mut Option<Rect>, meta: &mut Vec<(String, Rect)>) {
            match s {
                Shape::Rect(r) if r.fill == p.sel => *highlight = Some(r.rect),
                Shape::Text(t) => meta.push((t.galley.text().into(), t.visual_bounding_rect())),
                Shape::Vec(v) => v.iter().for_each(|s| collect(s, p, highlight, meta)),
                _ => {}
            }
        }
        let p = Pal::get(true);
        let ctx = egui::Context::default();
        for live in [true, false] {
            for title in ["A short title", "A much longer task title that needs more than a single line in the sidebar"] {
                let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(290.0, 400.0))), ..Default::default() };
                let out = ctx.run_ui(input, |ui| {
                    ui.spacing_mut().interact_size.y = crate::theme::BTN_H;
                    let mut e = entry();
                    e.title = title.into();
                    let third = if live { Third::Live { live: None, dot: p.ok, idle_word: "Working", reduced: true, now: 0.0 } } else { Third::Text("Working") };
                    row(ui, &p, &e, true, 0.0, third);
                });
                let (mut highlight, mut texts) = (None, vec![]);
                out.shapes.iter().for_each(|s| collect(&s.shape, &p, &mut highlight, &mut texts));
                let r = highlight.expect("selected row highlight");
                let tag = texts.iter().find(|(t, _)| t == "In progress").unwrap().1;
                let status = texts.iter().find(|(t, _)| t == "Working").unwrap().1;
                let top = tag.top() - r.top();
                let bottom = r.bottom() - status.bottom();
                assert!((top - bottom).abs() <= 3.0, "{title}, live={live}: top {top}, bottom {bottom}");
            }
        }
    }

    #[test]
    fn a_running_row_has_no_provider_icon_and_its_dot_starts_at_the_title() {
        crate::install_adapters();
        let ctx = egui::Context::default();
        let p = Pal::get(false);
        let mut e = entry();
        e.by = mu_core::adapters::providers().next().map(|r| r.provider().id());
        let out = ctx.run_ui(egui::RawInput::default(), |ui| {
            row(ui, &p, &e, false, 0.0, Third::Live { live: None, dot: p.ok, idle_word: "Working", reduced: true, now: 0.0 });
        });
        let (mut title, mut dot, mut images) = (None, None, 0);
        for s in &out.shapes {
            match &s.shape {
                Shape::Text(t) if t.galley.text() == e.title => title = Some(t.pos.x),
                Shape::Circle(c) => dot = Some(c.center.x - c.radius),
                Shape::Mesh(_) => images += 1,
                Shape::Rect(r) if r.brush.is_some() => images += 1,
                _ => {}
            }
        }
        assert_eq!(images, 0);
        assert!((title.unwrap() - dot.unwrap()).abs() <= 0.5, "title {title:?}, dot {dot:?}");
    }

    #[test]
    fn a_popup_scrolls_at_its_own_edge_below_a_fixed_header() {
        let ctx = egui::Context::default();
        let input = || egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 600.0))), ..Default::default() };
        let mut out = (Rect::NOTHING, Rect::NOTHING);
        for _ in 0..3 {
            let _ = ctx.run_ui(input(), |ui| {
                let p = Pal::get(false);
                out = popup_window(
                    ui.ctx(),
                    &p,
                    Pos2::new(50.0, 40.0),
                    572.0,
                    300.0,
                    "t",
                    &mut (),
                    |_, ui| {
                        ui.add_space(30.0);
                    },
                    |_, ui| {
                        ui.add_space(2000.0);
                    },
                );
            });
        }
        let (window, scroll) = out;
        // only the 1 px border is between them
        assert!((window.right() - scroll.right()).abs() <= 1.5 && (window.left() - scroll.left()).abs() <= 1.5, "{window:?} {scroll:?}");
        assert!((window.bottom() - scroll.bottom()).abs() <= 1.5, "{window:?} {scroll:?}");
        assert!(scroll.top() >= window.top() + 30.0, "the scrollbar starts below the title");
        assert!(window.height() <= 303.0, "{window:?}");
    }

    #[test]
    fn the_running_header_sums_the_rates() {
        assert_eq!(running_count([0.0, 0.0].into_iter()), "idle");
        assert_eq!(running_count([2100.0, 1300.0].into_iter()), "3.4k a minute");
    }
}
