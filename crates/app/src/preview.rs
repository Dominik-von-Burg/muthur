//! The preview window: one compact window for every row of every group. It floats over the CLI (620 px wide, 16 px from
//! the top), right of the left column for its rows and left of the right column for its rows, so it never covers the
//! list it came from. Header: repo, reference, "1 of 3", close. Body: subject, question or title, chips, an optional
//! 4-step history, short titled paragraphs. Footer: the actions (the first decisive one black) and "Next: <ref>".
//! A question or approval is answered in the body: each ready-made answer once, as a row that sends it, then one text
//! field with one Send for the user's own words (`answer_block`).
//! Escape closes it (unless the terminal has the keyboard), Tab moves through it, focus returns to the row.
use crate::board::{self, sha7, stage, Board, Entry, Group, What, STAGES};
use crate::review::{self, Load, Tone};
use crate::theme::{big_button, chip, mix, provider_button, semi, text_button, Pal, BODY, PREVIEW_TITLE, SMALL};
use crate::{extras, icons, motion, App};
use eframe::egui::{self, Color32, Id, Pos2, Rect, RichText, Stroke, Ui, Vec2};
use mu_core::inbox::{Action, Item, Kind};
use mu_core::ledger::{Phase, Request};
use mu_core::pr::host_name;

pub const WIDTH: f32 = 620.0;
pub const GAP: f32 = 16.0;
/// What the window's borders and the body's margins take of its width.
pub const INNER: f32 = 2.0 + 2.0 * 26.0;
/// How much of a PR's description shows before "Show more".
const DESC_HEIGHT: f32 = 180.0;

/// A text box and choice under an item, kept while the window lives.
#[derive(Default)]
pub struct Draft {
    pub text: String,
    /// The "what should change" box of a PR is open. A question or approval always shows its text field.
    pub open: bool,
    /// Give the box keyboard focus the next time it shows.
    pub focus: bool,
}

/// What a click in the preview asks for; done after drawing.
enum Act {
    Answer(Item, Action, String),
    ApprovePr(Item),
    Clear(Request),
    /// "Allow once" for a refused command of a worker, or take it off the list (false).
    Permit(mu_core::desktop::Permission, bool),
    Due(mu_core::rec::DueItem, crate::due::DueOp),
    AskSkip(String),
    CloseDone(mu_core::done::DoneItem),
    CloseAll,
    /// "Close all N" was clicked (true), or its question was cancelled.
    AskCloseAll(bool),
    Rework(mu_core::done::DoneItem, String),
    ToggleNote(String),
    Reload(String),
    Open(String),
    Files(String, extras::DAct),
    Select(Option<String>),
    Close,
}

impl Act {
    /// Whether it decides something for the user (an answer, an approval, a start, a close), not only what the window shows.
    fn decides(&self) -> bool {
        matches!(self, Act::Answer(..) | Act::ApprovePr(_) | Act::Clear(_) | Act::Permit(..) | Act::Due(..) | Act::CloseDone(_) | Act::CloseAll | Act::Rework(..))
    }
}

/// After a decision the window shows the next item with its buttons where the pointer already is. A second click of a
/// double click, or a key held a moment too long, would decide that one unread: no decision counts this long after.
pub const SETTLE: std::time::Duration = std::time::Duration::from_millis(500);

/// Whether the window may take a decision `since` it moved on to its item by itself (None: the user opened the item).
fn settled(since: Option<std::time::Duration>) -> bool {
    since.is_none_or(|d| d >= SETTLE)
}

/// What "Close all N" asks before it accepts every delivery, also the ones not opened.
fn close_all_question(n: usize) -> String {
    format!("Accept all {n} as good, also the ones you have not opened?")
}

/// One history step: (title, small mono text, class) with class n past, w problem, a now, z not reached.
type Step = (String, String, char);

/// Where the preview sits in the middle column: right of the left column, or left of the right column.
pub fn place(mid: Rect, right_side: bool) -> Rect {
    let w = WIDTH.min(mid.width() - 24.0).max(200.0);
    let x = if right_side { mid.right() - GAP - w } else { mid.left() + GAP };
    Rect::from_min_size(Pos2::new(x, mid.top() + GAP), Vec2::new(w, (mid.height() - 2.0 * GAP).max(120.0)))
}

impl App {
    /// The preview of the selected row, if any. `mid` is the middle column.
    pub(crate) fn preview(&mut self, ctx: &egui::Context, board: &Board, mid: Rect, p: &Pal) {
        // an open file stays open, whatever becomes of its row
        if self.reader.is_some() {
            self.reader_window(ctx, mid, p);
            return;
        }
        let Some((group, key)) = self.sel.clone() else {
            return;
        };
        let Some((idx, entry)) = board.find(group, &key) else {
            // gone (answered elsewhere, or closed): nothing to show
            self.close_preview(ctx);
            return;
        };
        let entry = entry.clone();
        let list = board.list(group);
        let next = board::next_after(list, &key).map(|e| (e.key.clone(), e.reference.clone()));
        let mut act: Option<Act> = None;
        let slot = place(mid, group.right_side());
        let label = next_label(next.as_ref().map(|(_, r)| r.as_str()));
        let went_next = self.window(
            ctx,
            p,
            slot,
            &entry.key,
            &label,
            &mut act,
            |app, ui, act| app.header(ui, p, &entry, idx, list.len(), act),
            |app, ui, act| app.body(ui, p, &entry, act),
            |app, ui, act| app.footer(ui, p, &entry, list.len(), act),
        );
        if went_next {
            act = Some(next.map_or(Act::Close, |(k, _)| Act::Select(Some(k))));
        }
        // the first frame after opening: the close button takes the keyboard, so Tab walks the window's controls
        if std::mem::take(&mut self.preview_focus) {
            ctx.memory_mut(|m| m.request_focus(Id::unique("preview-close")));
        }
        if let Some(a) = act.filter(|a| !a.decides() || settled(self.settle.map(|t| t.elapsed()))) {
            self.apply(ctx, board, &entry, a);
        }
    }

