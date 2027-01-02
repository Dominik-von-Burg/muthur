//! The file preview: a Markdown file, an image or a script's text, a deliverable or what a question is about, in the
//! preview's window, which grows to a reading size for it. Read only: the file is read and parsed on a background thread,
//! nothing in it runs or loads, and web links open in the browser only on a click. Back returns to the task, Escape closes
//! the window.
mod layout;
mod markdown;
mod page;

use crate::board::Group;
use crate::columns::{chevron, Turn};
use crate::extras::{DAct, Source};
use crate::preview::{self, close_button, error};
use crate::sync::Msg;
use crate::theme::{self, big_button, spinner, Pal, BODY, META, SMALL};
use crate::{motion, App};
use eframe::egui::{self, pos2, vec2, Id, Rect, Response, RichText, Sense, Ui};
use mu_core::ask::files::AskFile;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The window's width for reading; smaller when the app is.
const WIDTH: f32 = 880.0;
/// The largest file the preview renders.
const MAX_BYTES: u64 = 1024 * 1024;
/// The largest image file, and the longest side it is shown with (a larger one is scaled down).
const MAX_IMAGE: u64 = 32 * 1024 * 1024;
const MAX_SIDE: u32 = 4096;
/// Time per frame for laying out a long document.
const SLICE: Duration = Duration::from_millis(8);
/// The window grows from the task's size to the reading size.
const GROW: f32 = 0.16;

pub enum Load {
    Loading,
    Ready(Arc<markdown::Doc>),
    Picture(egui::TextureHandle),
    Failed(String),
}

/// What was read, and what the user has to know about it (the original changed since the question).
pub struct Shown {
    what: What,
    notice: Option<String>,
}

enum What {
    Doc(markdown::Doc),
    Picture(egui::ColorImage),
}

/// An open file.
pub struct Reader {
    /// Tells a late answer for an earlier file apart.
    pub id: u64,
    pub load: Load,
    notice: Option<String>,
    file: Source,
    /// Row key of its task's files, for the errors of Open and Show in folder.
    key: String,
    /// The task to go back to.
    task: String,
    right_side: bool,
    opened: Instant,
    /// The layout on show; the first one grows while it is made.
    page: Option<layout::Builder>,
    /// The layout being made for a new width or theme; it replaces `page` when complete.
    next: Option<layout::Builder>,
    laid: Option<(u32, bool, u32)>,
    view: page::View,
    meta_open: bool,
}

/// Markdown text inside another view (a pull request's description): parsed and laid out here, drawn like a file's page.
#[derive(Default)]
pub struct Text {
    source: String,
    doc: Option<markdown::Doc>,
    page: Option<layout::Builder>,
    laid: Option<(u32, bool, u32)>,
    view: page::View,
    /// Drawn in the last frame: only then is its selection the one Ctrl+C means.
    drawn: bool,
}

impl Text {
    /// Draw `source` over the width of `ui`, cut after `max` points of height when it is longer and `max` is given.
    /// Returns a web link that was clicked, and whether the text was cut.
    pub fn show(&mut self, ui: &mut Ui, p: &Pal, source: &str, salt: u64, max: Option<f32>) -> (Option<String>, bool) {
        let width = ui.available_width();
        let look = (width.round() as u32, ui.visuals().dark_mode, ui.ctx().pixels_per_point().to_bits());
        if self.source != source || self.doc.is_none() {
            (self.source, self.doc, self.laid) = (source.to_string(), Some(markdown::parse(source)), None);
            self.view = page::View::default();
            self.view.calm = true;
        }
        let Some(doc) = &self.doc else { return (None, false) };
        if self.laid != Some(look) {
            (self.laid, self.page) = (Some(look), Some(layout::Builder::new(width, *p)));
        }
        let Some(b) = &mut self.page else { return (None, false) };
        if !b.done {
            b.step(ui, doc, Instant::now() + SLICE);
            ui.ctx().request_repaint();
        }
        let height = max.map_or(b.page.height, |m| cut_at(&b.page, m));
        let cut = height < b.page.height;
        let (_, rect) = ui.allocate_space(vec2(width, height));
        let mut inner = ui.new_child(egui::UiBuilder::new().max_rect(rect));
        inner.set_clip_rect(rect.intersect(ui.clip_rect()));
        let open = page::show(&mut inner, p, doc, &b.page, &mut self.view, salt);
        // a click elsewhere drops the selection, so Ctrl+C belongs to the terminal again
        if ui.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|at| !inner.clip_rect().contains(at))) {
            self.view.sel = None;
        }
        self.drawn = true;
        (open, cut)
    }
}

