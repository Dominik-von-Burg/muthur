//! Places a document's blocks for one width: a flat list of text pieces and shapes with their positions. The page draws
//! only the visible ones. A long document is laid out over several frames (`Builder::step`), so the window never stalls.
use super::markdown::{Alignment, Block, Doc, Inline, Kind, Marker, Nest};
use crate::theme::{mix, Pal, PREVIEW_TITLE};
use eframe::egui::{self, pos2, text::LayoutJob, vec2, Color32, FontFamily, FontId, Galley, Rect, Stroke, TextFormat, Ui};
use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

/// Reading text: a little larger than the app's 13.5 px, with room between the lines.
const TEXT: f32 = 14.0;
const TEXT_LINE: f32 = 22.0;
const CELL: f32 = 13.0;
const CELL_LINE: f32 = 19.0;
const CODE: f32 = 12.5;
const CODE_LINE: f32 = 18.0;
/// The longest line of running text (about 95 characters); tables and code use the full width.
const MEASURE: f32 = 680.0;
const QUOTE_W: f32 = 18.0;
const ITEM_W: f32 = 22.0;
/// A table cell's padding.
const CELL_X: f32 = 12.0;
const CELL_Y: f32 = 8.0;
const CODE_PAD: f32 = 12.0;
/// Width a long text column may take in a table that scrolls sideways anyway.
const SCROLL_COL: f32 = 280.0;
/// Room under a wide table or code block for its scroll bar.
const BAR_H: f32 = 10.0;

pub struct TextItem {
    pub job: LayoutJob,
    /// Character ranges of links, with the index into `Doc::links`.
    pub links: Vec<(Range<usize>, usize)>,
    /// Character ranges with a line under them: links that can be opened.
    pub lines: Vec<Range<usize>>,
    /// Character ranges on a grey chip: inline code and image notes.
    pub chips: Vec<Range<usize>>,
    /// Copied in front of the text ("- ", "2. ").
    pub lead: String,
    /// Copied between the previous piece and this one.
    pub sep: &'static str,
}

pub enum What {
    Text(Box<TextItem>),
    Fill(Color32, u8),
    Dot,
    Check(bool),
}

pub struct Item {
    pub rect: Rect,
    /// Inside this sideways-scrolling area.
    pub wide: Option<usize>,
    pub what: What,
}

/// A table or code block wider than the page: scrolls sideways inside `rect`.
pub struct Wide {
    pub rect: Rect,
    pub content: f32,
}

#[derive(Default)]
pub struct Page {
    pub items: Vec<Item>,
    pub wide: Vec<Wide>,
    /// Headings by their link name, with their position.
    pub anchors: HashMap<String, f32>,
    pub height: f32,
}

/// Where a link leads.
#[derive(Debug, PartialEq)]
pub enum Target {
    /// http(s): the browser, on a click.
    Web(String),
    /// A heading of this document.
    Heading(String),
    /// Anything else (a file, another scheme): shown, never opened.
    Other,
}

pub fn target(link: &str) -> Target {
    if let Some(h) = link.strip_prefix('#') {
        return Target::Heading(h.to_lowercase());
    }
    mu_core::deliverable::check_url(link).map_or(Target::Other, Target::Web)
}

/// A heading's link name, as GitHub makes it.
fn slug(s: &str) -> String {
    s.trim().to_lowercase().chars().filter(|c| c.is_alphanumeric() || " -_".contains(*c)).map(|c| if c == ' ' { '-' } else { c }).collect()
}

/// How one kind of text looks.
#[derive(Clone, Copy)]
struct Face {
    size: f32,
    line: f32,
    color: Color32,
    semibold: bool,
}