    /// The window itself, shared by the preview, the Backlog's full view and the file reader: header, scrolling body (its scroll position
    /// kept per `salt`) and footer, whose actions wrap left of the `last` button ("Next: <next>" or "Close"). `state` is handed to
    /// all three. Returns whether that button was clicked.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn window<S>(
        &mut self,
        ctx: &egui::Context,
        p: &Pal,
        slot: Rect,
        salt: &str,
        last: &str,
        state: &mut S,
        header: impl FnOnce(&mut Self, &mut Ui, &mut S),
        body: impl FnOnce(&mut Self, &mut Ui, &mut S),
        footer: impl FnOnce(&mut Self, &mut Ui, &mut S),
    ) -> bool {
        let reduced = self.motion.reduced();
        let t = if reduced { 1.0 } else { (self.preview_at.elapsed().as_secs_f32() / motion::PREVIEW).min(1.0) };
        if t < 1.0 {
            ctx.request_repaint();
        }
        let pos = slot.min + Vec2::new(0.0, motion::RISE * (1.0 - t));
        let mut went_next = false;
        egui::Area::new(Id::unique("preview")).order(egui::Order::Foreground).fixed_pos(pos).show(ctx, |ui| {
            ui.multiply_opacity(t);
            ui.set_width(slot.width());
            egui::Frame::new()
                .fill(p.card)
                .stroke(Stroke::new(1.0, mix(p.stroke, p.text, 0.12)))
                .corner_radius(4)
                .shadow(egui::Shadow { offset: [0, 12], blur: 32, spread: 0, color: Color32::from_black_alpha(26) })
                .show(ui, |ui| {
                    ui.set_width(slot.width() - 2.0);
                    ui.set_max_height(slot.height());
                    ui.spacing_mut().item_spacing = Vec2::new(8.0, 0.0);
                    header(self, ui, state);
                    let foot_h = 59.0;
                    let body_max = (slot.height() - 51.0 - foot_h).max(80.0);
                    egui::ScrollArea::vertical().id_salt(("pv-body", salt)).max_height(body_max).auto_shrink([false, true]).show(ui, |ui| {
                        egui::Frame::new().inner_margin(egui::Margin::same(26)).show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.spacing_mut().item_spacing = Vec2::new(6.0, 18.0);
                            body(self, ui, state);
                        });
                    });
                    let r = ui.available_rect_before_wrap();
                    ui.painter().hline(r.x_range(), r.top(), Stroke::new(1.0, p.stroke));
                    egui::Frame::new().inner_margin(egui::Margin::symmetric(16, 12)).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        // it keeps its place on the right; the actions wrap in the rest
                        let next_w = crate::theme::text_w(ui, last, BODY, false) + 16.0;
                        // top-aligned: when the actions wrap, "Next" stays on the first row's line
                        ui.with_layout(egui::Layout::left_to_right(egui::Align::Min), |ui| {
                            ui.spacing_mut().item_spacing = Vec2::new(8.0, 8.0);
                            let actions_w = (ui.available_width() - next_w - 8.0).max(120.0);
                            ui.allocate_ui_with_layout(Vec2::new(actions_w, crate::theme::BIG_BTN_H), egui::Layout::left_to_right(egui::Align::Center).with_main_wrap(true), |ui| {
                                ui.set_width(actions_w);
                                footer(self, ui, state);
                            });
                            let b = ui.add_sized(Vec2::new(next_w, crate::theme::BIG_BTN_H), egui::Button::new(RichText::new(last).size(BODY).color(p.text)).frame(false));
                            went_next = b.clicked();
                        });
                    });
                });
        });
        went_next
    }

    pub(crate) fn open_preview(&mut self, group: Group, key: String, row: Option<Id>) {
        // a row beside the Backlog's full view takes its place, and the list does not come back over it
        if self.backlog_view.take().is_some() {
            self.popup = None;
        }
        if self.sel.as_ref() != Some(&(group, key.clone())) {
            self.preview_at = std::time::Instant::now();
            self.preview_focus = true;
            (self.settle, self.close_all_ask) = (None, false);
        }
        self.reader = None;
        self.open.insert(group, true);
        self.sel = Some((group, key));
        if row.is_some() {
            self.sel_row = row;
        }
    }

    /// The window moves on by itself after a decision: the next item takes no decision until it has settled.
    fn show_next(&mut self, group: Group, key: String) {
        self.open_preview(group, key, None);
        self.settle = Some(std::time::Instant::now());
    }

    pub(crate) fn close_preview(&mut self, ctx: &egui::Context) {
        (self.sel, self.reader) = (None, None);
        (self.settle, self.close_all_ask) = (None, false);
        if let Some(id) = self.sel_row.take() {
            ctx.memory_mut(|m| m.request_focus(id));
        }
    }

    fn header(&mut self, ui: &mut Ui, p: &Pal, e: &Entry, idx: usize, n: usize, act: &mut Option<Act>) {
        egui::Frame::new().inner_margin(egui::Margin { left: 20, right: 12, top: 10, bottom: 10 }).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                icons::show(ui, p, e.system, icons::NORMAL, "Task in");
                ui.label(RichText::new(&e.repo).size(SMALL).color(p.weak));
                if matches!(e.what, What::Item(_)) {
                    icons::show(ui, p, e.by, icons::NORMAL, "On");
                }
                ui.label(RichText::new(&e.reference).size(SMALL).family(egui::FontFamily::Name("medium".into())).color(p.text));
                if matches!(e.what, What::Task(_)) {
                    icons::show(ui, p, e.by, icons::NORMAL, "Its worker runs on");
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if close_button(ui, p) {
                        *act = Some(Act::Close);
                    }
                    ui.label(RichText::new(format!("{} of {n}", idx + 1)).size(SMALL).color(p.weak));
                    if let What::Item(Item { pr: Some(spec), .. }) = &e.what {
                        let tip = format!(
                            "Load the PR from {} again. It is checked every {} seconds while this is open: a new title, description or check shows by itself, a new head is announced here.",
                            host_name(spec),
                            crate::fresh::OPEN_EVERY.as_secs()
                        );
                        if matches!(self.reviews.get(spec), Some(Load::Ready(_))) && text_button(ui, p, "Reload", true).on_hover_text(tip).clicked() {
                            *act = Some(Act::Reload(spec.clone()));
                        }
                    }
                });
            });
        });
        let r = ui.available_rect_before_wrap();
        ui.painter().hline(r.x_range(), r.top(), Stroke::new(1.0, p.stroke));
    }

    // ---------- body ----------

    fn body(&mut self, ui: &mut Ui, p: &Pal, e: &Entry, act: &mut Option<Act>) {
        match &e.what {
            What::Item(it) => self.item_body(ui, p, it, act),
            What::Blocked(r) => {
                head(ui, p, &format!("{} · {}", e.reference, r.id), &board::action_title(r), &[(r.phase.label().to_string(), Tone::Warn)]);
                para_from(ui, p, board::answered_in(r), &answer_head(r), &board::answer_text(&r.response));
                if !r.result_note.is_empty() {
                    para(ui, p, "What happened", &crate::sync::clean(&r.result_note));
                }
                let start = matches!(r.kind.as_str(), "start" | "duty-start");
                let what = if r.kind == "duty-start" && r.nothing_started() {
                    "Nothing was started. Fix what is described above, then press Start on it again under Scheduled at the top. This leaves your list once a worker runs on the task or the task is closed."
                } else if start && r.nothing_started() {
                    "Nothing was started. Fix what is described above, then press Start on the task again. This leaves your list once a worker runs on the task or the task is closed."
                } else if start {
                    "MUTHUR does not know whether a worker started, so it does not start one again. Look at the task: when no worker runs on it, Clear takes this off your list and you can start it again. It leaves by itself once a worker runs or the task is closed."
                } else {
                    "Clear takes this off your list. It repeats nothing, and the history keeps the note. A question it was meant for is still open when it shows in this list: answer it again there."
                };
                para(ui, p, "What you can do", what);
                self.open_error(ui, p, &format!("action:{}", r.id));
            }
            What::Due(d) => {
                let today = jiff::Zoned::now().strftime("%Y-%m-%d").to_string();
                let mut chips = vec![(crate::due::due_text(d, &today), if d.overdue { Tone::Warn } else { Tone::Plain })];
                if let Some(m) = crate::due::missed_text(d) {
                    chips.push((m, Tone::Warn));
                }
                head(ui, p, "Recurring duty", &format!("Run \u{201c}{}\u{201d} now?", d.title), &chips);
                para(ui, p, "What happens", "Start authorizes today's execution on the existing task. Skip records the date (and missed days) without running it.");
                if let Some(err) = self.due_errors.get(&crate::due::key_of(d)) {
                    error(ui, p, err);
                }
            }
            What::Permission(r) => {
                let pm = &r.permit;
                let subject = self.snap.as_ref().and_then(|s| s.inbox.tasks.iter().find(|t| t.project == pm.project && t.id == pm.task)).map_or(pm.task.clone(), |t| t.title.clone());
                let title = if pm.allowed() {
                    "Allowed once: the worker may run this command"
                } else if pm.prompt {
                    "The worker asks for your permission"
                } else {
                    "Let the worker run this command once?"
                };
                head(ui, p, &subject, title, &[(pm.tool.clone(), Tone::Plain), (format!("{} at {}", if pm.prompt { "Asked" } else { "Refused" }, clock(&pm.asked_at)), Tone::Plain)]);
                para(ui, p, if ["Bash", "PowerShell"].contains(&pm.tool.as_str()) { "The command" } else { "What it wants to do" }, &pm.text);
                if !pm.prompt {
                    para(ui, p, &format!("Why {}\u{2019}s safety check refused it", r.cli), if pm.reason.is_empty() { "No reason was given." } else { &pm.reason });
                } else if !pm.reason.is_empty() {
                    para(ui, p, "What the worker says it is for", &pm.reason);
                }
                if !pm.cwd.is_empty() {
                    para(ui, p, "Folder", &pm.cwd);
                }
                if pm.allowed() {
                    let told = if pm.told {
                        "The worker was told to run it again.".to_string()
                    } else if pm.note.is_empty() {
                        "The worker has not been told yet. The command is let through when the worker runs it again.".to_string()
                    } else {
                        format!("The worker could not be told: {} The command is let through when the worker runs it again.", pm.note)
                    };
                    para(ui, p, "Now", &format!("Allowed once until {}. {told} This leaves the list when the command ran.", clock(&pm.expires_at)));
                } else if pm.prompt {
                    para(
                        ui,
                        p,
                        "What happens",
                        "The worker waits for you. Your answer is for this one call; the next one asks again. You can also answer in the worker\u{2019}s own terminal. MUTHUR cannot answer for you.",
                    );
                } else if pm.allowable {
                    para(ui, p, "What Allow once does", &format!("It lets exactly this command through one time, within {} minutes, and tells the worker to run it again. The safety check is not asked again for that one call. A command that differs in one character is refused again.\nMUTHUR cannot do this for you: only your click here, or your yes in the worker\u{2019}s own terminal, counts.", mu_core::permit::ALLOW_MINS));
                } else {
                    para(ui, p, "What you can do", "This call cannot be allowed from here: only a shell command can. Only your yes in the worker\u{2019}s own terminal counts. MUTHUR cannot give it.");
                }
                self.open_error(ui, p, &format!("permit:{}", pm.id));
            }
            What::Sending { item, answer, sent } => {
                head(ui, p, &e.repo, &item.title, &[]);
                steps(ui, p, &progress_steps(0, &[if *sent { "recorded" } else { "sending" }, "", ""]));
                para(ui, p, "Your answer", answer);
                para(ui, p, "Now", if *sent { "Recorded. It shows its progress here after the next refresh." } else { "Sending it to MUTHUR\u{2026}" });
            }
            What::Action(r) | What::Over(r) => {
                let over = matches!(e.what, What::Over(_));
                let (i, _) = stage(r);
                head(ui, p, &format!("{} · {}", e.reference, r.id), &board::action_title(r), &[]);
                let mut meta = ["", "", ""];
                meta[i] = "now";
                if !over {
                    steps(ui, p, &progress_steps(i, &meta));
                }
                para_from(
                    ui,
                    p,
                    board::answered_in(r),
                    &answer_head(r),
                    if r.unanswered() { "None. It was withdrawn before you answered.".into() } else { capital(&board::answer_text(&r.response)) }.as_str(),
                );
                if !over {
                    para(ui, p, "Now", &now_text(r));
                } else if !r.result_note.is_empty() {
                    para(ui, p, "How it ended", &crate::sync::clean(&r.result_note));
                }
                self.open_error(ui, p, &format!("action:{}", r.id));
            }
            What::Done(d) => {
                head(ui, p, &format!("Finished {}", short_day(&d.closed_at)), &d.title, &[]);
                if !d.message.trim().is_empty() {
                    para(ui, p, "What the worker did", d.message.trim());
                }
                self.files(ui, p, &d.project, &d.id, act);
                para(ui, p, "What to check", "Look over this result. Accept it or send it back with a note. Recurring tasks stay open.");
                let progress: Vec<Request> = self.snap.iter().flat_map(|s| s.inbox.done_actions(d)).cloned().collect();
                for r in &progress {
                    para(ui, p, &format!("{} · {}", r.id, r.phase.label()), &board::answer_text(&r.response));
                }
                let can_send = !self.read_only() && !self.queue_busy.contains(&d.key) && !self.dismissed.contains(&d.key);
                if let Some(text) = self.sendback.get_mut(&d.id) {
                    let (_, enter) =
                        text_box(ui, Id::unique(("pv-text", &d.key)), text, 3, "What should change? MUTHUR sends this result back with the note. Enter sends it, Shift+Enter starts a new line.");
                    let text = text.trim().to_string();
                    if enter && can_send && !text.is_empty() {
                        *act = Some(Act::Rework(d.clone(), text));
                    }
                }
                if let Some(err) = self.open_errors.get(&format!("verify:{}", d.id)) {
                    error(ui, p, err);
                }
            }
            What::Task(t) => {
                let tk = (t.project.clone(), t.id.clone());
                let live = self.live.lock().ok().and_then(|l| l.get(&tk).cloned());
                let total = live.as_ref().map_or(0, |l| l.total);
                let rate = live.as_ref().map_or(0.0, |l| l.rate());
                let unknown = live.as_ref().is_some_and(|l| l.unknown);
                let mut chips = vec![(if unknown { "Token count not available".into() } else { format!("{} tokens", crate::live::fmt_k(total as f64)) }, Tone::Plain)];
                if !unknown {
                    chips.push((if rate > 0.0 { format!("+{} a minute", crate::live::fmt_k(rate)) } else { "No tokens in the last few seconds".into() }, Tone::Plain));
                }
                if !e.detail.is_empty() {
                    chips.insert(0, (e.detail.clone(), Tone::Plain));
                }
                chips.insert(0, (e.tag.clone(), Tone::Plain));
                head(ui, p, &e.repo, &t.title, &chips);
                let doing = extras::human_note(&t.last_note).unwrap_or_else(|| "No note yet.".into());
                para(ui, p, "Last note", &doing);
                if let Some(w) = self.extras.waiting.get(&tk) {
                    let what = if w.is_empty() { "a permission".to_string() } else { w.clone() };
                    para(ui, p, "Waiting", &format!("The worker waits for {what}. MUTHUR sees it and tells you, but cannot answer it: only your answer in the worker\u{2019}s own terminal counts."));
                }
                for r in self.row_actions(t) {
                    para(ui, p, &format!("{} · {}", r.id, r.phase.label()), &board::answer_text(&r.response));
                }
                self.files(ui, p, &t.project, &t.id, act);
            }
        }
    }

    fn item_body(&mut self, ui: &mut Ui, p: &Pal, it: &Item, act: &mut Option<Act>) {
        let subject = it.group.as_ref().map(|(_, t)| t.clone()).filter(|t| !t.is_empty() && *t != it.title).unwrap_or_else(|| it.project.clone());
        let key = board::card_key(it);
        match it.kind {
            Kind::Question | Kind::Approval => {
                // the recommended answer is marked on its row below: every answer shows once
                head(ui, p, &subject, &it.title, &[]);
                // the file itself is listed below, which says more than its digest
                let listed = it.files.iter().any(|f| f.content);
                let context: Vec<&str> = it.context.lines().filter(|l| !(listed && l.starts_with("digest: "))).collect();
                let context = context.join("\n");
                if !context.trim().is_empty() {
                    para(ui, p, "What happened", context.trim());
                }
                if !it.files.is_empty() {
                    let k = format!("asked:{key}");
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 4.0;
                        ui.label(semi("Files to look at").size(SMALL).color(p.text));
                        if let Some(a) = extras::asked_panel(ui, p, &it.files, self.open_errors.get(&k)) {
                            *act = Some(Act::Files(k, a));
                        }
                    });
                }
                self.answer_block(ui, p, it, &key, act);
            }
            Kind::PrReview => {
                let spec = it.pr.clone().unwrap_or_default();
                let n = spec.rsplit_once('#').map_or(spec.as_str(), |(_, n)| n).to_string();
                let rv = match self.reviews.get(&spec) {
                    Some(Load::Ready(rv)) => Some(rv.clone()),
                    _ => None,
                };
                let ask = match (&rv, &it.replaces) {
                    (Some(rv), Some(_)) => format!("Merge #{n} at its new head {}?", sha7(&rv.head_sha)),
                    (Some(rv), None) => format!("Merge #{n} at {}?", sha7(&rv.head_sha)),
                    (None, _) => format!("Merge #{n}?"),
                };
                let chips = rv.as_deref().map(review::chips).unwrap_or_default();
                let title = rv.as_ref().map_or(subject.clone(), |rv| if rv.title.is_empty() { subject.clone() } else { format!("{subject} \u{b7} {}", rv.title) });
                head(ui, p, &title, &ask, &chips);
                // an old version, or one that cannot be approved any more: said first, where reading starts
                if let Some(text) = self.outdated(&spec) {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(text).size(BODY).color(p.warn));
                        if text_button(ui, p, "Show the new version", true).clicked() {
                            *act = Some(Act::Reload(spec.clone()));
                        }
                    });
                } else if let Some(why) = rv.as_ref().and_then(|rv| rv.not_approvable().map(String::from).or_else(|| review::failed_checks(rv, host_name(&spec)))) {
                    ui.add(egui::Label::new(RichText::new(why).size(BODY).color(p.warn)).wrap());
                }
                if let Some((id, old)) = &it.replaces {
                    let new = rv.as_ref().map_or("\u{2026}".to_string(), |rv| sha7(&rv.head_sha).to_string());
                    steps(
                        ui,
                        p,
                        &[("You approved".into(), sha7(old).into(), 'n'), ("Asked again".into(), id.clone(), 'w'), ("Current head".into(), new, 'n'), ("Your call".into(), "now".into(), 'a')],
                    );
                    let why = format!("Your approval was for {}. MUTHUR only merges the exact head you approved, so the new head needs your approval.", sha7(old));
                    para(ui, p, "Why MUTHUR asks again", &why);
                }
                if let Some(s) = self.worker_summary(&it.project, it.task.as_deref()) {
                    para(ui, p, "What the worker says", &s);
                }
                match self.reviews.get(&spec) {
                    Some(Load::Ready(rv)) => {
                        let rv = rv.clone();
                        if !rv.body.trim().is_empty() {
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 4.0;
                                ui.label(semi("Description").size(SMALL).color(p.text));
                                // rendered as a Markdown file is; a long one shows its start until asked for
                                let more = format!("body:{key}");
                                let all = self.expanded.contains(&more);
                                let (web, cut) = self.desc.show(ui, p, rv.body.trim(), egui::util::hash(&key), (!all).then_some(DESC_HEIGHT));
                                if let Some(url) = web {
                                    *act = Some(Act::Open(url));
                                }
                                if (cut || all) && crate::theme::link(ui, if all { "Show less" } else { "Show more" }, p.weak).clicked() {
                                    crate::theme::toggle(&mut self.expanded, &more);
                                }
                            });
                        }
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 4.0;
                            review::files_ui(ui, p, &key, &rv, &mut self.expanded);
                        });
                    }
                    Some(Load::Failed(err)) => {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new(format!("Could not load the PR from {}: {err}", host_name(&spec))).size(SMALL).color(p.danger));
                            if text_button(ui, p, "Retry", true).clicked() {
                                *act = Some(Act::Reload(spec.clone()));
                            }
                        });
                    }
                    _ => {
                        ui.horizontal(|ui| {
                            crate::theme::spinner(ui, p, 0.0);
                            ui.label(RichText::new(format!("Loading the PR from {}\u{2026}", host_name(&spec))).size(SMALL).color(p.weak));
                        });
                    }
                }
            }
        }
        if it.kind == Kind::PrReview {
            let can_send = self.can_send_changes(it);
            let d = self.drafts.entry(key.clone()).or_default();
            if d.open || !d.text.is_empty() {
                let (r, enter) = text_box(ui, Id::unique(("pv-text", &key)), &mut d.text, 3, "What should change? Enter sends it, Shift+Enter starts a new line.");
                if std::mem::take(&mut d.focus) {
                    r.request_focus();
                }
                let text = d.text.trim().to_string();
                if enter && can_send && !text.is_empty() {
                    *act = Some(Act::Answer(it.clone(), Action::Reject(Some(text.clone())), format!("changes: {text}")));
                }
            }
            if let Some(err) = self.errors.get(&key) {
                error(ui, p, &err.text(it));
            }
        }
    }

    /// May the user's change request for this PR be sent now? Not for an old version, and not before the PR has loaded.
    fn can_send_changes(&self, it: &Item) -> bool {
        let spec = it.pr.as_deref().unwrap_or_default();
        let key = board::card_key(it);
        it.task.is_some() && matches!(self.reviews.get(spec), Some(Load::Ready(_))) && self.outdated(spec).is_none() && !self.local.contains_key(&key) && self.error.is_none()
    }

    /// How a question or an approval is answered: every ready-made answer once, each a row that sends it with one click
    /// (the recommended one first, black and marked), then one text field with one Send for the user's own words
    /// (`Action::Comment`). They answer the request too, and never approve anything: MUTHUR acts on them or asks a new one. Text in the field goes along with a clicked answer as its note; Approve takes no note, so it waits.
    fn answer_block(&mut self, ui: &mut Ui, p: &Pal, it: &Item, key: &str, act: &mut Option<Act>) {
        let busy = self.local.contains_key(key);
        let ok = !busy && !self.read_only();
        // The core refuses it too: nobody approves content they cannot see
        let seen = !it.files.iter().any(|f| f.content && f.state == mu_core::ask::files::State::Lost);
        let d = self.drafts.entry(key.to_string()).or_default();
        let text = d.text.trim().to_string();
        let note = (!text.is_empty()).then(|| text.clone());
        let choices = choices(it);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 8.0;
            ui.label(semi("Your answer").size(SMALL).color(p.text));
            for (i, c) in choices.iter().enumerate() {
                // an approval is exact: it takes no note, so text in the field has to be sent or cleared first
                let off = matches!(c.action, Action::Approve { .. }) && (!seen || note.is_some());
                let r = answer_row(ui, p, &c.label, if c.recommended { "Recommended" } else { "" }, i == 0, ok && !off);
                let r = if matches!(c.action, Action::Approve { .. }) && note.is_some() { r.on_disabled_hover_text("An approval takes no note. Send your text, or clear it to approve.") } else { r };
                if r.clicked() {
                    *act = Some(Act::Answer(it.clone(), c.action.with_note(note.clone()), if text.is_empty() { c.label.clone() } else { format!("{}: {text}", c.label) }));
                }
            }
            let hint = if choices.is_empty() { "Write your answer" } else { "Or write your own answer" };
            let (r, enter) = text_box(ui, Id::unique(("pv-text", key)), &mut d.text, 2, hint);
            if std::mem::take(&mut d.focus) {
                r.request_focus();
            }
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 12.0;
                let send = big_button(ui, p, "Send", choices.is_empty(), ok && note.is_some()).on_hover_text("Sends your text to MUTHUR (Enter)");
                if (send.clicked() || enter && ok) && note.is_some() {
                    *act = Some(Act::Answer(it.clone(), Action::Comment(text.clone()), text.clone()));
                }
                if busy {
                    crate::theme::spinner(ui, p, 0.0);
                }
                ui.add(egui::Label::new(RichText::new(send_hint(it.kind, note.is_some(), !choices.is_empty())).size(SMALL).color(p.weak)).wrap());
            });
        });
        if let Some(err) = self.errors.get(key) {
            error(ui, p, &err.text(it));
        }
    }

    // ---------- footer ----------

    fn footer(&mut self, ui: &mut Ui, p: &Pal, e: &Entry, n: usize, act: &mut Option<Act>) {
        let offline = self.read_only();
        match &e.what {
            What::Item(it) => {
                let key = board::card_key(it);
                let busy = self.local.contains_key(&key);
                let (text, open) = self.drafts.get(&key).map(|d| (d.text.trim().to_string(), d.open)).unwrap_or_default();
                let note = (!text.is_empty()).then(|| text.clone());
                let ok = !busy && !offline;
                match it.kind {
                    // answered in the body (`answer_block`), which also shows that it is being sent
                    Kind::Question | Kind::Approval => return,
                    Kind::PrReview => {
                        let spec = it.pr.clone().unwrap_or_default();
                        let rv = match self.reviews.get(&spec) {
                            Some(Load::Ready(rv)) => Some(rv.clone()),
                            _ => None,
                        };
                        let label = rv.as_ref().map_or("Approve merge".to_string(), |rv| format!("Approve merge at {}", sha7(&rv.head_sha)));
                        // an old version is not approved and not sent back: the footer offers the new one instead
                        let outdated = self.outdated(&spec).is_some();
                        let why_not = rv.as_ref().and_then(|rv| rv.not_approvable());
                        if outdated {
                            if big_button(ui, p, "Show the new version", true, true).on_hover_text("The pull request changed while you were reading. This loads it as it is now.").clicked() {
                                *act = Some(Act::Reload(spec.clone()));
                            }
                        } else if big_button(ui, p, &label, true, ok && rv.is_some() && why_not.is_none())
                            .on_hover_text("Approves exactly the head and destination shown here")
                            .on_disabled_hover_text(why_not.unwrap_or("Not available yet"))
                            .clicked()
                        {
                            *act = Some(Act::ApprovePr(it.clone()));
                        }
                        if it.task.is_some() && rv.is_some() && !outdated {
                            if open && !text.is_empty() {
                                if big_button(ui, p, "Send changes", false, ok).clicked() {
                                    *act = Some(Act::Answer(it.clone(), Action::Reject(note.clone()), format!("changes: {text}")));
                                }
                            } else if big_button(ui, p, "Request changes", false, ok).clicked() {
                                *act = Some(Act::ToggleNote(key.clone()));
                            }
                        }
                        if let Some(rv) = &rv {
                            if !rv.url.is_empty() && provider_button(ui, p, e.by, &format!("Open on {}", host_name(it.pr.as_deref().unwrap_or_default()))).clicked() {
                                *act = Some(Act::Open(rv.url.clone()));
                            }
                        }
                    }
                }
                if busy {
                    crate::theme::spinner(ui, p, 0.0);
                }
            }
            What::Blocked(r) | What::Action(r) | What::Over(r) => {
                let key = format!("action:{}", r.id);
                let busy = self.queue_busy.contains(&key);
                let active = self.snap.as_ref().is_some_and(|s| s.inbox.actions.iter().any(|a| a.id == r.id));
                if !matches!(e.what, What::Over(_)) && active && r.clearable() && big_button(ui, p, "Clear", matches!(e.what, What::Blocked(_)), !busy && !offline).clicked() {
                    *act = Some(Act::Clear(Request::clone(r)));
                }
                if busy {
                    crate::theme::spinner(ui, p, 0.0);
                }
            }
            What::Due(d) => {
                let key = crate::due::key_of(d);
                let busy = self.due_busy.contains_key(&key);
                let ok = !busy && !offline;
                if big_button(ui, p, "Start", true, ok).clicked() {
                    *act = Some(Act::Due(d.clone(), crate::due::DueOp::Start));
                }
                if self.due_confirm.contains(&key) {
                    if big_button(ui, p, &crate::due::confirm_text(d), false, ok).clicked() {
                        *act = Some(Act::Due(d.clone(), crate::due::DueOp::Skip));
                    }
                } else if big_button(ui, p, "Skip", false, ok).clicked() {
                    *act = Some(if d.missed.is_empty() { Act::Due(d.clone(), crate::due::DueOp::Skip) } else { Act::AskSkip(key) });
                }
                if busy {
                    crate::theme::spinner(ui, p, 0.0);
                }
            }
            What::Done(d) => {
                let busy = self.queue_busy.contains(&d.key) || self.dismissed.contains(&d.key);
                let ok = !busy && !offline;
                match self.sendback.get(&d.id) {
                    Some(text) => {
                        let text = text.trim().to_string();
                        if big_button(ui, p, "Send back", true, ok && !text.is_empty()).clicked() {
                            *act = Some(Act::Rework(d.clone(), text));
                        }
                        if big_button(ui, p, "Cancel", false, true).clicked() {
                            *act = Some(Act::ToggleNote(format!("verify:{}", d.id)));
                        }
                    }
                    None if self.close_all_ask && n > 1 => {
                        ui.label(RichText::new(close_all_question(n)).size(SMALL).color(p.warn));
                        if big_button(ui, p, &format!("Close all {n}"), true, ok).clicked() {
                            *act = Some(Act::CloseAll);
                        }
                        if big_button(ui, p, "Cancel", false, true).clicked() {
                            *act = Some(Act::AskCloseAll(false));
                        }
                    }
                    None => {
                        if big_button(ui, p, "Accept delivery", true, ok).on_hover_text("It is right: take it off this list").clicked() {
                            *act = Some(Act::CloseDone(d.clone()));
                        }
                        if big_button(ui, p, "Send back with a note", false, ok).on_hover_text("MUTHUR sends the result back to work").clicked() {
                            *act = Some(Act::ToggleNote(format!("verify:{}", d.id)));
                        }
                        if n > 1 && text_button(ui, p, &format!("Close all {n}"), ok).on_hover_text("Accept every delivery in To verify. Asks first.").clicked() {
                            *act = Some(Act::AskCloseAll(true));
                        }
                    }
                }
            }
            What::Permission(r) => {
                let key = format!("permit:{}", r.permit.id);
                let busy = self.queue_busy.contains(&key);
                let ok = !busy && !offline && !self.permit_sent.contains_key(&key);
                if let Some(allow) = permission_buttons(ui, p, r, ok) {
                    *act = Some(Act::Permit(r.clone(), allow));
                }
                if busy {
                    crate::theme::spinner(ui, p, 0.0);
                }
            }
            What::Sending { .. } | What::Task(_) => {}
        }
    }

    fn files(&mut self, ui: &mut Ui, p: &Pal, project: &str, task: &str, act: &mut Option<Act>) {
        let key = format!("deliv:{project}/{task}");
        let items = self.extras.deliverables.get(&(project.to_string(), task.to_string())).cloned().unwrap_or_default();
        if items.is_empty() {
            return;
        }
        let ws = self.extras.workspaces.get(project).cloned();
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 4.0;
            ui.label(semi("Files").size(SMALL).color(p.text));
            if let Some(a) = extras::deliverables_panel(ui, p, &items, ws.as_ref(), self.open_errors.get(&key)) {
                *act = Some(Act::Files(key, a));
            }
        });
    }

    /// What to tell the user when the host has another version of this PR than the one on screen.
    fn outdated(&self, spec: &str) -> Option<String> {
        self.watch.get(spec).and_then(|w| w.newer.clone())
    }

    fn open_error(&self, ui: &mut Ui, p: &Pal, key: &str) {
        if let Some(e) = self.open_errors.get(key) {
            error(ui, p, e);
        }
    }

    /// The worker's last review-ready note for a PR's task, from the snapshot.
    fn worker_summary(&self, project: &str, task: Option<&str>) -> Option<String> {
        let (s, task) = (self.snap.as_ref()?, task?);
        s.data["projects"][project]["review_ready"].as_array()?.iter().find(|t| t["id"] == task).and_then(|t| t["last_note"].as_str()).map(String::from).filter(|n| !n.trim().is_empty())
    }

    // ---------- doing it ----------

    fn apply(&mut self, ctx: &egui::Context, board: &Board, e: &Entry, a: Act) {
        let list = board.list(e.group);
        // a decision takes the item off its list: show the next open one of the same group
        let decided = |app: &mut App, to_answered: bool| {
            let next = board::successor(list, &e.key);
            match next {
                Some(k) => app.show_next(e.group, k),
                None => app.close_preview(ctx),
            }
            if to_answered {
                app.flash_answered = Some(std::time::Instant::now());
            }
        };
        match a {
            Act::Answer(it, action, said) => {
                let key = board::card_key(&it);
                self.answers.insert(key, said);
                self.send(&it, action);
                decided(self, true);
            }
            Act::ApprovePr(it) => {
                let spec = it.pr.clone().unwrap_or_default();
                // the footer does not offer it for an old version; whatever gets here is still confirmed with the host
                if let (None, Some(Load::Ready(rv))) = (self.outdated(&spec), self.reviews.get(&spec)) {
                    let (head, base, base_sha) = (rv.head_sha.clone(), rv.base.clone(), rv.base_sha.clone());
                    self.answers.insert(board::card_key(&it), format!("approved at {}", sha7(&head)));
                    self.approve_reviewed(&it, head, base, base_sha);
                    decided(self, true);
                }
            }
            Act::Clear(r) => {
                let key = format!("action:{}", r.id);
                self.queue_busy.insert(key.clone());
                self.run_open(key, move || crate::client::submit(crate::client::Clear(r.id, r.revision)).map(|_| ()));
            }
            Act::Permit(r, allow) => {
                let key = format!("permit:{}", r.permit.id);
                self.queue_busy.insert(key.clone());
                let (id, digest, prompt) = (r.permit.id, r.permit.digest, r.permit.prompt);
                self.run_open(key, move || {
                    let v = crate::client::submit(if allow { crate::client::AllowOnce(id, digest) } else { crate::client::Deny(id) })?;
                    let a: mu_core::desktop::Allowed = serde_json::from_value(v).map_err(|e| e.to_string())?;
                    match a.error {
                        Some(e) if prompt => Err(e),
                        Some(e) => Err(format!("Allowed once, but the worker could not be told: {e} The command is let through when the worker runs it again.")),
                        None => Ok(()),
                    }
                });
            }
            Act::Due(d, op) => {
                self.due_act(&d, op);
            }
            Act::AskCloseAll(ask) => self.close_all_ask = ask,
            Act::AskSkip(k) => {
                self.due_confirm.insert(k);
            }
            Act::CloseDone(d) => {
                let all = self.snap.as_ref().map(|s| s.inbox.done.clone()).unwrap_or_default();
                self.dismiss(all, Some(format!("{}/{}", d.project, d.id)));
                decided(self, false);
            }
            Act::CloseAll => {
                let all = self.snap.as_ref().map(|s| s.inbox.done.clone()).unwrap_or_default();
                self.dismiss(all, None);
                self.close_preview(ctx);
            }
            Act::Rework(d, text) => {
                self.send_back(d, text);
                decided(self, true);
            }
            Act::ToggleNote(key) => {
                if let Some(id) = key.strip_prefix("verify:") {
                    if self.sendback.remove(id).is_none() {
                        self.sendback.insert(id.to_string(), String::new());
                    }
                } else {
                    let d = self.drafts.entry(key).or_default();
                    d.open = !d.open;
                    d.focus = d.open;
                }
            }
            Act::Reload(spec) => {
                self.reload_review(&spec);
            }
            Act::Open(url) => ctx.open_url(egui::OpenUrl::new_tab(url)),
            Act::Files(key, extras::DAct::Read(d)) => self.open_reader(d, key, e.reference.clone(), e.group),
            Act::Files(key, a) => self.deliverable_act(key, a),
            Act::Select(Some(k)) => self.open_preview(e.group, k, None),
            Act::Select(None) | Act::Close => self.close_preview(ctx),
        }
    }
}