/// Where a page longer than `max` is cut: below the last piece that ends within `max`, so no line is cut in half.
fn cut_at(page: &layout::Page, max: f32) -> f32 {
    if page.height <= max {
        return page.height;
    }
    let fits = page.items.iter().map(|i| i.rect.bottom()).filter(|b| *b <= max).fold(0.0, f32::max);
    if fits > 0.0 {
        fits
    } else {
        max
    }
}

enum Act {
    Back,
    Close,
    Open,
    Reveal,
    Reload,
    Web(String),
}

/// A file the preview renders.
pub fn is_markdown(p: &Path) -> bool {
    p.extension().is_some_and(|e| e.eq_ignore_ascii_case("md") || e.eq_ignore_ascii_case("markdown"))
}

fn is_image(p: &Path) -> bool {
    p.extension().is_some_and(|e| ["png", "jpg", "jpeg"].iter().any(|x| e.eq_ignore_ascii_case(x)))
}

/// A file this window shows by itself.
pub fn is_shown(p: &Path) -> bool {
    is_markdown(p) || is_image(p)
}

/// Read what `file` shows now.
fn read(file: &Source, home: &Path) -> Result<Shown, String> {
    match file {
        Source::Task(d) => {
            // without either copy the registered path names the reason
            Ok(Shown { what: load(&d.best_path().unwrap_or(d.path.clone()), None)?, notice: None })
        }
        Source::Asked(f) => Ok(Shown { what: load(&f.shown(home)?, Some(f))?, notice: f.notice(f.check(home)) }),
    }
}

/// Read and parse a file, or say in a sentence why not. For a question's file, only the content it was asked about.
fn load(path: &Path, asked: Option<&AskFile>) -> Result<What, String> {
    let image = is_image(path);
    let max = if image { MAX_IMAGE } else { MAX_BYTES };
    let gone = "The file is no longer there. It may have been moved or deleted.";
    let fail = |e: std::io::Error| match e.kind() {
        std::io::ErrorKind::NotFound => gone.to_string(),
        std::io::ErrorKind::PermissionDenied => crate::platform::NOT_READABLE.into(),
        _ => format!("The file could not be read: {e}"),
    };
    let meta = std::fs::metadata(path).map_err(fail)?;
    if !meta.is_file() {
        return Err(gone.into());
    }
    let too_big = |n: u64| format!("This file is too large for the preview ({:.1} MB, the limit is {} MB). Open it in its default app instead.", n as f64 / 1048576.0, max / 1048576);
    if meta.len() > max {
        return Err(too_big(meta.len()));
    }
    // it can grow while it is read
    let mut bytes = vec![];
    std::fs::File::open(path).map_err(fail)?.take(max + 1).read_to_end(&mut bytes).map_err(fail)?;
    if bytes.len() as u64 > max {
        return Err(too_big(bytes.len() as u64));
    }
    if asked.is_some_and(|f| !f.is(&bytes)) {
        return Err("The file changed while it was opened. Try again.".into());
    }
    if image {
        return picture(&bytes).map(What::Picture);
    }
    let text = decode(&bytes).ok_or("This file is not readable text, so the preview cannot show it. Open it in its default app instead.")?;
    if text.trim().is_empty() {
        return Err("This file is empty.".into());
    }
    Ok(What::Doc(if is_markdown(path) { markdown::parse(&text) } else { markdown::plain(&text) }))
}

