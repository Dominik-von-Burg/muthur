//! Markdown to a flat list of blocks (pulldown-cmark does the parsing). Files are untrusted: raw HTML stays text, images
//! become a line that says so, and nothing here opens or loads anything.
pub use pulldown_cmark::Alignment;
use pulldown_cmark::{BlockQuoteKind, CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd, TextMergeStream};

/// Text pieces are at most about this many characters, so one endless line cannot make a single huge layout.
const PIECE: usize = 4000;
/// Lines per piece of a code block (only the visible pieces are drawn).
const CODE_LINES: usize = 40;
/// Containers kept around a block: deeper ones add no more indent.
const MAX_NEST: usize = 8;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Style {
    pub bold: bool,
    pub italic: bool,
    pub strike: bool,
    pub code: bool,
    /// The note that stands in for an image.
    pub image: bool,
    /// Index into `Doc::links`.
    pub link: Option<usize>,
}

/// Styled text: each run ends at a byte offset of `text`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Inline {
    pub text: String,
    pub runs: Vec<(usize, Style)>,
}

impl Inline {
    fn push(&mut self, s: &str, style: Style) {
        if s.is_empty() {
            return;
        }
        self.text.push_str(s);
        match self.runs.last_mut() {
            Some((end, last)) if *last == style => *end = self.text.len(),
            _ => self.runs.push((self.text.len(), style)),
        }
    }

    /// The runs as (text, style).
    pub fn parts(&self) -> impl Iterator<Item = (&str, Style)> {
        let mut from = 0;
        self.runs.iter().map(move |(end, st)| (&self.text[std::mem::replace(&mut from, *end)..*end], *st))
    }

    /// Cut into pieces of about `PIECE` characters, at a space where there is one.
    fn split(self) -> Vec<Inline> {
        if self.text.len() <= PIECE {
            return vec![self];
        }
        let mut out = vec![];
        let mut cur = Inline::default();
        for (text, st) in self.parts() {
            for word in text.split_inclusive(' ') {
                for w in chunks(word, PIECE) {
                    if !cur.text.is_empty() && cur.text.len() + w.len() > PIECE {
                        out.push(std::mem::take(&mut cur));
                    }
                    cur.push(w, st);
                }
            }
        }
        out.push(cur);
        out
    }
}

/// `s` in parts of at most `n` bytes, cut between characters.
fn chunks(s: &str, n: usize) -> impl Iterator<Item = &str> {
    let mut rest = s;
    std::iter::from_fn(move || {
        let mut at = rest.len().min(n);
        while !rest.is_char_boundary(at) {
            at -= 1;
        }
        let (a, b) = rest.split_at(at);
        rest = b;
        (!a.is_empty()).then_some(a)
    })
}

#[derive(Clone, Debug, PartialEq)]
pub enum Marker {
    Bullet,
    Number(String),
    Task(bool),
}