// ---------- pieces ----------

/// The window's last button: on to the next row, or close when there is none.
pub(crate) fn next_label(next: Option<&str>) -> String {
    next.map_or_else(|| "Close".to_string(), |r| format!("Next: {r}"))
}

/// The header's cross, drawn by hand with a stable id so the window can give it the keyboard when it opens.
pub(crate) fn close_button(ui: &mut Ui, p: &Pal) -> bool {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(30.0), egui::Sense::hover());
    let close = ui.interact(rect, Id::unique("preview-close"), egui::Sense::click()).on_hover_text("Close (Esc)");
    if close.hovered() {
        ui.painter().rect_filled(rect, 3.0, p.hover);
    }
    // on the centre line of the header's letters, like the text beside it
    let (c, h) = (rect.center() + Vec2::new(0.0, crate::theme::optical_drop(ui, &egui::FontId::proportional(SMALL))), 4.5);
    let s = Stroke::new(1.3, p.weak);
    ui.painter().line_segment([c - Vec2::splat(h), c + Vec2::splat(h)], s);
    ui.painter().line_segment([c + Vec2::new(h, -h), c + Vec2::new(-h, h)], s);
    if close.has_focus() && crate::theme::kb_focus(ui.ctx()) {
        ui.painter().rect_stroke(rect, 3.0, Stroke::new(2.0, p.accent), egui::StrokeKind::Inside);
    }
    close.clicked()
}

