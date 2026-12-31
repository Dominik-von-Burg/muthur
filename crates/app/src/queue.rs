//! The titlebar's Queue: per project the Ready tasks, which the core starts by itself in this order, and the ones on hold.
//! Hold, Make ready, Pause all and dragging a row are requests to the core; the popup shows them at once (`Edit`) and
//! takes them back when the core refuses. A new task comes from MUTHUR, when the user asks for one in chat.
use crate::client;
use crate::columns::{padded, POPUP_PAD};
use crate::sync::{clean, Msg};
use crate::tasks::{start_tip, task_tip};
use crate::theme::{danger_text, muted, secondary_button, semi, spinner, task_title, text_button, text_w, tint, Pal, BODY, BTN_H, META, TEXT_GAP, TEXT_GAP_W};
use crate::App;
use eframe::egui::{self, RichText, Sense, Stroke};
use mu_core::desktop::{Instruction, Target};
use mu_core::queue::{in_order, running, Place};
use mu_core::snapshot::Snapshot;
use mu_core::status::TaskState;
use mu_core::task_system::Source;
use mu_core::tasks::{may_go_on, source_of, MuTask, Waits};
use std::time::Instant;

/// What a finished queue operation was.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Op {
    Start,
    Remove,
    /// The oldest `Edit` that was sent.
    Edit,
}

/// A change of the queue made here, shown before MUTHUR's projection has it.
#[derive(Clone, Debug, PartialEq)]
pub enum Edit {
    Hold(String, String),
    Ready(String, String),
    /// (project, task, the task it goes before; None: last)
    Move(String, String, Option<String>),
    Pause(bool),
}

impl Edit {
    fn instruction(&self) -> Instruction {
        match self.clone() {
            Edit::Hold(p, id) => client::Hold(p, id),
            Edit::Ready(p, id) => client::MakeReady(p, id),
            Edit::Move(p, id, before) => client::Move(p, id, before),
            Edit::Pause(on) => client::PauseQueue(on),
        }
    }
    fn key(&self) -> String {
        match self {
            Edit::Hold(p, id) | Edit::Ready(p, id) | Edit::Move(p, id, _) => format!("queue:{p}/{id}"),
            Edit::Pause(_) => "queue:".into(),
        }
    }
}

/// How far an edit is. They are sent one after the other, so two quick drags land in order.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Sent {
    No,
    Now,
    /// MUTHUR recorded it: a projection read after this has it.
    Done(Instant),
}

pub type Edits = Vec<(Edit, Sent)>;

/// One project of the popup.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Lane {
    pub project: String,
    pub name: String,
    pub workers: Option<u64>,
    pub limit: u64,
    pub ready: Vec<(MuTask, Place)>,
    pub hold: Vec<(MuTask, Place)>,
}

pub fn key_of(t: &MuTask) -> String {
    format!("queue:{}/{}", t.project, t.id)
}

/// The projects with waiting tasks, in MUTHUR's order, with this window's edits applied.
pub fn lanes(s: &Snapshot, waiting: &[MuTask], edits: &Edits) -> Vec<Lane> {
    let facts = &s.data["queue"]["projects"];
    let mut names: Vec<&str> = facts.as_object().into_iter().flatten().map(|(k, _)| k.as_str()).collect();
    for t in waiting {
        if !names.contains(&t.project.as_str()) {
            names.push(&t.project);
        }
    }
    let mut out = vec![];
    for p in names {
        let own = in_order(waiting.iter().filter(|t| t.project == p)).into_iter().map(|(t, q)| (t.clone(), q));
        let (ready, hold): (Vec<_>, Vec<_>) = own.partition(|(_, q)| q.ready);
        if ready.is_empty() && hold.is_empty() {
            continue;
        }
        let f = &facts[p];
        let mut lane = Lane { project: p.into(), name: f["name"].as_str().unwrap_or(p).into(), workers: f["workers"].as_u64(), limit: f["limit"].as_u64().unwrap_or(1), ready, hold };
        edits.iter().for_each(|(e, _)| apply(&mut lane, e));
        out.push(lane);
    }
    out
}

