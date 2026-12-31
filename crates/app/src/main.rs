#![windows_subsystem = "windows"]
//! mu-app: one frameless window with three flat columns: Needs you and Answered on the left, the MUTHUR session's
//! CLI in the middle, Running and To verify on the right; every row opens one preview window over the CLI. The titlebar
//! holds MUTHUR's status, Queue, Scheduled, Backlog, Integrations and the meters. The core service runs in this
//! process (`client`); background jobs ask it.
use mu_core::observe::Activity;
use mu_core::service::NotStarted;
use mu_core::snapshot::Snapshot;
use mu_core::status;
mod actions;
mod board;
mod chrome;
mod client;
mod closing;
mod columns;
mod due;
mod extras;
mod fresh;
mod icons;
mod integrations;
mod live;
mod motion;
mod mu;
mod notice;
mod platform;
mod preview;
mod queue;
mod reader;
mod review;
mod scheduled;
mod snap;
mod sync;
mod tasks;
mod term;
mod theme;
mod update;
mod work;
use board::{Board, Group, What};
use eframe::egui::{self, Id, RichText};
use preview::Draft;
use review::Load;
use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};
use sync::Msg;
use theme::{muted, Pal};

/// The two side columns.
const SIDE_W: f32 = 290.0;

/// What an item shows locally after the user acted on it.
#[derive(Clone, PartialEq, Debug)]
enum Local {
    Sending,
    /// The core recorded it, and when that came back here: only a reading asked for after that can know of it.
    Answered(std::time::Instant),
}

/// The titlebar popup that is open.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Popup {
    Queue,
    Scheduled,
    Backlog,
    Integrations,
    Warnings,
    /// What is not up to date (`notice`).
    Tasks,
}