/// One ready-made answer of a question or approval.
pub(crate) struct Choice {
    pub label: String,
    pub recommended: bool,
    /// What a click sends, without the note.
    pub action: Action,
}

trait WithNote {
    fn with_note(&self, note: Option<String>) -> Action;
}
impl WithNote for Action {
    /// The same answer with the text of the field as its note. An approval takes none (`answer_block` never offers it with one).
    fn with_note(&self, note: Option<String>) -> Action {
        match self {
            Action::Answer { choice, .. } => Action::Answer { choice: choice.clone(), text: note },
            Action::Reject(_) => Action::Reject(note),
            a => a.clone(),
        }
    }
}

/// The ready-made answers of `it`, each once, the recommended one first: a question's options, or Approve and Reject.
/// None for a question that only takes text.
pub(crate) fn choices(it: &Item) -> Vec<Choice> {
    match it.kind {
        Kind::Question => {
            let mut c: Vec<Choice> = it
                .options
                .iter()
                .map(|(k, l)| Choice {
                    label: if l.trim().is_empty() { k.clone() } else { l.clone() },
                    recommended: it.recommended.as_deref() == Some(k.as_str()),
                    action: Action::Answer { choice: Some(k.clone()), text: None },
                })
                .collect();
            c.sort_by_key(|c| !c.recommended);
            c
        }
        Kind::Approval => {
            vec![Choice { label: "Approve".into(), recommended: false, action: Action::Approve { sha: None } }, Choice { label: "Reject".into(), recommended: false, action: Action::Reject(None) }]
        }
        Kind::PrReview => vec![],
    }
}

