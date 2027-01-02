//! Draws a laid-out document and handles the pointer and keyboard on it: selecting across paragraphs and table cells,
//! copying, links, sideways scrolling of wide tables and code. Only visible pieces are drawn.
use super::layout::{baselines, boxes, layout, target, Item, Page, Target, TextItem, What};
use super::markdown::Doc;
use crate::theme::{mix, Pal};
use eframe::egui::{self, emath::GuiRounding as _, pos2, text::CCursor, text_selection::CCursorRange, vec2, Color32, CursorIcon, Id, Pos2, Rect, Sense, Stroke, Ui, Vec2};

/// A place in the text: (item, character).
pub type Spot = (usize, usize);

/// What the user did to the page: selection, scrolling. Survives a new layout (the items keep their numbers).
#[derive(Default)]
pub struct View {
    /// Where the selection started and where it is now.
    pub sel: Option<(Spot, Spot)>,
    /// How far each wide table or code block is scrolled sideways.
    wide_x: Vec<f32>,
    /// A heading to scroll to.
    go: Option<String>,
    /// Part of another view: it takes the keyboard on a click only, not when the pointer moves over it (a text field
    /// next to it would lose the keyboard while the user types).
    pub calm: bool,
}

impl View {
    pub fn has_selection(&self) -> bool {
        self.sel.is_some_and(|(a, b)| a != b)
    }

    fn range(&self) -> Option<(Spot, Spot)> {
        self.sel.filter(|(a, b)| a != b).map(|(a, b)| (a.min(b), a.max(b)))
    }

    /// The selected characters of item `i`, which has `len`.
    fn part(&self, i: usize, len: usize) -> Option<std::ops::Range<usize>> {
        let (a, b) = self.range()?;
        if i < a.0 || i > b.0 {
            return None;
        }
        let from = if i == a.0 { a.1.min(len) } else { 0 };
        let to = if i == b.0 { b.1.min(len) } else { len };
        Some(from..to)
    }

    pub fn select_all(&mut self, page: &Page) {
        let mut texts = page.items.iter().enumerate().filter_map(|(i, it)| text_of(it).map(|t| (i, t)));
        if let Some(first) = texts.next() {
            let last = texts.last().map_or((first.0, chars(first.1)), |(i, t)| (i, chars(t)));
            self.sel = Some(((first.0, 0), last));
        }
    }

    /// The selected text: list marks and line breaks as in the document, table cells separated by tabs.
    pub fn copy(&self, page: &Page) -> String {
        let mut out = String::new();
        let Some((a, b)) = self.range() else { return out };
        for (i, it) in page.items.iter().enumerate().take(b.0 + 1).skip(a.0) {
            let Some(t) = text_of(it) else { continue };
            let Some(part) = self.part(i, chars(t)) else { continue };
            if i > a.0 {
                out.push_str(t.sep);
            }
            if part.start == 0 && a.0 != b.0 {
                out.push_str(&t.lead);
            }
            out.extend(t.job.text.chars().skip(part.start).take(part.len()));
        }
        out
    }
}

fn chars(t: &TextItem) -> usize {
    t.job.text.chars().count()
}

/// Selectable text (not a list number).
fn text_of(it: &Item) -> Option<&TextItem> {
    match &it.what {
        What::Text(t) if !t.is_label() => Some(t),
        _ => None,
    }
}

/// The word around character `at`.
fn word(text: &str, at: usize) -> (usize, usize) {
    let c: Vec<char> = text.chars().collect();
    let is = |i: usize| c.get(i).is_some_and(|c| c.is_alphanumeric() || *c == '_');
    let (mut a, mut b) = (at.min(c.len()), at.min(c.len()));
    while a > 0 && is(a - 1) {
        a -= 1;
    }
    while is(b) {
        b += 1;
    }
    (a, b)
}