/// Widths of a table's columns: all text on one line when it fits. Else short columns stay on one line and the long ones
/// share the rest by need. The sum exceeds `avail` only when even the longest words do not fit (the table then scrolls
/// sideways).
pub fn columns(min: &[f32], max: &[f32], avail: f32) -> Vec<f32> {
    let (lo, hi): (f32, f32) = (min.iter().sum(), max.iter().sum());
    if hi <= avail {
        // nearly full: use the page's width, so tables below each other line up
        let grow = if hi > avail * 0.6 { avail / hi } else { 1.0 };
        return max.iter().map(|w| w * grow).collect();
    }
    if lo >= avail {
        return min.iter().zip(max).map(|(a, b)| b.min(a.max(SCROLL_COL))).collect();
    }
    // narrowest first: a column that fits in an even share of what is left keeps its text on one line
    let mut min = min.to_vec();
    let mut order: Vec<usize> = (0..max.len()).collect();
    order.sort_by(|a, b| max[*a].total_cmp(&max[*b]));
    let (mut left, mut lo) = (avail, lo);
    for (k, &c) in order.iter().enumerate() {
        let others = lo - min[c];
        if max[c] > left / (max.len() - k) as f32 || max[c] + others > left {
            break;
        }
        (left, lo, min[c]) = (left - max[c], others, max[c]);
    }
    let (lo, hi): (f32, f32) = (min.iter().sum(), max.iter().sum());
    let share = (avail - lo) / (hi - lo);
    min.iter().zip(max).map(|(a, b)| a + (b - a) * share).collect()
}

/// The boxes a character range covers, one per row.
pub fn boxes(g: &Galley, range: &Range<usize>) -> Vec<Rect> {
    let mut out = vec![];
    let mut at = 0;
    for row in &g.rows {
        let n = row.glyphs.len();
        let (a, b) = (range.start.max(at), range.end.min(at + n));
        if a < b {
            let x = |i: usize| row.pos.x + row.x_offset((i - at).into());
            out.push(Rect::from_min_max(pos2(x(a), row.pos.y), pos2(x(b), row.pos.y + row.size.y)));
        }
        at += n + usize::from(row.ends_with_newline);
    }
    out
}

/// Lays out one document for one width, block by block.
pub struct Builder {
    pub page: Page,
    pub done: bool,
    width: f32,
    p: Pal,
    next: usize,
    y: f32,
}

impl Builder {
    pub fn new(width: f32, p: Pal) -> Self {
        Builder { page: Page::default(), done: false, width, p, next: 0, y: 0.0 }
    }

    /// Lay out blocks until `until`; `done` tells when the document is complete.
    pub fn step(&mut self, ui: &Ui, doc: &Doc, until: std::time::Instant) {
        while let Some(b) = doc.blocks.get(self.next) {
            let prev = self.next.checked_sub(1).map(|i| &doc.blocks[i]);
            self.block(ui, doc, prev, b);
            self.next += 1;
            self.page.height = self.y;
            if std::time::Instant::now() >= until {
                break;
            }
        }
        self.done = self.next >= doc.blocks.len();
    }

    fn block(&mut self, ui: &Ui, doc: &Doc, prev: Option<&Block>, b: &Block) {
        let bottom = self.y;
        self.y += prev.map_or(0.0, |prev| gap(prev, b));
        let mut x = 0.0;
        let mut quoted = false;
        let mut bars = vec![];
        for (i, n) in b.nest.iter().enumerate() {
            match n {
                Nest::Quote(_) => {
                    let joined = prev.is_some_and(|p| p.nest.get(i) == Some(n));
                    bars.push((x, if joined { bottom } else { self.y }));
                    quoted = true;
                    x += QUOTE_W;
                }
                Nest::Item => x += ITEM_W,
            }
        }
        let x = x.min((self.width - 160.0).max(0.0));
        let p = self.p;
        let color = if quoted { p.weak } else { p.body };
        let mut lead = String::new();
        if let Some(m) = &b.marker {
            // on the first line's letters
            let mid = self.y + TEXT_LINE / 2.0;
            match m {
                Marker::Bullet => {
                    lead = "- ".into();
                    self.add(Rect::from_center_size(pos2(x - 13.0, mid + 1.0), vec2(4.0, 4.0)), None, What::Dot);
                }
                Marker::Task(done) => {
                    lead = if *done { "- [x] " } else { "- [ ] " }.into();
                    self.add(Rect::from_center_size(pos2(x - 12.0, mid), vec2(13.0, 13.0)), None, What::Check(*done));
                }
                Marker::Number(n) => {
                    lead = format!("{n} ");
                    let mut job = LayoutJob::simple_singleline(n.clone(), FontId::proportional(TEXT), p.weak);
                    job.sections[0].format.line_height = Some(TEXT_LINE);
                    let g = layout(ui, &job);
                    let r = Rect::from_min_size(pos2((x - 6.0 - g.size().x).max(0.0), self.y), g.size());
                    // a label only: the number is copied as the text's lead
                    self.page.items.push(Item { rect: r, wide: None, what: What::Text(Box::new(TextItem { job, links: vec![], lines: vec![], chips: vec![], lead: LABEL.into(), sep: "" })) });
                }
            }
        }
        let sep = if prev.is_none() {
            ""
        } else if b.tight {
            "\n"
        } else {
            "\n\n"
        };
        match &b.kind {
            Kind::Text(t) => {
                let face = Face { size: TEXT, line: TEXT_LINE, color, semibold: false };
                self.text(ui, doc, t, face, x, lead, sep);
            }
            Kind::Heading(level, t) => {
                let (size, line, color) = match level {
                    1 => (PREVIEW_TITLE, 28.0, p.text),
                    2 => (17.0, 24.0, p.text),
                    3 => (14.5, 21.0, p.text),
                    _ => (13.0, 20.0, p.weak),
                };
                let name = slug(&t.text);
                let n = (0..).map(|i| if i == 0 { name.clone() } else { format!("{name}-{i}") }).find(|n| !self.page.anchors.contains_key(n)).unwrap_or(name);
                self.page.anchors.insert(n, self.y);
                self.text(ui, doc, t, Face { size, line, color, semibold: true }, x, format!("{} ", "#".repeat(*level as usize)), sep);
            }
            Kind::Rule => {
                self.add(Rect::from_min_size(pos2(x, self.y), vec2(self.width - x, 1.0)), None, What::Fill(mix(p.stroke, p.text, 0.08), 0));
                self.y += 1.0;
            }
            Kind::Code(pieces) => self.code(ui, pieces, x, sep),
            Kind::Table { align, head, rows } => self.table(ui, doc, align, head, rows, x, sep),
        }
        for (bx, top) in bars {
            if bx < self.width - 160.0 {
                self.add(Rect::from_min_max(pos2(bx, top), pos2(bx + 3.0, self.y)), None, What::Fill(p.neutral, 0));
            }
        }
    }