/// Applying an edit that the projection already has changes nothing.
fn apply(l: &mut Lane, e: &Edit) {
    let at = |v: &[(MuTask, Place)], id: &str| v.iter().position(|(t, _)| t.id == id);
    match e {
        Edit::Hold(p, id) if *p == l.project => {
            if let Some(i) = at(&l.ready, id) {
                let (t, q) = l.ready.remove(i);
                l.hold.insert(0, (t, Place { ready: false, asked: false, reason: String::new(), ..q }));
            }
        }
        Edit::Ready(p, id) if *p == l.project => {
            if let Some(i) = at(&l.hold, id) {
                let (t, q) = l.hold.remove(i);
                l.ready.push((t, Place { ready: true, reason: String::new(), ..q }));
            }
        }
        Edit::Move(p, id, before) if *p == l.project && before.as_ref() != Some(id) => {
            if let Some(i) = at(&l.ready, id) {
                let row = l.ready.remove(i);
                let to = before.as_ref().and_then(|b| at(&l.ready, b)).unwrap_or(l.ready.len());
                l.ready.insert(to, row);
            }
        }
        _ => {}
    }
}

/// Where a row dropped at height `y` goes: the index of the row it goes before (`mids.len()`: last). None: it stays.
/// `mids`: the middles of the rows, top first; `from`: the dragged one.
pub fn drop_at(mids: &[f32], from: usize, y: f32) -> Option<usize> {
    let to = mids.iter().filter(|m| **m < y).count();
    (to != from && to != from + 1).then_some(to)
}

/// "2/2 workers" as the queue counts them; more than its limit only happens with starts the user asked for.
pub fn workers_text(n: Option<u64>, limit: u64) -> String {
    match n {
        None => format!("?/{limit} workers"),
        Some(n) if n > limit => format!("{n} workers, limit {limit}"),
        Some(n) => format!("{n}/{limit} workers"),
    }
}

/// "3 of 3 workers running": why the next one waits, when the project has no free slot.
pub fn full_text(n: Option<u64>, limit: u64) -> Option<String> {
    n.filter(|n| *n >= limit).map(|n| format!("{n} of {limit} workers running"))
}

/// The line under a waiting task's title, and whether it is a problem. `next`: it is the next one to start.
pub fn line(t: &MuTask, q: &Place, next: bool, full: Option<&str>) -> Option<(String, bool)> {
    if q.asked {
        return Some((full.map_or_else(|| "Starts as soon as a worker is free".into(), |f| format!("{f}: starts when one is free")), false));
    }
    if !q.reason.is_empty() {
        return Some((q.reason.clone(), true));
    }
    if let Some(what) = t.waits.as_ref().and_then(Waits::elsewhere) {
        return Some((format!("Waits {what}"), false));
    }
    if next {
        return Some((full.map_or_else(|| "Up next".into(), |f| format!("Up next: {f}")), false));
    }
    if q.duty {
        return Some(("Recurring duty: it starts only when you start it".into(), false));
    }
    match t.state {
        TaskState::InProgress => Some(("Its agent stopped before the task was done".into(), true)),
        TaskState::Waiting => Some(("Waiting. The task's notes say what for".into(), true)),
        _ => t.started.then(|| ("Started before, no agent works on it now".into(), false)),
    }
}

/// What was clicked in the popup.
enum Act {
    Edit(Edit),
    Start(MuTask),
    Remove(MuTask),
    /// Ask before removing (true), or not any more.
    Ask(String, bool),
    /// Show or hide a row's other actions.
    Toggle(String),
}

fn hairline(ui: &mut egui::Ui, p: &Pal) {
    let r = ui.allocate_exact_size(egui::vec2(ui.available_width(), 1.0), Sense::hover()).0;
    ui.painter().hline(r.x_range(), r.center().y, Stroke::new(1.0_f32, p.stroke));
}

impl App {
    pub(crate) fn row_actions(&self, t: &MuTask) -> Vec<mu_core::ledger::Request> {
        self.snap.iter().flat_map(|s| s.inbox.task_actions(t)).cloned().collect()
    }

    fn queue_paused(&self, s: &Snapshot) -> bool {
        self.queue_edits.iter().rev().find_map(|(e, _)| if let Edit::Pause(on) = e { Some(*on) } else { None }).unwrap_or(s.data["queue"]["paused"] == true)
    }

