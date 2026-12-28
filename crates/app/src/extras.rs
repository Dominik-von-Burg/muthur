//! The files of a task and of a question, as rows, and what a click on one does.
use crate::theme::{file_link, link, FileIcon, Pal};
use eframe::egui::{self, RichText};
use mu_core::ask::files::{AskFile, State};
use mu_core::deliverable::{self, Deliverable};
use mu_core::observe::DItem;
use std::path::{Path, PathBuf};

/// A task's last note as a sentence a person can read: no time stamp, none of MUTHUR's bookkeeping lines
/// ("exec started claude:7140...", session ids, key=value). None when there is nothing readable.
pub fn human_note(note: &str) -> Option<String> {
    let mut t = note.trim();
    let b = t.as_bytes();
    if b.len() > 17 && b[4] == b'-' && b[7] == b'-' && b[10] == b' ' && b[13] == b':' && b[16] == b' ' && b[..4].iter().all(u8::is_ascii_digit) {
        t = t[17..].trim();
    }
    let l = t.to_lowercase();
    let jargon =
        ["exec started", "exec start", "t3:", "session ", "worktree", "exec_thread"].iter().any(|j| l.contains(j)) || mu_core::adapters::agents().iter().any(|a| l.contains(&format!("{}:", a.id())));
    let id_like =
        t.split_whitespace().any(|w| w.len() >= 8 && w.chars().all(|c| c.is_ascii_hexdigit() || c == '-') && w.chars().any(|c| c.is_ascii_digit()) && w.chars().any(|c| c.is_ascii_alphabetic()));
    (!t.is_empty() && !jargon && !id_like).then(|| t.to_string())
}

/// A file the window shows.
#[derive(Clone, Debug)]
pub enum Source {
    /// Registered for a task.
    Task(Deliverable),
    /// What a question or an approval is about: always the content from when it was asked.
    Asked(AskFile),
}

impl Source {
    pub fn name(&self) -> &str {
        match self {
            Source::Task(d) => &d.name,
            Source::Asked(f) => &f.name,
        }
    }
    /// The original's path.
    pub fn path(&self) -> &Path {
        match self {
            Source::Task(d) => &d.path,
            Source::Asked(f) => Path::new(&f.path),
        }
    }
    fn url(&self) -> Option<&String> {
        match self {
            Source::Task(d) => d.url.as_ref(),
            Source::Asked(f) => f.url.as_ref(),
        }
    }
    /// It has a program of its own to open in (a script is only ever shown as text).
    pub fn opens(&self) -> bool {
        !matches!(self, Source::Asked(f) if f.runs())
    }
    /// Shown in this window instead of in another program.
    fn read_here(&self) -> bool {
        self.url().is_none() && (crate::reader::is_shown(self.path()) || !self.opens())
    }
    pub fn open(&self, home: &Path) -> Result<(), String> {
        match self {
            Source::Task(d) => deliverable::open(d),
            Source::Asked(f) => f.open(home),
        }
    }
    pub fn reveal(&self, home: &Path) -> Result<(), String> {
        match self {
            Source::Task(d) => deliverable::reveal(d),
            Source::Asked(f) => f.reveal(home),
        }
    }
}

/// What one file action does.
pub enum DAct {
    /// In its default program (a web page: in the browser).
    Open(Source),
    /// Shown in the preview's window (Markdown, images, scripts as text).
    Read(Source),
    Reveal(Source),
    Project(PathBuf),
}

/// One line: an icon and the file name (opens it, or shows it in this window), a muted "Show in folder" and `mark`: a word
/// about the file with its explanation. `there`: something can be shown.
fn file_row(ui: &mut egui::Ui, p: &Pal, s: &Source, there: bool, mark: Option<(&str, egui::Color32, &str)>) -> Option<DAct> {
    let mut act = None;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 10.0;
        let mark_w = mark.map_or(0.0, |(t, ..)| crate::theme::text_w(ui, t, crate::theme::META, false) + 15.0);
        let word = |ui: &mut egui::Ui| {
            if let Some((t, color, tip)) = mark {
                let r = ui.label(RichText::new(t).small().color(color));
                if !tip.is_empty() {
                    r.on_hover_text(tip);
                }
            }
        };
        if !there {
            file_link(ui, p, FileIcon::File, s.name(), false, mark_w);
            word(ui);
            return;
        }
        if let Some(u) = s.url() {
            let icon = mu_core::pr::host_of_address(u).map_or(FileIcon::Web, |h| FileIcon::Of(h.id()));
            if file_link(ui, p, icon, s.name(), true, 0.0).on_hover_text(u).clicked() {
                act = Some(DAct::Open(s.clone()));
            }
            return;
        }
        let read = s.read_here();
        let tip = if read { "Read it here" } else { "Open in its default app" };
        if file_link(ui, p, FileIcon::File, s.name(), true, 95.0 + mark_w).on_hover_text(tip).clicked() {
            act = Some(if read { DAct::Read(s.clone()) } else { DAct::Open(s.clone()) });
        }
        word(ui);
        if link(ui, "Show in folder", p.weak).clicked() {
            act = Some(DAct::Reveal(s.clone()));
        }
    });
    act
}