/// Decode an image, scaled down to what the graphics card takes.
fn picture(bytes: &[u8]) -> Result<egui::ColorImage, String> {
    let fail = |e: String| format!("This image cannot be shown ({e}). Open it in its default app instead.");
    let mut r = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format().map_err(|e| fail(e.to_string()))?;
    let mut limits = image::Limits::default();
    (limits.max_image_width, limits.max_image_height) = (Some(20_000), Some(20_000));
    r.limits(limits);
    let mut img = r.decode().map_err(|e| fail(e.to_string()))?;
    if img.width().max(img.height()) > MAX_SIDE {
        img = img.thumbnail(MAX_SIDE, MAX_SIDE);
    }
    let img = img.into_rgba8();
    Ok(egui::ColorImage::from_rgba_unmultiplied([img.width() as usize, img.height() as usize], &img))
}

/// UTF-8, or UTF-16 with its byte order mark (Windows PowerShell writes that).
fn decode(b: &[u8]) -> Option<String> {
    let wide = |b: &[u8], f: fn([u8; 2]) -> u16| String::from_utf16(&b.chunks_exact(2).map(|c| f([c[0], c[1]])).collect::<Vec<_>>()).ok();
    match b {
        [0xFF, 0xFE, rest @ ..] => wide(rest, u16::from_le_bytes),
        [0xFE, 0xFF, rest @ ..] => wide(rest, u16::from_be_bytes),
        _ => std::str::from_utf8(b.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(b)).ok().filter(|s| !s.contains('\0')).map(String::from),
    }
}

/// Where the reading window sits: from the edge of the list it came from, over the CLI and, when that is too narrow,
/// over the other column. It never covers its own list.
fn place(mid: Rect, all: Rect, right_side: bool) -> Rect {
    let small = preview::place(mid, right_side);
    let room = if right_side { small.right() - all.left() } else { all.right() - small.left() } - preview::GAP;
    let w = WIDTH.min(room).max(small.width());
    let x = if right_side { small.right() - w } else { small.left() };
    Rect::from_min_size(pos2(x, small.top()), vec2(w, small.height()))
}

impl App {
    /// Open a file in the window. `task` names the task to go back to.
    pub(crate) fn open_reader(&mut self, file: Source, key: String, task: String, group: Group) {
        self.reader_id += 1;
        let r = Reader {
            id: self.reader_id,
            load: Load::Loading,
            notice: None,
            file,
            key,
            task,
            right_side: group.right_side(),
            opened: Instant::now(),
            page: None,
            next: None,
            laid: None,
            view: page::View::default(),
            meta_open: false,
        };
        self.open_errors.remove(&r.key);
        self.read_file(&r);
        self.reader = Some(r);
        self.preview_focus = true;
    }

    fn read_file(&self, r: &Reader) {
        let (id, file) = (r.id, r.file.clone());
        self.spawn(move || Msg::File { id, result: read(&file, &mu_core::status::find_home()) });
    }

    pub(crate) fn file_loaded(&mut self, id: u64, result: Result<Shown, String>) {
        if let Some(r) = self.reader.as_mut().filter(|r| r.id == id) {
            (r.load, r.notice) = match result {
                Ok(Shown { what: What::Doc(d), notice }) => (Load::Ready(Arc::new(d)), notice),
                Ok(Shown { what: What::Picture(i), notice }) => (Load::Picture(self.ctx.load_texture("reader", i, egui::TextureOptions::LINEAR)), notice),
                Err(e) => (Load::Failed(crate::sync::clean(&e)), None),
            };
        }
    }

    /// Ctrl+C with text selected in the file: copied here, before the terminal (which may have the keyboard) sees it.
    pub(crate) fn reader_copy(&mut self, ctx: &egui::Context) {
        // a description that is no longer on screen keeps no selection: Ctrl+C is the terminal's
        if !std::mem::take(&mut self.desc.drawn) {
            self.desc.view.sel = None;
        }
        let (view, page) = match &self.reader {
            Some(r) => (&r.view, &r.page),
            None => (&self.desc.view, &self.desc.page),
        };
        let (true, Some(b)) = (view.has_selection(), page) else { return };
        if ctx.input_mut(take_copy) {
            ctx.copy_text(view.copy(&b.page));
        }
    }