    fn add(&mut self, rect: Rect, wide: Option<usize>, what: What) {
        self.page.items.push(Item { rect, wide, what });
    }

    #[allow(clippy::too_many_arguments)]
    fn text(&mut self, ui: &Ui, doc: &Doc, t: &Inline, face: Face, x: f32, lead: String, sep: &'static str) {
        let mut item = self.item(ui, doc, t, face);
        item.job.wrap.max_width = (self.width - x).min(MEASURE);
        (item.lead, item.sep) = (lead, sep);
        let size = layout(ui, &item.job).size();
        self.add(Rect::from_min_size(pos2(x, self.y), size), None, What::Text(Box::new(item)));
        self.y += size.y;
    }

    fn code(&mut self, ui: &Ui, pieces: &[String], x: f32, sep: &'static str) {
        let p = self.p;
        let outer_w = self.width - x;
        let mut format = TextFormat::simple(FontId::monospace(CODE), p.body);
        format.line_height = Some(CODE_LINE);
        let bg = self.page.items.len();
        let top = self.y;
        self.add(Rect::NOTHING, None, What::Fill(p.side, 4));
        self.y += CODE_PAD - 2.0;
        let wide = self.page.wide.len();
        let mut content: f32 = 0.0;
        for (i, s) in pieces.iter().enumerate() {
            let mut job = LayoutJob::single_section(s.clone(), format.clone());
            job.wrap.max_width = f32::INFINITY;
            let size = layout(ui, &job).size();
            content = content.max(size.x);
            let item = TextItem { job, links: vec![], lines: vec![], chips: vec![], lead: String::new(), sep: if i == 0 { sep } else { "\n" } };
            self.add(Rect::from_min_size(pos2(x + CODE_PAD, self.y), size), Some(wide), What::Text(Box::new(item)));
            self.y += size.y;
        }
        self.y += CODE_PAD - 2.0;
        let view = Rect::from_min_max(pos2(x + CODE_PAD, top), pos2(x + outer_w - CODE_PAD, self.y));
        self.finish_wide(bg, wide, view, content);
        self.page.items[bg].rect = Rect::from_min_max(pos2(x, top), pos2(x + outer_w, self.y));
    }