/// The files of a question or an approval, each with what became of it since. Returns the clicked action.
pub fn asked_panel(ui: &mut egui::Ui, p: &Pal, files: &[AskFile], error: Option<&String>) -> Option<DAct> {
    let mut act = None;
    ui.vertical(|ui| {
        for f in files {
            let mark = match f.state {
                State::Same if f.content => Some(("what you approve", p.weak)),
                State::Same => None,
                State::Changed => Some(("changed since", p.warn)),
                State::Missing => Some(("original missing", p.warn)),
                State::Lost => Some(("not available", p.danger)),
            };
            let clicked = file_row(ui, p, &Source::Asked(f.clone()), f.state != State::Lost, mark.map(|(t, c)| (t, c, "")));
            act = clicked.or(act.take());
            if let Some(n) = f.notice(f.state) {
                ui.add(egui::Label::new(RichText::new(n).size(crate::theme::SMALL).color(p.body)).wrap());
            }
        }
        if let Some(e) = error {
            ui.label(RichText::new(e).small().color(p.danger));
        }
    });
    act
}

/// One line per deliverable, and a muted project-folder link. Returns the clicked action.
pub fn deliverables_panel(ui: &mut egui::Ui, p: &Pal, items: &[DItem], workspace: Option<&PathBuf>, error: Option<&String>) -> Option<DAct> {
    let mut act = None;
    ui.vertical(|ui| {
        for it in items {
            let mark = match (it.exists, it.copied) {
                (false, _) => Some(("missing", p.danger, "")),
                (_, true) => Some(("copy", p.weak, "The original is gone; the kept copy is used.")),
                _ => None,
            };
            act = file_row(ui, p, &Source::Task(it.d.clone()), it.exists, mark).or(act.take());
        }
        if let Some(ws) = workspace {
            if items.iter().any(|i| i.d.url.is_none()) && link(ui, "Project folder", p.weak).clicked() {
                act = Some(DAct::Project(ws.clone()));
            }
        }
        if let Some(e) = error {
            ui.label(RichText::new(e).small().color(p.danger));
        }
    });
    act
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dv(p: &str, t: &str, n: &str) -> Deliverable {
        Deliverable { id: n.into(), project: p.into(), task: t.into(), name: n.into(), path: PathBuf::from(n), copy: None, url: None, registered_at: String::new() }
    }

    #[test]
    fn notes_are_shown_only_when_a_person_can_read_them() {
        crate::install_adapters();
        assert_eq!(human_note("2026-12-16 10:00 Waiting for a free slot: proj-a is full").as_deref(), Some("Waiting for a free slot: proj-a is full"));
        assert_eq!(human_note("2026-12-16 10:00 exec started claude:7140abcd-1111"), None);
        assert_eq!(human_note("started by 7140abcd-1111-2222"), None);
        assert_eq!(human_note("   "), None);
        assert_eq!(human_note("Draft is ready for review").as_deref(), Some("Draft is ready for review"));
    }

    #[test]
    fn a_click_shows_text_and_images_here_and_opens_the_rest() {
        let asked = |path: &str| Source::Asked(AskFile { path: path.into(), ..Default::default() });
        for (path, here, opens) in [("a.md", true, true), ("a.PNG", true, true), ("a.jpeg", true, true), ("a.pptx", false, true), ("a.pdf", false, true), ("a.ps1", true, false)] {
            assert_eq!((asked(path).read_here(), asked(path).opens()), (here, opens), "{path}");
        }
        assert!(!Source::Asked(AskFile { url: Some("https://x.y/a.md".into()), ..Default::default() }).read_here(), "a web page opens in the browser");
        assert!(Source::Task(dv("p", "t", "a.md")).read_here() && !Source::Task(dv("p", "t", "a.xlsx")).read_here());
    }
}