    /// The open file in the preview's window.
    pub(crate) fn reader_window(&mut self, ctx: &egui::Context, mid: Rect, p: &Pal) {
        let Some(mut r) = self.reader.take() else { return };
        let full = place(mid, ctx.content_rect(), r.right_side);
        let t = if self.motion.reduced() { 1.0 } else { (r.opened.elapsed().as_secs_f32() / GROW).min(1.0) };
        if t < 1.0 {
            ctx.request_repaint();
        }
        let small = preview::place(mid, r.right_side);
        let slot = small.lerp_towards(&full, motion::ease(t));
        let mut act = None;
        let salt = format!("file:{}", r.id);
        let opens = r.file.opens();
        let mut state = (&mut r, &mut act);
        let closed = self.window(
            ctx,
            p,
            slot,
            &salt,
            "Close",
            &mut state,
            |_, ui, (r, act)| header(ui, p, r, act),
            |app, ui, (r, act)| {
                if let Some(e) = app.open_errors.get(&r.key) {
                    error(ui, p, e);
                }
                body(ui, p, r, full.width() - preview::INNER, act);
            },
            |_, ui, (_, act)| {
                if opens && big_button(ui, p, "Open in default app", false, true).clicked() {
                    **act = Some(Act::Open);
                }
                if big_button(ui, p, "Show in folder", false, true).clicked() {
                    **act = Some(Act::Reveal);
                }
            },
        );
        // the page takes the keyboard, so the arrow and page keys scroll at once
        if std::mem::take(&mut self.preview_focus) {
            ctx.memory_mut(|m| m.request_focus(Id::unique(("reader-page", r.id))));
        }
        // a click elsewhere drops the selection, so Ctrl+C belongs to the terminal again
        if ctx.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|at| !slot.contains(at))) {
            r.view.sel = None;
        }
        let back = ctx.input_mut(|i| i.consume_key(egui::Modifiers::ALT, egui::Key::ArrowLeft) || i.pointer.button_pressed(egui::PointerButton::Extra1));
        if closed {
            act = Some(Act::Close);
        } else if back {
            act = Some(Act::Back);
        }
        match act {
            Some(Act::Close) => return self.close_preview(ctx),
            Some(Act::Back) => {
                self.preview_focus = true;
                return;
            }
            Some(Act::Open) => self.deliverable_act(r.key.clone(), DAct::Open(r.file.clone())),
            Some(Act::Reveal) => self.deliverable_act(r.key.clone(), DAct::Reveal(r.file.clone())),
            Some(Act::Reload) => {
                r.load = Load::Loading;
                self.read_file(&r);
            }
            Some(Act::Web(url)) => ctx.open_url(egui::OpenUrl::new_tab(url)),
            None => {}
        }
        self.reader = Some(r);
    }
}

/// Take this frame's Ctrl+C away from every other widget; whether there was one.
fn take_copy(i: &mut egui::InputState) -> bool {
    let hit = i.events.iter().any(|e| matches!(e, egui::Event::Copy));
    if hit {
        i.events.retain(|e| !matches!(e, egui::Event::Copy) && !matches!(e, egui::Event::Key { key: egui::Key::C, modifiers, .. } if modifiers.command));
    }
    hit
}