/// The line beside Send.
fn send_hint(kind: Kind, has_text: bool, has_choices: bool) -> &'static str {
    match (kind, has_text, has_choices) {
        (Kind::Approval, true, _) => "Your text never approves. Enter sends it alone; Reject sends it as the reason.",
        (_, true, true) => "Enter sends your text alone. A click on an answer above sends it as a note with that answer.",
        _ => "MUTHUR acts on your text or asks you again. Enter sends.",
    }
}

/// A text field that sends on Enter: (the field, whether a lone Enter was pressed in it). Shift+Enter starts a new line.
pub(crate) fn text_box(ui: &mut Ui, id: Id, text: &mut String, rows: usize, hint: &str) -> (egui::Response, bool) {
    let lone = |m: &egui::Modifiers| !m.shift && !m.ctrl && !m.alt && !m.command;
    let enter = ui.memory(|m| m.has_focus(id))
        && ui.input_mut(|i| {
            let n = i.events.len();
            // taken away before the field sees it, or it would also start a new line
            i.events.retain(|e| !matches!(e, egui::Event::Key { key: egui::Key::Enter, pressed: true, modifiers, .. } if lone(modifiers)));
            i.events.len() != n
        });
    (ui.add(egui::TextEdit::multiline(text).id(id).desired_rows(rows).desired_width(f32::INFINITY).hint_text(hint)).on_hover_text("Enter sends, Shift+Enter starts a new line"), enter)
}