    /// Why nothing starts by itself now, other than Pause all.
    fn queue_held_back<'a>(&self, s: &'a Snapshot) -> Option<&'a str> {
        s.data["queue"]["held_back"].as_str().filter(|_| s.data["queue"]["paused"] != true && !self.queue_paused(s))
    }

    /// "Queue N", whether tasks start by themselves, and Pause all: the popup's fixed top.
    pub fn queue_header(&mut self, ui: &mut egui::Ui, s: &Snapshot, n: usize, p: &Pal) {
        let paused = self.queue_paused(s);
        let held = self.queue_held_back(s);
        let mut press = false;
        ui.add_space(12.0);
        ui.horizontal(|ui| {
            ui.label(semi(format!("Queue {n}")).size(BODY).color(p.text));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let (word, tip) = if paused {
                    ("Resume", "Start Ready tasks by themselves again")
                } else {
                    ("Pause all", "No task starts by itself until you resume. Every task keeps its place, and running agents go on.")
                };
                press = secondary_button(ui, p, word, true).on_hover_text(tip).clicked();
                let (text, c) = if paused {
                    ("Auto-start off", p.weak)
                } else if held.is_some() {
                    ("Auto-start waits", p.warn)
                } else {
                    ("Auto-start on", p.ok)
                };
                ui.label(RichText::new(text).size(META).color(c)).on_hover_text("Ready tasks start by themselves, top first, when a worker is free in their project");
            });
        });
        if let Some(why) = held {
            ui.label(RichText::new(why).size(META).color(p.warn));
        }
        if let Some(e) = self.queue_errors.get("queue:") {
            ui.label(RichText::new(e).size(META).color(p.danger));
        }
        ui.add_space(10.0);
        hairline(ui, p);
        if press {
            self.queue_edit(Edit::Pause(!paused));
        }
    }

    pub fn queue_section(&mut self, ui: &mut egui::Ui, s: &Snapshot, waiting: &[MuTask], p: &Pal) {
        // a row is dragged by its text too
        ui.style_mut().interaction.selectable_labels = false;
        ui.spacing_mut().item_spacing.y = 0.0;
        let runs = !self.queue_paused(s) && self.queue_held_back(s).is_none();
        let mut act = None;
        let lanes = lanes(s, waiting, &self.queue_edits);
        for (i, l) in lanes.iter().enumerate() {
            if i > 0 {
                padded(ui, |ui| hairline(ui, p));
            }
            self.lane(ui, p, s, l, runs, &mut act);
        }
        for (project, _) in &s.inbox.unread {
            padded(ui, |ui| muted(ui, p, &format!("{project}: its waiting tasks are not known.")));
        }
        if let Some(u) = self.notice.gap(&s.inbox).filter(|_| lanes.is_empty()) {
            ui.add_space(8.0);
            padded(ui, |ui| muted(ui, p, &u));
            ui.add_space(8.0);
        } else if lanes.is_empty() {
            ui.add_space(12.0);
            padded(ui, |ui| muted(ui, p, "Nothing waits. Ask MUTHUR for a task: it starts by itself when it is its turn."));
            ui.add_space(12.0);
        }
        match act {
            Some(Act::Edit(e)) => self.queue_edit(e),
            Some(Act::Start(t)) => self.queue_start(&t),
            Some(Act::Remove(t)) => self.queue_remove(&t),
            Some(Act::Ask(k, true)) => {
                self.queue_confirm.insert(k);
            }
            Some(Act::Ask(k, false)) => {
                self.queue_confirm.remove(&k);
            }
            Some(Act::Toggle(k)) => self.queue_open = if self.queue_open.as_ref() == Some(&k) { None } else { Some(k) },
            None => {}
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn lane(&self, ui: &mut egui::Ui, p: &Pal, s: &Snapshot, l: &Lane, runs: bool, act: &mut Option<Act>) {
        let fresh = self.extras.workers.as_ref().filter(|w| !w.contains_key(&(String::new(), String::new()))).map(|w| running(w, &l.project) as u64);
        let full = full_text(fresh.or(l.workers), l.limit);
        ui.add_space(12.0);
        padded(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(semi(&l.name).size(BODY).color(p.text));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let tip = format!(
                        "At most {} workers run here at once, however they are started. To change that, tell MUTHUR how many workers of {} may run at once (setting max_parallel).",
                        l.limit, l.name
                    );
                    ui.label(RichText::new(workers_text(fresh.or(l.workers), l.limit)).size(META).color(p.weak)).on_hover_text(tip);
                });
            });
        });
        let section = |ui: &mut egui::Ui, name: &str, n: usize| {
            ui.add_space(8.0);
            padded(ui, |ui| ui.label(semi(format!("{name} {n}")).size(META).color(p.weak)));
            ui.add_space(2.0);
        };
        if !l.ready.is_empty() {
            section(ui, "Ready", l.ready.len());
            // the one that goes next: a start that was asked for, else the first that waits for nothing
            let next = l.ready.iter().position(|(t, q)| q.asked || may_go_on(t.waits.as_ref()));
            let mut rects = vec![];
            let mut drag = None;
            for (i, (t, q)) in l.ready.iter().enumerate() {
                let r = self.row(ui, p, t, q, source_of(&s.data, &t.project, &t.id), i > 0, next == Some(i), full.as_deref(), runs, act);
                rects.push(r.rect);
                if !q.asked && (r.dragged() || r.drag_stopped()) {
                    drag = Some((i, r));
                }
            }
            if let Some((from, r)) = drag {
                self.dragging(ui, p, l, from, &r, &rects, act);
            }
        }
        if !l.hold.is_empty() {
            section(ui, "On hold", l.hold.len());
            for (i, (t, q)) in l.hold.iter().enumerate() {
                self.row(ui, p, t, q, source_of(&s.data, &t.project, &t.id), i > 0, false, None, runs, act);
            }
        }
        ui.add_space(6.0);
    }

    /// The line where a dragged Ready row will go, and the request once it is dropped.
    #[allow(clippy::too_many_arguments)]
    fn dragging(&self, ui: &mut egui::Ui, p: &Pal, l: &Lane, from: usize, r: &egui::Response, rects: &[egui::Rect], act: &mut Option<Act>) {
        let Some(at) = r.interact_pointer_pos().or(ui.input(|i| i.pointer.latest_pos())) else { return };
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
        // starts that were asked for stay on top
        let first = l.ready.iter().filter(|(_, q)| q.asked).count();
        let mids: Vec<f32> = rects.iter().map(|r| r.center().y).collect();
        let to = drop_at(&mids, from, at.y).map(|i| i.max(first)).filter(|i| *i != from);
        if let Some(i) = to {
            if r.drag_stopped() {
                let before = l.ready.get(i).map(|(t, _)| t.id.clone());
                *act = Some(Act::Edit(Edit::Move(l.project.clone(), l.ready[from].0.id.clone(), before)));
            } else {
                let y = rects.get(i).map_or_else(|| rects[rects.len() - 1].bottom(), |r| r.top());
                let x = r.rect.x_range().shrink(POPUP_PAD as f32);
                ui.painter().hline(x, y, Stroke::new(2.0_f32, p.accent));
            }
        }
        // a long queue scrolls along
        let view = ui.clip_rect();
        let past = if at.y < view.top() + 24.0 {
            6.0
        } else if at.y > view.bottom() - 24.0 {
            -6.0
        } else {
            0.0
        };
        if past != 0.0 && !r.drag_stopped() {
            ui.scroll_with_delta(egui::vec2(0.0, past));
            ui.ctx().request_repaint();
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn row(&self, ui: &mut egui::Ui, p: &Pal, t: &MuTask, q: &Place, from: Option<Source>, divide: bool, next: bool, full: Option<&str>, runs: bool, act: &mut Option<Act>) -> egui::Response {
        let key = key_of(t);
        let progress = self.row_actions(t);
        // how its last start ended is not known: that is answered under Needs you first
        let unknown = progress.iter().any(|r| r.kind == "start" && r.phase == mu_core::ledger::Phase::Failed && !r.nothing_started());
        let busy = self.queue_busy.contains(&key);
        let asking = self.queue_confirm.contains(&key);
        let open = self.queue_open.as_ref() == Some(&key) && !busy && !unknown;
        let word = if q.ready {
            "Hold"
        } else if q.duty {
            "Start"
        } else {
            "Make ready"
        };
        if divide {
            padded(ui, |ui| hairline(ui, p));
        }
        let sense = if q.ready && !q.asked { Sense::click_and_drag() } else { Sense::click() };
        let out = ui.scope_builder(egui::UiBuilder::new().id_salt(&key).sense(sense), |ui| {
            let r = ui.response();
            if r.dragged() {
                ui.painter().rect_filled(r.rect, 0.0, p.sel);
            } else if r.hovered() {
                ui.painter().rect_filled(r.rect, 0.0, tint(p.hover, 160));
            }
            egui::Frame::new().inner_margin(egui::Margin::symmetric(POPUP_PAD, 8)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.horizontal(|ui| {
                    let right = if busy || unknown { BTN_H } else { text_w(ui, word, META, true) } + 14.0;
                    ui.vertical(|ui| {
                        ui.set_width((ui.available_width() - right).max(40.0));
                        task_title(ui, p, self.extras.task_provider(&t.project, &t.id), &t.title).on_hover_ui(|ui| task_tip(ui, p, &t.title, &t.project, &t.id));
                        let failed = progress.iter().find(|r| r.nothing_started() && r.kind == "start" && !q.ready).map(|r| clean(&r.result_note));
                        let text = if unknown {
                            Some(("Nobody knows yet whether its last start worked: see Needs you".to_string(), true))
                        } else {
                            line(t, q, next, full).filter(|(_, bad)| *bad).or(failed.map(|f| (f, true))).or_else(|| line(t, q, next, full))
                        };
                        let said = text.map(|(text, bad)| {
                            (
                                text,
                                if bad {
                                    p.warn
                                } else if next && runs && full.is_none() {
                                    p.ok
                                } else {
                                    p.weak
                                },
                            )
                        });
                        match (from, said) {
                            (Some(from), Some((text, c))) => {
                                ui.spacing_mut().interact_size.y = 0.0;
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing.x = TEXT_GAP_W;
                                    crate::theme::source_mark(ui, p, Some(&from));
                                    ui.label(RichText::new(text).size(META).color(c));
                                });
                            }
                            (from, None) => crate::theme::source_mark(ui, p, from.as_ref()),
                            (None, Some((text, c))) => {
                                ui.label(RichText::new(text).size(META).color(c));
                            }
                        }
                        for r in progress.iter().filter(|r| r.kind == "rework") {
                            ui.label(RichText::new(format!("{}{TEXT_GAP}{}{TEXT_GAP}{}", r.id, r.response, r.phase.label())).size(META).color(p.weak));
                        }
                        if let Some(e) = self.queue_errors.get(&key) {
                            ui.label(RichText::new(e).size(META).color(p.danger));
                        }
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if busy {
                            spinner(ui, p, 0.0);
                        } else if !unknown {
                            let (c, tip) = match word {
                                "Hold" => (p.weak, "Keep it from starting by itself"),
                                "Start" => (p.accent, start_tip(t)),
                                _ => (p.accent, "Let it start by itself: it goes to the bottom of Ready"),
                            };
                            let b = ui
                                .add(egui::Button::new(RichText::new(word).size(META).color(c)).frame(false).min_size(egui::vec2(0.0, BTN_H)))
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                .on_hover_text(tip);
                            if b.clicked() {
                                let (pid, id) = (t.project.clone(), t.id.clone());
                                *act = Some(match word {
                                    "Hold" => Act::Edit(Edit::Hold(pid, id)),
                                    "Start" => Act::Start(t.clone()),
                                    _ => Act::Edit(Edit::Ready(pid, id)),
                                });
                            }
                        }
                    });
                });
                if open || asking {
                    self.more_actions(ui, p, t, q, &key, asking, next, act);
                }
            });
        });
        let r = out.response;
        if r.clicked() && act.is_none() && !busy && !unknown {
            *act = Some(Act::Toggle(key));
        }
        r
    }

    /// What a click on a row opens.
    #[allow(clippy::too_many_arguments)]
    fn more_actions(&self, ui: &mut egui::Ui, p: &Pal, t: &MuTask, q: &Place, key: &str, asking: bool, next: bool, act: &mut Option<Act>) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 16.0;
            if asking {
                ui.label(RichText::new("Remove it? The task is closed without being done.").size(META).color(p.weak));
                if danger_text(ui, p, "Remove").clicked() {
                    *act = Some(Act::Remove(t.clone()));
                }
                if text_button(ui, p, "Keep", true).clicked() {
                    *act = Some(Act::Ask(key.into(), false));
                }
                return;
            }
            if !q.asked && !q.duty && text_button(ui, p, "Start now", true).on_hover_text(start_tip(t)).clicked() {
                *act = Some(Act::Start(t.clone()));
            }
            if q.ready && !q.asked && !next && text_button(ui, p, "Move to top", true).clicked() {
                *act = Some(Act::Edit(Edit::Move(t.project.clone(), t.id.clone(), self.first_ready(&t.project))));
            }
            if t.queued && danger_text(ui, p, "Remove").on_hover_text("Close the task without doing it").clicked() {
                *act = Some(Act::Ask(key.into(), true));
            }
            ui.label(RichText::new(&t.id).size(META).color(p.weak));
        });
    }

    fn first_ready(&self, project: &str) -> Option<String> {
        let s = self.snap.as_deref()?;
        let own: Vec<MuTask> = s.inbox.tasks.iter().filter(|t| t.project == project).cloned().collect();
        lanes(s, &own, &self.queue_edits).first()?.ready.iter().find(|(_, q)| !q.asked).map(|(t, _)| t.id.clone())
    }

    /// Show a change at once and hand it to the core.
    fn queue_edit(&mut self, e: Edit) {
        self.queue_errors.remove(&e.key());
        self.queue_open = None;
        self.queue_edits.push((e, Sent::No));
        self.send_edit();
    }

    fn send_edit(&mut self) {
        if self.queue_edits.iter().any(|(_, s)| *s == Sent::Now) {
            return;
        }
        let Some((e, sent)) = self.queue_edits.iter_mut().find(|(_, s)| *s == Sent::No) else { return };
        *sent = Sent::Now;
        let (key, request) = (e.key(), e.instruction());
        self.spawn(move || Msg::Queue { key, op: Op::Edit, result: client::submit(request).map(|_| ()) });
    }

    /// Start a worker on a task now. Its row shows a spinner meanwhile.
    pub fn queue_start(&mut self, t: &MuTask) {
        let (target, key) = (Target::task(t), key_of(t));
        self.queue_op(key, Op::Start, client::Start(target));
    }

    fn queue_remove(&mut self, t: &MuTask) {
        let (target, key) = (Target::task(t), key_of(t));
        self.queue_confirm.remove(&key);
        self.queue_op(key, Op::Remove, client::Remove(target));
    }

    fn queue_op(&mut self, key: String, op: Op, request: Instruction) {
        self.queue_errors.remove(&key);
        self.queue_open = None;
        if !self.queue_busy.insert(key.clone()) {
            return;
        }
        self.spawn(move || Msg::Queue { key, op, result: client::submit(request).map(|_| ()) });
    }

    /// A queue operation finished. The next MUTHUR projection, not a local success flag, moves or removes the row.
    pub fn queue_done(&mut self, key: String, op: Op, result: Result<(), String>) {
        if op == Op::Edit {
            let i = self.queue_edits.iter().position(|(_, s)| *s == Sent::Now);
            match (i, &result) {
                (Some(i), Ok(_)) => self.queue_edits[i].1 = Sent::Done(Instant::now()),
                (Some(i), Err(_)) => {
                    self.queue_edits.remove(i);
                }
                (None, _) => {}
            }
            self.send_edit();
        } else {
            self.queue_busy.remove(&key);
        }
        if let Err(e) = result {
            self.queue_errors.insert(key, clean(&e));
        }
    }

    /// MUTHUR's projection, put together from `started` on, has every change recorded before that.
    pub fn queue_seen(&mut self, started: Instant) {
        self.queue_edits.retain(|(_, s)| !matches!(s, Sent::Done(at) if *at <= started));
    }
}

