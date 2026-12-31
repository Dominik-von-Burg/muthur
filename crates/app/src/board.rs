//! The four groups of the window and the due duties of the titlebar, built from MUTHUR's projection and what the window did locally. Pure: no egui here.
//!
//! - Needs you: what waits on the user: open questions, approvals and PR reviews (re-approvals after a refused merge or a
//!   new head included), commands of workers that their agent CLI's safety check refused ("Allow once"), and actions that
//!   failed and need a retry or a check. Never a task that waits to be started: that
//!   is in the Queue, with the reason when its start failed. Nor a due duty: it shows only in the titlebar's Scheduled.
//! - Answered: what you decided (Sending, With MUTHUR, Done), newest first. Completed answers stay until
//!   their task is accepted, independently of the active action list. The requests that are over follow in the
//!   same list, the last to end first.
//! - To verify: closed MUTHUR tasks waiting for your check.
//! - Running: the other open MUTHUR tasks, with their worker's tokens, and what is being started right now.
//!
//! A start the user asked for never sits in Needs you while it runs or waits: it is Running (Starting), or in the Queue
//! until a worker slot is free. One whose outcome is unknown comes back, because only the user can check it.
use crate::Local;
use mu_core::done::DoneItem;
use mu_core::inbox::{Item, Kind};
use mu_core::ledger::{Phase, Request};
use mu_core::rec::DueItem;
use mu_core::snapshot::Snapshot;
use mu_core::tasks::MuTask;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Group {
    Need,
    Answered,
    Verify,
    Running,
    /// The due duties of the titlebar's Scheduled: no column section, only the list its previews step through.
    Due,
}

impl Group {
    pub const ALL: [Group; 4] = [Group::Need, Group::Answered, Group::Running, Group::Verify];

    /// The right column's groups open their preview to the left of it, the left column's to the right.
    pub fn right_side(self) -> bool {
        matches!(self, Group::Verify | Group::Running)
    }

    pub fn title(self) -> &'static str {
        match self {
            Group::Need => "Needs you",
            Group::Answered => "Answered",
            Group::Verify => "To verify",
            Group::Running => "Running",
            Group::Due => "Scheduled",
        }
    }
}

/// What a row stands for.
#[derive(Clone, Debug)]
pub enum What {
    /// A question, approval or PR review waiting for an answer.
    Item(Item),
    /// An action that failed or is blocked: retry it, check its result, or clear it once MUTHUR reported on it.
    Blocked(Arc<Request>),
    Due(DueItem),
    /// A worker's call that needs the user's permission: it waits at a prompt, or its agent CLI's safety check refused it
    /// (then it stays until an "Allow once" was used).
    Permission(mu_core::desktop::Permission),
    /// An answer of this window that MUTHUR does not show as an action yet.
    Sending {
        item: Item,
        answer: String,
        sent: bool,
    },
    Action(Arc<Request>),
    /// A request that is over: it continues Answered below the others. Shared with the history read, which can be long:
    /// the board is built anew every frame.
    Over(Arc<Request>),
    Done(DoneItem),
    Task(MuTask),
}

#[derive(Clone, Debug)]
pub struct Entry {
    /// Stable within its group across refreshes (selection, focus).
    pub key: String,
    pub group: Group,
    pub repo: String,
    /// Where its task comes from (`GitHub #117`); empty when all tasks are from one place.
    pub source: String,
    /// The provider that holds its task.
    pub system: Option<&'static str>,
    /// The provider the third line is about: the agent CLI of the worker that runs, the code host of a pull request, or the
    /// request channel the user answered in.
    pub by: Option<&'static str>,
    /// "PR #213", a task ID, an action ID.
    pub reference: String,
    /// The word right of the repo; orange only when `warn`.
    pub tag: String,
    pub warn: bool,
    pub title: String,
    /// The grey third line.
    pub detail: String,
    pub what: What,
}

#[derive(Default, Debug)]
pub struct Board {
    pub need: Vec<Entry>,
    pub answered: Vec<Entry>,
    pub verify: Vec<Entry>,
    pub running: Vec<Entry>,
    /// The duties of the titlebar's Scheduled that are due and not started.
    pub due: Vec<Entry>,
    /// The tasks of the titlebar's Queue: they wait to be started.
    pub queue: Vec<MuTask>,
    /// Some project's tasks could not be read: the sentence that says so. Then no list here is complete, and an empty
    /// one does not mean "nothing".
    pub unknown: Option<String>,
}

impl Board {
    pub fn list(&self, g: Group) -> &[Entry] {
        match g {
            Group::Need => &self.need,
            Group::Answered => &self.answered,
            Group::Verify => &self.verify,
            Group::Running => &self.running,
            Group::Due => &self.due,
        }
    }

    pub fn find(&self, g: Group, key: &str) -> Option<(usize, &Entry)> {
        self.list(g).iter().enumerate().find(|(_, e)| e.key == key)
    }
}

/// What the window knows besides the projection.
#[derive(Default)]
pub struct Input<'a> {
    /// Items answered here: sending, or sent and waiting for the next projection.
    pub local: Option<&'a HashMap<String, Local>>,
    /// The answer text of those items, for the Answered row.
    pub answers: Option<&'a HashMap<String, String>>,
    /// Responses to items that MUTHUR did not take.
    pub refused: Option<&'a HashMap<String, Refused>>,
    pub due: &'a [DueItem],
    /// Completed answers for work not yet accepted, from the core's read-only projection.
    pub retained_answers: &'a [Request],
    /// The requests that are over, newest first.
    pub history: &'a [Arc<Request>],
    /// Done keys closed here, hidden until the projection drops them.
    pub dismissed: Option<&'a HashSet<String>>,
    /// Done keys sent back here, hidden until the projection drops them.
    pub reworking: Option<&'a HashSet<String>>,
    /// Live worker state per (project, task); None until read once.
    pub workers: Option<&'a HashMap<(String, String), String>>,
    /// Workers waiting for a permission, by task.
    pub waiting: Option<&'a HashSet<(String, String)>>,
    /// The loaded PRs by `<owner/repo>#<n>` (from the read-only review): (head, title), for a row's title and its
    /// "Approve merge at <head>".
    pub prs: Option<&'a HashMap<String, (String, String)>>,
    pub permissions: &'a [mu_core::desktop::Permission],
    /// Row keys (`queue::key_of`, `due::key_of`) whose Start was pressed here and has not answered yet.
    pub starting: Option<&'a HashSet<String>>,
    /// Which providers hold the tasks and run the workers.
    pub activity: Option<&'a mu_core::observe::Activity>,
}