/// A ready-made answer as a row over the full width: its text wraps, `mark` ("Recommended") stands at its right end,
/// `primary` is the black one. One click (or Enter on it) sends it.
fn answer_row(ui: &mut Ui, p: &Pal, label: &str, mark: &str, primary: bool, enabled: bool) -> egui::Response {
    let (fill, fg) = match (primary, enabled) {
        (true, true) => (p.accent, p.on_accent),
        (true, false) => (mix(p.accent, p.bg, 0.55), p.on_accent),
        (false, true) => (p.card, p.text),
        (false, false) => (p.card, p.weak),
    };
    let (w, pad) = (ui.available_width(), Vec2::new(14.0, 8.0));
    let mark_font = egui::FontId::proportional(SMALL);
    let mark_w = if mark.is_empty() { 0.0 } else { crate::theme::text_w(ui, mark, SMALL, false) + 16.0 };
    let font = egui::FontId::new(BODY, if primary { crate::theme::semibold_family() } else { egui::FontFamily::Proportional });
    let galley = ui.fonts_mut(|f| f.layout(label.to_string(), font, fg, (w - 2.0 * pad.x - mark_w).max(40.0)));
    let size = Vec2::new(w, (galley.size().y + 2.0 * pad.y).max(crate::theme::BIG_BTN_H));
    let (rect, r) = ui.allocate_exact_size(size, if enabled { egui::Sense::click() } else { egui::Sense::hover() });
    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, label));
    if ui.is_rect_visible(rect) {
        let fill = if enabled && r.hovered() { mix(fill, if primary { p.card } else { p.text }, 0.08) } else { fill };
        ui.painter().rect(rect, 3.0, fill, Stroke::new(1.0, if primary { fill } else { mix(p.stroke, p.text, 0.12) }), egui::StrokeKind::Inside);
        let h = galley.size().y;
        ui.painter().galley(Pos2::new(rect.left() + pad.x, rect.center().y - h / 2.0), galley, fg);
        if !mark.is_empty() {
            ui.painter().text(Pos2::new(rect.right() - pad.x, rect.center().y), egui::Align2::RIGHT_CENTER, mark, mark_font, if primary { mix(fg, fill, 0.25) } else { p.weak });
        }
        if r.has_focus() && crate::theme::kb_focus(ui.ctx()) {
            ui.painter().rect_stroke(rect.expand(2.0), 4.0, Stroke::new(2.0, p.accent), egui::StrokeKind::Outside);
        }
    }
    if enabled {
        r.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        r
    }
}