/// A waiting task whose start failed: the titlebar's Queue turns orange.
pub fn any_failed(waiting: &[MuTask]) -> bool {
    waiting.iter().any(|t| t.place().is_some_and(|q| !q.reason.is_empty()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use mu_core::inbox::Inbox;
    use serde_json::json;

    fn t(id: &str, queue: Option<Place>) -> MuTask {
        MuTask { id: id.into(), project: "p".into(), title: id.into(), queue, ..Default::default() }
    }

    fn ready(pos: usize) -> Option<Place> {
        Some(Place { ready: true, pos, ..Default::default() })
    }

    fn ids(v: &[(MuTask, Place)]) -> Vec<&str> {
        v.iter().map(|(t, _)| t.id.as_str()).collect()
    }

    #[test]
    fn lanes_follow_mu_and_show_edits_at_once() {
        let asked = Some(Place { ready: true, asked: true, ..Default::default() });
        let tasks = [t("a", ready(1)), t("b", ready(0)), t("c", None), t("d", asked), t("e", ready(2))];
        let s = Snapshot { data: json!({"queue": {"projects": {"none": {}, "p": {"name": "Pro", "workers": 2, "limit": 2}}}}), inbox: Inbox::default() };
        let get = |edits: &[Edit]| lanes(&s, &tasks, &edits.iter().map(|e| (e.clone(), Sent::No)).collect()).remove(0);
        let l = get(&[]);
        assert_eq!((l.name.as_str(), l.workers, l.limit), ("Pro", Some(2), 2));
        assert_eq!((ids(&l.ready), ids(&l.hold)), (vec!["d", "b", "a", "e"], vec!["c"]), "a project without waiting tasks has no lane");
        let p = || "p".to_string();
        let moved = Edit::Move(p(), "e".into(), Some("b".into()));
        assert_eq!(ids(&get(std::slice::from_ref(&moved)).ready), ["d", "e", "b", "a"]);
        assert_eq!(ids(&get(&[moved.clone(), moved]).ready), ["d", "e", "b", "a"], "the projection may have it already");
        assert_eq!(ids(&get(&[Edit::Move(p(), "b".into(), None)]).ready), ["d", "a", "e", "b"]);
        let l = get(&[Edit::Hold(p(), "b".into()), Edit::Ready(p(), "c".into())]);
        assert_eq!((ids(&l.ready), ids(&l.hold)), (vec!["d", "a", "e", "c"], vec!["b"]));
        assert_eq!(ids(&get(&[Edit::Hold("other".into(), "b".into())]).ready), ["d", "b", "a", "e"]);
    }

    #[test]
    fn a_row_is_dropped_between_two_others_or_stays() {
        let mids = [10.0, 30.0, 50.0];
        assert_eq!(drop_at(&mids, 0, 5.0), None);
        assert_eq!(drop_at(&mids, 0, 20.0), None, "just below itself");
        assert_eq!(drop_at(&mids, 0, 40.0), Some(2));
        assert_eq!(drop_at(&mids, 0, 90.0), Some(3), "last");
        assert_eq!(drop_at(&mids, 2, 5.0), Some(0));
        assert_eq!(drop_at(&mids, 2, 40.0), None);
        assert_eq!(drop_at(&mids, 1, 90.0), Some(3));
    }

    #[test]
    fn each_row_says_what_it_waits_for() {
        let q = |f: fn(&mut Place)| {
            let mut q = Place::default();
            f(&mut q);
            q
        };
        let queued = t("a", None);
        assert_eq!(line(&queued, &q(|q| q.ready = true), true, None).unwrap().0, "Up next");
        let full = full_text(Some(3), 3);
        assert_eq!(line(&queued, &q(|q| q.ready = true), true, full.as_deref()).unwrap().0, "Up next: 3 of 3 workers running");
        assert_eq!(full_text(Some(2), 3), None);
        assert_eq!(line(&queued, &q(|q| q.ready = true), false, None), None);
        let blocked = MuTask { waits: Some(Waits::Tasks { ids: vec!["p-1".into(), "p-2".into()] }), ..t("a", None) };
        assert_eq!(line(&blocked, &Place::default(), false, None).unwrap().0, "Waits for p-1, p-2");
        assert_eq!(line(&queued, &q(|q| q.reason = "Could not start: no trust".into()), false, None), Some(("Could not start: no trust".into(), true)));
        assert!(line(&MuTask { state: TaskState::InProgress, ..t("b", None) }, &Place::default(), false, None).unwrap().1);
        assert_eq!((workers_text(Some(2), 2), workers_text(Some(3), 1), workers_text(None, 1)), ("2/2 workers".into(), "3 workers, limit 1".into(), "?/1 workers".into()));
    }
}