/// Draw `page` at the top of `ui` and handle input. Returns a web link that was clicked.
pub fn show(ui: &mut Ui, p: &Pal, doc: &Doc, page: &Page, view: &mut View, salt: u64) -> Option<String> {
    let (_, rect) = ui.allocate_space(vec2(ui.available_width(), page.height));
    let r = ui.interact(rect, Id::unique(("reader-page", salt)), Sense::click_and_drag());
    let o = rect.min.to_vec2();
    let clip = ui.clip_rect();
    view.wide_x.resize(page.wide.len(), 0.0);
    keys(ui, &r, page, view, clip);
    if let Some(y) = view.go.take().and_then(|h| page.anchors.get(&h).copied()) {
        ui.scroll_to_rect(Rect::from_min_size(pos2(rect.left(), rect.top() + y - 8.0), vec2(1.0, 1.0)), Some(egui::Align::TOP));
    }

    // sideways scrolling of the area under the pointer
    let hover = r.hover_pos().filter(|h| clip.contains(*h));
    for (i, w) in page.wide.iter().enumerate() {
        let area = w.rect.translate(o);
        let most = (w.content - w.rect.width()).max(0.0);
        if hover.is_some_and(|h| area.contains(h)) {
            view.wide_x[i] -= ui.input(|i| i.smooth_scroll_delta().x);
        }
        view.wide_x[i] = view.wide_x[i].clamp(0.0, most);
    }
    let shift = |view: &View, it: &Item| it.wide.map_or(0.0, |w| view.wide_x[w]);

    // the text nearest to a point, and the character there
    let spot = |view: &View, at: Pos2| -> Option<Spot> {
        let d = at - o;
        let near = page.items.iter().enumerate().filter(|(_, it)| text_of(it).is_some()).map(|(i, it)| {
            let q = it.rect.translate(vec2(-shift(view, it), 0.0));
            let dy = (q.top() - d.y).max(d.y - q.bottom()).max(0.0);
            let dx = (q.left() - d.x).max(d.x - q.right()).max(0.0);
            (i, q, dy * 1000.0 + dx)
        });
        let (i, q, _) = near.min_by(|a, b| a.2.total_cmp(&b.2))?;
        let g = layout(ui, &text_of(&page.items[i])?.job);
        Some((i, g.cursor_from_pos(d - q.min).index.0))
    };
    // the link exactly under a point
    let link_at = |view: &View, at: Pos2| -> Option<&String> {
        let d = at - o;
        page.items.iter().find_map(|it| {
            let q = it.rect.translate(vec2(-shift(view, it), 0.0));
            let t = text_of(it).filter(|t| !t.links.is_empty() && q.contains(d))?;
            if it.wide.is_some_and(|w| !page.wide[w].rect.contains(d)) {
                return None;
            }
            let g = layout(ui, &t.job);
            let (_, l) = t.links.iter().find(|(c, _)| boxes(&g, c).iter().any(|b| b.contains(d - q.min.to_vec2())))?;
            doc.links.get(*l)
        })
    };

    let mut open = None;
    let pointer = r.interact_pointer_pos();
    if r.is_pointer_button_down_on() || r.clicked() {
        r.request_focus();
    }
    if let Some(at) = pointer {
        if r.triple_clicked() {
            view.sel = spot(view, at).and_then(|(i, _)| Some(((i, 0), (i, chars(text_of(&page.items[i])?)))));
        } else if r.double_clicked() {
            view.sel = spot(view, at).and_then(|(i, c)| {
                let (a, b) = word(&text_of(&page.items[i])?.job.text, c);
                Some(((i, a), (i, b)))
            });
        } else if r.clicked() {
            let extend = ui.input(|i| i.modifiers.shift).then(|| view.sel.map(|(a, _)| a)).flatten();
            view.sel = extend.and_then(|a| Some((a, spot(view, at)?)));
            if extend.is_none() {
                match link_at(view, at).map(|l| target(l)) {
                    Some(Target::Web(url)) => open = Some(url),
                    Some(Target::Heading(h)) => {
                        view.go = Some(h);
                        ui.ctx().request_repaint();
                    }
                    _ => {}
                }
            }
        } else if r.drag_started_by(egui::PointerButton::Primary) {
            let from = ui.input(|i| i.pointer.press_origin()).unwrap_or(at);
            view.sel = spot(view, from).map(|s| (s, s));
        }
        if r.dragged_by(egui::PointerButton::Primary) {
            if let (Some((a, _)), Some(b)) = (view.sel, spot(view, at)) {
                view.sel = Some((a, b));
            }
            // past the top or bottom edge: scroll on
            let past = (at.y - clip.bottom()).max(0.0) - (clip.top() - at.y).max(0.0);
            if past != 0.0 {
                let dt = ui.input(|i| i.stable_dt).min(0.05);
                ui.scroll_with_delta_animation(vec2(0.0, -past.clamp(-80.0, 80.0) * 12.0 * dt), egui::style::ScrollAnimation::none());
                ui.ctx().request_repaint();
            }
        }
    }
    let link = hover.and_then(|h| link_at(view, h));
    if let Some(h) = hover {
        let over_text = page.items.iter().any(|it| text_of(it).is_some() && it.rect.translate(o - vec2(shift(view, it), 0.0)).contains(h));
        match link.map(|l| target(l)) {
            Some(Target::Web(_) | Target::Heading(_)) => ui.ctx().set_cursor_icon(CursorIcon::PointingHand),
            _ if over_text => ui.ctx().set_cursor_icon(CursorIcon::Text),
            _ => {}
        }
    }
    draw(ui, p, page, view, o, clip);
    for (i, w) in page.wide.iter().enumerate() {
        let area = w.rect.translate(o);
        if ui.is_rect_visible(area) {
            view.wide_x[i] += wide_bar(ui, p, area, w.content, view.wide_x[i], Id::unique(("reader-wide", salt, i)));
        }
    }
    if let Some(l) = link {
        let mut tip: String = l.chars().take(200).collect();
        if target(l) == Target::Other {
            tip = format!("{tip}\nNot a web page: this preview does not open it");
        }
        r.on_hover_text_at_pointer(tip);
    }
    open
}