struct App {
    rx: Receiver<Msg>,
    msg_tx: Sender<Msg>,
    ctx: egui::Context,
    /// The core's latest view that this window took (`take_view`), and its number.
    snap: Option<Arc<Snapshot>>,
    seen: u64,
    error: Option<String>,
    /// Why the last dismissal was not written. Not a failed reading: what shows is current and can be answered.
    dismiss_error: Option<String>,
    /// The workers are being stopped before the window or MUTHUR's session closes, or the user is asked about it.
    closing: Option<closing::Closing>,
    /// That is over and the window closes.
    may_close: bool,
    /// The close waits for changes that are still being carried out. Asked for once more, the window closes at once.
    finishing: bool,
    local: HashMap<String, Local>,
    /// What the user answered, by item key, for the Answered row until MUTHUR shows the action.
    answers: HashMap<String, String>,
    /// Responses MUTHUR did not take, by item key, until the user responds again or the item is gone.
    errors: HashMap<String, board::Refused>,
    drafts: HashMap<String, Draft>,
    /// Expanded descriptions and diffs.
    expanded: HashSet<String>,
    /// Adopt / Drop being saved or just saved for a Backlog task, keyed `<project>/<id>`, until a later snapshot.
    triage: HashMap<String, Local>,
    triage_errors: HashMap<String, String>,
    /// The task, `<project>/<id>`, whose Drop waits for the user's confirmation.
    drop_asked: Option<String>,
    /// Done keys dismissed in this window: hidden at once (#25), until a snapshot no longer lists them.
    dismissed: HashSet<String>,
    extras: Arc<Activity>,
    /// Which tasks are not up to date, as of this frame.
    notice: notice::Notice,
    /// Loaded PR reviews by `<owner/repo>#<n>`.
    reviews: HashMap<String, Load>,
    /// The checks that keep each loaded review current, and the PR whose preview is open.
    watch: HashMap<String, fresh::Watch>,
    open_pr: Option<String>,
    /// The description of the PR in the open preview, as rendered Markdown.
    desc: reader::Text,
    /// Inline errors of deliverable / recovery / send-back actions, by row key.
    open_errors: HashMap<String, String>,
    /// To verify rows whose "Reopen with a note" box is open, with its text (by task id).
    sendback: HashMap<String, String>,
    /// The Queue: rows being started/removed, refusals, remove confirmations, the row showing its other
    /// actions, and changes MUTHUR's projection does not have yet.
    queue_busy: HashSet<String>,
    /// Refused commands (`permit:<id>`) answered here; their rows change with the next view.
    permit_sent: HashMap<String, Instant>,
    queue_errors: HashMap<String, String>,
    queue_confirm: HashSet<String>,
    queue_open: Option<String>,
    queue_edits: queue::Edits,
    /// Due duties, rows being started / skipped, refusals, skip confirmations.
    due: Vec<mu_core::rec::DueItem>,
    due_busy: HashMap<String, due::DueOp>,
    due_errors: HashMap<String, String>,
    due_confirm: HashSet<String>,
    mu: mu::MuPane,
    updater: update::Updater,
    /// Which sections are open.
    open: HashMap<Group, bool>,
    /// The row whose preview shows: (group, key); the row's widget, to give the keyboard back to on close.
    sel: Option<(Group, String)>,
    sel_row: Option<Id>,
    preview_at: Instant,
    preview_focus: bool,
    /// When the window last moved on to the next item by itself, after a decision (`preview::settled`).
    settle: Option<Instant>,
    /// "Close all N" was clicked: its question shows in the footer.
    close_all_ask: bool,
    /// When a decision last moved an item to Answered (its header lights up).
    flash_answered: Option<Instant>,
    popup: Option<Popup>,
    integrations: integrations::Panel,
    /// The Backlog's full view of one task. The Backlog popup stays "open" behind it (not drawn) and comes back on close.
    backlog_view: Option<work::TaskView>,
    /// Pull requests under Needs you that are merged or closed, as MUTHUR was told.
    over: HashSet<String>,
    /// What the core was told of each pull request.
    told: HashMap<String, mu_core::channel::Seen>,
    /// Completed answers for work that has not yet been accepted.
    retained_answers: Result<Vec<mu_core::ledger::Request>, String>,
    /// The requests that are over, at the end of Answered. None: not read yet.
    history: Option<Result<Vec<std::sync::Arc<mu_core::ledger::Request>>, String>>,
    /// The file open in the preview's window, over its task.
    reader: Option<reader::Reader>,
    reader_id: u64,
    live: live::Shared,
    motion: motion::Motion,
    shots: snap::Shots,
    /// Height of Answered's rows last frame: its panel is as tall as them.
    /// MU_APP_SELECT (screenshots): open this row's preview once the data is there.
    demo_select: Option<(Group, usize)>,
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>, before: update::FromBefore) -> Self {
        let (tx, rx) = channel();
        if let Some(core) = client::observe() {
            let ctx = cc.egui_ctx.clone();
            core.on_change(move || ctx.request_repaint());
        }
        theme::install(&cc.egui_ctx);
        platform::adopt(cc);
        let home = status::find_home();
        let mut mu = mu::MuPane::new(&cc.egui_ctx, home);
        mu.start();
        // the theme follows the system (light or dark); MU_THEME=light|dark overrides it (for screenshots and checks)
        match std::env::var("MU_THEME").or_else(|_| std::env::var("MU_APP_THEME")).as_deref() {
            Ok("light") => cc.egui_ctx.set_theme(egui::Theme::Light),
            Ok("dark") => cc.egui_ctx.set_theme(egui::Theme::Dark),
            _ => platform::theme().into_iter().for_each(|t| cc.egui_ctx.set_theme(t)),
        }
        App {
            rx,
            msg_tx: tx,
            ctx: cc.egui_ctx.clone(),
            snap: None,
            seen: 0,
            error: None,
            dismiss_error: None,
            local: HashMap::new(),
            answers: HashMap::new(),
            errors: HashMap::new(),
            drafts: HashMap::new(),
            expanded: HashSet::new(),
            triage: HashMap::new(),
            triage_errors: HashMap::new(),
            drop_asked: None,
            dismissed: HashSet::new(),
            extras: Arc::default(),
            notice: Default::default(),
            reviews: HashMap::new(),
            watch: HashMap::new(),
            open_pr: None,
            desc: reader::Text::default(),
            open_errors: HashMap::new(),
            sendback: HashMap::new(),
            queue_busy: HashSet::new(),
            permit_sent: HashMap::new(),
            queue_errors: HashMap::new(),
            queue_confirm: HashSet::new(),
            queue_open: None,
            queue_edits: vec![],
            due: vec![],
            due_busy: HashMap::new(),
            due_errors: HashMap::new(),
            due_confirm: HashSet::new(),
            mu,
            updater: update::Updater::new(&cc.egui_ctx, before),
            open: Group::ALL.iter().map(|g| (*g, true)).collect(),
            sel: None,
            sel_row: None,
            preview_at: Instant::now(),
            preview_focus: false,
            closing: None,
            may_close: false,
            finishing: false,
            settle: None,
            close_all_ask: false,
            flash_answered: None,
            popup: None,
            integrations: integrations::Panel::default(),
            backlog_view: None,
            over: HashSet::new(),
            told: HashMap::new(),
            retained_answers: Ok(vec![]),
            history: None,
            reader: None,
            reader_id: 0,
            live: live::start(cc.egui_ctx.clone()),
            motion: motion::Motion::default(),
            shots: snap::Shots::from_env(),
            demo_select: std::env::var("MU_APP_SELECT").ok().and_then(|v| demo_select(&v)),
        }
    }

    /// What shows is not current, because the last view could not be put together: nothing can be sent.
    pub(crate) fn read_only(&self) -> bool {
        self.error.is_some()
    }

    /// The user asks for it: every program outside is asked again. Everything else shows by itself.
    fn refresh(&self) {
        if let Some(core) = client::observe() {
            core.refresh();
        }
    }

    /// The four groups from the snapshot and what this window did.
    fn board(&self, s: &Snapshot) -> Board {
        let x = &self.extras;
        let waiting: HashSet<(String, String)> = x.waiting.keys().cloned().collect();
        // a To verify item being sent back leaves at once; its rework then shows in Answered
        let mut reworking: HashSet<String> = s.inbox.done.iter().filter(|d| self.queue_busy.contains(&d.key) || s.inbox.done_actions(d).next().is_some()).map(|d| d.key.clone()).collect();
        reworking.extend(self.queue_busy.iter().cloned());
        let prs: HashMap<String, (String, String)> = self
            .reviews
            .iter()
            .filter_map(|(k, l)| match l {
                Load::Ready(rv) => Some((k.clone(), (rv.head_sha.clone(), rv.title.clone()))),
                _ => None,
            })
            .collect();
        let mut starting = self.queue_busy.clone();
        starting.extend(self.due_busy.iter().filter(|(_, op)| **op == due::DueOp::Start).map(|(k, _)| k.clone()));
        board::build(
            s,
            &board::Input {
                local: Some(&self.local),
                refused: Some(&self.errors),
                answers: Some(&self.answers),
                due: &self.due,
                retained_answers: self.retained_answers.as_deref().unwrap_or_default(),
                history: match &self.history {
                    Some(Ok(l)) => l,
                    _ => &[],
                },
                permissions: &x.permissions,
                dismissed: Some(&self.dismissed),
                reworking: Some(&reworking),
                workers: x.workers.as_ref(),
                waiting: Some(&waiting),
                prs: Some(&prs),
                starting: Some(&starting),
                activity: Some(x),
                notice: Some(&self.notice),
            },
        )
    }

    /// Every PR in Needs you loads its review at once: its row names its title and head, its preview is ready when opened.
    fn load_reviews(&mut self, b: &Board) {
        let specs: Vec<String> = b
            .need
            .iter()
            .filter_map(|e| match &e.what {
                What::Item(it) => it.pr.clone(),
                _ => None,
            })
            .collect();
        // off the list: read again should it ever come back, it may be open again by then
        for gone in self.over.extract_if(|s| !specs.contains(s)) {
            self.reviews.remove(&gone);
            self.told.remove(&gone);
        }
        for s in specs {
            self.load_review(&s);
            if let Some(Load::Ready(r)) = self.reviews.get(&s) {
                // a glance may know a newer version than the one shown
                if !self.told.contains_key(&s) {
                    fresh::tell(&mut self.told, &s, r);
                }
                if matches!(r.state.as_str(), "MERGED" | "CLOSED") && self.over.insert(s.clone()) {
                    client::send(client::PullRequestOver(s, r.state == "MERGED"));
                }
            }
        }
    }

    fn rows(&mut self, ui: &mut egui::Ui, p: &Pal, list: &[board::Entry], g: Group, flash: f32, reduced: bool) {
        let now = ui.input(|i| i.time) as f32;
        egui::Frame::new().inner_margin(egui::Margin { left: columns::LIST_PAD as i8, right: columns::LIST_PAD as i8, top: 0, bottom: 8 }).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
            // only the rows in or near the view are laid out, so that a long list stays smooth
            let view = ui.clip_rect().expand(columns::NEAR);
            let focus = ui.memory(|m| m.focused());
            let focused = focus.and_then(|f| list.iter().position(|e| columns::row_id(e) == f));
            for (i, e) in list.iter().enumerate() {
                // Tab steps to a neighbour of the focused row, also when that one is out of sight
                let near_focus = focused.is_some_and(|f| f.abs_diff(i) <= 1);
                let selected = self.sel.as_ref().is_some_and(|(sg, k)| *sg == g && *k == e.key);
                let height = egui::Id::unique(("row-height", columns::row_id(e)));
                let h = ui.data(|d| d.get_temp::<f32>(height)).unwrap_or(columns::ROW_H);
                let top = ui.cursor().top();
                if !selected && !near_focus && (top > view.bottom() || top + h < view.top()) {
                    ui.allocate_space(egui::vec2(ui.available_width(), h));
                    continue;
                }
                let row_flash = if g == Group::Answered && matches!(e.what, What::Sending { .. }) { flash } else { 0.0 };
                let r = if g == Group::Running {
                    let tk = match &e.what {
                        What::Task(t) => (t.project.clone(), t.id.clone()),
                        _ => Default::default(),
                    };
                    let live = self.live.lock().ok().and_then(|l| l.get(&tk).cloned());
                    let dot = match e.detail.as_str() {
                        "Working" | "Worker starting" => p.ok,
                        "" | "PR ready" | "Worker idle" => p.neutral,
                        _ => p.warn,
                    };
                    let dot = if live.as_ref().is_some_and(live::TaskLive::live) { p.ok } else { dot };
                    columns::row(ui, p, e, selected, row_flash, columns::Third::Live { live: live.as_ref(), dot, idle_word: &e.detail, reduced, now })
                } else {
                    columns::row(ui, p, e, selected, row_flash, columns::Third::Text(&e.detail))
                };
                ui.data_mut(|d| d.insert_temp(height, r.rect.height()));
                if r.clicked() {
                    if selected {
                        self.close_preview(ui.ctx());
                    } else {
                        self.open_preview(g, e.key.clone(), Some(r.id));
                    }
                }
            }
        });
    }

    /// A side column: two sections, each list scrolling below its own header. Closed, the lower header sits at the
    /// bottom. Open, it follows the upper list, which keeps up to half the room however long the lower one is.
    fn column(&mut self, ui: &mut egui::Ui, p: &Pal, b: &Board, upper: Group, lower: Group, reduced: bool) {
        // what the two lists share
        let room = (ui.available_height() - 2.0 * columns::SECTION_H).max(0.0);
        let cap = |lower_h: f32| (room - lower_h).max(room / 2.0);
        ui.spacing_mut().item_spacing.y = 0.0;
        // how long the lower list was when last laid out
        let memory = Id::unique(("list-height", lower as u8));
        let lower_h = if self.open[&lower] { ui.data(|d| d.get_temp::<f32>(memory)).unwrap_or(0.0) } else { 0.0 };

        self.head(ui, p, b, upper, reduced);
        egui::ScrollArea::vertical().id_salt(("list", upper as u8)).max_height(cap(lower_h)).min_scrolled_height(0.0).auto_shrink([false, true]).show(ui, |ui| self.list(ui, p, b, upper, reduced));
        if !self.open[&lower] {
            ui.add_space((ui.available_height() - columns::SECTION_H).max(0.0));
        }
        let r = ui.available_rect_before_wrap();
        ui.painter().hline(r.x_range(), r.top(), egui::Stroke::new(1.0, p.stroke));
        self.head(ui, p, b, lower, reduced);
        if self.open[&lower] {
            let out = egui::ScrollArea::vertical().id_salt(("list", lower as u8)).auto_shrink([false; 2]).show(ui, |ui| self.list(ui, p, b, lower, reduced));
            let h = out.content_size.y;
            ui.data_mut(|d| d.insert_temp(memory, h));
            // the upper list was given the wrong height: lay the frame out again before it shows
            if (cap(h) - cap(lower_h)).abs() > 0.5 {
                ui.ctx().request_discard("side column");
            }
        }
    }

    /// How brightly Answered lights up right after a decision (0..1).
    fn flash(&self, ctx: &egui::Context, g: Group, reduced: bool) -> f32 {
        let flash = self.flash_answered.filter(|_| g == Group::Answered).map_or(0.0, |t| motion::flash_alpha(t.elapsed(), reduced));
        if flash > 0.0 {
            ctx.request_repaint();
        }
        flash
    }

    /// A section's header, which opens and closes it.
    fn head(&mut self, ui: &mut egui::Ui, p: &Pal, b: &Board, g: Group, reduced: bool) {
        let count = match g {
            Group::Running if !b.running.is_empty() => {
                let l = self.live.lock().unwrap_or_else(|e| e.into_inner());
                columns::running_count(b.running.iter().filter_map(|e| match &e.what {
                    What::Task(t) => l.get(&(t.project.clone(), t.id.clone())).map(live::TaskLive::rate),
                    _ => None,
                }))
            }
            _ => Some(b.list(g).len()).filter(|n| *n > 0).map_or_else(String::new, |n| n.to_string()),
        };
        let open = self.open[&g];
        // the header lights up only while the section is closed; open, its new row does
        let flash = if open { 0.0 } else { self.flash(ui.ctx(), g, reduced) };
        if columns::section_head(ui, p, Id::unique(("section", g as u8)), g.title(), &count, open, flash) {
            self.open.insert(g, !open);
        }
    }

    /// What scrolls below a section's header: its rows when open. Needs you ends with what failed, open or not.
    fn list(&mut self, ui: &mut egui::Ui, p: &Pal, b: &Board, g: Group, reduced: bool) {
        let list = b.list(g);
        if !self.open[&g] {
        } else if g == Group::Answered {
            if let Err(e) = &self.retained_answers {
                egui::Frame::new().inner_margin(egui::Margin::symmetric(columns::EDGE as i8, 6)).show(ui, |ui| {
                    ui.label(RichText::new(format!("Could not read completed answers: {}", sync::clean(e))).size(theme::SMALL).color(p.danger));
                });
            }
            if !list.is_empty() {
                let flash = self.flash(ui.ctx(), g, reduced);
                self.rows(ui, p, list, g, flash, reduced);
            }
            // what is over is still being read, or could not be: the list ends there
            match &self.history {
                None => answered_line(ui, "Reading\u{2026}", p.weak),
                Some(Err(e)) => answered_line(ui, e, p.danger),
                Some(Ok(_)) if list.is_empty() && self.retained_answers.is_ok() => columns::empty(ui, p, g),
                Some(Ok(_)) => {}
            }
        } else if list.is_empty() {
            // never "You're caught up." while that is not known
            match &b.unknown {
                Some(u) => columns::unknown(ui, p, u),
                None => columns::empty(ui, p, g),
            }
            ui.add_space(6.0);
        } else {
            self.rows(ui, p, list, g, 0.0, reduced);
        }
        if g == Group::Need {
            let dismiss = self.dismiss_error.as_deref().map(|e| (dismiss_line(e), true));
            for (text, failed) in refresh_line(self.error.as_deref(), self.snap.is_none()).into_iter().chain(dismiss) {
                egui::Frame::new().inner_margin(egui::Margin::symmetric(columns::EDGE as i8, 6)).show(ui, |ui| {
                    ui.label(RichText::new(text).size(theme::SMALL).color(if failed { p.danger } else { p.weak }));
                });
            }
        }
    }

    /// The open titlebar popup, under its button. A click outside closes it, as does Escape.
    fn popup(&mut self, ctx: &egui::Context, p: &Pal, s: &Snapshot, board: &Board, anchors: [egui::Rect; 6]) {
        let Some(which) = self.popup else { return };
        let queued = &board.queue;
        let anchor = anchors[which as usize];
        if anchor == egui::Rect::NOTHING {
            self.popup = None;
            return;
        }
        let pos = egui::pos2(anchor.left(), anchor.bottom() + 6.0);
        let (width, salt) = match which {
            Popup::Queue => (492.0, "queue"),
            Popup::Scheduled => (492.0, "scheduled"),
            Popup::Backlog => (572.0, "backlog"),
            Popup::Integrations => (492.0, "integrations"),
            Popup::Warnings => (492.0, "warnings"),
            Popup::Tasks => (420.0, "tasks"),
        };
        let max_h = ctx.content_rect().height() * 0.7 + 32.0;
        let (rect, _) = columns::popup_window(
            ctx,
            p,
            pos,
            width,
            max_h,
            salt,
            self,
            |app, ui| {
                if app.read_only() && !matches!(which, Popup::Integrations | Popup::Tasks) {
                    ui.disable();
                }
                match which {
                    Popup::Queue => columns::padded(ui, |ui| app.queue_header(ui, s, queued.len(), p)),
                    Popup::Scheduled => columns::popup_title(ui, p, "Scheduled"),
                    Popup::Backlog => columns::popup_title(ui, p, "Backlog"),
                    Popup::Integrations => columns::popup_title(ui, p, "Integrations"),
                    Popup::Warnings => columns::popup_title(ui, p, "Warnings"),
                    Popup::Tasks => columns::popup_title(ui, p, "Tasks not up to date"),
                }
            },
            |app, ui| {
                // the providers are read on their own, not with the tasks
                if app.read_only() && !matches!(which, Popup::Integrations | Popup::Tasks) {
                    ui.disable();
                }
                match which {
                    Popup::Queue => app.queue_section(ui, s, queued, p),
                    Popup::Scheduled => app.scheduled_section(ui, s, board, p),
                    Popup::Backlog => app.other_work(ui, s, p),
                    Popup::Integrations => app.integrations_section(ui, p),
                    Popup::Warnings => columns::padded(ui, |ui| {
                        for w in &s.inbox.warnings {
                            ui.label(RichText::new(w).size(theme::SMALL).color(p.warn));
                            ui.add_space(4.0);
                        }
                    }),
                    Popup::Tasks => columns::padded(ui, |ui| {
                        if app.notice.details(ui, p) {
                            app.refresh();
                        }
                    }),
                }
            },
        );
        // its dialog is over it, and takes the clicks and Escape
        if self.integrations.dialog.is_some() {
            return;
        }
        let outside = ctx.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|pos| !rect.contains(pos) && !anchor.contains(pos)));
        if outside || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.popup = None;
        }
    }
}

