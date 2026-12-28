//! The Backlog (in the titlebar): open tasks MUTHUR did not start, by project. A row offers Open and Adopt;
//! the full view (the preview's window) shows the whole task and offers Adopt and Drop.
use crate::columns::{group_head, padded, GROUP_TEXT, POPUP_PAD};
use crate::preview::{self, capital, close_button, error, head, para, short_day};
use crate::review::Tone;
use crate::tasks::task_tip;
use crate::theme::{self, big_button, item_row, list_card, muted, spinner, task_title, text_button, text_w, Pal, BODY, META, SMALL};
use crate::{icons, App, Local};
use eframe::egui::{self, Id, Rect, RichText, Ui};
use mu_core::desktop::TaskDetail;
use mu_core::done::DoneItem;
use mu_core::inbox;
use mu_core::snapshot::Snapshot;
use mu_core::tasks::{source_of, OtherTask};
use std::collections::{HashMap, HashSet};

/// The task the full view shows.
pub struct TaskView {
    /// `<project>/<id>`.
    pub key: String,
    pub load: TaskLoad,
    /// The list's row, to give the keyboard back to on close.
    row: Option<Id>,
}

pub enum TaskLoad {
    Loading,
    Ready(Box<TaskDetail>),
    Failed(String),
}

/// What a click in the full view asks for; done after drawing.
enum ViewAct {
    Triage(inbox::Triage),
    /// Drop was pressed on a task whose close others can see: ask first.
    AskDrop,
    CancelDrop,
    Show(OtherTask),
    Reload,
    Close,
}

impl App {
    /// The state of a recorded instruction, and what came of it.
    fn action_progress(&mut self, ui: &mut Ui, p: &Pal, r: &mu_core::ledger::Request) {
        let color = if r.phase == mu_core::ledger::Phase::Failed { p.danger } else { p.accent };
        ui.label(RichText::new(format!("{} · {} · {}", r.id, r.response, r.phase.label())).size(META).color(color));
        if !r.result_note.is_empty() {
            ui.label(RichText::new(crate::sync::clean(&r.result_note)).size(META).color(p.weak));
        }
    }