/// A container around a block; the number tells two neighbouring quotes apart.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Nest {
    Quote(usize),
    Item,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Text(Inline),
    /// Level 1 to 6.
    Heading(u8, Inline),
    /// The lines of a code block, in pieces.
    Code(Vec<String>),
    Rule,
    Table {
        align: Vec<Alignment>,
        head: Vec<Inline>,
        rows: Vec<Vec<Inline>>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Block {
    pub nest: Vec<Nest>,
    /// Set on the first block of a list item.
    pub marker: Option<Marker>,
    /// Text of a tight list: little space above it.
    pub tight: bool,
    pub kind: Kind,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Doc {
    /// The metadata block at the top of the file, without its `---` lines.
    pub meta: Option<String>,
    pub blocks: Vec<Block>,
    /// Link targets as written.
    pub links: Vec<String>,
}

/// The metadata block (between `---` lines at the very top, starting with a `key:`) and the rest.
pub fn split_meta(text: &str) -> (Option<&str>, &str) {
    let none = (None, text);
    let Some(rest) = text.strip_prefix("---").and_then(|r| r.strip_prefix("\r\n").or_else(|| r.strip_prefix('\n'))) else {
        return none;
    };
    let is_key = rest.lines().next().is_some_and(|l| l.split_once(':').is_some_and(|(k, _)| !k.is_empty() && k.chars().all(|c| c.is_alphanumeric() || "_-. ".contains(c))));
    if !is_key {
        return none;
    }
    let mut at = 0;
    for line in rest.split_inclusive('\n') {
        if matches!(line.trim_end(), "---" | "...") {
            return (Some(rest[..at].trim_end()), &rest[at + line.len()..]);
        }
        at += line.len();
    }
    none
}

pub fn parse(text: &str) -> Doc {
    let (meta, body) = split_meta(text);
    let opts = Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_FOOTNOTES | Options::ENABLE_GFM;
    let mut b = Builder { doc: Doc { meta: meta.map(String::from), ..Default::default() }, ..Default::default() };
    for e in TextMergeStream::new(Parser::new_ext(body, opts)) {
        b.event(e);
    }
    b.flush(false);
    b.doc
}

/// A text file as it is: one code block.
pub fn plain(text: &str) -> Doc {
    Doc { blocks: vec![Block { nest: vec![], marker: None, tight: false, kind: Kind::Code(code_pieces(text)) }], ..Default::default() }
}

#[derive(Default)]
struct Builder {
    doc: Doc,
    nest: Vec<Nest>,
    quotes: usize,
    marker: Option<Marker>,
    /// Text being collected; None between blocks.
    cur: Option<Inline>,
    heading: Option<u8>,
    bold: usize,
    italic: usize,
    strike: usize,
    links: Vec<usize>,
    /// The next number of each open list (None: bullets).
    lists: Vec<Option<u64>>,
    /// Alt text and target of the open image.
    image: Option<(String, String)>,
    /// Text of the open code or HTML block.
    code: Option<String>,
    table: Option<(Vec<Alignment>, Vec<Vec<Inline>>)>,
}

impl Builder {
    fn style(&self) -> Style {
        Style { bold: self.bold > 0, italic: self.italic > 0, strike: self.strike > 0, link: self.links.last().copied(), ..Default::default() }
    }

    fn put(&mut self, s: &str, style: Style) {
        self.cur.get_or_insert_with(Inline::default).push(s, style);
    }

    fn link(&mut self, url: &str) -> usize {
        self.doc.links.push(url.to_string());
        self.doc.links.len() - 1
    }

    /// Plain text, with bare web addresses made into links.
    fn text(&mut self, s: &str) {
        let st = self.style();
        let mut rest = s;
        while st.link.is_none() {
            let Some(at) = ["https://", "http://"].iter().filter_map(|p| rest.find(p)).min() else { break };
            let tail = &rest[at..];
            let end = tail.find(|c: char| c.is_whitespace() || "<>\"|`".contains(c)).unwrap_or(tail.len());
            let mut url = tail[..end].trim_end_matches(['.', ',', ';', ':', '!', '?', '\'', '*', '_', ']']);
            // a closing bracket belongs to the sentence unless the address opened it
            while url.ends_with(')') && url.matches(')').count() > url.matches('(').count() {
                url = &url[..url.len() - 1];
            }
            self.put(&rest[..at], st);
            let link = (!url.ends_with("//")).then(|| self.link(url));
            self.put(url, Style { link, ..st });
            rest = &tail[url.len()..];
        }
        self.put(rest, st);
    }

    fn push(&mut self, kind: Kind, tight: bool) {
        let marker = self.marker.take();
        self.doc.blocks.push(Block { nest: self.nest.iter().take(MAX_NEST).copied().collect(), marker, tight, kind });
    }

    /// End the open text block. Text outside a paragraph is a tight list item's.
    fn flush(&mut self, tight: bool) {
        let Some(t) = self.cur.take() else { return };
        if let Some(level) = self.heading.take() {
            self.push(Kind::Heading(level, t), false);
            return;
        }
        for t in t.split() {
            self.push(Kind::Text(t), tight);
        }
    }

    fn event(&mut self, e: Event) {
        match e {
            Event::Start(t) => self.start(t),
            Event::End(t) => self.end(t),
            Event::Text(s) => {
                if let Some(c) = &mut self.code {
                    c.push_str(&s);
                } else if let Some((alt, _)) = &mut self.image {
                    alt.push_str(&s);
                } else {
                    self.text(&s);
                }
            }
            Event::Code(s) => {
                if let Some((alt, _)) = &mut self.image {
                    alt.push_str(&s);
                } else {
                    let st = Style { code: true, ..self.style() };
                    self.put(&s, st);
                }
            }
            Event::Html(s) => self.code.get_or_insert_default().push_str(&s),
            Event::InlineHtml(s) => {
                let tag: String = s.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_ascii_lowercase();
                let st = self.style();
                if matches!(tag.as_str(), "<br>" | "<br/>") {
                    self.put("\n", st);
                } else if !s.starts_with("<!--") {
                    self.put(&s, st);
                }
            }
            Event::InlineMath(s) | Event::DisplayMath(s) => self.text(&s),
            Event::FootnoteReference(s) => {
                let st = self.style();
                self.put(&format!("[{s}]"), st);
            }
            Event::SoftBreak | Event::HardBreak => {
                let s = if matches!(e, Event::SoftBreak) { " " } else { "\n" };
                if let Some((alt, _)) = &mut self.image {
                    alt.push(' ');
                } else {
                    let st = self.style();
                    self.put(s, st);
                }
            }
            Event::Rule => {
                self.flush(true);
                self.push(Kind::Rule, false);
            }
            Event::TaskListMarker(done) => self.marker = Some(Marker::Task(done)),
        }
    }

    fn start(&mut self, t: Tag) {
        match t {
            Tag::Paragraph => {
                self.flush(true);
                self.cur = Some(Inline::default());
            }
            Tag::Heading { level, .. } => {
                self.flush(true);
                self.heading = Some(level as u8 - HeadingLevel::H1 as u8 + 1);
                self.cur = Some(Inline::default());
            }
            Tag::BlockQuote(kind) => {
                self.flush(true);
                self.quotes += 1;
                self.nest.push(Nest::Quote(self.quotes));
                let name = match kind {
                    Some(BlockQuoteKind::Note) => "Note",
                    Some(BlockQuoteKind::Tip) => "Tip",
                    Some(BlockQuoteKind::Important) => "Important",
                    Some(BlockQuoteKind::Warning) => "Warning",
                    Some(BlockQuoteKind::Caution) => "Caution",
                    None => return,
                };
                self.put(name, Style { bold: true, ..Default::default() });
                self.flush(false);
            }
            Tag::CodeBlock(CodeBlockKind::Indented | CodeBlockKind::Fenced(_)) | Tag::HtmlBlock => {
                self.flush(true);
                self.code = Some(String::new());
            }
            Tag::List(first) => {
                self.flush(true);
                self.lists.push(first);
            }
            Tag::Item => {
                self.flush(true);
                self.marker = Some(match self.lists.last_mut() {
                    Some(Some(n)) => {
                        let m = Marker::Number(format!("{n}."));
                        *n = n.saturating_add(1);
                        m
                    }
                    _ => Marker::Bullet,
                });
                self.nest.push(Nest::Item);
            }
            Tag::FootnoteDefinition(label) => {
                self.flush(true);
                self.marker = Some(Marker::Number(format!("[{label}]")));
                self.nest.push(Nest::Item);
            }
            Tag::Table(align) => {
                self.flush(true);
                self.table = Some((align, vec![]));
            }
            Tag::TableHead | Tag::TableRow => {
                if let Some((_, rows)) = &mut self.table {
                    rows.push(vec![]);
                }
            }
            Tag::TableCell => self.cur = Some(Inline::default()),
            Tag::Emphasis => self.italic += 1,
            Tag::Strong => self.bold += 1,
            Tag::Strikethrough => self.strike += 1,
            Tag::Link { dest_url, .. } => {
                let i = self.link(&dest_url);
                self.links.push(i);
            }
            Tag::Image { dest_url, .. } => self.image = Some((String::new(), dest_url.to_string())),
            _ => {}
        }
    }

    fn end(&mut self, t: TagEnd) {
        match t {
            TagEnd::Paragraph | TagEnd::Heading(_) => self.flush(false),
            TagEnd::BlockQuote(_) => {
                self.flush(true);
                self.nest.pop();
            }
            TagEnd::CodeBlock | TagEnd::HtmlBlock => {
                let code = self.code.take().unwrap_or_default();
                let code = code.trim_end_matches(['\n', '\r']);
                let comment = matches!(t, TagEnd::HtmlBlock) && code.trim_start().starts_with("<!--") && code.trim_end().ends_with("-->");
                if !comment {
                    self.push(Kind::Code(code_pieces(code)), false);
                }
            }
            TagEnd::List(_) => {
                self.flush(true);
                self.lists.pop();
            }
            TagEnd::Item | TagEnd::FootnoteDefinition => {
                if self.marker.is_some() {
                    self.cur.get_or_insert_with(Inline::default); // an empty item still shows its marker
                }
                self.flush(true);
                self.nest.pop();
            }
            TagEnd::Table => {
                self.cur = None;
                if let Some((align, mut rows)) = self.table.take() {
                    let head = if rows.is_empty() { vec![] } else { rows.remove(0) };
                    self.push(Kind::Table { align, head, rows }, false);
                }
            }
            TagEnd::TableCell => {
                let cell = self.cur.take().unwrap_or_default();
                let mut parts = cell.split();
                let more = parts.len() > 1;
                let mut cell = parts.swap_remove(0);
                if more {
                    cell.push(" \u{2026} (cell shortened)", Style::default());
                }
                if let Some(row) = self.table.as_mut().and_then(|(_, rows)| rows.last_mut()) {
                    row.push(cell);
                }
            }
            TagEnd::Emphasis => self.italic = self.italic.saturating_sub(1),
            TagEnd::Strong => self.bold = self.bold.saturating_sub(1),
            TagEnd::Strikethrough => self.strike = self.strike.saturating_sub(1),
            TagEnd::Link => {
                self.links.pop();
            }
            TagEnd::Image => {
                let (alt, url) = self.image.take().unwrap_or_default();
                let name = url.rsplit(['/', '\\']).next().unwrap_or_default();
                let name = if alt.trim().is_empty() { name } else { alt.trim() };
                let st = Style { image: true, ..self.style() };
                self.put(&format!("Image not shown: {name}"), st);
            }
            _ => {}
        }
    }
}

/// A code block's text in pieces of `CODE_LINES` lines; tabs become spaces, endless lines are cut.
pub fn code_pieces(code: &str) -> Vec<String> {
    let code = code.replace('\t', "    ").replace('\r', "");
    let lines: Vec<&str> = code.split('\n').flat_map(|l| if l.is_empty() { vec![""] } else { chunks(l, PIECE).collect() }).collect();
    lines.chunks(CODE_LINES).map(|c| c.join("\n")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(d: &Doc) -> Vec<String> {
        d.blocks
            .iter()
            .map(|b| match &b.kind {
                Kind::Text(t) => t.text.clone(),
                Kind::Heading(n, t) => format!("h{n} {}", t.text),
                Kind::Code(c) => format!("code {}", c.join("\n")),
                Kind::Rule => "rule".into(),
                Kind::Table { head, rows, .. } => format!("table {}x{}", head.len(), rows.len()),
            })
            .collect()
    }

    fn style_of(d: &Doc, word: &str) -> Style {
        d.blocks
            .iter()
            .find_map(|b| match &b.kind {
                Kind::Text(t) => t.parts().find(|(s, _)| s.contains(word)).map(|(_, st)| st),
                _ => None,
            })
            .unwrap_or_else(|| panic!("no {word}"))
    }

    #[test]
    fn blocks_keep_their_order_and_nesting() {
        let d = parse("# Title\n\nHello\nworld\n\n- a\n  - b\n- [x] c\n\n3. n\n\n> q\n>\n> - in\n\n---\n\n```rust\nfn x() {}\n```\n");
        assert_eq!(texts(&d), ["h1 Title", "Hello world", "a", "b", "c", "n", "q", "in", "rule", "code fn x() {}"]);
        let nest: Vec<usize> = d.blocks.iter().map(|b| b.nest.len()).collect();
        assert_eq!(nest, [0, 0, 1, 2, 1, 1, 1, 2, 0, 0]);
        assert_eq!(d.blocks[4].marker, Some(Marker::Task(true)));
        assert_eq!(d.blocks[5].marker, Some(Marker::Number("3.".into())));
        assert!(d.blocks[2].tight && !d.blocks[1].tight);
    }

    #[test]
    fn inline_styles_and_links() {
        let d = parse("**bold** *it* ~~no~~ `code` [site](https://a.example/x) see https://b.example/y_z(1). End");
        assert!(style_of(&d, "bold").bold && style_of(&d, "it").italic && style_of(&d, "no").strike && style_of(&d, "code").code);
        assert_eq!(style_of(&d, "site").link, Some(0));
        assert_eq!(d.links, ["https://a.example/x", "https://b.example/y_z(1)"]);
        assert_eq!(style_of(&d, ". End").link, None);
        // brackets around a bare address stay outside it
        assert_eq!(parse("(https://c.example)").links, ["https://c.example"]);
    }

    #[test]
    fn tables_keep_cells_alignment_and_breaks() {
        let d = parse("| A | B |\n|---|--:|\n| x<br>y | `1` |\n| z |\n");
        let Kind::Table { align, head, rows } = &d.blocks[0].kind else { panic!("{d:?}") };
        assert_eq!((head.len(), rows.len(), align[1]), (2, 2, Alignment::Right));
        assert_eq!(rows[0][0].text, "x\ny");
        assert!(rows[0][1].runs[0].1.code);
        assert_eq!(rows[1].len(), 2, "short rows are filled up");
    }

    #[test]
    fn html_and_images_stay_text() {
        let d = parse("<script>alert(1)</script>\n\nUse <Dest> here ![chart](https://evil.example/x.png) ![](//host/share/p.png)\n\n<!-- hidden -->\n");
        assert_eq!(texts(&d), ["code <script>alert(1)</script>", "Use <Dest> here Image not shown: chart Image not shown: p.png"]);
        assert!(d.links.is_empty(), "an image's address is never a link");
    }

    #[test]
    fn metadata_is_split_off_only_at_the_top() {
        let d = parse("---\nid: a.b\ntitle: 'x'\n---\n\n# T\n");
        assert_eq!(d.meta.as_deref(), Some("id: a.b\ntitle: 'x'"));
        assert_eq!(texts(&d), ["h1 T"]);
        assert_eq!(split_meta("---\r\nid: a\r\n---\r\nx").1, "x");
        for plain in ["---\n\ntext\n\n---\n", "---\nid: never closed\n", "text\n---\nid: a\n---\n"] {
            assert_eq!(split_meta(plain), (None, plain));
        }
    }

    #[test]
    fn endless_text_is_cut_into_pieces() {
        let long = "word ".repeat(3000);
        let d = parse(&long);
        assert!(d.blocks.len() >= 3);
        assert_eq!(texts(&d).concat().trim(), long.trim());
        let d = parse(&format!("```\n{}\n```", "é".repeat(9000)));
        let Kind::Code(c) = &d.blocks[0].kind else { panic!() };
        assert!(c[0].lines().all(|l| l.len() <= PIECE));
        assert_eq!(code_pieces(&"x\n".repeat(100)).len(), 3);
    }

    #[test]
    fn odd_input_does_not_panic() {
        for s in ["", "|", "| a |\n|---|", "- ", "- [ ]", "1.", "> ", "[^1]: x\n\ny[^1]", "![", "**", "https://", "```", "<", "<!--", "# ", "- ```\n  x"] {
            parse(s);
        }
        parse(&"> ".repeat(5000));
        parse(&"- ".repeat(5000));
        assert_eq!(parse("- \n- b").blocks.len(), 2, "an empty item keeps its marker");
    }
}