/// The subject (grey), the question or title (21 px semibold) and the chips.
pub(crate) fn head(ui: &mut Ui, p: &Pal, subject: &str, title: &str, chips: &[(String, Tone)]) {
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 6.0;
        ui.label(RichText::new(subject).size(SMALL).color(p.weak));
        ui.label(semi(title).size(PREVIEW_TITLE).color(p.text));
        if !chips.is_empty() {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);
                for (t, tone) in chips {
                    let (fg, bg) = match tone {
                        Tone::Ok => (p.ok, p.ok_soft),
                        Tone::Warn => (p.warn, p.warn_soft),
                        Tone::Plain => (p.body, p.subtle),
                    };
                    chip(ui, t, fg, bg);
                }
            });
        }
    });
}

/// A short titled paragraph.
pub(crate) fn para(ui: &mut Ui, p: &Pal, title: &str, text: &str) {
    para_from(ui, p, None, title, text);
}

/// The same with the icon of the provider the text came from.
fn para_from(ui: &mut Ui, p: &Pal, provider: Option<&str>, title: &str, text: &str) {
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 4.0;
        icons::line(ui, SMALL, 6.0, |ui| {
            icons::show(ui, p, provider, icons::NORMAL, "");
            ui.label(semi(title).size(SMALL).color(p.text));
        });
        ui.add(egui::Label::new(RichText::new(text).size(BODY).color(p.body)).wrap());
    });
}

pub(crate) fn error(ui: &mut Ui, p: &Pal, text: &str) {
    ui.label(RichText::new(text).size(SMALL).color(p.danger));
}

/// The 4-step history: a 2 px rule on top of each step (grey past, orange problem, black now, light grey not reached).
fn steps(ui: &mut Ui, p: &Pal, steps: &[Step]) {
    let w = ui.available_width();
    let gap = 8.0;
    let n = steps.len().max(1) as f32;
    let col = (w - gap * (n - 1.0)) / n;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, 44.0), egui::Sense::hover());
    for (i, (title, meta, class)) in steps.iter().enumerate() {
        let x = rect.left() + i as f32 * (col + gap);
        let color = match class {
            'w' => p.warn,
            'a' => p.accent,
            'z' => p.track,
            _ => p.neutral,
        };
        ui.painter().rect_filled(Rect::from_min_size(Pos2::new(x, rect.top()), Vec2::new(col, 2.0)), 0.0, color);
        let tc = if *class == 'z' { p.weak } else { p.text };
        let clip = Rect::from_min_size(Pos2::new(x, rect.top()), Vec2::new(col, 44.0));
        let painter = ui.painter().with_clip_rect(clip);
        painter.text(Pos2::new(x, rect.top() + 10.0), egui::Align2::LEFT_TOP, title, egui::FontId::proportional(SMALL), tc);
        painter.text(Pos2::new(x, rect.top() + 27.0), egui::Align2::LEFT_TOP, meta, egui::FontId::monospace(11.5), p.weak);
    }
}

/// Sent -> With MUTHUR -> Done, with `at` the current stage.
fn progress_steps(at: usize, meta: &[&str; 3]) -> Vec<Step> {
    STAGES
        .iter()
        .enumerate()
        .map(|(i, s)| {
            (
                s.to_string(),
                meta[i].to_string(),
                if i < at {
                    'n'
                } else if i == at {
                    'a'
                } else {
                    'z'
                },
            )
        })
        .collect()
}

/// The heading over an answer: it says so when the user did not click it.
fn answer_head(r: &Request) -> String {
    match r.answered_elsewhere() {
        Some(_) if r.from_chat() => "Your answer, recorded by MUTHUR from the chat".into(),
        Some(place) => format!("Your answer, {place}"),
        None => "Your answer".into(),
    }
}

/// What an answer's action is doing now, in a sentence.
fn now_text(r: &Request) -> String {
    let mut s = match r.phase {
        Phase::Sending | Phase::Awaiting => return "Sending\u{2026}".into(),
        Phase::Open if r.waits_for_slot() => "Every worker slot of the project is busy. It starts by itself when one is free.".to_string(),
        Phase::Open if r.is_merge() => "Approved. The worker merges exactly this version.".into(),
        Phase::Open if r.mu_notified_at.is_empty() => "Recorded. MUTHUR reads it at its next turn.".into(),
        Phase::Open => "With MUTHUR or the worker. It is done when its question or task is closed. Clear dismisses the active action.".into(),
        Phase::Done => "Done. Answers stay here until their task is accepted.".into(),
        Phase::Failed => "Failed.".into(),
        Phase::Withdrawn => "Withdrawn.".into(),
    };
    if !r.result_note.is_empty() {
        s = format!("{s}\n{}", crate::sync::clean(&r.result_note));
    }
    s
}

/// "2026-12-21T10:05:00Z" -> "11:05" on this computer's clock; the text itself when it is no time.
pub(crate) fn clock(iso: &str) -> String {
    iso.parse::<jiff::Timestamp>().map_or_else(|_| iso.to_string(), |t| t.to_zoned(jiff::tz::TimeZone::system()).strftime("%H:%M").to_string())
}

pub(crate) fn capital(s: &str) -> String {
    let mut c = s.chars();
    c.next().map_or_else(String::new, |f| f.to_uppercase().collect::<String>() + c.as_str())
}

/// "2026-12-21T10:00:00Z" -> "21 Dec".
pub(crate) fn short_day(iso: &str) -> String {
    const M: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let (m, d) = (iso.get(5..7).and_then(|m| m.parse::<usize>().ok()), iso.get(8..10).and_then(|d| d.parse::<u32>().ok()));
    match (m.and_then(|m| M.get(m.wrapping_sub(1))), d) {
        (Some(m), Some(d)) => format!("{d} {m}"),
        _ => String::new(),
    }
}