    /// The Backlog: one collapsible list per project, rows with Open and Adopt.
    pub(crate) fn other_work(&mut self, ui: &mut egui::Ui, s: &Snapshot, p: &Pal) {
        let n: usize = s.inbox.other.iter().map(|(_, l)| l.len()).sum();
        if let Some(u) = s.inbox.unknown() {
            padded(ui, |ui| ui.label(RichText::new(format!("{u} Its open tasks are not shown.")).small().color(p.warn)));
            ui.add_space(6.0);
        }
        // what a project says about its task systems: a calm line, also under an empty list
        let notes = |ui: &mut egui::Ui| {
            for (project, note) in &s.inbox.notes {
                padded(ui, |ui| {
                    let line = ui.label(RichText::new(format!("{project}: {}", note.line)).small().color(p.weak));
                    if let Some(why) = &note.why {
                        line.on_hover_text(why);
                    }
                });
            }
        };
        if n == 0 {
            if s.inbox.unread.is_empty() {
                padded(ui, |ui| muted(ui, p, "The Backlog is empty."));
            }
            notes(ui);
            return;
        }
        let mut act: Option<(OtherTask, inbox::Triage)> = None;
        let mut open: Option<(OtherTask, Id)> = None;
        padded(ui, |ui| muted(ui, p, "Open tasks MUTHUR did not start. Adopt one to hand it to MUTHUR; open one to read or drop it."));
        notes(ui);
        for (project, list) in &s.inbox.other {
            let mut group = group_head(ui, p, Id::unique(("backlog-group", project)), &format!("{project} · {}", list.len()));
            group.show_body_unindented(ui, |ui| {
                list_card(ui, p, |ui| {
                    for (i, t) in list.iter().enumerate() {
                        let key = format!("{}/{}", t.project, t.id);
                        let progress: Vec<_> = s.inbox.other_actions(t).cloned().collect();
                        let state = self.triage_state(&key);
                        // one that failed is shown and may be tried again
                        let under_way = progress.iter().any(|r| r.phase != mu_core::ledger::Phase::Failed);
                        let rw = if under_way {
                            text_w(ui, "Open", META, true)
                        } else {
                            text_w(ui, "Open", META, true)
                                + 8.0
                                + match &state {
                                    Triage::Sending(_) => text_w(ui, "Adopt", META, true), // the spinner takes the button's place
                                    Triage::Open => text_w(ui, "Adopt", META, true),
                                }
                        };
                        let status = t.status.replace('_', " ");
                        // the row is clickable behind its own content, so the buttons on it win
                        let id = Id::unique(("backlog-row", &key));
                        let bg = ui.painter().add(egui::Shape::Noop);
                        let row = ui
                            .scope_builder(egui::UiBuilder::new().scope_id(id).sense(egui::Sense::click()), |ui| {
                                // selectable text would take the click meant for the row
                                ui.style_mut().interaction.selectable_labels = false;
                                item_row(
                                    ui,
                                    p,
                                    i == 0,
                                    (GROUP_TEXT, POPUP_PAD),
                                    rw,
                                    |ui| {
                                        task_title(ui, p, self.extras.task_provider(&t.project, &t.id), &t.title).on_hover_ui(|ui| task_tip(ui, p, &t.title, &t.project, &t.id));
                                        ui.spacing_mut().interact_size.y = 0.0;
                                        ui.horizontal(|ui| {
                                            ui.spacing_mut().item_spacing.x = 0.0;
                                            let from = source_of(&s.data, &t.project, &t.id);
                                            theme::source_mark(ui, p, from.as_ref());
                                            ui.label(RichText::new(if from.is_some() { format!(" \u{b7} {status}") } else { status }).size(META).color(p.weak));
                                        });
                                        for r in &progress {
                                            self.action_progress(ui, p, r);
                                        }
                                        if let Some(e) = self.triage_errors.get(&key) {
                                            ui.label(RichText::new(e).size(META).color(p.danger));
                                        }
                                    },
                                    |ui| {
                                        // right to left: the last one added is leftmost
                                        if !under_way {
                                            match &state {
                                                Triage::Sending(word) => {
                                                    spinner(ui, p, text_w(ui, "Adopt", META, true)).on_hover_text(*word);
                                                }
                                                Triage::Open => {
                                                    if text_button(ui, p, "Adopt", true).on_hover_text("MUTHUR takes it over").clicked() {
                                                        act = Some((t.clone(), inbox::Triage::Adopt));
                                                    }
                                                }
                                            }
                                        }
                                        if text_button(ui, p, "Open", true).on_hover_text("Read the whole task").clicked() {
                                            open = Some((t.clone(), id));
                                        }
                                    },
                                );
                            })
                            .response;
                        if row.hovered() {
                            ui.painter().set(bg, egui::Shape::rect_filled(row.rect, 0.0, p.hover));
                        }
                        if row.has_focus() && theme::kb_focus(ui.ctx()) {
                            ui.painter().rect_stroke(row.rect, 3.0, egui::Stroke::new(2.0, p.accent), egui::StrokeKind::Inside);
                        }
                        if row.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                            open = Some((t.clone(), id));
                        }
                    }
                });
            });
        }
        if let Some((t, a)) = act {
            self.triage(&t, a);
        }
        if let Some((t, row)) = open {
            (self.sel, self.reader) = (None, None); // one window at a time
            self.show_task(&t, Some(row));
        }
    }

    fn triage_state(&self, key: &str) -> Triage {
        match self.triage.get(key) {
            Some(Local::Sending) => Triage::Sending("Saving\u{2026}"),
            Some(_) => Triage::Sending("Refreshing\u{2026}"),
            None => Triage::Open,
        }
    }

    /// Open the full view on `t` and read it (afresh every time: it is never cached).
    fn show_task(&mut self, t: &OtherTask, row: Option<Id>) {
        let row = row.or_else(|| self.backlog_view.as_ref().and_then(|v| v.row));
        self.drop_asked = None;
        self.backlog_view = Some(TaskView { key: format!("{}/{}", t.project, t.id), load: TaskLoad::Loading, row });
        self.preview_at = std::time::Instant::now();
        self.preview_focus = true;
        self.load_task(t.project.clone(), t.id.clone());
    }

    /// Back to the list, which kept its scroll position and open groups.
    pub(crate) fn close_task_view(&mut self, ctx: &egui::Context) {
        self.drop_asked = None;
        if let Some(id) = self.backlog_view.take().and_then(|v| v.row) {
            ctx.memory_mut(|m| m.request_focus(id));
        }
    }

    /// The full view: the preview's window over the CLI, where the preview of a left-column row sits.
    pub(crate) fn task_view(&mut self, ctx: &egui::Context, s: &Snapshot, mid: Rect, p: &Pal) {
        let Some(key) = self.backlog_view.as_ref().map(|v| v.key.clone()) else { return };
        let all: Vec<&OtherTask> = s.inbox.other.iter().flat_map(|(_, list)| list).collect();
        let Some(idx) = all.iter().position(|t| format!("{}/{}", t.project, t.id) == key) else {
            // gone (adopted, dropped or closed elsewhere): back to the list
            self.close_task_view(ctx);
            return;
        };
        let t = all[idx].clone();
        let next = (all.len() > 1).then(|| all[(idx + 1) % all.len()].clone());
        let mut act: Option<ViewAct> = None;
        let system = self.extras.task_provider(&t.project, &t.id);
        let went_next = self.window(
            ctx,
            p,
            preview::place(mid, false),
            &format!("backlog:{key}"),
            &preview::next_label(next.as_ref().map(|t| t.id.as_str())),
            &mut act,
            |_, ui, act| {
                egui::Frame::new().inner_margin(egui::Margin { left: 20, right: 12, top: 10, bottom: 10 }).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 10.0;
                        icons::show(ui, p, system, icons::NORMAL, "Task in");
                        ui.label(RichText::new(&t.project).size(SMALL).color(p.weak));
                        ui.label(RichText::new(&t.id).size(SMALL).family(egui::FontFamily::Name("medium".into())).color(p.text));
                        if let Some(from) = source_of(&s.data, &t.project, &t.id) {
                            if from.url.is_empty() {
                                theme::source_mark(ui, p, Some(&from));
                            } else {
                                icons::show(ui, p, mu_core::pr::host_of_address(&from.url).map(|h| h.id()), icons::NORMAL, "On");
                                ui.hyperlink_to(RichText::new(from.mark()).size(SMALL), &from.url).on_hover_text("Open it in the browser");
                            }
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if close_button(ui, p) {
                                *act = Some(ViewAct::Close);
                            }
                            ui.label(RichText::new(format!("{} of {}", idx + 1, all.len())).size(SMALL).color(p.weak));
                        });
                    });
                });
                let r = ui.available_rect_before_wrap();
                ui.painter().hline(r.x_range(), r.top(), egui::Stroke::new(1.0, p.stroke));
            },
            |app, ui, act| app.task_body(ui, p, s, &t, act),
            |app, ui, act| app.task_footer(ui, p, s, &t, act),
        );
        if went_next {
            act = Some(next.map_or(ViewAct::Close, ViewAct::Show));
        }
        if std::mem::take(&mut self.preview_focus) {
            ctx.memory_mut(|m| m.request_focus(Id::unique("preview-close")));
        }
        match act {
            // the list's row shows what became of it
            Some(ViewAct::Triage(a)) => {
                self.triage(&t, a);
                self.close_task_view(ctx);
            }
            Some(ViewAct::AskDrop) => self.drop_asked = Some(key.clone()),
            Some(ViewAct::CancelDrop) => self.drop_asked = None,
            Some(ViewAct::Show(next)) => self.show_task(&next, None),
            Some(ViewAct::Reload) => self.show_task(&t, None),
            Some(ViewAct::Close) => self.close_task_view(ctx),
            None => {}
        }
    }

    fn task_body(&mut self, ui: &mut Ui, p: &Pal, s: &Snapshot, t: &OtherTask, act: &mut Option<ViewAct>) {
        let key = format!("{}/{}", t.project, t.id);
        // out of `self` while drawing: the progress rows below need all of it
        let Some(view) = self.backlog_view.take() else { return };
        let full = match &view.load {
            TaskLoad::Ready(full) => Some(full.as_ref()),
            _ => None,
        };
        let status = full.map_or(t.status.as_str(), |f| f.status.as_str()).replace('_', " ");
        let mut chips = vec![(capital(&status), Tone::Plain)];
        if let Some(f) = full {
            if let Some(n) = f.priority {
                chips.push((format!("Priority P{n}"), Tone::Plain));
            }
            if !f.issue_type.is_empty() {
                chips.push((capital(&f.issue_type), Tone::Plain));
            }
        }
        head(ui, p, "Backlog", full.map_or(t.title.as_str(), |f| f.title.as_str()), &chips);
        for r in s.inbox.other_actions(t) {
            self.action_progress(ui, p, r);
        }
        if let Some(e) = self.triage_errors.get(&key) {
            error(ui, p, e);
        }
        match &view.load {
            TaskLoad::Loading => {
                ui.horizontal(|ui| {
                    spinner(ui, p, 0.0);
                    ui.label(RichText::new("Reading the task\u{2026}").size(SMALL).color(p.weak));
                });
            }
            TaskLoad::Failed(e) => {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(format!("Could not read the task: {e}")).size(SMALL).color(p.danger));
                    if text_button(ui, p, "Retry", true).clicked() {
                        *act = Some(ViewAct::Reload);
                    }
                });
            }
            TaskLoad::Ready(f) => {
                for (title, text) in [("Description", &f.description), ("Acceptance criteria", &f.acceptance), ("Design", &f.design), ("Notes", &f.notes)] {
                    if !text.trim().is_empty() {
                        para(ui, p, title, text.trim_end());
                    }
                }
                if f.description.trim().is_empty() {
                    ui.label(RichText::new("No description.").size(BODY).color(p.weak));
                }
                for c in &f.comments {
                    let by = [c.author.clone(), short_day(&c.created_at)].into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join(" \u{b7} ");
                    para(ui, p, &format!("Comment \u{b7} {by}"), c.text.trim_end());
                }
                if let Some(e) = &f.comments_error {
                    error(ui, p, &format!("Could not read the comments: {e}"));
                }
            }
        }
        self.backlog_view = Some(view);
    }

    fn task_footer(&mut self, ui: &mut Ui, p: &Pal, s: &Snapshot, t: &OtherTask, act: &mut Option<ViewAct>) {
        if s.inbox.other_actions(t).any(|r| r.phase != mu_core::ledger::Phase::Failed) {
            return; // already under way: the progress above says where it stands
        }
        let key = format!("{}/{}", t.project, t.id);
        match self.triage_state(&key) {
            Triage::Sending(word) => {
                spinner(ui, p, 0.0);
                ui.label(RichText::new(word).size(SMALL).color(p.weak));
            }
            Triage::Open if self.drop_asked.as_ref() == Some(&key) => {
                let ok = !self.read_only();
                if let Some(question) = drop_question(t) {
                    ui.label(RichText::new(question).size(SMALL).color(p.warn));
                }
                if big_button(ui, p, "Close it", false, ok).clicked() {
                    *act = Some(ViewAct::Triage(inbox::Triage::Drop(None)));
                }
                if big_button(ui, p, "Cancel", true, true).clicked() {
                    *act = Some(ViewAct::CancelDrop);
                }
            }
            Triage::Open => {
                let ok = !self.read_only();
                if big_button(ui, p, "Adopt", true, ok).on_hover_text("MUTHUR takes it over").clicked() {
                    *act = Some(ViewAct::Triage(inbox::Triage::Adopt));
                }
                if big_button(ui, p, "Drop", false, ok).on_hover_text("Close it, it is not needed").clicked() {
                    *act = Some(if drop_question(t).is_some() { ViewAct::AskDrop } else { ViewAct::Triage(inbox::Triage::Drop(None)) });
                }
            }
        }
    }
}