fn draw(ui: &Ui, p: &Pal, page: &Page, view: &View, o: Vec2, clip: Rect) {
    for (i, it) in page.items.iter().enumerate() {
        let mut painter = ui.painter().clone();
        let mut q = it.rect.translate(o);
        if q.bottom() < clip.top() || q.top() > clip.bottom() {
            continue;
        }
        if let Some(w) = it.wide {
            painter.set_clip_rect(clip.intersect(page.wide[w].rect.translate(o)));
            q = q.translate(vec2(-view.wide_x[w], 0.0));
        }
        match &it.what {
            What::Fill(c, radius) => {
                // hairlines stay on whole pixels
                let q = if q.height() <= 1.0 { Rect::from_min_size(q.min.round_to_pixels(painter.pixels_per_point()), q.size()) } else { q };
                painter.rect_filled(q, *radius, *c);
            }
            What::Dot => {
                painter.circle_filled(q.center(), q.width() / 2.0, p.weak);
            }
            What::Check(done) => check(&painter, p, q, *done),
            What::Text(t) => {
                let mut g = layout(ui, &t.job);
                for chip in &t.chips {
                    for b in boxes(&g, chip) {
                        let h = (b.height() - 2.0).min(18.0);
                        painter.rect_filled(Rect::from_center_size(b.center(), vec2(b.width() + 6.0, h)).translate(q.min.to_vec2()), 3.0, p.subtle);
                    }
                }
                for link in &t.lines {
                    for (b, base) in boxes(&g, link).iter().zip(baselines(&g, link)) {
                        painter.hline((b.left() + q.left())..=(b.right() + q.left()), q.top() + base + 2.5, Stroke::new(1.0, mix(p.card, p.text, 0.4)));
                    }
                }
                if !t.is_label() {
                    if let Some(part) = view.part(i, chars(t)) {
                        egui::text_selection::visuals::paint_text_selection(&mut g, ui.visuals(), &CCursorRange::two(CCursor::new(part.start), CCursor::new(part.end)), None);
                    }
                }
                painter.galley(q.min, g, Color32::PLACEHOLDER);
            }
        }
    }
}

/// A task list's box: an outline, or filled with a check mark.
fn check(painter: &egui::Painter, p: &Pal, q: Rect, done: bool) {
    let q = Rect::from_min_size(q.min.round_to_pixels(painter.pixels_per_point()), q.size());
    if !done {
        painter.rect_stroke(q, 3.0, Stroke::new(1.3, mix(p.card, p.weak, 0.8)), egui::StrokeKind::Inside);
        return;
    }
    painter.rect_filled(q, 3.0, p.accent);
    let at = |x: f32, y: f32| q.min + vec2(x, y) * (q.width() / 13.0);
    painter.line(vec![at(3.4, 6.8), at(5.6, 9.0), at(9.7, 4.4)], Stroke::new(1.5, p.on_accent));
}