/// "< chief-802 | report.md ... x"
fn header(ui: &mut Ui, p: &Pal, r: &Reader, act: &mut Option<Act>) {
    egui::Frame::new().inner_margin(egui::Margin { left: 12, right: 12, top: 10, bottom: 10 }).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            if back_button(ui, p, &r.task).on_hover_text("Back to the task (Alt+Left)").clicked() {
                *act = Some(Act::Back);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if close_button(ui, p) {
                    *act = Some(Act::Close);
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    let name = RichText::new(r.file.name()).size(SMALL).family(egui::FontFamily::Name("medium".into())).color(p.text);
                    ui.add(egui::Label::new(name).truncate().show_tooltip_when_elided(false)).on_hover_text(r.file.path().display().to_string());
                });
            });
        });
    });
    let line = ui.available_rect_before_wrap();
    ui.painter().hline(line.x_range(), line.top(), egui::Stroke::new(1.0, p.stroke));
}

fn body(ui: &mut Ui, p: &Pal, r: &mut Reader, width: f32, act: &mut Option<Act>) {
    if let Some(n) = &r.notice {
        egui::Frame::new().fill(p.warn_soft).corner_radius(4).inner_margin(egui::Margin::symmetric(12, 10)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.add(egui::Label::new(RichText::new(n).size(SMALL).color(p.warn)).wrap());
        });
    }
    let doc = match &r.load {
        Load::Loading => {
            ui.horizontal(|ui| {
                spinner(ui, p, 0.0);
                ui.label(RichText::new("Reading the file\u{2026}").size(SMALL).color(p.weak));
            });
            return;
        }
        Load::Failed(e) => {
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 10.0;
                ui.add(egui::Label::new(RichText::new(e).size(BODY).color(p.body)).wrap());
                if theme::text_button(ui, p, "Try again", true).clicked() {
                    *act = Some(Act::Reload);
                }
            });
            return;
        }
        Load::Picture(t) => {
            // its own size, or the window's width when it is wider
            let size = t.size_vec2();
            ui.add(egui::Image::new((t.id(), size * (width / size.x).min(1.0))).alt_text(r.file.name()));
            return;
        }
        Load::Ready(d) => d.clone(),
    };
    ui.set_width(width);
    if let Some(meta) = &doc.meta {
        metadata(ui, p, meta, &mut r.meta_open);
    }
    // a new width, theme or display scale needs a new layout; the old one stays until it is complete
    let look = (width.round() as u32, ui.visuals().dark_mode, ui.ctx().pixels_per_point().to_bits());
    if r.laid != Some(look) {
        r.laid = Some(look);
        let b = layout::Builder::new(width, *p);
        if r.page.as_ref().is_some_and(|b| b.done) {
            r.next = Some(b);
        } else {
            (r.page, r.next) = (Some(b), None);
        }
    }
    if let Some(b) = r.next.as_mut().or(r.page.as_mut()).filter(|b| !b.done) {
        b.step(ui, &doc, Instant::now() + SLICE);
        ui.ctx().request_repaint();
    }
    if r.next.as_ref().is_some_and(|b| b.done) {
        r.page = r.next.take();
    }
    if let Some(b) = &r.page {
        if let Some(url) = page::show(ui, p, &doc, &b.page, &mut r.view, r.id) {
            *act = Some(Act::Web(url));
        }
    }
}

