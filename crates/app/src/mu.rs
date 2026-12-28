//! The MUTHUR coordinator session embedded in the middle of the window: host its terminal, take its state from the core
//! (`mu_core::observe::MuState`), and type one line into it only when that cannot collide with the user's own typing or a permission prompt. Its status and meters show in the titlebar.
//! Whether a session may start, be renewed or counts as ended is decided by the core (`mu_core::coordinator`); this
//! pane asks for it and reports what its terminal does.
mod gate;
use crate::client;
use crate::term::{is_draft_event, Term};
use crate::theme::{card_frame, primary_button, semi, tint, Pal};
use eframe::egui::{self, Color32, RichText};
pub use gate::prompt_line_empty;
use gate::{decide, due_ids, notify_line, Gate, Pending, Verdict};
use mu_core::coordinator::{Launch, Signal};
use mu_core::observe::MuState;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant};

/// A response must have waited this long before the app types into the terminal.
pub const NOTIFY_AFTER_SECS: u64 = 60;
/// Pause between the typed line and its Enter, so Claude's prompt does not take both as one paste.
const ENTER_DELAY: Duration = Duration::from_millis(250);
/// How often the core is asked whether the user has confirmed.
const CONFIRM_EVERY: Duration = Duration::from_secs(1);
/// After a refused renewal the old session goes on; ask again this much later.
const RENEW_AGAIN: Duration = Duration::from_secs(60);

/// Whether a live session in `state` (as its hooks last reported it) is in the middle of a turn.
fn mid_turn(live: bool, state: &str) -> bool {
    live && matches!(state, "busy" | "waiting")
}

// ---------- the pane ----------

/// How the titlebar colours the session's state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Ok,
    Warn,
    Off,
}

#[derive(PartialEq, Debug, Clone)]
enum Phase {
    Starting,
    Running,
    /// No session yet: the user confirms something of the agent program in the terminal (`Launch::confirm`), and what.
    Confirming(String),
    /// Closed because MUTHUR asked for it (`mu shutdown done`).
    Stopped,
    /// The session ended by itself, with how it exited.
    Ended(String),
    /// The core or the system did not let it start, and why.
    Failed(String),
}

pub struct MuPane {
    home: PathBuf,
    ctx: egui::Context,
    term: Option<Term>,
    phase: Phase,
    session_id: String,
    /// The core's answer to a request for a (fresh) session.
    launch_rx: Option<Receiver<Result<Launch, String>>>,
    /// The core's answer whether the user has confirmed, and when it was last asked.
    confirm_rx: Option<Receiver<Result<bool, String>>>,
    confirm_asked: Instant,
    /// The user has just confirmed: one that is asked for again would never end.
    confirmed: bool,
    /// What the core said to a report about a session: (its id, whether that was its end, the problem).
    report_tx: std::sync::mpsc::Sender<(String, bool, String)>,
    report_rx: Receiver<(String, bool, String)>,
    /// What went wrong with the session's lifecycle while the terminal itself is fine. Shown until the next start.
    problem: Option<String>,
    renew_at: Option<Instant>,
    /// `wants_close` has said so.
    close_seen: bool,
    /// The core's latest word about the session (`tick`), and when each answer that waits for MUTHUR was first seen.
    watch: MuState,
    first_seen: HashMap<String, Instant>,
    draft_dirty: bool,
    prev_state: String,
    grid_hash: u64,
    grid_changed: Instant,
    grid_checked: Instant,
    term_id: Option<egui::Id>,
    term_rect: egui::Rect,
    /// Ids already typed to MUTHUR (the ledger write may still be running).
    sent: Vec<String>,
    /// The Enter that follows a typed line.
    enter_at: Option<Instant>,
    /// "Send now" met an unsent draft: ask the user to clear the prompt first.
    ask_clear: bool,
    msg: Option<String>,
    /// Attachments saved in the background: paths to type into the prompt (or the reason it failed).
    attach_tx: std::sync::mpsc::Sender<Result<Vec<PathBuf>, String>>,
    attach_rx: Receiver<Result<Vec<PathBuf>, String>>,
    /// A short line in the status row (attachment result), with its birth time.
    note: Option<(String, Instant)>,
}