pub fn sha7(s: &str) -> &str {
    s.get(..7).unwrap_or(s)
}

/// A response MUTHUR did not take: nothing was recorded.
#[derive(Clone, Debug, PartialEq)]
pub struct Refused {
    /// The version of the item the user responded to (`Target::revision`).
    pub revision: String,
    pub error: String,
}

impl Refused {
    /// What to tell the user, next to the item as it is now. The technical reason means nothing any more once the text on
    /// screen is a newer one than they responded to.
    pub fn text(&self, it: &Item) -> String {
        if mu_core::desktop::Target::item(it).revision == self.revision {
            return self.error.clone();
        }
        "Your response was not recorded: this was changed before it arrived. You now see the current version. Read it again, then respond.".into()
    }
}

/// The key of an item's local state: bound to the PR head, so a new head starts afresh.
pub fn card_key(it: &Item) -> String {
    format!("{}/{}/{}", it.project, it.pr.as_ref().unwrap_or(&it.reference), it.head_sha)
}

/// Drop the local states that a view put together at `asked` made obsolete: one being sent when its item is gone or its
/// PR head moved, an answered one as soon as the snapshot was asked for after the answer was recorded. An older
/// snapshot may still list the item as open, and must not bring it back under Needs you.
pub fn prune(local: &mut HashMap<String, Local>, items: &[Item], asked: std::time::Instant) {
    local.retain(|r, state| match state {
        Local::Sending => items.iter().any(|i| &card_key(i) == r),
        Local::Answered(at) => asked < *at,
    });
}

/// "example/shared-toolkits#213" -> "PR #213".
pub fn pr_ref(spec: &str) -> String {
    spec.rsplit_once('#').map_or_else(|| spec.to_string(), |(_, n)| format!("PR #{n}"))
}

/// What the user answered, without the "User: " prefix the journal stores.
pub fn answer_text(response: &str) -> String {
    mu_core::ledger::answer_of(response).unwrap_or(response.trim()).to_string()
}

/// The stage of an answer: (index into `STAGES`, word).
pub fn stage(r: &mu_core::ledger::Request) -> (usize, &'static str) {
    match r.phase {
        Phase::Awaiting | Phase::Sending => (0, "Sending"),
        Phase::Open if r.waits_for_slot() => (0, "Waiting for a slot"),
        Phase::Open => (1, "With MUTHUR"),
        Phase::Done => (2, "Done"),
        Phase::Withdrawn => (2, "Withdrawn"),
        Phase::Failed => (1, "Failed"),
    }
}

pub const STAGES: [&str; 3] = ["Sent", "With MUTHUR", "Done"];

/// What the user is asked to do with a PR item, with the head when it is known: the small line of its row.
pub fn pr_title(it: &Item, head: Option<&str>) -> String {
    let verb = if it.replaces.is_some() { "Re-approve merge" } else { "Approve merge" };
    match head.filter(|h| !h.is_empty()) {
        Some(h) => format!("{verb} at {}", sha7(h)),
        None => verb.to_string(),
    }
}

/// The task a question is about.
fn asked_about(it: &Item) -> String {
    it.task.clone().unwrap_or_else(|| it.reference.clone())
}

/// What the user said in an entry's second line, and where, unless they clicked it here.
fn your_answer(r: &Request) -> String {
    format!("You{}: {}", r.answered_elsewhere().map_or(String::new(), |place| format!(", {place}")), answer_text(&r.response))
}

/// The provider the user answered through. None: in the app or in the chat, which are no providers.
pub fn answered_in(r: &Request) -> Option<&'static str> {
    r.recorded_by.and_then(|by| mu_core::adapters::provider(by.key())).map(|p| p.provider().id())
}

/// The title an action shows: the reviewed subject's, else what it did.
pub fn action_title(r: &Request) -> String {
    for k in ["title", "task_title"] {
        if let Some(t) = r.subject[k].as_str().filter(|t| !t.trim().is_empty()) {
            return t.to_string();
        }
    }
    if let Some(t) = r.subject["text"].as_str().filter(|_| r.kind == mu_core::permit::KIND) {
        return format!("Run {}", mu_core::permit::short(t));
    }
    let verb = match r.kind.as_str() {
        "start" => "Start a worker on",
        "stop" => "Stop the worker of",
        "resume" => "Resume the worker of",
        "remove" => "Remove",
        "rework" => "Send back",
        "adopt" => "Adopt",
        "drop" => "Drop",
        "queue" => "Queue",
        "duty-start" => "Start the duty",
        "duty-skip" => "Skip the duty",
        _ if r.is_merge_request() => "Merge",
        _ => "Answer to",
    };
    format!("{verb} {}", r.reference)
}

fn first_line(s: &str) -> String {
    s.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("").to_string()
}

/// What a Running row says beside the task's state: the most important fact, with the freshest word on its worker.
fn now_word(t: &MuTask, starts: bool, worker: Option<&str>, asks_permission: bool) -> String {
    let worker = if starts {
        Some("starting")
    } else if asks_permission {
        Some("waiting")
    } else {
        worker.or(t.worker.as_deref())
    };
    let t = MuTask { worker: worker.map(String::from), ..t.clone() };
    crate::preview::capital(t.facts().first().unwrap_or(&""))
}