impl App {
    /// The workers are stopped, or the user decided.
    fn closed(&mut self, ctx: &egui::Context, outcome: closing::Outcome) {
        self.closing = None;
        match outcome {
            closing::Outcome::Close { what: closing::What::Window, now } => {
                (self.may_close, self.finishing) = (true, self.finishing || now);
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            closing::Outcome::Close { .. } => self.mu.stopped(),
            closing::Outcome::Stay => update::cancel(),
        }
    }
}

impl eframe::App for App {
    /// Also called while the window is minimized, when `ui` is not: it can be closed from the taskbar then.
    fn logic(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        let asked = ctx.input(|i| i.viewport().close_requested());
        // the workers stop first, however the close was asked for (the X, Alt+F4, the taskbar)
        let stays = if asked && !self.may_close && !self.shots.closing() {
            match &mut self.closing {
                Some(c) => c.window_too(),
                None => self.closing = Some(closing::Closing::begin(ctx, closing::What::Window, self.mu.working())),
            }
            true
        } else if asked && !self.finishing && client::finishing(ctx) {
            (self.finishing, self.may_close) = (true, true);
            true
        } else {
            if self.finishing && !client::finishing(ctx) {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            false
        };
        if self.closing.is_none() && self.mu.wants_close() {
            self.closing = Some(closing::Closing::begin(ctx, closing::What::Session, false));
        }
        let asking = self.closing.as_ref().is_some_and(|c| c.asks());
        if let Some(outcome) = self.closing.as_mut().and_then(|c| c.poll(ctx)) {
            self.closed(ctx, outcome);
        }
        // so that a question, or what the close waits for, is seen
        let asks = !asking && self.closing.as_ref().is_some_and(|c| c.asks());
        if stays {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        }
        if stays || asks {
            if ctx.input(|i| i.viewport().minimized == Some(true)) {
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            }
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        self.drain();
        self.updater.started();
        let ctx = ui.ctx().clone();
        self.shots.tick(&ctx);
        theme::track_kb_focus(&ctx);
        self.reader_copy(&ctx);
        // Escape in the Backlog's full view goes back to the list
        if self.backlog_view.is_some() && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
            self.close_task_view(&ctx);
        }
        // while the preview is open, Escape closes it and does not reach the CLI (where it would interrupt MUTHUR)
        if self.sel.is_some() && self.popup.is_none() && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
            self.close_preview(&ctx);
        }
        let p = Pal::get(ui.visuals().dark_mode);
        let reduced = self.motion.reduced();
        let snap = self.snap.clone();
        self.notice = snap.as_deref().map_or_else(Default::default, |s| notice::Notice::of(&s.inbox, &s.data, jiff::Timestamp::now()));
        // the last project answered
        if self.notice.projects.is_empty() && self.popup == Some(Popup::Tasks) {
            self.popup = None;
        }
        let board = snap.as_deref().map_or_else(|| Board { unknown: Some("Still reading the tasks.".into()), ..Default::default() }, |s| self.board(s));
        self.load_reviews(&board);
        self.watch_reviews(&board);
        if let Some((g, i)) = self.demo_select {
            if let Some(e) = board.list(g).get(i) {
                self.demo_select = None;
                self.open_preview(g, e.key.clone(), None);
            }
        }
        // the titlebar
        let (status, tone, status_tip) = self.mu.status();
        let since = client::observe().and_then(|o| o.reading_since()).map(|t| t.elapsed());
        let status_tip = match header_status(since) {
            Some(r) if status_tip.is_empty() => r,
            Some(r) => format!("{status_tip}\n{r}"),
            None => status_tip,
        };
        let quiet = snap.as_deref().map(|s| notice::quiet(&s.inbox, &self.notice)).unwrap_or_default();
        let status_tip = [status_tip].into_iter().chain(quiet).filter(|l| !l.is_empty()).collect::<Vec<_>>().join("\n");
        let (cu, cl, limits) = self.mu.meters();
        let now = jiff::Timestamp::now().as_second();
        let warnings = snap.as_deref().map_or(0, |s| s.inbox.warnings.len());
        let backlog = snap.as_deref().map_or(0, |s| s.inbox.other.iter().map(|(_, l)| l.len()).sum());
        let bar = chrome::Bar {
            unknown: board.unknown.is_some(),
            status,
            tone,
            status_tip,
            queue: board.queue.len(),
            queue_failed: queue::any_failed(&board.queue),
            due: board.due.len(),
            backlog,
            warnings,
            tasks: (!self.notice.projects.is_empty()).then(|| chrome::Mark { count: self.notice.projects.len(), warning: self.notice.warning(), tip: self.notice.sentence() }),
            meters: chrome::meters(cu, cl, &limits, now),
            can_paste: self.mu.running(),
            update: self.updater.label(),
        };
        let mut anchors = [egui::Rect::NOTHING; 6];
        egui::Panel::top("titlebar").exact_size(chrome::TITLE_H).resizable(false).show_separator_line(false).frame(egui::Frame::new().fill(p.bg)).show(ui, |ui| {
            let (clicks, a) = chrome::titlebar(ui, &p, ui.max_rect(), &bar);
            anchors = a;
            for c in clicks {
                let which = match c {
                    // over the full view, Backlog goes back to the list; the other popups replace it
                    chrome::Click::Backlog if self.backlog_view.is_some() => {
                        self.close_task_view(&ctx);
                        continue;
                    }
                    chrome::Click::Queue => Popup::Queue,
                    chrome::Click::Scheduled => Popup::Scheduled,
                    chrome::Click::Backlog => Popup::Backlog,
                    chrome::Click::Integrations => Popup::Integrations,
                    chrome::Click::Warnings => Popup::Warnings,
                    chrome::Click::Tasks => Popup::Tasks,
                    chrome::Click::Refresh => {
                        self.refresh();
                        continue;
                    }
                    chrome::Click::Update => {
                        self.updater.clicked();
                        continue;
                    }
                    chrome::Click::PasteImage => {
                        self.mu.paste_image();
                        continue;
                    }
                };
                let over_view = self.backlog_view.take().is_some();
                self.popup = if self.popup == Some(which) && !over_view { None } else { Some(which) };
                if self.popup == Some(Popup::Integrations) {
                    self.integrations_open();
                }
            }
        });
        let line = egui::Stroke::new(1.0, p.stroke);
        egui::Panel::left("left").exact_size(SIDE_W).resizable(false).show_separator_line(false).frame(egui::Frame::new().fill(p.side)).show(ui, |ui| {
            let r = ui.max_rect();
            if snap.is_none() && self.error.is_none() {
                ui.add_space(16.0);
                egui::Frame::new().inner_margin(egui::Margin::symmetric(columns::EDGE as i8, 0)).show(ui, |ui| muted(ui, &p, "Loading\u{2026}"));
            } else {
                if self.read_only() && snap.is_some() {
                    ui.disable();
                }
                self.column(ui, &p, &board, Group::Need, Group::Answered, reduced);
            }
            ui.painter().vline(r.right() - 0.5, r.y_range(), line);
        });
        egui::Panel::right("right").exact_size(SIDE_W).resizable(false).show_separator_line(false).frame(egui::Frame::new().fill(p.bg)).show(ui, |ui| {
            let r = ui.max_rect();
            if self.read_only() && snap.is_some() {
                ui.disable();
            }
            self.column(ui, &p, &board, Group::Running, Group::Verify, reduced);
            ui.painter().vline(r.left() + 0.5, r.y_range(), line);
        });
        let (bg, _) = term::term_colors(ui.visuals().dark_mode);
        let mid = egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(bg))
            .show(ui, |ui| {
                self.mu.ui(ui, &p);
            })
            .response
            .rect;
        self.preview(&ctx, &board, mid, &p);
        if let Some(s) = &snap {
            // decided before the full view draws: the click that closes it must not also close the list behind it
            if self.backlog_view.is_some() {
                self.task_view(&ctx, s, mid, &p);
            } else {
                self.popup(&ctx, &p, s, &board, anchors);
            }
        }
        self.integrations_dialog(&ctx, &p);
        // the package is ready: close as the user would, so that busy workers are asked about first
        if self.closing.is_none() && !self.may_close && self.updater.ui(&ctx, &p) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        if let Some(outcome) = self.closing.as_mut().and_then(|c| c.ui(&ctx, &p, |project, id| snap.as_ref()?.inbox.tasks.iter().find(|t| t.project == project && t.id == id).map(|t| t.title.clone())))
        {
            self.closed(&ctx, outcome);
        }
        if self.finishing && chrome::finishing(&ctx, &p) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        chrome::resize_edges(&ctx);
        platform::round_corners(&ctx);
        ctx.request_repaint_after(Duration::from_secs(1));
    }