/// The scroll bar at the bottom of a wide area; returns how far it was dragged, in content points.
fn wide_bar(ui: &Ui, p: &Pal, area: Rect, content: f32, x: f32, id: Id) -> f32 {
    let track = Rect::from_min_max(pos2(area.left(), area.bottom() - 7.0), pos2(area.right(), area.bottom() - 2.0));
    let scale = area.width() / content;
    let thumb = Rect::from_min_size(pos2(track.left() + x * scale, track.top()), vec2(track.width() * scale, track.height()));
    let r = ui.interact(track.expand2(vec2(0.0, 3.0)), id, Sense::drag());
    let c = if r.hovered() || r.dragged() { p.weak } else { p.neutral };
    ui.painter().rect_filled(track, 2.5, p.track);
    ui.painter().rect_filled(thumb, 2.5, c);
    r.drag_delta().x / scale
}

/// Scrolling with the keyboard, select all; the page takes the keyboard while the pointer moves over it.
fn keys(ui: &Ui, r: &egui::Response, page: &Page, view: &mut View, clip: Rect) {
    use egui::{Key, Modifiers};
    if !view.calm && r.hovered() && !r.has_focus() && ui.input(|i| i.pointer.is_moving()) {
        r.request_focus();
    }
    if !r.has_focus() {
        return;
    }
    ui.memory_mut(|m| m.set_focus_lock_filter(r.id, egui::EventFilter { vertical_arrows: true, ..Default::default() }));
    let sheet = (clip.height() - 44.0).max(40.0);
    let far = page.height + sheet;
    let dy: f32 = ui.input_mut(|i| {
        [(Key::ArrowDown, -44.0), (Key::ArrowUp, 44.0), (Key::PageDown, -sheet), (Key::Space, -sheet), (Key::PageUp, sheet), (Key::Home, far), (Key::End, -far)]
            .into_iter()
            .map(|(k, dy)| i.count_and_consume_key(Modifiers::NONE, k) as f32 * dy)
            .sum()
    });
    if dy != 0.0 {
        ui.scroll_with_delta(vec2(0.0, dy));
    }
    if ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::A)) {
        view.select_all(page);
    }
}

#[cfg(test)]
mod tests {
    use super::super::layout::Builder;
    use super::super::markdown::{parse, Doc};
    use super::*;
    use std::time::{Duration, Instant};

    const SCREEN: Rect = Rect { min: Pos2::ZERO, max: Pos2::new(800.0, 600.0) };

    /// A page in a headless window: feed events, look at the result.
    struct Bench {
        ctx: egui::Context,
        doc: Doc,
        page: Builder,
        view: View,
        time: f64,
    }

    impl Bench {
        fn new(text: &str) -> Bench {
            let ctx = egui::Context::default();
            crate::theme::install(&ctx);
            let mut b = Bench { ctx, doc: parse(text), page: Builder::new(800.0, Pal::get(false)), view: View::default(), time: 0.0 };
            b.frame(vec![]);
            b.frame(vec![]);
            b
        }

        fn frame(&mut self, events: Vec<egui::Event>) -> (Option<String>, egui::FullOutput) {
            self.time += 0.05;
            let mut open = None;
            let raw = egui::RawInput { screen_rect: Some(SCREEN), time: Some(self.time), events, focused: true, ..Default::default() };
            let mut out = self.ctx.clone().run_ui(raw, |ui| {
                while !self.page.done {
                    self.page.step(ui, &self.doc, Instant::now() + Duration::from_secs(5));
                }
                egui::ScrollArea::vertical().show(ui, |ui| {
                    open = show(ui, &Pal::get(false), &self.doc, &self.page.page, &mut self.view, 1);
                });
            });
            out.textures_delta.clear();
            (open, out)
        }

        fn button(at: Pos2, pressed: bool) -> egui::Event {
            egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() }
        }