pub fn build(s: &Snapshot, i: &Input) -> Board {
    let mut b = Board { unknown: s.inbox.unknown(), ..Board::default() };
    let ib = &s.inbox;
    let empty_local = HashMap::new();
    let local = i.local.unwrap_or(&empty_local);
    let empty_set = HashSet::new();
    let pr = |it: &Item| it.pr.as_ref().and_then(|spec| i.prs?.get(spec)).map(|(head, title)| (head.as_str(), title.as_str()));

    // due duties go to the titlebar's Scheduled; one being started shows in Running
    let starting = |key: &str| i.starting.is_some_and(|s| s.contains(key));
    for d in i.due {
        // once its occurrence has a start of its own, that one shows how it goes
        let started = |r: &&Request| r.kind == "start" && r.project == d.project && Some(&r.reference) == d.issue_id.as_ref();
        if d.running || ib.actions.iter().any(|r| crate::due::belongs_to(r, d) && !r.nothing_started()) || ib.actions.iter().any(|r| started(&r)) {
            continue;
        }
        let key = crate::due::key_of(d);
        if starting(&key) {
            b.running.push(Entry {
                key,
                group: Group::Running,
                repo: d.project.clone(),
                source: String::new(),
                system: None,
                by: None,
                reference: d.duty_id.clone(),
                tag: "Open".into(),
                warn: false,
                title: d.title.clone(),
                detail: "Worker starting".into(),
                what: What::Due(d.clone()),
            });
            continue;
        }
        b.due.push(Entry {
            key,
            group: Group::Due,
            repo: d.project.clone(),
            source: String::new(),
            system: None,
            by: None,
            reference: d.duty_id.clone(),
            tag: "Due".into(),
            warn: false,
            title: d.title.clone(),
            detail: d.duty_id.clone(),
            what: What::Due(d.clone()),
        });
    }
    // Needs you: the items in MUTHUR's order, then failures
    let mut items: Vec<&Item> = ib.items.iter().collect();
    items.sort_by_key(|it| ib.order.iter().position(|(p, r)| p == &it.project && r == it.pr.as_ref().unwrap_or(&it.reference)).unwrap_or(usize::MAX));
    for it in items {
        let key = card_key(it);
        if let Some(state) = local.get(&key) {
            let answer = i.answers.and_then(|a| a.get(&key)).cloned().unwrap_or_default();
            b.answered.push(Entry {
                key: key.clone(),
                group: Group::Answered,
                repo: it.project.clone(),
                source: String::new(),
                system: None,
                by: None,
                reference: it.pr.as_deref().map(pr_ref).unwrap_or_else(|| asked_about(it)),
                tag: if *state == Local::Sending { "Sending".into() } else { "Sent".into() },
                warn: false,
                title: entry_title(it, pr(it)),
                detail: format!("You: {answer}"),
                what: What::Sending { item: it.clone(), answer, sent: matches!(state, Local::Answered(_)) },
            });
            continue;
        }
        let (tag, reference) = match it.kind {
            // named by its task; the request's own ID stands beside it
            Kind::Question => ("Question", asked_about(it)),
            Kind::Approval => ("Approval", asked_about(it)),
            Kind::PrReview => ("Merge", it.pr.as_deref().map(pr_ref).unwrap_or_default()),
        };
        let refused = i.refused.is_some_and(|r| r.contains_key(&key));
        b.need.push(Entry {
            key,
            group: Group::Need,
            repo: it.project.clone(),
            source: String::new(),
            system: None,
            by: None,
            reference: reference.clone(),
            tag: if refused { "Not recorded" } else { tag }.into(),
            warn: refused,
            title: entry_title(it, pr(it)),
            detail: if it.kind == Kind::PrReview { format!("{reference} · {}", pr_title(it, pr(it).map(|(head, _)| head))) } else { format!("{reference} · {}", it.reference) },
            what: What::Item(it.clone()),
        });
    }
    for r in i.permissions {
        let (group, tag, detail) = if r.permit.allowed() { (Group::Answered, "Allowed once", "You: allow once".to_string()) } else { (Group::Need, "Permission", r.permit.task.clone()) };
        let e = Entry {
            key: format!("permit:{}", r.permit.id),
            group,
            repo: r.permit.project.clone(),
            source: String::new(),
            system: None,
            by: None,
            reference: r.permit.task.clone(),
            tag: tag.into(),
            warn: false,
            title: match (r.permit.prompt, r.permit.tool.as_str()) {
                (true, "Bash" | "PowerShell") => format!("May it run {}", mu_core::permit::short(&r.permit.text)),
                (true, tool) => format!("May it use {tool}"),
                (false, _) => format!("Refused: {}", mu_core::permit::short(&r.permit.text)),
            },
            detail,
            what: What::Permission(r.clone()),
        };
        if r.permit.allowed() {
            b.answered.push(e)
        } else {
            b.need.push(e)
        }
    }
    let mut actions: Vec<&Request> = ib.actions.iter().collect();
    // newest first: the journal numbers actions in the order they were recorded
    actions.sort_by_key(|r| std::cmp::Reverse((r.recorded_at.clone(), r.id.trim_start_matches('r').parse::<u64>().unwrap_or(0))));
    let starts_now =
        |t: &MuTask| t.place().is_some() && (starting(&crate::queue::key_of(t)) || ib.task_actions(t).any(|r| r.starting()) || ib.actions.iter().any(|r| r.starting() && crate::due::creates(r, t)));
    let has_worker = |t: &MuTask| i.workers.is_some_and(|w| w.contains_key(&(t.project.clone(), t.id.clone())));
    // a due duty's row stands for its occurrence
    let due_row = |t: &MuTask| i.due.iter().any(|d| d.project == t.project && d.issue_id.as_ref() == Some(&t.id) && b.due.iter().chain(&b.running).any(|e| e.key == crate::due::key_of(d)));
    b.queue = ib.tasks.iter().filter(|t| t.place().is_some() && !starts_now(t) && !has_worker(t) && !due_row(t)).cloned().collect();
    for r in &actions {
        // it shows on its task in the Queue
        if r.kind == "start" && (r.waits_for_slot() || r.nothing_started()) && b.queue.iter().any(|t| t.project == r.project && t.id == r.reference) {
            continue;
        }
        let reference = if r.is_merge_request() { pr_ref(&r.reference) } else { r.reference.clone() };
        if r.phase == Phase::Failed {
            b.need.push(Entry {
                key: format!("action:{}", r.id),
                group: Group::Need,
                repo: r.project.clone(),
                source: String::new(),
                system: None,
                by: None,
                reference: reference.clone(),
                tag: "Failed".into(),
                warn: true,
                title: action_title(r),
                detail: format!("{reference} · {}", r.id),
                what: What::Blocked(Arc::new((*r).clone())),
            });
        } else {
            b.answered.push(Entry {
                key: format!("action:{}", r.id),
                group: Group::Answered,
                repo: r.project.clone(),
                source: String::new(),
                system: None,
                by: None,
                reference,
                tag: stage(r).1.into(),
                warn: false,
                title: action_title(r),
                detail: your_answer(r),
                what: What::Action(Arc::new((*r).clone())),
            });
        }
    }
    // An accepted delivery disappears immediately, even before the next core view arrives.
    let just_accepted = |r: &Request| ib.done.iter().any(|d| {
        i.dismissed.is_some_and(|keys| keys.contains(&d.key)) && d.project == r.project
            && r.task.as_ref().is_some_and(|task| &d.id == task)
    });
    for r in i.retained_answers.iter().filter(|r| !ib.actions.iter().any(|a| a.id == r.id) && !just_accepted(r)) {
        if b.answered.iter().any(|e| e.key == format!("permit:{}", r.id)) {
            continue;
        }
        b.answered.push(Entry {
            key: format!("action:{}", r.id),
            group: Group::Answered,
            repo: r.project.clone(),
            source: String::new(),
            system: None,
            by: None,
            reference: if r.is_merge_request() { pr_ref(&r.reference) } else { r.task.clone().unwrap_or_else(|| r.reference.clone()) },
            tag: stage(r).1.into(),
            warn: false,
            title: action_title(r),
            detail: your_answer(r),
            what: What::Action(Arc::new(r.clone())),
        });
    }
    // Local sends first, then the live permissions, then all recorded answers newest first,
    // regardless of whether they still need processing or came from the journal.
    b.answered.sort_by_key(|e| match &e.what {
        What::Sending { .. } => (0, std::cmp::Reverse(String::new()), std::cmp::Reverse(0)),
        What::Action(r) => (2, std::cmp::Reverse(r.recorded_at.clone()), std::cmp::Reverse(r.id.trim_start_matches('r').parse::<u64>().unwrap_or(0))),
        _ => (1, std::cmp::Reverse(String::new()), std::cmp::Reverse(0)),
    });
    let visible: HashSet<_> = b.answered.iter().filter_map(|e| match &e.what {
        What::Action(r) => Some(r.id.clone()),
        _ => None,
    }).collect();
    // Then the requests that are over, as they ended last.
    for r in i.history.iter().filter(|r| !ib.actions.iter().any(|a| a.id == r.id) && !visible.contains(&r.id)) {
        let answer = answer_text(&r.response);
        b.answered.push(Entry {
            key: format!("action:{}", r.id),
            group: Group::Answered,
            repo: r.project.clone(),
            source: String::new(),
            system: None,
            by: None,
            reference: if r.is_merge_request() { pr_ref(&r.reference) } else { r.task.clone().unwrap_or_else(|| r.reference.clone()) },
            tag: if r.phase == Phase::Withdrawn {
                "Withdrawn"
            } else if r.phase == Phase::Failed {
                "Failed"
            } else {
                "Done"
            }
            .into(),
            warn: false,
            title: action_title(r),
            detail: if answer.is_empty() { "Not answered".into() } else { your_answer(r) },
            what: What::Over(Arc::clone(r)),
        });
    }
    let waiting = i.waiting.unwrap_or(&empty_set);
    for t in ib.tasks.iter().filter(|t| t.place().is_none() || starts_now(t) || has_worker(t)) {
        let tk = (t.project.clone(), t.id.clone());
        let worker = i.workers.and_then(|w| w.get(&tk)).map(String::as_str);
        b.running.push(Entry {
            key: format!("task:{}/{}", t.project, t.id),
            group: Group::Running,
            repo: t.project.clone(),
            source: String::new(),
            system: None,
            by: None,
            reference: t.id.clone(),
            tag: t.state.label().into(),
            warn: false,
            title: t.title.clone(),
            detail: now_word(t, starts_now(t), worker, waiting.contains(&tk)),
            what: What::Task(t.clone()),
        });
    }
    let no_keys = HashSet::new();
    let dismissed = i.dismissed.unwrap_or(&no_keys);
    let reworking = i.reworking.unwrap_or(&no_keys);
    for d in ib.done.iter().filter(|d| !dismissed.contains(&d.key) && !reworking.contains(&d.key)) {
        let what = first_line(&d.message);
        b.verify.push(Entry {
            key: d.key.clone(),
            group: Group::Verify,
            repo: d.project.clone(),
            source: String::new(),
            system: None,
            by: None,
            reference: d.id.clone(),
            tag: "Check".into(),
            warn: false,
            title: d.title.clone(),
            detail: if what.is_empty() { format!("{} closed", d.id) } else { what },
            what: What::Done(d.clone()),
        });
    }
    let mark = |e: &mut Entry| {
        let id = task_of(&e.what);
        e.source = id.and_then(|id| mu_core::tasks::source_of(&s.data, &e.repo, id)).map(|f| f.mark()).unwrap_or_default();
    };
    [&mut b.need, &mut b.answered, &mut b.verify, &mut b.running, &mut b.due].into_iter().flatten().for_each(mark);
    let identify = |e: &mut Entry| {
        e.system = task_of(&e.what).and_then(|id| i.activity?.task_provider(&e.repo, id));
        e.by = match &e.what {
            What::Item(it) => it.pr.as_deref().and_then(mu_core::pr::host_id),
            What::Task(t) => i.activity.and_then(|a| a.agents.get(&(t.project.clone(), t.id.clone())).copied()),
            What::Action(r) | What::Over(r) => answered_in(r),
            _ => None,
        };
    };
    [&mut b.need, &mut b.answered, &mut b.verify, &mut b.running, &mut b.due].into_iter().flatten().for_each(identify);
    b
}