    fn raw_input_hook(&mut self, _ctx: &egui::Context, raw: &mut egui::RawInput) {
        self.shots.input(raw);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.mu.shutdown();
    }
}

/// "need:0", "verify:1", "running:0", "answered:0" (screenshots and checks).
fn demo_select(v: &str) -> Option<(Group, usize)> {
    let (g, i) = v.split_once(':')?;
    let g = match g {
        "need" => Group::Need,
        "answered" => Group::Answered,
        "verify" => Group::Verify,
        "running" => Group::Running,
        _ => return None,
    };
    Some((g, i.parse().ok()?))
}

/// A line in Answered, under its rows.
fn answered_line(ui: &mut egui::Ui, text: &str, color: egui::Color32) {
    egui::Frame::new().inner_margin(egui::Margin { left: columns::EDGE as i8, right: columns::EDGE as i8, top: 0, bottom: 10 }).show(ui, |ui| {
        ui.label(RichText::new(text).size(theme::SMALL).color(color));
    });
}

/// Status tooltip: only a running refresh that takes long enough to notice (the task system or the code host can be slow when other agents use
/// them at the same time). A failed refresh is shown in the left column.
fn header_status(refreshing: Option<Duration>) -> Option<String> {
    match refreshing.map(|d| d.as_secs()) {
        Some(s) if s >= 60 => Some(format!("Refreshing for {}m {}s…", s / 60, s % 60)),
        Some(s) if s >= 15 => Some(format!("Refreshing for {s}s…")),
        _ => None,
    }
}