        fn click(&mut self, at: Pos2) -> Option<String> {
            self.time += 1.0; // not a double click
            self.frame(vec![egui::Event::PointerMoved(at)]);
            self.frame(vec![Self::button(at, true)]);
            self.frame(vec![Self::button(at, false)]).0
        }

        fn drag(&mut self, a: Pos2, b: Pos2) {
            self.time += 1.0;
            self.frame(vec![egui::Event::PointerMoved(a)]);
            self.frame(vec![Self::button(a, true)]);
            self.frame(vec![egui::Event::PointerMoved(a + (b - a) / 2.0)]);
            self.frame(vec![egui::Event::PointerMoved(b)]);
            self.frame(vec![Self::button(b, false)]);
        }

        /// The place of the text piece that contains `s`.
        fn rect(&self, s: &str) -> Rect {
            self.page.page.items.iter().find(|i| text_of(i).is_some_and(|t| t.job.text.contains(s))).unwrap_or_else(|| panic!("no {s}")).rect
        }
    }

    #[test]
    fn a_selection_runs_across_lists_and_tables_and_copies_as_text() {
        let mut b = Bench::new("# Head\n\nIntro **bold** text\n\n- one\n- two\n\n| A | B |\n|---|---|\n| x | y |\n");
        b.view.select_all(&b.page.page);
        assert_eq!(b.view.copy(&b.page.page), "# Head\n\nIntro bold text\n- one\n- two\n\nA\tB\nx\ty");
        let (from, to) = (b.rect("Intro"), b.rect("two"));
        b.drag(from.left_center() + vec2(-1.0, 0.0), to.right_center() + vec2(5.0, 0.0));
        assert!(b.view.has_selection());
        assert_eq!(b.view.copy(&b.page.page), "Intro bold text\n- one\n- two");
        // backwards selects the same
        b.drag(to.right_center() + vec2(5.0, 0.0), from.left_center() + vec2(-1.0, 0.0));
        assert_eq!(b.view.copy(&b.page.page), "Intro bold text\n- one\n- two");
        b.click(pos2(700.0, from.center().y));
        assert!(!b.view.has_selection(), "a click drops the selection");
    }

    #[test]
    fn web_links_are_returned_only_on_a_click_and_other_links_never() {
        let mut b = Bench::new("[web](https://example.com/a)\n\n[file](C:/Windows/notes.md)\n\n[js](javascript:alert(1))\n\n[share](//host/x) plain\n");
        let web = b.rect("web").center();
        let (open, out) = b.frame(vec![egui::Event::PointerMoved(web)]);
        assert!(open.is_none() && out.platform_output.commands.is_empty(), "nothing opens on hover");
        assert_eq!(b.click(web).as_deref(), Some("https://example.com/a"));
        for other in ["file", "js", "share"] {
            let at = b.rect(other).left_center() + vec2(6.0, 0.0);
            assert_eq!(b.click(at), None, "{other}");
        }
    }

    #[test]
    fn keys_scroll_and_heading_links_jump() {
        let long = format!("[go](#the-end)\n\n{}\n\n## The end\n\n{}", "para\n\n".repeat(80), "tail\n\n".repeat(80));
        let mut b = Bench::new(&long);
        let top = |b: &Bench| b.ctx.read_response(Id::unique(("reader-page", 1u64))).unwrap().rect.top();
        let start = top(&b);
        b.click(b.rect("go").center());
        (0..30).for_each(|_| drop(b.frame(vec![])));
        let y = b.page.page.anchors["the-end"];
        assert!((top(&b) + y - start).abs() < 20.0, "the heading is at the top: {}", top(&b) + y);
        let key = |key| egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: Default::default() };
        b.frame(vec![key(egui::Key::Home)]);
        (0..30).for_each(|_| drop(b.frame(vec![])));
        assert_eq!(top(&b), start);
        b.frame(vec![key(egui::Key::PageDown)]);
        (0..30).for_each(|_| drop(b.frame(vec![])));
        assert!(top(&b) < start - 300.0);
    }

    #[test]
    fn a_double_click_takes_a_word() {
        assert_eq!(word("one two_2, three", 5), (4, 9));
        assert_eq!(word("one", 3), (0, 3));
        assert_eq!(word("", 0), (0, 0));
    }
}