/// The task a row is about.
fn task_of(w: &What) -> Option<&str> {
    match w {
        What::Item(it) | What::Sending { item: it, .. } => it.task.as_deref().or(it.group.as_ref().map(|(k, _)| k.as_str())).or(Some(&it.reference)).filter(|t| !t.contains('#')),
        What::Blocked(r) | What::Action(r) | What::Over(r) => r.task.as_deref().or(Some(&r.reference).filter(|_| r.kind != "queue").map(String::as_str)).filter(|t| !t.contains('#')),
        What::Due(d) => Some(&d.duty_id),
        What::Permission(r) => Some(&r.permit.task),
        What::Done(d) => Some(&d.id),
        What::Task(t) => Some(&t.id),
    }
}

/// A row's title. A PR's is its own title once the PR has loaded (`pr`: head, title); until then, and for a PR
/// without a title, the item's: its task's title, or the PR's name when it has no task.
fn entry_title(it: &Item, pr: Option<(&str, &str)>) -> String {
    pr.map(|(_, title)| title.trim()).filter(|t| !t.is_empty()).unwrap_or(&it.title).to_string()
}

/// The entry after `key` in its group, wrapping; None when it is the only one (or gone).
pub fn next_after<'a>(list: &'a [Entry], key: &str) -> Option<&'a Entry> {
    let i = list.iter().position(|e| e.key == key)?;
    (list.len() > 1).then(|| &list[(i + 1) % list.len()])
}