/// The line under Needs you while what shows is not current, and whether it is a failure (red). The first
/// moments after a start are not one.
fn refresh_line(error: Option<&str>, updating: bool) -> Option<(String, bool)> {
    match error {
        Some(e) => Some((format!("Couldn't refresh: {e}. Showing the last data."), true)),
        None => updating.then(|| ("Updating\u{2026}".to_string(), false)),
    }
}

/// The line under Needs you after a dismissal that was not written. It says nothing about the data shown.
fn dismiss_line(error: &str) -> String {
    format!("Couldn't dismiss: {error}. The items are shown again.")
}

/// The providers MUTHUR can use.
#[cfg(not(test))]
fn install_adapters() {
    mu_core::adapters::install(mu_core::adapters::Adapters {
        agents: &[&mu_claude::CLAUDE_CODE, &mu_copilot::COPILOT, &mu_codex::CODEX],
        hosts: &[&mu_github::GitHub],
        tasks: &[&mu_beads::BEADS, &mu_github::ISSUES],
        default_tasks: &mu_beads::BEADS,
        channels: &[&mu_slack::SLACK, &mu_telegram::TELEGRAM],
    });
}

/// And one more of each kind, which only declare themselves differently: the window must show those too.
#[cfg(test)]
fn install_adapters() {
    mu_core::adapters::install(mu_core::adapters::Adapters {
        agents: &[&mu_claude::CLAUDE_CODE, &mu_copilot::COPILOT, &mu_codex::CODEX, &mu_mock_adapters::MockAgent],
        hosts: &[&mu_github::GitHub, &mu_mock_adapters::MockHost],
        tasks: &[&mu_beads::BEADS, &mu_github::ISSUES, &mu_mock_adapters::MockTasks],
        default_tasks: &mu_beads::BEADS,
        channels: &[&mu_slack::SLACK, &mu_telegram::TELEGRAM, &mu_mock_adapters::MockChannel],
    });
}