    /// Keep the sideways-scrolling area only when the content needs it.
    fn finish_wide(&mut self, from: usize, wide: usize, mut view: Rect, content: f32) {
        if content > view.width() + 0.5 {
            self.y += BAR_H;
            view.max.y = self.y;
            self.page.wide.push(Wide { rect: view, content });
        } else {
            self.page.items[from..].iter_mut().filter(|i| i.wide == Some(wide)).for_each(|i| i.wide = None);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn table(&mut self, ui: &Ui, doc: &Doc, align: &[Alignment], head: &[Inline], rows: &[Vec<Inline>], x: f32, sep: &'static str) {
        let p = self.p;
        let n = head.len();
        if n == 0 {
            return;
        }
        let avail = self.width - x;
        let head_face = Face { size: 12.5, line: CELL_LINE, color: p.weak, semibold: true };
        let face = Face { size: CELL, line: CELL_LINE, color: p.body, semibold: false };
        // measure every cell on one line: the column's widest text and longest word
        let (mut min, mut max) = (vec![0.0f32; n], vec![0.0f32; n]);
        let mut cells: Vec<Vec<(TextItem, egui::Vec2)>> = Vec::with_capacity(rows.len() + 1);
        for (r, row) in std::iter::once(head).chain(rows.iter().map(Vec::as_slice)).enumerate() {
            let mut line = Vec::with_capacity(n);
            for (c, cell) in row.iter().take(n).enumerate() {
                let item = self.item(ui, doc, cell, if r == 0 { head_face } else { face });
                let g = layout(ui, &item.job);
                max[c] = max[c].max(g.size().x + 2.0 * CELL_X);
                min[c] = min[c].max(longest_word(&g).min(170.0) + 2.0 * CELL_X);
                line.push((item, g.size()));
            }
            cells.push(line);
        }
        let widths = columns(&min, &max, avail);
        let total: f32 = widths.iter().sum();
        let wide = self.page.wide.len();
        let from = self.page.items.len();
        let top = self.y;
        for (r, line) in cells.into_iter().enumerate() {
            let row_top = self.y;
            let mut h = CELL_LINE;
            let mut cx = x;
            for (c, (mut item, mut size)) in line.into_iter().enumerate() {
                let room = widths[c] - 2.0 * CELL_X;
                if size.x > room {
                    item.job.wrap.max_width = room + 0.5;
                    size = layout(ui, &item.job).size();
                }
                let free = (room - size.x).max(0.0);
                let dx = match align.get(c) {
                    Some(Alignment::Right) => free,
                    Some(Alignment::Center) => free / 2.0,
                    _ => 0.0,
                };
                item.sep = if c > 0 {
                    "\t"
                } else if r > 0 {
                    "\n"
                } else {
                    sep
                };
                h = h.max(size.y);
                self.add(Rect::from_min_size(pos2(cx + CELL_X + dx, row_top + CELL_Y), size), Some(wide), What::Text(Box::new(item)));
                cx += widths[c];
            }
            self.y = row_top + h + 2.0 * CELL_Y;
            if r == 0 {
                self.page.items.insert(from, Item { rect: Rect::from_min_max(pos2(x, row_top), pos2(x + total, self.y)), wide: Some(wide), what: What::Fill(p.side, 0) });
            }
            let line = if r == 0 { mix(p.stroke, p.text, 0.25) } else { p.stroke };
            self.add(Rect::from_min_size(pos2(x, self.y), vec2(total, 1.0)), Some(wide), What::Fill(line, 0));
            self.y += 1.0;
        }
        let view = Rect::from_min_max(pos2(x, top), pos2(x + avail, self.y));
        self.finish_wide(from, wide, view, total);
    }

    /// The text with its styles as one layout job on one line (the caller sets the wrap width).
    fn item(&self, ui: &Ui, doc: &Doc, t: &Inline, face: Face) -> TextItem {
        let p = &self.p;
        let mut job = LayoutJob::default();
        job.wrap.max_width = f32::INFINITY;
        let (mut links, mut lines, mut chips) = (vec![], vec![], vec![]);
        let mut at = 0;
        let mut after_chip = false;
        let body = FontId::new(face.size, if face.semibold { FontFamily::Name("semibold".into()) } else { FontFamily::Proportional });
        for (s, st) in t.parts() {
            let family = if st.code {
                FontFamily::Monospace
            } else if st.bold || face.semibold {
                FontFamily::Name("semibold".into())
            } else {
                FontFamily::Proportional
            };
            let size = if st.code {
                face.size * 0.92
            } else if st.image {
                face.size - 1.0
            } else {
                face.size
            };
            let color = if st.image {
                p.weak
            } else if st.bold {
                p.text
            } else {
                face.color
            };
            let font = FontId::new(size, family);
            // egui centres each font in the line; a smaller line height moves the code font down onto the text's baseline
            let up = if st.code { baseline(ui, &body, face.line) - baseline(ui, &font, face.line) } else { 0.0 };
            let mut f = TextFormat::simple(font, color);
            f.line_height = Some(face.line - 2.0 * up.max(0.0));
            f.italics = st.italic;
            if st.strike {
                f.strikethrough = Stroke::new(1.0, color);
            }
            let chars = at..at + s.chars().count();
            let first = at == 0;
            at = chars.end;
            if let Some(l) = st.link {
                if doc.links.get(l).is_some_and(|l| target(l) != Target::Other) {
                    f.color = p.text;
                    lines.push(chars.clone());
                }
                links.push((chars.clone(), l));
            }
            if st.code || st.image {
                chips.push(chars);
            }
            // a little air on both sides of a chip
            let chip = st.code || st.image;
            job.append(s, if !first && (chip || after_chip) { 2.0 } else { 0.0 }, f);
            after_chip = chip;
        }
        if t.runs.is_empty() {
            let mut f = TextFormat::simple(FontId::proportional(face.size), face.color);
            f.line_height = Some(face.line);
            job.append("", 0.0, f);
        }
        TextItem { job, links, lines, chips, lead: String::new(), sep: "" }
    }
}

/// `TextItem::lead` of a list number: drawn, but not part of the selectable text.
pub const LABEL: &str = "\0";

impl TextItem {
    pub fn is_label(&self) -> bool {
        self.lead == LABEL
    }
}

pub fn layout(ui: &Ui, job: &LayoutJob) -> Arc<Galley> {
    ui.fonts_mut(|f| f.layout_job(job.clone()))
}

/// Where `font` puts its baseline in a line of this height.
fn baseline(ui: &Ui, font: &FontId, line: f32) -> f32 {
    let mut job = LayoutJob::simple_singleline("x".into(), font.clone(), Color32::WHITE);
    job.sections[0].format.line_height = Some(line);
    layout(ui, &job).rows.first().and_then(|r| r.glyphs.first()).map_or(0.0, |g| g.pos.y)
}

fn longest_word(g: &Galley) -> f32 {
    let mut best: f32 = 0.0;
    for row in &g.rows {
        let mut start = None;
        for gl in &row.glyphs {
            if gl.chr.is_whitespace() {
                start = None;
            } else {
                let from = *start.get_or_insert(gl.pos.x);
                best = best.max(gl.max_x() - from);
            }
        }
    }
    best
}

/// Space above `b`.
fn gap(prev: &Block, b: &Block) -> f32 {
    let after_heading = matches!(prev.kind, Kind::Heading(..));
    match &b.kind {
        Kind::Heading(..) if after_heading => 14.0,
        Kind::Heading(1 | 2, _) => 32.0,
        Kind::Heading(..) => 24.0,
        Kind::Rule => 24.0,
        _ if matches!(prev.kind, Kind::Rule) => 24.0,
        Kind::Table { .. } if after_heading => 6.0,
        Kind::Text(_) if b.tight && prev.tight => 6.0,
        _ if after_heading => 8.0,
        Kind::Table { .. } | Kind::Code(_) => 14.0,
        _ => 12.0,
    }
}

/// The baseline of each row `boxes` returns for the same range.
pub fn baselines(g: &Galley, range: &Range<usize>) -> Vec<f32> {
    let mut at = 0;
    let mut out = vec![];
    for row in &g.rows {
        let n = row.glyphs.len();
        let first = range.start.max(at);
        if first < range.end.min(at + n) {
            out.push(row.pos.y + row.glyphs[first - at].pos.y);
        }
        at += n + usize::from(row.ends_with_newline);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::super::markdown::parse;
    use super::*;
    use std::time::{Duration, Instant};

    /// Lay `text` out headlessly; the page and the longest single step.
    fn page(text: &str, width: f32, slice: Duration) -> (Page, Duration) {
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let doc = parse(text);
        let mut b = Builder::new(width, Pal::get(false));
        let mut longest = Duration::ZERO;
        while !b.done {
            ctx.run_ui(egui::RawInput::default(), |ui| {
                let t = Instant::now();
                b.step(ui, &doc, t + slice);
                longest = longest.max(t.elapsed());
            }).drop_without_applying_deltas();
        }
        (b.page, longest)
    }

    const ALL: Duration = Duration::from_secs(60);

    #[test]
    fn short_columns_stay_on_one_line_and_long_ones_share_the_rest() {
        let w = columns(&[60.0, 80.0, 90.0], &[70.0, 100.0, 900.0], 600.0);
        assert_eq!((w[0], w[1]), (70.0, 100.0));
        assert!((w.iter().sum::<f32>() - 600.0).abs() < 0.1);
        let w = columns(&[80.0, 80.0], &[500.0, 1000.0], 600.0);
        assert!(w[1] > w[0] && w[0] > 80.0 && (w[0] + w[1] - 600.0).abs() < 0.1);
        // fits: nearly full tables use the whole width, small ones stay small
        assert_eq!(columns(&[50.0, 50.0], &[200.0, 200.0], 500.0), [250.0, 250.0]);
        assert_eq!(columns(&[50.0, 50.0], &[60.0, 60.0], 500.0), [60.0, 60.0]);
        // cannot fit: wider than the page, so it scrolls
        assert!(columns(&[200.0; 5], &[400.0; 5], 600.0).iter().sum::<f32>() > 600.0);
    }

    #[test]
    fn only_wide_tables_and_code_scroll_sideways_and_nothing_else_leaves_the_page() {
        let many = format!("|{}\n|{}\n|{}\n", " Header |".repeat(16), "---|".repeat(16), " 1,234,567 |".repeat(16));
        let text = format!("# T\n\n{}\n\n| a | b |\n|---|---|\n| {} | x |\n\n{many}\n```\n{}\n```\n", "word ".repeat(200), "cell ".repeat(100), "x".repeat(400));
        for width in [300.0, 826.0] {
            let (p, _) = page(&text, width, ALL);
            assert_eq!(p.wide.len(), 2, "{width}");
            for i in p.items.iter().filter(|i| i.wide.is_none()) {
                assert!(i.rect.right() <= width + 1.0 && i.rect.bottom() <= p.height + 1.0, "{:?}", i.rect);
            }
        }
    }

    #[test]
    fn pieces_never_overlap_going_down() {
        let (p, _) = page("# A\n\ntext\n\n- a\n  - b\n\n> q\n\n```\nc\n```\n\n| t |\n|---|\n| u |\n\nend", 600.0, ALL);
        let texts: Vec<Rect> = p.items.iter().filter(|i| matches!(&i.what, What::Text(t) if !t.is_label())).map(|i| i.rect).collect();
        assert!(texts.windows(2).all(|w| w[0].bottom() <= w[1].top() + 0.5), "{texts:?}");
    }

    #[test]
    fn links_lead_to_the_web_or_a_heading_or_nowhere() {
        assert_eq!(target("https://a.example/b"), Target::Web("https://a.example/b".into()));
        assert_eq!(target("#Part-1"), Target::Heading("part-1".into()));
        for l in ["file:///C:/x.exe", "javascript:alert(1)", "other.md", "//host/share", "C:/x", "mailto:a@b.example", "https://", ""] {
            assert_eq!(target(l), Target::Other, "{l}");
        }
        assert_eq!(slug("What's next: Part 1"), "whats-next-part-1");
        let (p, _) = page("# A b\n\n# A b\n", 600.0, ALL);
        assert!(p.anchors["a-b"] < p.anchors["a-b-1"]);
    }

    #[test]
    fn a_file_of_the_largest_size_is_laid_out_in_steps() {
        let text = "Some **bold** text with `code` and a [link](https://example.com) in it, long enough to wrap.\n\n".repeat(10_000);
        let (p, longest) = page(&text, 800.0, Duration::from_millis(8));
        assert!(p.height > 100_000.0);
        // far above the slice of 8 ms, so a busy build machine passes, and far below a laid out whole
        assert!(longest < Duration::from_millis(400), "{longest:?}");
        let table = format!("| a | b | c |\n|---|---|---|\n{}", "| some words here | more words in this cell, enough to wrap it once or twice in the column | 1 |\n".repeat(10_000));
        let (_, longest) = page(&table, 800.0, Duration::from_millis(8));
        assert!(longest < Duration::from_millis(400), "one table is one step: {longest:?}");
    }
}