/// After a decision on `key` (which leaves the list), the item that takes its place: the next one, else the previous.
pub fn successor(list: &[Entry], key: &str) -> Option<String> {
    let i = list.iter().position(|e| e.key == key)?;
    list.get(i + 1).or_else(|| i.checked_sub(1).and_then(|j| list.get(j))).map(|e| e.key.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use mu_core::inbox::Inbox;
    use mu_core::status::TaskState;
    use mu_core::tasks::Waits;
    use serde_json::json;

    fn item(kind: Kind, reference: &str, pr: Option<&str>) -> Item {
        Item {
            reference: reference.into(),
            kind,
            project: "shared-toolkits".into(),
            title: "Clear the open issue backlog".into(),
            context: String::new(),
            options: vec![],
            recommended: None,
            pr: pr.map(String::from),
            task: Some("shared-toolkits-1".into()),
            head_sha: String::new(),
            url: String::new(),
            group: None,
            replaces: None,
            files: vec![],
        }
    }

    /// A task in progress, or waiting, with this worker.
    fn task(id: &str, worker: &str) -> MuTask {
        let state = if worker.is_empty() { TaskState::Open } else { TaskState::InProgress };
        MuTask { id: id.into(), project: "p".into(), title: format!("Task {id}"), state, worker: Some(worker.to_string()).filter(|w| !w.is_empty()), ..Default::default() }
    }

    fn action(id: &str, phase: Phase) -> Request {
        Request {
            id: id.into(),
            kind: "decision".into(),
            reference: "p-1.1".into(),
            project: "p".into(),
            response: "User: approved".into(),
            phase,
            subject: json!({"title": "Ship it?"}),
            recorded_at: format!("2026-12-21T09:0{}:00Z", id.len()),
            ..Default::default()
        }
    }

    fn snap(inbox: Inbox) -> Snapshot {
        Snapshot { data: json!({}), inbox }
    }

    #[test]
    fn an_answer_from_the_chat_is_not_shown_as_a_click() {
        use mu_core::ledger::By;
        let line = |by| your_answer(&Request { recorded_by: by, ..action("r1", Phase::Open) });
        assert_eq!(line(Some(By::Muthur)), "You, in the chat: approved");
        assert_eq!(line(Some(By::App)), "You: approved");
    }

    #[test]
    fn re_approvals_name_the_new_head() {
        crate::install_adapters();
        let mut re = item(Kind::PrReview, "shared-toolkits-1", Some("example/shared-toolkits#213"));
        re.replaces = Some(("r97".into(), "b80e951".repeat(6)[..40].to_string()));
        let plain = item(Kind::PrReview, "shared-toolkits-1", Some("example/shared-toolkits#223"));
        assert_eq!(pr_title(&re, Some("8128e8c0123")), "Re-approve merge at 8128e8c");
        assert_eq!(pr_title(&re, None), "Re-approve merge");
        assert_eq!(pr_title(&plain, Some("05e031a9")), "Approve merge at 05e031a");
        let prs: HashMap<String, (String, String)> = [("example/shared-toolkits#213".to_string(), ("8128e8c0123".to_string(), "Add the export".to_string()))].into();
        let b = build(&snap(Inbox { items: vec![re, plain], ..Default::default() }), &Input { prs: Some(&prs), ..Default::default() });
        // the row is named by the PR's title; until the PR has loaded, by the item's (its task's)
        let rows: Vec<_> = b.need.iter().map(|e| (e.title.as_str(), e.detail.as_str(), e.tag.as_str())).collect();
        assert_eq!(rows, [("Add the export", "PR #213 · Re-approve merge at 8128e8c", "Merge"), ("Clear the open issue backlog", "PR #223 · Approve merge", "Merge")]);
    }

    #[test]
    fn an_answer_moves_from_needs_you_to_the_top_of_answered() {
        let q = item(Kind::Question, "p-1.1", None);
        let mut inbox = Inbox { items: vec![q.clone()], actions: vec![action("r1", Phase::Open)], ..Default::default() };
        inbox.items[0].title = "Stop the old worker?".into();
        let b = build(&snap(inbox.clone()), &Input::default());
        assert_eq!(b.need.len(), 1);
        assert_eq!(b.answered[0].tag, "With MUTHUR");
        assert_eq!(b.answered[0].detail, "You: approved");
        let local: HashMap<String, Local> = [(card_key(&q), Local::Sending)].into();
        let answers: HashMap<String, String> = [(card_key(&q), "Stop the old worker".to_string())].into();
        let b = build(&snap(inbox), &Input { local: Some(&local), answers: Some(&answers), ..Default::default() });
        assert!(b.need.is_empty(), "it leaves Needs you at once");
        assert_eq!((b.answered[0].tag.as_str(), b.answered[0].detail.as_str()), ("Sending", "You: Stop the old worker"));
        assert_eq!(b.answered[1].tag, "With MUTHUR");
    }

    #[test]
    fn an_answer_shows_the_channel_it_came_through() {
        crate::install_adapters();
        use mu_core::ledger::By;
        let by = |by| {
            let r = Request { recorded_by: by, ..action("r1", Phase::Open) };
            let e = build(&snap(Inbox { actions: vec![r], ..Default::default() }), &Input::default()).answered.remove(0);
            (e.by, e.detail)
        };
        assert_eq!(by(Some(By::Channel("pager"))), (Some("pager"), "You, in Pager: approved".to_string()));
        for b in [None, Some(By::App), Some(By::Muthur), Some(By::Channel("no-longer-there"))] {
            assert_eq!(by(b).0, None, "{b:?}");
        }
    }

    /// plan-466.6 and .7: approved on a text that had just been corrected; the user saw nothing in the list.
    #[test]
    fn a_refused_response_shows_in_the_list_and_explains_a_changed_item() {
        let old = item(Kind::Approval, "p-1.6", None);
        let mut new = old.clone();
        new.context = "Corrected".into();
        let refused = Refused { revision: mu_core::desktop::Target::item(&old).revision, error: "no".into() };
        assert_eq!(refused.text(&old), "no", "the same version: the reason MUTHUR gave");
        assert!(refused.text(&new).contains("was changed before it arrived"));
        let map: HashMap<String, Refused> = [(card_key(&old), refused)].into();
        let b = build(&snap(Inbox { items: vec![new, item(Kind::Approval, "p-1.7", None)], ..Default::default() }), &Input { refused: Some(&map), ..Default::default() });
        let tags: Vec<_> = b.need.iter().map(|e| (e.tag.as_str(), e.warn)).collect();
        assert_eq!(tags, [("Not recorded", true), ("Approval", false)]);
    }

    #[test]
    fn a_refused_command_needs_you_until_you_allowed_it_once() {
        let permit =
            mu_core::permit::Permit { id: "p3".into(), project: "p".into(), task: "p-2".into(), text: "gh workflow run deploy.yml\n-f dry_run=false".into(), allowable: true, ..Default::default() };
        let mut cmds = [mu_core::desktop::Permission { cli: "Claude Code".into(), permit }];
        let b = build(&snap(Inbox::default()), &Input { permissions: &cmds, ..Default::default() });
        let row = &b.need[0];
        assert_eq!((row.key.as_str(), row.tag.as_str(), row.reference.as_str(), row.title.as_str()), ("permit:p3", "Permission", "p-2", "Refused: gh workflow run deploy.yml\u{2026}"));
        cmds[0].permit.expires_at = "2026-12-24T10:00:00Z".into();
        let b = build(&snap(Inbox::default()), &Input { permissions: &cmds, ..Default::default() });
        assert!(b.need.is_empty());
        assert_eq!((b.answered[0].key.as_str(), b.answered[0].tag.as_str()), ("permit:p3", "Allowed once"));
    }

    #[test]
    fn failures_need_the_user_and_are_the_only_orange_tags() {
        let inbox = Inbox {
            actions: vec![action("r2", Phase::Failed), action("r3", Phase::Done)],
            tasks: vec![MuTask { state: TaskState::Waiting, ..task("p-1", "") }, task("p-2", ""), task("p-3", ""), MuTask { waits: Some(Waits::Review), ..task("p-4", "idle") }],
            ..Default::default()
        };
        let workers: HashMap<(String, String), String> = [(("p".to_string(), "p-2".to_string()), "busy".to_string())].into();
        let b = build(&snap(inbox), &Input { workers: Some(&workers), ..Default::default() });
        let need: Vec<_> = b.need.iter().map(|e| (e.key.as_str(), e.tag.as_str(), e.warn)).collect();
        assert_eq!(need, [("action:r2", "Failed", true)]);
        assert_eq!(queued(&b), ["p-1", "p-3"], "what no worker runs waits in the Queue");
        assert_eq!(b.answered.iter().map(|e| e.tag.as_str()).collect::<Vec<_>>(), ["Done"]);
        let running: Vec<_> = b.running.iter().map(|e| (e.reference.as_str(), e.tag.as_str(), e.detail.as_str(), e.warn)).collect();
        assert_eq!(running, [("p-2", "Open", "Working", false), ("p-4", "In progress", "PR ready", false)]);
    }

    #[test]
    fn retained_answers_are_visible_in_order_until_accepted_and_never_twice() {
        let old = Request { task: Some("p-1".into()), recorded_at: "2026-12-21T09:00:00Z".into(), ..action("r1", Phase::Done) };
        let processing = Request { task: Some("p-2".into()), recorded_at: "2026-12-21T09:01:00Z".into(), ..action("r2", Phase::Open) };
        let recent = Request { task: Some("p-2".into()), recorded_at: "2026-12-21T09:02:00Z".into(), ..action("r3", Phase::Done) };
        let done = DoneItem { id: "p-1".into(), project: "p".into(), title: "Delivered".into(), message: String::new(),
            closed_at: "2026-12-21T10:00:00Z".into(), key: "p/p-1@2026-12-21T10:00:00Z".into() };
        let inbox = Inbox { actions: vec![processing.clone()], done: vec![done.clone()], tasks: vec![task("p-2", "")], ..Default::default() };
        let s = snap(inbox);
        let retained = [old.clone(), recent.clone(), processing.clone()];
        let history = [old, recent, processing].map(Arc::new);
        let b = build(&s, &Input { retained_answers: &retained, history: &history, ..Default::default() });
        assert_eq!(b.answered.iter().map(|e| (e.key.as_str(), e.tag.as_str())).collect::<Vec<_>>(),
            [("action:r3", "Done"), ("action:r2", "With MUTHUR"), ("action:r1", "Done")]);
        let dismissed = HashSet::from([done.key]);
        let b = build(&s, &Input { retained_answers: &retained, history: &history, dismissed: Some(&dismissed), ..Default::default() });
        assert_eq!(b.answered.iter().map(|e| (e.key.as_str(), matches!(e.what, What::Over(_)))).collect::<Vec<_>>(),
            [("action:r3", false), ("action:r2", false), ("action:r1", true)], "accepted: it follows as over");
    }

    #[test]
    fn requests_that_are_over_follow_the_answered_ones() {
        let done = Request { subject: json!({"title": "Which colour?"}), response: "User: option A".into(), task: Some("p-1".into()), ..action("r1", Phase::Done) };
        let gone = Request { subject: json!({"title": "Which font?"}), response: String::new(), ..action("r2", Phase::Withdrawn) };
        let call = Request { kind: mu_core::permit::KIND.into(), subject: json!({"text": "npm install"}), ..action("r3", Phase::Done) };
        let history = [done, gone, call, action("r9", Phase::Done)].map(Arc::new);
        let inbox = Inbox { actions: vec![action("r9", Phase::Done)], ..Default::default() };
        let b = build(&snap(inbox.clone()), &Input { history: &history, ..Default::default() });
        let rows: Vec<_> = b.answered.iter().map(|e| (e.title.as_str(), e.tag.as_str(), e.detail.as_str())).collect();
        assert_eq!(rows[1..3], [("Which colour?", "Done", "You: option A"), ("Which font?", "Withdrawn", "Not answered")]);
        assert_eq!((rows[3].0, rows.len()), ("Run npm install", 4), "r9 is still answered: it shows once, on top");
        assert!(matches!(b.answered[0].what, What::Action(_)) && b.answered[1..].iter().all(|e| matches!(e.what, What::Over(_))));
        assert_eq!(build(&snap(inbox), &Input::default()).answered.len(), 1);
    }

    #[test]
    fn no_task_that_waits_to_be_started_needs_the_user() {
        let workers = HashMap::new();
        let waits = [task("open", ""), task("lost", "lost"), MuTask { state: TaskState::Waiting, ..task("waiting", "") }];
        let others = [MuTask { waits: Some(Waits::Question), ..task("ask", "") }, MuTask { waits: Some(Waits::Review), ..task("pr", "") }, task("?", "unknown")];
        let tasks: Vec<MuTask> = waits.into_iter().chain(others).collect();
        for workers in [None, Some(&workers)] {
            let b = build(&snap(Inbox { tasks: tasks.clone(), ..Default::default() }), &Input { workers, ..Default::default() });
            assert!(b.need.is_empty(), "{:?}", rows(&b.need));
            assert_eq!(queued(&b), ["open", "lost", "waiting"]);
            assert_eq!(b.running.iter().map(|e| (e.tag.as_str(), e.detail.as_str())).collect::<Vec<_>>(), [("Open", "Question for you"), ("Open", "PR ready"), ("In progress", "Worker not known")]);
        }
        // a worker appeared since MUTHUR's projection
        let workers = HashMap::from([(("p".to_string(), "p-1".to_string()), "busy".to_string())]);
        let b = build(&snap(Inbox { tasks: vec![MuTask { waits: Some(Waits::Question), ..task("p-1", "") }], ..Default::default() }), &Input { workers: Some(&workers), ..Default::default() });
        assert!(b.queue.is_empty() && b.running.len() == 1);
        assert_eq!((b.running[0].tag.as_str(), b.running[0].detail.as_str()), ("Open", "Working"), "a question does not hide that work goes on, and nothing here changes the state");
    }

    fn queued(b: &Board) -> Vec<&str> {
        b.queue.iter().map(|t| t.id.as_str()).collect()
    }

    fn start(id: &str, kind: &str, reference: &str, phase: Phase) -> Request {
        Request { kind: kind.into(), reference: reference.into(), response: "Start worker".into(), subject: json!({}), ..action(id, phase) }
    }

    fn duty(issue: Option<&str>) -> DueItem {
        DueItem {
            project: "p".into(),
            duty_id: "p-8".into(),
            title: "Morning check".into(),
            due: "2026-12-22T07:00:00-06:00".into(),
            overdue: true,
            missed: vec![],
            issue_id: issue.map(String::from),
            running: false,
        }
    }

    /// Key and what goes on.
    fn going(list: &[Entry]) -> Vec<(&str, &str)> {
        list.iter().map(|e| (e.key.as_str(), e.detail.as_str())).collect()
    }

    fn rows(list: &[Entry]) -> Vec<(&str, &str)> {
        list.iter().map(|e| (e.key.as_str(), e.tag.as_str())).collect()
    }

    #[test]
    fn a_start_that_runs_or_waits_is_never_under_needs_you() {
        let workers = HashMap::new();
        let input = |due, starting| Input { workers: Some(&workers), due, starting, ..Default::default() };
        // pressed here, not recorded yet
        let pressed: HashSet<String> = ["queue:p/p-1".to_string(), "due:p/p-8@2026-12-22T07:00:00-06:00".to_string()].into();
        let due = [duty(None)];
        let b = build(&snap(Inbox { tasks: vec![task("p-1", "lost")], ..Default::default() }), &input(&due, Some(&pressed)));
        assert!(b.need.is_empty(), "{:?}", rows(&b.need));
        assert_eq!(going(&b.running), [("due:p/p-8@2026-12-22T07:00:00-06:00", "Worker starting"), ("task:p/p-1", "Worker starting")]);
        // recorded and running
        let b = build(&snap(Inbox { tasks: vec![task("p-1", "")], actions: vec![start("r1", "start", "p-1", Phase::Sending)], ..Default::default() }), &input(&[], None));
        assert!(b.need.is_empty() && going(&b.running) == [("task:p/p-1", "Worker starting")]);
        // a duty: its occurrence exists, the worker's own start is not recorded yet
        let mut outer = start("r1", "duty-start", "p-8@2026-12-22", Phase::Sending);
        outer.subject = json!({"duty_id": "p-8", "due": "2026-12-22T07:00:00-06:00", "title": "Morning check"});
        let mut occ = task("p-8", "");
        occ.title = "Morning check".into();
        let due = [duty(Some("p-8"))];
        let b = build(&snap(Inbox { tasks: vec![occ.clone()], actions: vec![outer], ..Default::default() }), &input(&due, None));
        assert!(b.need.is_empty() && going(&b.running) == [("task:p/p-8", "Worker starting")], "{:?}", rows(&b.need));
        // waiting for a slot: only in the Queue
        occ.queued = true;
        let mut waiting = start("r2", "start", "p-8", Phase::Open);
        waiting.binding = json!({"queued": {}});
        let b = build(&snap(Inbox { tasks: vec![occ], actions: vec![waiting], ..Default::default() }), &input(&due, None));
        assert!(b.need.is_empty() && b.running.is_empty() && b.answered.is_empty(), "{:?}", rows(&b.need));
        assert_eq!(queued(&b), ["p-8"]);
        // a duty that is due has one row, in Scheduled
        let b = build(&snap(Inbox { tasks: vec![task("p-8", "")], ..Default::default() }), &input(&due, None));
        assert_eq!((b.need.len(), b.queue.len(), b.due.len()), (0, 0, 1));
    }

    #[test]
    fn a_due_duty_is_not_under_needs_you_and_does_not_count_there() {
        let due = [duty(None)];
        let q = item(Kind::Question, "p-1.1", None);
        let b = build(&snap(Inbox { items: vec![q], ..Default::default() }), &Input { due: &due, ..Default::default() });
        assert_eq!(rows(&b.need).iter().map(|r| r.1).collect::<Vec<_>>(), ["Question"]);
        assert_eq!(rows(&b.due), [("due:p/p-8@2026-12-22T07:00:00-06:00", "Due")]);
        assert!(next_after(b.list(Group::Need), &b.need[0].key).is_none(), "Next does not step into it");
        assert!(b.find(Group::Due, &b.due[0].key).is_some(), "its preview opens from Scheduled");
    }

    #[test]
    fn a_start_whose_outcome_is_unknown_is_under_needs_you() {
        let workers = HashMap::new();
        let mut failed = start("r1", "start", "p-1", Phase::Failed);
        let inbox = |r: &Request| Inbox { tasks: vec![task("p-1", "")], actions: vec![r.clone()], ..Default::default() };
        let b = build(&snap(inbox(&failed)), &Input { workers: Some(&workers), ..Default::default() });
        assert_eq!(rows(&b.need), [("action:r1", "Failed")]);
        // certain that nothing was started: the Queue shows the reason
        failed.binding = json!({"safe_restart": true});
        let b = build(&snap(inbox(&failed)), &Input { workers: Some(&workers), ..Default::default() });
        assert!(b.need.is_empty() && queued(&b) == ["p-1"]);
    }

    #[test]
    fn to_verify_shows_what_finished_and_hides_what_was_closed_here() {
        let d = |id: &str, msg: &str| DoneItem { id: id.into(), project: "demo_app".into(), title: id.into(), message: msg.into(), closed_at: "t".into(), key: format!("demo_app/{id}@t") };
        let inbox = Inbox { done: vec![d("g-1", "\nChecked that g-4gm is delivered.\nMore."), d("g-2", ""), d("g-3", "x")], ..Default::default() };
        let gone: HashSet<String> = ["demo_app/g-3@t".to_string()].into();
        let b = build(&snap(inbox), &Input { dismissed: Some(&gone), ..Default::default() });
        let v: Vec<_> = b.verify.iter().map(|e| e.detail.as_str()).collect();
        assert_eq!(v, ["Checked that g-4gm is delivered.", "g-2 closed"]);
    }

    #[test]
    fn next_and_successor_cycle_within_the_group() {
        let e = |k: &str| Entry {
            key: k.into(),
            group: Group::Need,
            repo: String::new(),
            source: String::new(),
            system: None,
            by: None,
            reference: k.into(),
            tag: String::new(),
            warn: false,
            title: String::new(),
            detail: String::new(),
            what: What::Task(task(k, "agent working")),
        };
        let list = vec![e("a"), e("b"), e("c")];
        assert_eq!(next_after(&list, "c").map(|e| e.key.as_str()), Some("a"));
        assert!(next_after(&list[..1], "a").is_none());
        assert_eq!(successor(&list, "b").as_deref(), Some("c"));
        assert_eq!(successor(&list, "c").as_deref(), Some("b"));
        assert_eq!(successor(&list[..1], "a"), None);
    }

    #[test]
    fn small_words() {
        assert_eq!(sha7("0123456789abcdef"), "0123456");
        assert_eq!(sha7("abc"), "abc");
        assert_eq!(pr_ref("example/shared-toolkits#213"), "PR #213");
        assert_eq!(answer_text("User: option C, fix the old paths first"), "option C, fix the old paths first");
        assert_eq!(answer_text("User (own words): why?"), "why?");
        assert_eq!(stage(&action("r1", Phase::Open)), (1, "With MUTHUR"));
    }

    #[test]
    fn an_older_snapshot_does_not_bring_an_answered_item_back() {
        use std::time::{Duration, Instant};
        let q = item(Kind::Question, "alpha-1", None);
        let key = card_key(&q);
        let (before, answered) = (Instant::now(), Instant::now() + Duration::from_secs(1));
        let after = answered + Duration::from_secs(1);
        let listed = snap(Inbox { items: vec![q.clone()], ..Default::default() });
        let mut local: HashMap<String, Local> = [(key.clone(), Local::Answered(answered))].into();
        // asked for before the answer was recorded, arrives after it: still lists the question as open
        prune(&mut local, &listed.inbox.items, before);
        assert_eq!(local.get(&key), Some(&Local::Answered(answered)));
        let b = build(&listed, &Input { local: Some(&local), ..Default::default() });
        assert!(b.need.is_empty(), "not back under Needs you");
        assert_eq!(b.answered.iter().map(|e| e.tag.as_str()).collect::<Vec<_>>(), ["Sent"]);
        // the same when that older snapshot no longer lists it
        prune(&mut local, &[], before);
        assert_eq!(local.len(), 1);
        // asked for after the answer: it knows, so what it says counts
        prune(&mut local, &listed.inbox.items, after);
        assert!(local.is_empty());
    }

    #[test]
    fn an_item_being_sent_is_kept_while_the_snapshot_lists_it() {
        let q = item(Kind::Question, "alpha-1", None);
        let key = card_key(&q);
        let now = std::time::Instant::now();
        let mut local: HashMap<String, Local> = [(key.clone(), Local::Sending), ("gone".to_string(), Local::Sending)].into();
        prune(&mut local, &[q], now);
        assert_eq!(local.keys().collect::<Vec<_>>(), [&key], "the one whose item left the list is dropped");
    }
}