fn main() -> eframe::Result {
    let before = update::from_before();
    install_adapters();
    match client::start(&status::find_home()) {
        Ok(()) => {}
        Err(NotStarted::Running) => {
            platform::already_running();
            return Ok(());
        }
        // without it a second MUTHUR could run beside this one, so there is no window either
        Err(NotStarted::Failed(why)) => {
            platform::say(&format!("MUTHUR cannot start. {why}"));
            return Ok(());
        }
    }
    // MU_APP_SIZE=1100x800 (screenshots and checks) sets the first size
    let size = std::env::var("MU_APP_SIZE").ok().and_then(|v| v.split_once('x').and_then(|(w, h)| Some([w.parse::<f32>().ok()?, h.parse::<f32>().ok()?]))).unwrap_or([1440.0, 900.0]);
    let viewport = platform::main_viewport(egui::ViewportBuilder::default().with_inner_size(size).with_min_inner_size([1080.0, 560.0]).with_title("MUTHUR").with_decorations(false));
    let opts = eframe::NativeOptions { viewport, ..Default::default() };
    let closed = eframe::run_native("mu", opts, Box::new(|cc| Ok(Box::new(App::new(cc, before)))));
    client::stop();
    update::apply();
    closed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn demo_selection_names_a_group_and_row() {
        assert_eq!(demo_select("verify:1"), Some((Group::Verify, 1)));
        assert_eq!(demo_select("nope:1"), None);
        assert_eq!(demo_select("need"), None);
    }

    #[test]
    fn the_wait_at_start_is_not_shown_as_a_failure() {
        assert_eq!(refresh_line(None, false), None);
        assert_eq!(refresh_line(None, true), Some(("Updating\u{2026}".into(), false)));
        let (text, failed) = refresh_line(Some("bd timed out"), true).unwrap();
        assert!(failed && text.starts_with("Couldn't refresh: bd timed out."));
    }

    #[test]
    fn header_shows_a_slow_refresh() {
        assert_eq!(header_status(None), None);
        assert_eq!(header_status(Some(Duration::from_secs(5))), None);
        assert_eq!(header_status(Some(Duration::from_secs(20))).as_deref(), Some("Refreshing for 20s…"));
        assert_eq!(header_status(Some(Duration::from_secs(185))).as_deref(), Some("Refreshing for 3m 5s…"));
    }
}