impl MuPane {
    pub fn new(ctx: &egui::Context, home: PathBuf) -> Self {
        let (attach_tx, attach_rx) = channel();
        let (report_tx, report_rx) = channel();
        let now = Instant::now();
        MuPane {
            home,
            ctx: ctx.clone(),
            term: None,
            phase: Phase::Starting,
            session_id: String::new(),
            launch_rx: None,
            confirm_rx: None,
            confirm_asked: now,
            confirmed: false,
            report_tx,
            report_rx,
            problem: None,
            renew_at: None,
            close_seen: false,
            watch: MuState::default(),
            first_seen: HashMap::new(),
            draft_dirty: false,
            prev_state: String::new(),
            grid_hash: 0,
            grid_changed: now,
            grid_checked: now,
            term_id: None,
            term_rect: egui::Rect::NOTHING,
            sent: vec![],
            enter_at: None,
            ask_clear: false,
            msg: None,
            attach_tx,
            attach_rx,
            note: None,
        }
    }

    /// Ask the core for a MUTHUR session.
    pub fn start(&mut self) {
        self.confirmed = false;
        self.request(None);
    }

    /// `renew`: replace this running session by a fresh one. The core stops it, once it is sure that it may start another.
    fn request(&mut self, renew: Option<String>) {
        if self.launch_rx.is_some() {
            return;
        }
        self.phase = Phase::Starting;
        let (tx, rx) = channel();
        self.launch_rx = Some(rx);
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(client::read(client::StartMu { host: std::process::id(), renew }));
            ctx.request_repaint();
        });
    }

    /// Run the session the core registered in a new terminal, and report its process.
    fn launched(&mut self, l: Launch) {
        // a renewed session is gone by now; its terminal goes with it
        self.term = None;
        self.problem = l.warning;
        self.renew_at = None;
        self.msg = None;
        self.draft_dirty = false;
        self.ask_clear = false;
        self.enter_at = None;
        self.prev_state.clear();
        self.grid_changed = Instant::now();
        if let Some(core) = client::observe() {
            core.watch_mu(&l.session_id);
        }
        if let Some(why) = l.confirm.as_ref().filter(|_| self.confirmed) {
            return self.fail(why.clone());
        }
        self.session_id = l.session_id;
        let c = self.ctx.clone();
        let repaint: egui_xterm::pty::RepaintCallback = Box::new(move || c.request_repaint());
        let pid = match Term::spawn(&l.program, &l.args, Some(l.cwd), l.env, (110, 32), Some(repaint)) {
            Ok(t) => {
                let pid = t.pid;
                self.term = Some(t);
                pid
            }
            Err(e) => return self.fail(e),
        };
        if let Some(why) = l.confirm {
            self.phase = Phase::Confirming(why);
            return;
        }
        match pid {
            Some(pid) => {
                self.phase = Phase::Running;
                self.report(client::MuRuns(self.session_id.clone(), pid));
            }
            None => self.fail(format!("{} did not name its process", mu_core::platform::NAME)),
        }
    }

    /// Tell the core in the background; a problem comes back through `report_rx`.
    fn report(&self, what: client::Instruction) {
        let (id, tx, ctx) = (self.session_id.clone(), self.report_tx.clone(), self.ctx.clone());
        let closing = matches!(what, client::CloseMu(_));
        std::thread::spawn(move || {
            if let Err(e) = client::read::<()>(what) {
                let _ = tx.send((id, closing, e));
                ctx.request_repaint();
            }
        });
    }

    /// End the terminal's program and let the core confirm and record it.
    fn close(&mut self) {
        if let Some(t) = &mut self.term {
            t.kill();
        }
        if !self.session_id.is_empty() {
            self.report(client::CloseMu(self.session_id.clone()));
            self.session_id.clear();
        }
    }

    fn fail(&mut self, why: String) {
        self.close();
        self.phase = Phase::Failed(why);
    }

    /// Window closing: stop the terminal now; its end is recorded once the window is gone (`client::stop`).
    pub fn shutdown(&mut self) {
        if let Some(mut t) = self.term.take() {
            t.kill();
        }
        if !self.session_id.is_empty() {
            client::ended(std::mem::take(&mut self.session_id));
        }
    }

    /// Answers of the core about the session, and what the terminal did by itself.
    fn lifecycle(&mut self) {
        while let Ok((id, closing, problem)) = self.report_rx.try_recv() {
            // the running session was not accepted: it may not go on. One that is over by now needed no acceptance.
            if id == self.session_id && self.phase == Phase::Running {
                self.fail(problem);
            } else if closing {
                self.problem = Some(problem);
            }
        }
        if let Some(r) = self.launch_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.launch_rx = None;
            match r {
                Ok(l) => self.launched(l),
                Err(e) if self.alive() => {
                    self.phase = Phase::Running;
                    self.problem = Some(format!("MUTHUR's context could not be renewed, the session goes on. {e}"));
                    self.renew_at = Some(Instant::now() + RENEW_AGAIN);
                }
                Err(e) => self.fail(e),
            }
        }
        self.confirming();
        // asked before its end is noticed: the reason is more than an exit code
        if self.phase == Phase::Running && self.watch.session_id == self.session_id && self.watch.signal == Signal::Unguarded {
            return self.fail(mu_core::coordinator::unguarded(&self.home));
        }
        if self.phase == Phase::Running && !self.alive() {
            let code = self.term.as_ref().and_then(|t| t.exit_code);
            self.phase = Phase::Ended(code.filter(|c| *c != 0).map(|c| format!("exit code {c}")).unwrap_or_default());
            self.close();
        }
    }

    /// While the user confirms something: ask the core whether they have, then end that terminal and start the session.
    fn confirming(&mut self) {
        let Phase::Confirming(why) = &self.phase else {
            self.confirm_rx = None;
            return;
        };
        let why = why.clone();
        match self.confirm_rx.as_ref().map(|rx| rx.try_recv()) {
            Some(Ok(answer)) => {
                self.confirm_rx = None;
                match answer {
                    Ok(true) => {
                        self.term = None;
                        self.confirmed = true;
                        self.request(None);
                    }
                    _ if !self.alive() => self.fail(why),
                    Ok(false) => self.problem = None,
                    Err(e) => self.problem = Some(e),
                }
            }
            Some(Err(std::sync::mpsc::TryRecvError::Empty)) => {}
            _ if self.confirm_asked.elapsed() >= CONFIRM_EVERY || !self.alive() => {
                self.confirm_asked = Instant::now();
                let (tx, rx) = channel();
                self.confirm_rx = Some(rx);
                let ctx = self.ctx.clone();
                std::thread::spawn(move || {
                    let _ = tx.send(client::read(client::MuConfirmed));
                    ctx.request_repaint();
                });
            }
            _ => {}
        }
        self.ctx.request_repaint_after(CONFIRM_EVERY);
    }

    /// The answers MUTHUR should have heard of by now.
    fn due(&self) -> Vec<String> {
        let now = jiff::Timestamp::now().as_second();
        let age = |id: &str, at: &str| gate::age_secs(at, now).unwrap_or_else(|| self.first_seen.get(id).map_or(0, |t| t.elapsed().as_secs()));
        let pending: Vec<Pending> = self.watch.pending.iter().map(|(id, at)| Pending { id: id.clone(), age_secs: age(id, at) }).collect();
        due_ids(&pending, &self.sent, NOTIFY_AFTER_SECS)
    }

    fn state(&self) -> String {
        self.watch.state.clone()
    }

    fn alive(&self) -> bool {
        self.term.as_ref().is_some_and(|t| t.alive())
    }

    fn gate_verdict(&self) -> Verdict {
        let state = self.state();
        let (lines, cursor, up) = match &self.term {
            Some(t) => (t.visible_lines(), t.cursor(), t.scrolled_up()),
            None => (vec![], (0, 0), 0),
        };
        decide(&Gate {
            alive: self.alive() && self.enter_at.is_none(),
            state: &state,
            draft_dirty: self.draft_dirty,
            prompt_empty: prompt_line_empty(&lines, cursor, up),
            quiet_secs: self.grid_changed.elapsed().as_secs_f32(),
        })
    }

    /// Type `line` and Enter into the MUTHUR session. Only when MUTHUR is idle (hooks, or an empty prompt at rest),
    /// The user has not typed since the last submit and nothing waits for a permission. Returns false otherwise.
    pub fn notify_mu(&mut self, line: &str) -> bool {
        if self.gate_verdict() != Verdict::Send {
            return false;
        }
        self.inject(line);
        true
    }

    fn inject(&mut self, line: &str) {
        let one: String = line.chars().map(|c| if c == '\r' || c == '\n' { ' ' } else { c }).collect();
        if let Some(t) = &mut self.term {
            t.write(one.as_bytes());
            self.enter_at = Some(Instant::now() + ENTER_DELAY);
        }
    }

    /// The "Send now" button: ignores idle checks, but never a permission wait and never the user's draft.
    fn send_now(&mut self, ids: &[String]) {
        let state = self.state();
        if !self.alive() {
            self.msg = Some("MUTHUR is not running.".into());
        } else if state == "waiting" {
            self.msg = Some("MUTHUR waits for a permission. Answer it in the terminal first.".into());
        } else if self.draft_dirty && !self.ask_clear {
            self.ask_clear = true;
        } else if self.enter_at.is_none() {
            self.msg = None;
            self.ask_clear = false;
            self.draft_dirty = false;
            self.inject(&notify_line(ids));
            self.after_sent(ids);
        }
    }

    /// Remember the ids as typed and record it in the ledger (background).
    fn after_sent(&mut self, ids: &[String]) {
        self.sent.extend(ids.iter().cloned());
        let (ids, ctx) = (ids.to_vec(), self.ctx.clone());
        std::thread::spawn(move || {
            let _ = client::submit(client::Notified(ids));
            ctx.request_repaint();
        });
    }

    /// Type text into the prompt WITHOUT Enter (the user's own action: it is their draft from now on).
    pub fn insert_text(&mut self, text: &str) -> bool {
        match &mut self.term {
            Some(t) if t.alive() => {
                t.write(text.as_bytes());
                self.draft_dirty = true;
                true
            }
            _ => false,
        }
    }

    /// Copy dropped or picked files into MUTHUR's attachments in the background, then type their quoted paths into the prompt.
    pub fn attach_files(&mut self, files: Vec<PathBuf>) {
        let (home, tx, ctx) = (self.home.clone(), self.attach_tx.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let mut out = vec![];
            // a dropped folder is not a file to attach
            for f in files.iter().filter(|p| p.is_file()) {
                match mu_core::attach::save_file(&home, f) {
                    Ok(p) => out.push(p),
                    Err(e) => {
                        let _ = tx.send(Err(format!("{}: {}", f.display(), e.trim_start_matches('\u{2}'))));
                    }
                }
            }
            if !out.is_empty() {
                let _ = tx.send(Ok(out));
            }
            ctx.request_repaint();
        });
    }

    /// Save an image from the clipboard as a PNG attachment and type its path into the prompt.
    pub fn paste_image(&mut self) {
        let (home, tx, ctx) = (self.home.clone(), self.attach_tx.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let r = clipboard_png().and_then(|png| {
                let name = format!("screenshot-{}.png", jiff::Zoned::now().strftime("%Y%m%d-%H%M%S"));
                mu_core::attach::save_bytes(&home, &name, &png).map(|p| vec![p])
            });
            let _ = tx.send(r);
            ctx.request_repaint();
        });
    }

    /// Per-frame housekeeping: the session's lifecycle, draft flag, what the core wants, notifications.
    fn tick(&mut self) {
        while let Ok(r) = self.attach_rx.try_recv() {
            self.note = Some(match r {
                Ok(paths) => {
                    let line: String = paths.iter().map(|p| format!("\"{}\" ", p.display())).collect();
                    if self.insert_text(&line) {
                        (format!("Attached {} file{} (path typed into the prompt)", paths.len(), if paths.len() == 1 { "" } else { "s" }), Instant::now())
                    } else {
                        (format!("Saved, but MUTHUR is not running: {}", line.trim()), Instant::now())
                    }
                }
                Err(e) => (format!("Attachment failed: {e}"), Instant::now()),
            });
        }
        if self.note.as_ref().is_some_and(|(_, at)| at.elapsed() > Duration::from_secs(12)) {
            self.note = None;
        }
        self.lifecycle();
        if let Some(at) = self.enter_at {
            if Instant::now() >= at {
                self.enter_at = None;
                if let Some(t) = &mut self.term {
                    t.write(b"\r");
                }
            } else {
                self.ctx.request_repaint_after(at - Instant::now());
            }
        }
        if let Some(core) = client::observe() {
            self.watch = core.mu();
        }
        let w = self.watch.clone();
        self.first_seen.retain(|id, _| w.pending.iter().any(|(p, _)| p == id));
        for (id, _) in &w.pending {
            self.first_seen.entry(id.clone()).or_insert_with(Instant::now);
        }
        // the draft flag clears when the session goes busy (a prompt was submitted)
        if w.state == "busy" && self.prev_state != "busy" {
            self.draft_dirty = false;
            self.ask_clear = false;
        }
        self.prev_state = w.state.clone();
        if self.phase != Phase::Running {
            return;
        }
        // read for an earlier session: not about this one
        let signal = if w.session_id == self.session_id { w.signal } else { Signal::None };
        match signal {
            Signal::Renew if self.renew_at.is_none_or(|t| Instant::now() >= t) && self.gate_verdict() == Verdict::Send => {
                self.request(Some(self.session_id.clone()));
                return;
            }
            _ => {}
        }
        let due = self.due();
        if !due.is_empty() && self.notify_mu(&notify_line(&due)) {
            self.after_sent(&due);
        }
    }

    fn track_grid(&mut self) {
        if self.grid_checked.elapsed() < Duration::from_millis(250) {
            return;
        }
        self.grid_checked = Instant::now();
        if let Some(t) = &self.term {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            t.visible_lines().hash(&mut h);
            t.cursor().hash(&mut h);
            let v = h.finish();
            if v != self.grid_hash {
                self.grid_hash = v;
                self.grid_changed = Instant::now();
            }
        }
    }

    /// The titlebar's view of the session: (word, tone) with tone ok / busy / warn / off, and what a permission waits for.
    pub fn status(&self) -> (&'static str, Tone, String) {
        let w = &self.watch;
        match (&self.phase, w.state.as_str()) {
            (Phase::Starting, _) => ("Starting", Tone::Off, String::new()),
            (Phase::Confirming(why), _) => ("Needs your OK", Tone::Warn, why.clone()),
            (Phase::Stopped, _) => ("Stopped", Tone::Off, String::new()),
            (Phase::Ended(_), _) => ("Ended", Tone::Off, String::new()),
            (Phase::Failed(why), _) => ("Not started", Tone::Warn, why.clone()),
            (Phase::Running, "busy") => ("Busy", Tone::Ok, String::new()),
            (Phase::Running, "idle") => ("Idle", Tone::Off, String::new()),
            (Phase::Running, "waiting") => ("Waiting", Tone::Warn, w.waiting_for.clone()),
            (Phase::Running, _) => ("Starting", Tone::Off, String::new()),
        }
    }

    /// (context tokens used, context limit, plan limit windows) as the statusline last reported them.
    pub fn meters(&self) -> (Option<u64>, Option<u64>, Vec<mu_core::limits::Window>) {
        let w = &self.watch;
        (w.ctx_tokens, w.ctx_limit, w.limits.clone())
    }

    /// MUTHUR is in the middle of a turn (also one that waits for a permission): closing the window would cut it off.
    pub fn working(&self) -> bool {
        mid_turn(self.phase == Phase::Running && self.alive(), &self.state())
    }

    /// MUTHUR finished a shutdown (`mu shutdown done`). True once, until the user has kept it open and it asks again. Also for
    /// a minimized window, which draws nothing.
    pub fn wants_close(&mut self) -> bool {
        let core = client::observe().filter(|_| self.phase == Phase::Running).map(|c| c.mu());
        let wants = core.is_some_and(|w| w.session_id == self.session_id && w.signal == Signal::Close);
        !std::mem::replace(&mut self.close_seen, wants) && wants
    }

    /// After `wants_close`, once the workers are stopped.
    pub fn stopped(&mut self) {
        self.close();
        self.phase = Phase::Stopped;
    }

    pub fn running(&self) -> bool {
        self.phase == Phase::Running
    }

    /// The middle column: the responses bar and attachment note when there are any, then the terminal, unchanged.
    pub fn ui(&mut self, ui: &mut egui::Ui, p: &Pal) {
        self.tick();
        let running = self.phase == Phase::Running;
        let (bg, _) = crate::term::term_colors(ui.visuals().dark_mode);
        let confirm = if let Phase::Confirming(why) = &self.phase { Some(why) } else { None };
        for problem in confirm.into_iter().chain(&self.problem) {
            egui::Frame::new().fill(tint(p.warn, 30)).inner_margin(egui::Margin::symmetric(12, 5)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new(problem).small().color(p.text));
            });
        }
        if let Some((n, _)) = &self.note {
            egui::Frame::new().fill(bg).inner_margin(egui::Margin::symmetric(12, 4)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new(n).small().color(p.weak));
            });
        }
        let dropped: Vec<PathBuf> = ui.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect());
        if !dropped.is_empty() {
            self.attach_files(dropped);
        }
        let due = self.due();
        if !due.is_empty() && running {
            self.waiting_bar(ui, p, &due);
        }
        // 12 px around the terminal in the terminal's own colour, as it has always been
        egui::Frame::new().fill(bg).inner_margin(egui::Margin { left: 12, right: 8, top: 12, bottom: 8 }).show(ui, |ui| {
            let area = ui.available_rect_before_wrap();
            self.terminal(ui);
            self.overlay(ui, p, area);
        });
    }

    fn waiting_bar(&mut self, ui: &mut egui::Ui, p: &Pal, due: &[String]) {
        let mut go = false;
        egui::Frame::new().fill(tint(p.warn, 30)).inner_margin(egui::Margin::symmetric(12, 5)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                let n = due.len();
                if self.ask_clear {
                    ui.label(RichText::new("You have typed in MUTHUR's prompt. Clear it in the terminal first, then").small().color(p.text));
                    go = ui.button("Prompt is clear, send").clicked();
                } else {
                    ui.label(RichText::new(format!("{n} response{} waiting for MUTHUR", if n == 1 { "" } else { "s" })).small().color(p.text));
                    go = ui.button("Send now").clicked();
                }
                if let Some(m) = &self.msg {
                    ui.label(RichText::new(m).small().color(p.danger));
                }
            });
        });
        if go {
            self.send_now(due);
        }
    }

    fn terminal(&mut self, ui: &mut egui::Ui) {
        let Some(t) = &mut self.term else { return };
        // keyboard focus: the terminal takes it while the pointer is over it (a click is handled by the widget itself)
        if let Some(id) = self.term_id {
            if crate::term::takes_keyboard(ui, self.term_rect) && !ui.memory(|m| m.has_focus(id)) {
                ui.memory_mut(|m| m.request_focus(id));
            }
            // anything the user types into the terminal makes the prompt theirs
            if t.alive() && ui.memory(|m| m.has_focus(id)) {
                let sel = t.has_selection();
                if ui.input(|i| i.events.iter().any(|e| is_draft_event(e, sel))) {
                    self.draft_dirty = true;
                }
            }
        }
        t.cfg.theme.scheme = crate::term::scheme_for(ui.visuals().dark_mode);
        let r = t.show(ui);
        self.term_id = Some(r.response.id);
        self.term_rect = r.response.rect;
        self.track_grid();
    }

    fn overlay(&mut self, ui: &mut egui::Ui, p: &Pal, area: egui::Rect) {
        let (head, detail) = match &self.phase {
            Phase::Running | Phase::Confirming(_) => return,
            Phase::Starting => {
                ui.put(egui::Rect::from_center_size(area.center(), egui::vec2(260.0, 40.0)), egui::Label::new(RichText::new("Starting MUTHUR…").color(p.weak)));
                return;
            }
            Phase::Stopped => ("MUTHUR stopped", String::new()),
            Phase::Ended(how) => ("MUTHUR session ended", how.clone()),
            Phase::Failed(why) => ("MUTHUR could not start", why.clone()),
        };
        if self.term.is_some() {
            ui.painter().rect_filled(area, 0.0, Color32::from_black_alpha(150));
        }
        let mut start = false;
        let card = egui::Rect::from_center_size(area.center(), egui::vec2(area.width().min(440.0), 130.0));
        ui.scope_builder(egui::UiBuilder::new().max_rect(card), |ui| {
            card_frame(p).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.vertical_centered(|ui| {
                    ui.label(semi(head));
                    if !detail.is_empty() {
                        ui.label(RichText::new(detail).small().color(p.weak));
                    }
                    ui.add_space(6.0);
                    start = primary_button(ui, p, "Start MUTHUR", true).clicked();
                });
            });
        });
        if start {
            self.start();
        }
    }
}