/// The buttons of a permission: Some(true) for "Allow once", Some(false) for "Deny" (a refused command: "Dismiss").
/// Neither takes the keyboard by itself, so a key pressed elsewhere (Enter after an answer in the window before) allows nothing.
fn permission_buttons(ui: &mut Ui, p: &Pal, r: &mu_core::desktop::Permission, enabled: bool) -> Option<bool> {
    let pm = &r.permit;
    if !pm.allowed()
        && pm.allowable
        && big_button(ui, p, "Allow once", true, enabled)
            .on_hover_text(if pm.prompt { "The worker goes on with this one call" } else { "Lets exactly this command through one time and tells the worker" })
            .clicked()
    {
        return Some(true);
    }
    if pm.prompt {
        return big_button(ui, p, "Deny", false, enabled).on_hover_text("The worker is told no and goes on without this call").clicked().then_some(false);
    }
    if text_button(ui, p, "Dismiss", enabled).on_hover_text("Takes this off your list. Nothing is allowed, an unused Allow once ends, and the worker is not told.").clicked() {
        return Some(false);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_window_never_covers_the_list_it_came_from() {
        let mid = Rect::from_min_max(Pos2::new(290.0, 40.0), Pos2::new(1150.0, 900.0));
        let left = place(mid, false);
        assert_eq!((left.left(), left.top(), left.width()), (306.0, 56.0, 620.0));
        let right = place(mid, true);
        assert_eq!(right.right(), 1134.0);
        // about 1100 px wide: the middle column is 520 px, the window shrinks to fit
        let narrow = Rect::from_min_max(Pos2::new(290.0, 40.0), Pos2::new(810.0, 700.0));
        assert_eq!(place(narrow, false).width(), 496.0);
        assert!(place(narrow, true).left() >= narrow.left());
    }

    fn asked(kind: Kind, options: &[(&str, &str)], recommended: Option<&str>) -> Item {
        let v = serde_json::json!({"reference": "p-1.1", "kind": kind, "project": "p", "title": "Which one?", "context": "", "options": options, "recommended": recommended,
            "pr": null, "task": null, "head_sha": "", "url": "", "group": null, "files": []});
        serde_json::from_value(v).unwrap()
    }

    /// chief-1sg: every ready-made answer shows once and sends with one click; own text is never one of them.
    #[test]
    fn every_ready_made_answer_is_offered_once_with_the_recommended_one_first() {
        let q = asked(Kind::Question, &[("A", "Only a click counts"), ("B", "A yes in chat also counts"), ("C", "")], Some("B"));
        let c = choices(&q);
        assert_eq!(c.iter().map(|c| (c.label.as_str(), c.recommended)).collect::<Vec<_>>(), [("A yes in chat also counts", true), ("Only a click counts", false), ("C", false)]);
        assert_eq!(c[0].action, Action::Answer { choice: Some("B".into()), text: None });
        // text in the field goes along as the note of a clicked answer or of a rejection, and never turns into an approval
        assert_eq!(c[0].action.with_note(Some("but later".into())), Action::Answer { choice: Some("B".into()), text: Some("but later".into()) });
        let a = choices(&asked(Kind::Approval, &[], None));
        assert_eq!(a.iter().map(|c| c.label.as_str()).collect::<Vec<_>>(), ["Approve", "Reject"]);
        assert_eq!(a[0].action.with_note(Some("only on Friday".into())), Action::Approve { sha: None });
        assert_eq!(a[1].action.with_note(Some("too early".into())), Action::Reject(Some("too early".into())));
        assert!(choices(&asked(Kind::Question, &[], None)).is_empty(), "a question that only takes text");
        assert!(!c.iter().chain(&a).any(|c| matches!(c.action, Action::Comment(_))), "own words are typed, never offered");
    }

    #[test]
    fn a_reply_says_that_mu_is_on_it_until_the_question_changes() {
        assert!(send_hint(Kind::Approval, true, true).starts_with("Your text never approves"));
    }

    #[test]
    fn history_steps_mark_past_now_and_not_reached() {
        let s = progress_steps(1, &["", "now", ""]);
        assert_eq!(s.iter().map(|x| x.2).collect::<String>(), "naz");
        assert_eq!(s[1].0, "With MUTHUR");
        assert_eq!(short_day("2026-12-21T10:00:00Z"), "21 Dec");
        assert_eq!(short_day("?"), "");
        assert_eq!(capital("option A"), "Option A");
    }

    /// chief-ep7: a double click on an answer does not also answer the item the window shows next.
    #[test]
    fn no_decision_counts_right_after_the_window_moved_on_by_itself() {
        use std::time::Duration;
        assert!(settled(None), "an item the user opened takes a click at once");
        assert!(!settled(Some(Duration::ZERO)) && !settled(Some(Duration::from_millis(400))));
        assert!(settled(Some(SETTLE)));
        let q = asked(Kind::Question, &[("A", "Yes")], None);
        for a in [Act::Answer(q.clone(), Action::Approve { sha: None }, String::new()), Act::ApprovePr(q), Act::CloseAll] {
            assert!(a.decides());
        }
        // what only changes the window is never held back: closing it, the next item, a note box, the question of "Close all"
        for a in [Act::Close, Act::Select(None), Act::ToggleNote(String::new()), Act::AskCloseAll(true), Act::AskSkip(String::new())] {
            assert!(!a.decides());
        }
        assert_eq!(close_all_question(3), "Accept all 3 as good, also the ones you have not opened?");
    }

    #[test]
    fn allow_once_is_a_click_and_never_a_key_pressed_elsewhere() {
        let ctx = egui::Context::default();
        let permit = mu_core::permit::Permit { id: "p1".into(), text: "deploy --live".into(), allowable: true, ..Default::default() };
        let r = mu_core::desktop::Permission { cli: "Claude Code".into(), permit };
        let frame = |events: Vec<egui::Event>, r: &mu_core::desktop::Permission, enabled: bool| {
            let mut out = (None, egui::Rect::NOTHING);
            let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::Vec2::new(800.0, 600.0))), events, ..Default::default() };
            let _ = ctx.run_ui(input, |ui| {
                let before = ui.cursor().min;
                out.0 = permission_buttons(ui, &Pal::get(false), r, enabled);
                out.1 = egui::Rect::from_min_size(before + egui::Vec2::new(4.0, 4.0), egui::Vec2::splat(8.0));
            });
            out
        };
        let key = |key| egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: Default::default() };
        let (none, at) = frame(vec![], &r, true);
        assert_eq!(none, None);
        for k in [egui::Key::Enter, egui::Key::Space] {
            assert_eq!(frame(vec![key(k)], &r, true).0, None, "{k:?} with the keyboard elsewhere");
            assert_eq!(frame(vec![], &r, true).0, None);
        }
        let press = |pressed| egui::Event::PointerButton { pos: at.center(), button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
        // while it is sent, and once it is allowed, a click allows nothing
        let _ = frame(vec![egui::Event::PointerMoved(at.center()), press(true)], &r, false);
        assert_eq!(frame(vec![press(false)], &r, false).0, None, "disabled");
        // a press finds the buttons as the frame before drew them
        let _ = frame(vec![], &r, true);
        let _ = frame(vec![press(true)], &r, true);
        assert_eq!(frame(vec![press(false)], &r, true).0, Some(true), "a click allows once");
        let mut allowed = r.clone();
        allowed.permit.expires_at = "2026-12-24T10:00:00Z".into();
        let _ = frame(vec![], &allowed, true);
        let _ = frame(vec![press(true)], &allowed, true);
        assert_eq!(frame(vec![press(false)], &allowed, true).0, Some(false), "only Dismiss is left");
    }
}