/// "< chief-802": a chevron and the task to go back to.
fn back_button(ui: &mut Ui, p: &Pal, task: &str) -> Response {
    let w = theme::text_w(ui, task, SMALL, false) + 30.0;
    let (rect, r) = ui.allocate_exact_size(vec2(w, 30.0), Sense::click());
    r.widget_info(|| egui::WidgetInfo::labeled(egui::accesskit::Role::Button, true, format!("Back to {task}")));
    if r.hovered() {
        ui.painter().rect_filled(rect, 3.0, p.hover);
    }
    let y = rect.center().y;
    chevron(ui, pos2(rect.left() + 12.0, y), Turn::Left, p.weak);
    theme::text_on_line(ui, rect.left() + 22.0, y, egui::Align::Min, task, egui::FontId::proportional(SMALL), if r.hovered() { p.text } else { p.weak });
    ring(ui, p, &r);
    r.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// A quiet line with a chevron that opens and closes what is below it.
fn fold(ui: &mut Ui, p: &Pal, text: &str, open: bool) -> Response {
    let (rect, r) = ui.allocate_exact_size(vec2(theme::text_w(ui, text, META, false) + 18.0, 20.0), Sense::click());
    r.widget_info(|| egui::WidgetInfo::selected(egui::accesskit::Role::Button, true, open, text));
    let c = if r.hovered() { p.text } else { p.weak };
    let y = rect.center().y;
    chevron(ui, pos2(rect.left() + 5.0, y), if open { Turn::Down } else { Turn::Right }, c);
    theme::text_on_line(ui, rect.left() + 16.0, y, egui::Align::Min, text, egui::FontId::proportional(META), c);
    ring(ui, p, &r);
    r.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn ring(ui: &Ui, p: &Pal, r: &Response) {
    if r.has_focus() && theme::kb_focus(ui.ctx()) {
        ui.painter().rect_stroke(r.rect, 3.0, egui::Stroke::new(2.0, p.accent), egui::StrokeKind::Inside);
    }
}

/// The file's metadata block: one quiet line that unfolds.
fn metadata(ui: &mut Ui, p: &Pal, meta: &str, open: &mut bool) {
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 8.0;
        let n = meta.lines().count();
        let text = format!("File metadata, {n} line{}", if n == 1 { "" } else { "s" });
        if fold(ui, p, &text, *open).clicked() {
            *open = !*open;
        }
        if *open {
            egui::Frame::new().fill(p.side).corner_radius(4).inner_margin(egui::Margin::symmetric(12, 10)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = 0.0;
                for s in markdown::code_pieces(meta) {
                    ui.add(egui::Label::new(RichText::new(s).font(egui::FontId::monospace(11.5)).color(p.weak)).wrap());
                }
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_description_is_cut_between_its_pieces() {
        let piece = |top: f32, bottom: f32| layout::Item { rect: Rect::from_min_max(pos2(0.0, top), pos2(100.0, bottom)), wide: None, what: layout::What::Dot };
        let page = layout::Page { items: vec![piece(0.0, 40.0), piece(50.0, 90.0), piece(100.0, 300.0)], height: 300.0, ..Default::default() };
        assert_eq!(cut_at(&page, 180.0), 90.0);
        assert_eq!(cut_at(&page, 300.0), 300.0, "all of it fits");
        // one piece taller than the limit: cut at the limit
        assert_eq!(cut_at(&layout::Page { items: vec![piece(0.0, 300.0)], height: 300.0, ..Default::default() }, 180.0), 180.0);
    }

    fn dir(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("mu-reader-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn files_that_cannot_be_shown_say_why() {
        let d = dir("errors");
        let put = |n: &str, b: &[u8]| {
            std::fs::write(d.join(n), b).unwrap();
            load(&d.join(n), None).err().unwrap()
        };
        assert!(load(&d.join("gone.md"), None).err().unwrap().contains("no longer there"));
        assert!(load(&d, None).err().unwrap().contains("no longer there"), "a folder is not a file");
        assert!(put("empty.md", b" \n").contains("empty"));
        assert!(put("binary.md", b"PK\x03\x04\0\0").contains("not readable text"));
        assert!(put("latin.md", b"caf\xE9").contains("not readable text"));
        let big = put("big.md", &vec![b'a'; MAX_BYTES as usize + 1]);
        assert!(big.contains("too large") && big.contains("default app"), "{big}");
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_question_shows_only_the_content_it_was_asked_about() {
        let d = dir("asked");
        std::fs::write(d.join("a.md"), "# Asked").unwrap();
        let f = AskFile { path: d.join("a.md").display().to_string(), sha256: mu_core::ask::files::sha256(b"# Asked"), content: true, ..Default::default() };
        let shown = read(&Source::Asked(f.clone()), &d).ok().unwrap();
        assert!(matches!(shown.what, What::Doc(_)) && shown.notice.is_none());
        // the original changed and there is no copy: the reason, never the new text
        std::fs::write(d.join("a.md"), "# Other").unwrap();
        assert!(read(&Source::Asked(f.clone()), &d).err().unwrap().contains("can no longer be shown"));
        assert!(load(&d.join("a.md"), Some(&f)).err().unwrap().contains("changed while"));
        // MUTHUR's copy is there: shown, with the notice
        let copy = f.copy(&d).unwrap();
        std::fs::create_dir_all(copy.parent().unwrap()).unwrap();
        std::fs::write(&copy, "# Asked").unwrap();
        let shown = read(&Source::Asked(f), &d).ok().unwrap();
        assert!(matches!(&shown.what, What::Doc(x) if matches!(&x.blocks[0].kind, markdown::Kind::Heading(1, t) if t.text == "Asked")));
        assert!(shown.notice.unwrap().contains("was changed after you were asked"));
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn images_and_scripts_are_shown() {
        let d = dir("image");
        let png = crate::mu::encode_png(2, 1, &[255, 0, 0, 255, 0, 255, 0, 255]).unwrap();
        std::fs::write(d.join("a.png"), png).unwrap();
        assert!(matches!(load(&d.join("a.png"), None), Ok(What::Picture(i)) if i.size == [2, 1]));
        std::fs::write(d.join("b.png"), "no image").unwrap();
        assert!(load(&d.join("b.png"), None).err().unwrap().contains("default app"));
        std::fs::write(d.join("c.ps1"), "# not a heading").unwrap();
        assert!(matches!(load(&d.join("c.ps1"), None), Ok(What::Doc(x)) if matches!(x.blocks[0].kind, markdown::Kind::Code(_))));
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn text_with_byte_order_marks_is_read() {
        let d = dir("bom");
        let wide: Vec<u8> = [0xFF, 0xFE].into_iter().chain("# Tïtle".encode_utf16().flat_map(u16::to_le_bytes)).collect();
        for (n, b) in [("a.md", b"\xEF\xBB\xBF# T\xC3\xAFtle".to_vec()), ("b.md", wide)] {
            std::fs::write(d.join(n), b).unwrap();
            let Ok(What::Doc(doc)) = load(&d.join(n), None) else { panic!("{n}") };
            assert!(matches!(&doc.blocks[0].kind, markdown::Kind::Heading(1, t) if t.text == "Tïtle"), "{n}");
        }
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn copying_from_the_file_never_reaches_the_terminal() {
        let c = egui::Event::Key { key: egui::Key::C, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::COMMAND };
        for (events, copy, left) in [(vec![c.clone(), egui::Event::Copy, egui::Event::Text("x".into())], true, 1), (vec![egui::Event::Text("c".into())], false, 1)] {
            let ctx = egui::Context::default();
            ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
                assert_eq!(ui.input_mut(take_copy), copy);
                assert_eq!(ui.input(|i| i.events.len()), left);
            }).drop_without_applying_deltas();
        }
    }

    #[test]
    fn only_markdown_files_open_here() {
        for (n, yes) in [("a.md", true), ("A.MD", true), ("a.markdown", true), ("a.txt", false), ("a.md.exe", false), ("md", false)] {
            assert_eq!(is_markdown(Path::new(n)), yes, "{n}");
        }
    }

    #[test]
    fn the_window_grows_for_reading_but_never_covers_its_own_list() {
        // the app at its first size, a large one and the smallest one
        for (w, reading) in [(1440.0, 880.0), (2200.0, 880.0), (1080.0, 758.0)] {
            let all = Rect::from_min_size(pos2(0.0, 0.0), vec2(w, 800.0));
            let mid = Rect::from_min_max(pos2(290.0, 40.0), pos2(w - 290.0, 800.0));
            for right in [false, true] {
                let (r, small) = (place(mid, all, right), preview::place(mid, right));
                assert_eq!(r.width(), reading, "{w} {right}");
                assert!(r.width() > small.width() && all.contains_rect(r));
                assert!(if right { r.right() <= mid.right() } else { r.left() >= mid.left() });
            }
        }
    }
}