/// The clipboard's image as PNG bytes.
fn clipboard_png() -> Result<Vec<u8>, String> {
    let img = arboard::Clipboard::new().map_err(|e| format!("cannot open the clipboard: {e}"))?.get_image().map_err(|_| "no image on the clipboard".to_string())?;
    encode_png(img.width as u32, img.height as u32, &img.bytes)
}

/// RGBA8 pixels to PNG.
pub fn encode_png(w: u32, h: u32, rgba: &[u8]) -> Result<Vec<u8>, String> {
    if w == 0 || h == 0 || rgba.len() != (w as usize) * (h as usize) * 4 {
        return Err("the clipboard image has an unexpected size".into());
    }
    let mut out = vec![];
    let mut enc = png::Encoder::new(&mut out, w, h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header().and_then(|mut wr| wr.write_image_data(rgba)).map_err(|e| format!("cannot encode the image: {e}"))?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// chief-ep7: the window asks before it closes only when that would cut a turn off.
    #[test]
    fn only_a_live_session_in_a_turn_is_working() {
        assert!(mid_turn(true, "busy") && mid_turn(true, "waiting"));
        assert!(!mid_turn(true, "idle") && !mid_turn(true, ""));
        assert!(!mid_turn(false, "busy"), "a session that ended left its last state behind");
    }

    #[test]
    fn png_encoding_has_the_signature_and_checks_the_size() {
        let png = encode_png(2, 1, &[255, 0, 0, 255, 0, 255, 0, 255]).unwrap();
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        assert!(encode_png(2, 2, &[0; 4]).is_err());
        assert!(encode_png(0, 0, &[]).is_err());
    }
}