/// Where Adopt / Drop stands for one task.
enum Triage {
    /// Under way; what is being waited for.
    Sending(&'static str),
    Open,
}

/// What the user confirms before a Drop that others can see (closing a GitHub issue). None: a Drop takes effect at once.
fn drop_question(t: &OtherTask) -> Option<String> {
    t.public.as_ref().map(|what| format!("Close {what}? Others can see that it is closed."))
}

/// Forget local dismissals a snapshot no longer lists (the file now hides them).
pub fn prune_dismissed(dismissed: &mut HashSet<String>, done: &[DoneItem]) {
    dismissed.retain(|k| done.iter().any(|d| &d.key == k));
}

/// Forget Adopt / Drop states that a view made obsolete: the task left the list, or the click was saved before the
/// reading of its project began (`read_since`).
pub fn prune_triage(local: &mut HashMap<String, Local>, other: &[(String, Vec<OtherTask>)], read_since: impl Fn(&str, std::time::Instant) -> bool) {
    local.retain(|k, state| {
        let listed = other.iter().flat_map(|(_, list)| list.iter()).any(|t| format!("{}/{}", t.project, t.id) == *k);
        listed
            && match state {
                Local::Sending => true,
                Local::Answered(at) => !read_since(k.split_once('/').map_or("", |(p, _)| p), *at),
            }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn done_item(id: &str) -> DoneItem {
        DoneItem { id: id.into(), project: "p".into(), title: id.into(), message: String::new(), closed_at: "t".into(), key: format!("p/{id}@t") }
    }

    #[test]
    fn dismiss_hides_at_once_and_until_the_file_does() {
        // #25: the card goes the moment Dismiss is clicked, not after the next (slow) refresh
        let done = vec![done_item("a"), done_item("b")];
        let mut gone: HashSet<String> = ["p/a@t".to_string()].into();
        let shown = crate::board::build(
            &mu_core::snapshot::Snapshot { data: serde_json::json!({}), inbox: mu_core::inbox::Inbox { done: done.clone(), ..Default::default() } },
            &crate::board::Input { dismissed: Some(&gone), ..Default::default() },
        );
        assert_eq!(shown.verify.iter().map(|e| e.reference.as_str()).collect::<Vec<_>>(), ["b"]);
        // a snapshot taken before the write still lists it: stays hidden
        prune_dismissed(&mut gone, &done);
        assert!(gone.contains("p/a@t"));
        // once the snapshot no longer lists it, the local entry is dropped
        prune_dismissed(&mut gone, &[done_item("b")]);
        assert!(gone.is_empty());
    }

    fn other(public: Option<&str>) -> OtherTask {
        OtherTask { id: "p-1".into(), project: "p".into(), title: "x".into(), status: "open".into(), public: public.map(String::from) }
    }

    #[test]
    fn triage_state_kept_until_a_later_snapshot() {
        let listed = vec![("p".to_string(), vec![other(None)])];
        let before = std::time::Instant::now();
        let at = before + std::time::Duration::from_secs(1);
        let mut m = HashMap::from([("p/p-1".to_string(), Local::Answered(at))]);
        prune_triage(&mut m, &listed, |_, t| before >= t);
        assert_eq!(m.len(), 1, "a reading from before the click was saved says nothing about it");
        prune_triage(&mut m, &listed, |p, t| p == "p" && at >= t);
        assert!(m.is_empty(), "a later one is the truth, whatever it lists");
        m.insert("p/p-1".to_string(), Local::Sending);
        prune_triage(&mut m, &[], |_, t| before >= t);
        assert!(m.is_empty(), "the task left the list");
    }

    #[test]
    fn only_a_close_others_see_is_confirmed() {
        assert_eq!(drop_question(&other(None)), None);
        assert_eq!(drop_question(&other(Some("GitHub #117"))).unwrap(), "Close GitHub #117? Others can see that it is closed.");
    }
}
