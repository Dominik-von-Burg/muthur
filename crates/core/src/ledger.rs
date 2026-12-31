//! The requests between MUTHUR, its workers and the user (state/actions.json, history in state/actions.jsonl): questions,
//! approvals, merge approvals, permissions (`permit`) and what the user asked for themselves. Saved before anyone is told, so nothing is lost
//! between the app and the sessions.
//!
//! The one lifecycle is `State`: pending, answered, resolved, or withdrawn while it was pending. What was asked, its type
//! and the response are never changed after they were written, and a request never goes back: a changed question is a new
//! request that names the one it `replaces`. The store refuses any other write (`storage::follows`), so no caller has to
//! know these rules. Only `Phase` is stored: how the delivery of an answer goes (being written, with MUTHUR, done, failed),
//! never whether the approved action worked. The state is read from it. What ends a request is in `sync_actions`, what removes it in `prune`.
//! Also the coordinator's runtime flags (state/mu.json) and `mu shutdown`.
use crate::inbox::{Inbox, Item};
use crate::refuse;
use crate::status::{self, lock, lock_wait, state_dir, Ctx};
use jiff::Timestamp;
use serde_json::{json, Map, Value};
use std::path::Path;

pub const FILE: &str = "actions.json";
pub const MU_FILE: &str = "mu.json";

/// Current time as `2026-12-16T10:00:00Z`.
pub fn now() -> String {
    Timestamp::now().strftime("%Y-%m-%dT%H:%M:%SZ").to_string()
}

mod storage;
pub use storage::{answered_since, ended, history, HISTORY_FILE};
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Phase {
    /// A card the user has not answered yet.
    Awaiting,
    /// Saved, and the write it stands for runs now. One that was interrupted fails: nothing is repeated by itself.
    Sending,
    /// Recorded: MUTHUR or the worker has it.
    #[default]
    Open,
    Done,
    Failed,
    /// It went away before the user answered: it was asked again, or is not needed any more.
    Withdrawn,
}
/// Where a request stands in its one lifecycle. It only ever moves down this list; the last two are the end.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum State {
    Pending,
    Answered,
    Resolved,
    Withdrawn,
}
impl State {
    pub fn key(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Answered => "answered",
            Self::Resolved => "resolved",
            Self::Withdrawn => "withdrawn",
        }
    }
}
impl Phase {
    /// What the files store. Never reworded.
    pub fn key(self) -> &'static str {
        match self {
            Self::Awaiting => "awaiting",
            Self::Sending => "sending",
            Self::Open => "open",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Withdrawn => "withdrawn",
        }
    }
    /// What people read.
    pub fn label(self) -> &'static str {
        match self {
            Self::Awaiting => "Waiting for you",
            Self::Sending => "Sending",
            Self::Open => "With MUTHUR or the worker",
            Self::Done => "Done",
            Self::Failed => "Failed",
            Self::Withdrawn => "Withdrawn",
        }
    }
    /// A stored phase. Anything unknown is Failed: it gets a look and grants nothing.
    fn parse(stored: &str) -> Self {
        match stored {
            "awaiting" => Self::Awaiting,
            "sending" => Self::Sending,
            "open" => Self::Open,
            "withdrawn" => Self::Withdrawn,
            "done" => Self::Done,
            _ => Self::Failed,
        }
    }
}
/// Who put an answer of the user into MUTHUR.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum By {
    /// The user, with a click in the app.
    App,
    /// MUTHUR, on what the user said in the chat.
    #[default]
    Muthur,
    /// The user, in the request channel with this provider id.
    Channel(&'static str),
}
impl By {
    /// What the files store. Never reworded.
    pub fn key(self) -> &'static str {
        match self {
            Self::App => "app",
            Self::Muthur => "muthur",
            Self::Channel(id) => id,
        }
    }
    fn parse(stored: &str) -> Option<Self> {
        // the id of a channel is kept as it is, also when MUTHUR no longer has that channel
        static CHANNELS: std::sync::Mutex<std::collections::BTreeSet<&'static str>> = std::sync::Mutex::new(std::collections::BTreeSet::new());
        let channel = || {
            let mut known = CHANNELS.lock().unwrap_or_else(|e| e.into_inner());
            let id = known.get(stored).copied().unwrap_or_else(|| Box::leak(stored.into()));
            known.insert(id);
            Self::Channel(id)
        };
        (!stored.is_empty()).then(|| [Self::App, Self::Muthur].into_iter().find(|b| b.key() == stored).unwrap_or_else(channel))
    }
    /// Where the user answered, for a sentence.
    pub fn place(self) -> String {
        match self {
            Self::App => "in the app".into(),
            Self::Muthur => "in the chat".into(),
            Self::Channel(id) => format!("in {}", crate::adapters::provider(id).map_or(id, |p| p.provider().name())),
        }
    }
    /// What a note about the answer adds to "by the user".
    pub(crate) fn noted(self) -> String {
        match self {
            Self::App => String::new(),
            Self::Muthur => " (recorded by MUTHUR from the chat)".into(),
            Self::Channel(_) => format!(" ({})", self.place()),
        }
    }
}
impl serde::Serialize for By {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.key())
    }
}
impl<'de> serde::Deserialize<'de> for By {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let stored = <String as serde::Deserialize>::deserialize(d)?;
        By::parse(&stored).ok_or_else(|| serde::de::Error::custom("nobody MUTHUR knows recorded this"))
    }
}
/// One request and its response. Timestamp and note fields are empty strings while unset (JSON null on disk).
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Request {
    pub phase: Phase,
    pub subject: Value,
    pub binding: Value,
    pub revision: u64,
    pub id: String,
    pub kind: String,
    pub reference: String,
    pub project: String,
    pub task: Option<String>,
    pub response: String,
    pub sha: Option<String>,
    pub digest: Option<String>,
    /// The earlier request this one takes the place of: it was asked again, or its answer could not be used.
    pub replaces: Option<String>,
    /// When it was put before the user; empty for what the user started themselves.
    pub asked_at: String,
    /// When the user answered.
    pub recorded_at: String,
    /// Who recorded the answer; None while there is none, and for what is no answer of the user (a start, a stop).
    pub recorded_by: Option<By>,
    pub mu_notified_at: String,
    pub mu_notified_via: String,
    /// The session a permission was given to.
    pub delivered_to: String,
    pub claimed_at: String,
    pub failed_at: String,
    pub result_note: String,
    pub closed_at: String,
}

fn s(v: &Value, k: &str) -> String {
    v[k].as_str().unwrap_or("").to_string()
}

fn opt(v: &Value, k: &str) -> Option<String> {
    v[k].as_str().filter(|x| !x.is_empty()).map(String::from)
}

fn nz(x: &str) -> Value {
    if x.is_empty() {
        Value::Null
    } else {
        json!(x)
    }
}

impl Request {
    pub fn from_json(v: &Value) -> Request {
        Request {
            phase: Phase::parse(&s(v, "phase")),
            subject: v["subject"].clone(),
            binding: v["binding"].clone(),
            revision: v["revision"].as_u64().unwrap_or_default(),
            id: s(v, "id"),
            kind: s(v, "kind"),
            reference: s(v, "ref"),
            project: s(v, "project"),
            task: opt(v, "task"),
            response: s(v, "response"),
            sha: opt(v, "sha"),
            digest: opt(v, "digest"),
            replaces: opt(v, "replaces"),
            asked_at: s(v, "asked_at"),
            recorded_at: s(v, "recorded_at"),
            recorded_by: By::parse(&s(v, "recorded_by")),
            mu_notified_at: s(v, "mu_notified_at"),
            mu_notified_via: s(v, "mu_notified_via"),
            delivered_to: s(v, "delivered_to"),
            claimed_at: s(v, "claimed_at"),
            failed_at: s(v, "failed_at"),
            result_note: s(v, "result_note"),
            closed_at: s(v, "closed_at"),
        }
    }

    /// The stored form plus the derived `type`, `state` and `status`.
    pub fn to_json(&self) -> Value {
        json!({"type": self.asks(), "state": self.state().key(), "phase": self.phase.key(), "subject": self.subject, "binding": self.binding, "revision": self.revision, "id": self.id, "kind": self.kind, "ref": self.reference,
            "project": self.project, "task": self.task, "response": self.response, "sha": self.sha, "digest": self.digest,
            "status": self.status(), "replaces": self.replaces, "asked_at": nz(&self.asked_at), "recorded_at": self.recorded_at, "recorded_by": self.recorded_by.map(By::key),
            "mu_notified_at": nz(&self.mu_notified_at), "mu_notified_via": nz(&self.mu_notified_via), "delivered_to": nz(&self.delivered_to),
            "claimed_at": nz(&self.claimed_at), "failed_at": nz(&self.failed_at), "result_note": nz(&self.result_note), "closed_at": nz(&self.closed_at),
            "merge_rule": self.merge_rule()})
    }

    /// Its place in the lifecycle. An answer whose delivery failed is still an answer: it is resolved once it is over
    /// (the user dismissed it).
    pub fn state(&self) -> State {
        match self.phase {
            Phase::Awaiting => State::Pending,
            Phase::Withdrawn => State::Withdrawn,
            Phase::Done => State::Resolved,
            Phase::Sending | Phase::Open => State::Answered,
            Phase::Failed => {
                if self.cleared() {
                    State::Resolved
                } else {
                    State::Answered
                }
            }
        }
    }

    /// MUTHUR recorded the answer from the chat: the user did not click it.
    pub fn from_chat(&self) -> bool {
        self.recorded_by == Some(By::Muthur)
    }

    /// Where the user answered when it was not in the app.
    pub fn answered_elsewhere(&self) -> Option<String> {
        self.recorded_by.filter(|b| *b != By::App).map(By::place)
    }

    /// Finished: it ended, or the user dismissed it.
    pub(crate) fn over(&self) -> bool {
        self.cleared() || self.state() >= State::Resolved
    }

    /// When it was put before the user, or recorded when they started it themselves.
    pub(crate) fn made_at(&self) -> &str {
        if self.asked_at.is_empty() {
            &self.recorded_at
        } else {
            &self.asked_at
        }
    }

    /// When a finished one ended.
    fn ended_at(&self) -> &str {
        [&self.closed_at, &self.failed_at, &self.recorded_at].into_iter().find(|t| !t.is_empty()).map_or("", String::as_str)
    }

    /// The one rule for what `mu action list` and the app show of the stored requests: all that is not finished, and what
    /// the user was asked until its task or run is gone (`Accepted::gone`, and `prune` for what only the task system knows).
    fn listed(&self, accepted: &Accepted) -> bool {
        !self.over() || self.to_user() && !accepted.gone(self)
    }

    /// The user has not answered it (yet).
    pub fn unanswered(&self) -> bool {
        matches!(self.phase, Phase::Awaiting | Phase::Withdrawn)
    }

    /// What is asked of the user. `kind` says what they did.
    pub fn asks(&self) -> &'static str {
        if self.is_merge_request() {
            return "merge";
        }
        match self.subject["kind"].as_str() {
            Some("approval") => "approval",
            Some("question") => "question",
            Some(crate::permit::KIND) => "permission",
            _ if self.kind == "approval" => "approval",
            _ if self.on_decision() => "question",
            _ => "instruction",
        }
    }

    /// The pending request is over without an answer.
    pub(crate) fn withdraw(&mut self, why: &str) {
        self.phase = Phase::Withdrawn;
        self.closed_at = now();
        self.result_note = why.into();
    }

    /// The phase in one word, with what telling MUTHUR adds to it: an open request is `recorded` until MUTHUR was told of
    /// it, then `notified`.
    pub fn status(&self) -> &'static str {
        match self.phase {
            Phase::Open if self.mu_notified_at.is_empty() => "recorded",
            Phase::Open => "notified",
            p => p.key(),
        }
    }

    /// MUTHUR or a worker still has to deal with it.
    pub(crate) fn to_handle(&self) -> bool {
        self.phase == Phase::Open && !self.cleared()
    }

    /// A start, a stop, a queue change or a permission: MUTHUR carries it out itself, nobody has to be told.
    pub(crate) fn local_execution(&self) -> bool {
        matches!(self.kind.as_str(), crate::permit::KIND | "queue" | "start" | "stop" | "resume" | "remove" | "duty-start" | "duty-skip")
    }

    /// The user's answer or approval has not reached MUTHUR yet.
    pub(crate) fn on_its_way(&self) -> bool {
        !self.local_execution() && (self.phase == Phase::Sending || self.phase == Phase::Open && self.mu_notified_at.is_empty() || self.untold_news())
    }

    /// An adopt or drop: the click itself changes the task, so it is done before MUTHUR hears of it.
    pub(crate) fn is_news(&self) -> bool {
        matches!(self.kind.as_str(), "adopt" | "drop")
    }

    /// It happened and MUTHUR has not heard of it.
    fn untold_news(&self) -> bool {
        self.is_news() && self.phase == Phase::Done && self.mu_notified_at.is_empty() && !self.cleared()
    }

    /// A question to the user or the approval of an action (`mu ask`), not of a merge.
    pub(crate) fn on_decision(&self) -> bool {
        matches!(self.kind.as_str(), "decision" | "approval") && !self.is_merge_request()
    }

    /// It asked the user something: a question, an approval, a merge or a worker's permission. The rest is what they told
    /// MUTHUR to do by themselves.
    pub fn to_user(&self) -> bool {
        self.on_decision() || self.is_merge_request() || self.kind == crate::permit::KIND
    }

    /// A question or an approval that waits for the user's answer.
    pub fn open_question(&self) -> bool {
        self.phase == Phase::Awaiting && self.on_decision()
    }

    /// What names its row. A task can have several questions, so those go by their own ID.
    pub fn row(&self) -> &str {
        if self.on_decision() {
            &self.id
        } else {
            &self.reference
        }
    }

    /// It asks for, or answers, the approval of a merge.
    pub fn is_merge_request(&self) -> bool {
        self.kind == "approval" && self.binding["operation"] == "merge"
    }
    pub fn is_merge(&self) -> bool {
        self.is_merge_request() && self.is_approval()
    }

    /// The user said yes.
    pub fn is_approval(&self) -> bool {
        self.kind == "approval" && self.binding["approved"] == true
    }
}

/// Stands after the author of what the user wrote in their own words on a yes/no approval, before the colon: it answers the
/// request and approves nothing.
pub(crate) const COMMENT_MARK: &str = " (own words)";

/// The words after the "User:" prefix of a stored response, or of the user's own words on an approval; None without one.
pub fn answer_of(response: &str) -> Option<&str> {
    let r = response.trim().strip_prefix("User")?;
    r.strip_prefix(COMMENT_MARK).unwrap_or(r).strip_prefix(':').map(str::trim)
}

impl Request {
    /// The open pull request card is this request: nothing new has to be asked for it. Not when the answer did not arrive, or
    /// when the approval can no longer be used.
    fn covers_card(&self) -> bool {
        self.phase == Phase::Awaiting || self.is_merge() && self.phase != Phase::Failed && !self.cleared()
    }
    pub(crate) fn about(&self, spec: &str) -> bool {
        self.is_merge_request() && spec.eq_ignore_ascii_case(&self.reference)
    }
}

/// The request about pull request `spec` that waits for the user.
pub(crate) fn merge_asked(all: &[Request], spec: &str) -> Option<String> {
    all.iter().find(|r| r.phase == Phase::Awaiting && r.about(spec)).map(|r| r.id.clone())
}

/// What MUTHUR itself knows of the deliveries: the runs of the recurring tasks, and what the user accepted under To verify.
/// What cannot be read is empty here: then nothing is known to be gone.
#[derive(Default)]
pub(crate) struct Accepted {
    runs: std::sync::Arc<Vec<crate::rec::Run>>,
    keys: std::sync::Arc<Map<String, Value>>,
}

impl Accepted {
    fn load(home: &Path) -> Self {
        Self { runs: crate::rec::runs(home).unwrap_or_default(), keys: crate::done::accepted(home) }
    }

    /// The user accepted the delivery `r` belongs to, or its run ended with nothing to accept.
    fn gone(&self, r: &Request) -> bool {
        let Some(task) = &r.task else { return false };
        let run = crate::rec::run_of(&self.runs, r).is_some_and(|run| {
            run.finished_at.is_some() && (run.outcome != Some(crate::rec::Outcome::Delivered) || self.keys.contains_key(&format!("{}/{}", run.project, run.reference())))
        });
        let secs = |t: &str| t.parse::<Timestamp>().ok().map(|t| t.as_second());
        // `DoneItem::key`: of a task that was reopened since, only what was asked before it was closed belongs to that delivery
        let closed = || self.keys.keys().filter_map(|k| secs(k.strip_prefix(&r.project)?.strip_prefix('/')?.strip_prefix(task.as_str())?.strip_prefix('@')?));
        run || secs(r.made_at()).is_some_and(|made| closed().any(|at| at >= made))
    }

    /// The delivery `r` belongs to waits under To verify (`done`).
    fn waits(&self, r: &Request, done: &[crate::done::DoneItem]) -> bool {
        let run = crate::rec::run_of(&self.runs, r).map(crate::rec::Run::reference);
        done.iter().any(|d| d.project == r.project && (r.task.as_ref() == Some(&d.id) || run.as_ref() == Some(&d.id)))
    }
}

#[derive(Clone, Default)]
pub struct Store {
    pub counter: u64,
    pub requests: Vec<Request>,
}

pub fn load(home: &Path) -> Result<Vec<Request>, String> {
    storage::load(home)
}
/// The stored requests that `mu action list` shows (`Request::listed`), oldest first. The app gets the same ones (`join`).
pub(crate) fn listed(home: &Path) -> Result<Vec<Request>, String> {
    let accepted = Accepted::load(home);
    Ok(load(home)?.into_iter().filter(|r| r.listed(&accepted)).collect())
}
pub(crate) fn peek(home: &Path) -> Vec<Request> {
    storage::peek(home)
}
pub(crate) fn update<T>(home: &Path, f: impl FnOnce(&mut Store) -> Result<T, String>) -> Result<T, String> {
    storage::access(home, f)
}

pub fn get(home: &Path, id: &str) -> Result<Request, String> {
    load(home)?.into_iter().find(|r| r.id == id).ok_or_else(|| refuse(not_listed(home, id)))
}

/// Why `id` is not in actions.json: it never existed, or it is over and left the list. Call it without the store's lock.
pub(crate) fn not_listed(home: &Path, id: &str) -> String {
    match storage::departed(home, id) {
        Some(r) if r.unanswered() => format!("{id} was withdrawn before the user answered it. mu action history {id} shows it"),
        Some(r) => {
            let note = if r.result_note.is_empty() || r.local_execution() { String::new() } else { format!(": {}", r.result_note) };
            format!("{id} is {} and no longer in the list{note}. Nothing is left to do for it; mu action history {id} shows every step", r.phase.label())
        }
        None => format!("no request '{id}' - run mu action list"),
    }
}

/// The last revision of a request that is over and left actions.json.
pub(crate) fn departed(home: &Path, id: &str) -> Option<Request> {
    storage::departed(home, id)
}

/// Append a request as `action::submit` leaves an answer: open, MUTHUR not told yet. Production records through
/// `action::submit`; this is for tests and for a `Runner` that does not persist.
pub fn record(home: &Path, kind: &str, reference: &str, project: &str, task: Option<&str>, response: &str, sha: Option<&str>) -> Result<Request, String> {
    update(home, |st| {
        st.counter += 1;
        let r = Request {
            id: format!("r{}", st.counter),
            kind: kind.into(),
            reference: reference.into(),
            project: project.into(),
            task: task.map(String::from),
            response: response.into(),
            sha: sha.map(String::from),
            recorded_at: now(),
            ..Default::default()
        };
        st.requests.push(r.clone());
        Ok(r)
    })
}

/// Requests MUTHUR has not been told about yet.
pub fn pending_for_mu(home: &Path) -> Result<Vec<Request>, String> {
    Ok(load(home)?.into_iter().filter(|r| r.status() == "recorded" || r.untold_news()).collect())
}

/// Mark `ids` told (via watch | stop-hook | terminal) unless already told. Returns the ids that changed.
pub fn mark_mu_notified(home: &Path, ids: &[String], via: &str) -> Result<Vec<String>, String> {
    update(home, |st| {
        let mut done = vec![];
        for r in st.requests.iter_mut().filter(|r| ids.contains(&r.id) && r.mu_notified_at.is_empty()) {
            r.mu_notified_at = now();
            r.mu_notified_via = via.into();
            done.push(r.id.clone());
        }
        Ok(done)
    })
}

/// The requests of one task that MUTHUR or its worker still has (oldest first).
pub fn open_for_task(home: &Path, project: &str, task: &str) -> Result<Vec<Request>, String> {
    Ok(load(home)?.into_iter().filter(|r| r.project == project && r.task.as_deref() == Some(task) && r.phase == Phase::Open && !r.local_execution()).collect())
}

// ---- how a request ends, and when it leaves ----

/// Days a finished request stays when it has no task, or when its task is neither seen open nor closed.
pub const KEEP_DAYS: i64 = 14;

/// What one refresh positively saw. Only these facts end or remove a request: an item missing from a result, or a
/// failed lookup, is never one of them (pull request cards aside, see `withdraw_gone`).
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Observed {
    /// (project, task id, closed_at) of the tasks reported as closed.
    pub closed_tasks: Vec<(String, String, String)>,
    /// (project, task id) of MUTHUR's tasks reported as open.
    pub open_tasks: Vec<(String, String)>,
    /// (project, duty id, due, task id) of the duty occurrences that exist.
    pub occurrences: Vec<(String, String, String, String)>,
    /// The projects of which every lookup succeeded, so their pull requests are the complete list of open cards, each with
    /// when the reading began. A request made after that says nothing by being absent.
    pub complete: Vec<(String, String)>,
    /// Every registered project.
    pub projects: Vec<String>,
}

/// `task` was closed at or after `r` was recorded.
pub(crate) fn closed_since(seen: &Observed, r: &Request, task: &str, local: &jiff::tz::TimeZone) -> bool {
    closed_after(seen, &r.project, task, &r.recorded_at, local)
}

fn closed_after(seen: &Observed, project: &str, task: &str, since: &str, local: &jiff::tz::TimeZone) -> bool {
    seen.closed_tasks.iter().any(|(p, i, at)| p == project && i == task && (since.is_empty() || ts(at, local).zip(ts(since, local)).is_some_and(|(c, s)| c >= s)))
}

pub(crate) fn ts(s: &str, local: &jiff::tz::TimeZone) -> Option<Timestamp> {
    (!s.is_empty()).then(|| status::parse_ts(s, local).ok()).flatten()
}

/// How a request ends by itself: the refresh saw its task closed after it was recorded. `mu action done` ends the rest.
/// An answer MUTHUR was not told about yet waits for that: a later refresh ends it.
fn complete_closed(st: &mut Store, seen: &Observed, local: &jiff::tz::TimeZone) {
    for r in st.requests.iter_mut().filter(|r| r.phase == Phase::Open && !r.local_execution()) {
        let unheard = r.on_decision() && r.on_its_way();
        if !unheard && r.task.as_ref().is_some_and(|id| closed_since(seen, r, id, local)) {
            r.end("Its task is closed");
        }
    }
}

/// Remove the entries that are over; returns their ids. `cards`: (project, `<owner/repo>#<n>`) of the open pull request cards.
///
/// One rule for everything the user did: an entry that is Done, withdrawn, or that the user dismissed, leaves once the
/// user accepted its task under To verify, or the refresh saw the task closed with nothing to accept. For a recurring task
/// the same goes for the run it belongs to (`Accepted`). While its task is open or waits under To verify (`done`) it stays,
/// however old it is. `KEEP_DAYS` after it ended is the limit for one without a task, and for one
/// whose task a complete reading does not show (deleted, or its project is no longer registered). A PR's entries stay while
/// the PR is an open card. A start, stop or queue change that worked never gets here: `action::submit` removes it at once.
/// Everything else stays: somebody still has it, or it failed and nobody dismissed it. The history keeps all of it.
pub(crate) fn prune(st: &mut Store, seen: &Observed, accepted: &Accepted, done: &[crate::done::DoneItem], cards: &[(String, String)], now: Timestamp, local: &jiff::tz::TimeZone) -> Vec<String> {
    let old = |r: &Request| ts(r.ended_at(), local).is_some_and(|t| now.as_second() - t.as_second() > KEEP_DAYS * 86400);
    let unseen = |r: &Request, task: &str| {
        !seen.projects.contains(&r.project) || seen.complete.iter().any(|(p, _)| *p == r.project) && !seen.open_tasks.iter().any(|(p, t)| *p == r.project && t == task)
    };
    let over = |r: &Request| {
        let up = r.is_merge_request() && cards.iter().any(|(_, spec)| r.about(spec));
        let gone = match &r.task {
            // by when it was asked: the user may have answered after the task was closed
            Some(t) => accepted.gone(r) || !accepted.waits(r, done) && (closed_after(seen, &r.project, t, r.made_at(), local) || old(r) && unseen(r, t)),
            None => old(r),
        };
        !up && gone
    };
    let leaves = |r: &Request| match r.phase {
        Phase::Sending => false,
        // `withdraw_gone` ends it first
        Phase::Awaiting => false,
        // a drop closes its task at once, so it waits here until MUTHUR was told (or it is old)
        Phase::Done if r.untold_news() => old(r),
        Phase::Done | Phase::Withdrawn => over(r),
        Phase::Open | Phase::Failed => r.cleared() && over(r),
    };
    let gone: Vec<String> = st.requests.iter().filter(|r| leaves(r)).map(|r| r.id.clone()).collect();
    st.requests.retain(|r| !gone.contains(&r.id));
    gone
}

/// A pending request is withdrawn when its task was seen closed. A merge request also when a complete reading
/// of its project (`Observed::complete`) that began after it does not list its pull request any more, or the project is gone; a question is in this store alone, so no lookup
/// says anything about it. `cards` as in `prune`.
fn withdraw_gone(st: &mut Store, seen: &Observed, cards: &[(String, String)], local: &jiff::tz::TimeZone) {
    for r in st.requests.iter_mut().filter(|r| r.phase == Phase::Awaiting && r.kind != crate::permit::KIND) {
        let closed = r.task.as_ref().is_some_and(|id| closed_since(seen, r, id, local));
        let up = cards.iter().any(|(p, spec)| *p == r.project && r.about(spec));
        let secs = |t: &str| ts(t, local).map(|t| t.as_second());
        let read = seen.complete.iter().any(|(p, at)| *p == r.project && secs(&r.asked_at).is_none_or(|asked| secs(at).is_some_and(|at| asked < at)));
        if if r.is_merge_request() { !up && (closed || read || !seen.projects.contains(&r.project)) } else { closed } {
            r.withdraw("Its answer is not needed any more");
        }
    }
}

/// One pending request per pull request card. The questions are requests already.
fn ask_for_cards<'a>(st: &mut Store, items: impl Iterator<Item = &'a Item>) {
    for (it, spec) in items.filter_map(|it| Some((it, it.pr.as_ref()?))) {
        let last = st.requests.iter().rfind(|r| r.about(spec));
        if !last.is_some_and(Request::covers_card) {
            ask_for_merge(st, it, spec, json!({"operation": "merge", "approved": false}));
        }
    }
}

/// Put pull request `spec`, shown as `it`, before the user. It takes the place of the last request about it.
pub(crate) fn ask_for_merge(st: &mut Store, it: &Item, spec: &str, binding: Value) -> Request {
    let replaces = st.requests.iter().rfind(|r| r.about(spec)).map(|r| r.id.clone());
    st.counter += 1;
    let r = Request {
        id: format!("r{}", st.counter),
        kind: "approval".into(),
        project: it.project.clone(),
        reference: spec.into(),
        task: it.task.clone(),
        binding,
        subject: it.to_json(),
        replaces,
        asked_at: now(),
        phase: Phase::Awaiting,
        ..Default::default()
    };
    st.requests.push(r.clone());
    r
}

/// Bring the requests in line with a new reading of the projects `fresh`. Never infer that something is over from its
/// absence: only what that reading positively saw closed (`Inbox::observed`) ends a request (`complete_closed`) or removes
/// one (`prune`). An older reading decides nothing.
pub fn settle(ib: &Inbox, ctx: &Ctx, fresh: &[String]) -> Result<(), String> {
    let home = &ctx.home;
    let mut seen = ib.observed.clone();
    seen.closed_tasks.retain(|t| fresh.contains(&t.0));
    seen.open_tasks.retain(|t| fresh.contains(&t.0));
    seen.occurrences.retain(|t| fresh.contains(&t.0));
    seen.complete.retain(|t| fresh.contains(&t.0));
    crate::action::recover(home)?;
    let sessions = crate::sessions::load(home)?;
    // in a write of its own: the history then holds how each one ended before `prune` takes it out
    let cards: Vec<(String, String)> = ib.items.iter().filter_map(|it| Some((it.project.clone(), it.pr.clone()?))).collect();
    update(home, |st| {
        complete_closed(st, &seen, &ctx.local);
        crate::starts::settle(st, &seen, &sessions, &ctx.local);
        withdraw_gone(st, &seen, &cards, &ctx.local);
        crate::action::expire(st);
        ask_for_cards(st, ib.items.iter().filter(|it| fresh.contains(&it.project)));
        Ok(())
    })?;
    update(home, |st| {
        prune(st, &seen, &Accepted::load(home), &ib.done, &cards, ctx.now, &ctx.local);
        Ok(())
    })
}

/// Join the inbox with the requests as they are now, once for all clients, including when a submitted subject disappeared
/// from the tasks. Changes nothing.
pub fn join(ib: &mut Inbox, home: &Path) -> Result<(), String> {
    let all = load(home)?;
    ib.order = all.iter().map(|r| (r.project.clone(), r.row().to_string())).collect();
    // A question is listed while it waits. An approval takes its pull request off the list, unless the user was asked again
    // since; feedback on it does not.
    ib.items.retain(|it| match &it.pr {
        None => all.iter().any(|r| r.id == it.reference && r.open_question()),
        Some(spec) => !all.iter().rfind(|r| r.about(spec)).is_some_and(|r| !r.unanswered() && r.covers_card()),
    });
    let accepted = Accepted::load(home);
    let mut seen_starts = std::collections::HashSet::new();
    for r in all.into_iter().rev() {
        if r.kind == "start" && !seen_starts.insert((r.project.clone(), r.reference.clone())) {
            continue;
        }
        if r.over() {
            if r.listed(&accepted) {
                ib.over.push(r.into());
            }
            continue;
        }
        // permissions are read with the workers, more often than this
        if r.unanswered() || r.kind == crate::permit::KIND {
            continue;
        }
        // Keep provider rows: their phase is independent of the instruction. Clients attach the durable instruction
        // there, or show its retained subject when provider data no longer contains a row.
        ib.actions.push(r)
    }
    ib.actions.reverse();
    // stable: of those that ended in the same second the later request comes first
    ib.over.sort_by(|a, b| b.ended_at().cmp(a.ended_at()));
    Ok(())
}

#[cfg(test)]
pub(crate) fn sync(ib: &mut Inbox, ctx: &Ctx, fresh: &[&str]) {
    settle(ib, ctx, &fresh.iter().map(|p| p.to_string()).collect::<Vec<_>>()).unwrap();
    join(ib, &ctx.home).unwrap();
}

// ---- mu.json: coordinator runtime flags ----

fn mu_flags(path: &Path) -> Result<std::sync::Arc<Map<String, Value>>, String> {
    crate::store::read(path, |text| serde_json::from_str(text.unwrap_or("{}")).map_err(|e| format!("{}: {e}", path.display())))
}

/// Best-effort reads can show empty flags. Updates must preserve unreadable files.
pub fn mu_state(home: &Path) -> Value {
    Value::Object(mu_flags(&state_dir(home).join(MU_FILE)).map(|m| (*m).clone()).unwrap_or_default())
}

pub fn set_mu_state(home: &Path, f: impl FnOnce(&mut Map<String, Value>)) -> Result<(), String> {
    let dir = state_dir(home);
    let _l = lock(&dir, "mu")?;
    let path = dir.join(MU_FILE);
    let old = mu_flags(&path)?;
    let mut v = (*old).clone();
    f(&mut v);
    if v == *old {
        return Ok(());
    }
    // Only titlebar context updates can wait.
    fn flags(m: &Map<String, Value>) -> impl Iterator<Item = (&String, &Value)> {
        m.iter().filter(|(k, _)| !k.starts_with("context_"))
    }
    let bytes = serde_json::to_vec_pretty(&v).map_err(|e| e.to_string())?;
    if flags(&old).ne(flags(&v)) {
        crate::store::save(&path, v, &bytes)?;
        crate::observe::changed();
    } else {
        crate::store::later(&path, v, bytes);
    }
    Ok(())
}

// ---- what MUTHUR is told ----

/// A response of the user as MUTHUR is told it, in one line with all it needs to act on it: what was asked, the answer and
/// exactly what an approval covers.
pub fn told(r: &Request) -> String {
    let flat = |s: &str, max: usize| {
        let t = s.split_whitespace().collect::<Vec<_>>().join(" ");
        if t.chars().count() > max {
            t.chars().take(max).collect::<String>() + &format!("... (all of it: mu action show {})", r.id)
        } else {
            t
        }
    };
    let what = r.task.as_deref().filter(|t| !t.is_empty()).unwrap_or(&r.reference);
    let mut out = format!("{} {what} {} ({})", r.id, r.kind, r.project);
    if r.reference != what {
        out += &format!(" {}", r.reference);
    }
    if let Some(q) = r.subject["title"].as_str().filter(|q| !q.is_empty()) {
        out += &format!(", asked \"{}\"", flat(q, 200));
    }
    out += &format!(": {}", flat(&r.response, 1500));
    if r.is_news() {
        let done = if r.kind == "adopt" { "it is one of your tasks now" } else { "it is closed" };
        let how = match r.recorded_by {
            Some(By::App) => " by the user's click".into(),
            Some(By::Muthur) => " on the user's word in the chat".into(),
            Some(by) => format!(" by the user {}", by.place()),
            None => String::new(),
        };
        return out + &format!(" -- already done{how}, {done}: nothing to carry out");
    }
    // what became of the note on its task, when that failed
    if r.on_decision() && !r.result_note.is_empty() {
        out += &format!(" -- {}", flat(&r.result_note, 400));
    }
    if !r.is_approval() {
        return if r.kind == "approval" || r.binding["scope"].is_string() { out + " -- not a yes: it approves nothing" } else { out };
    }
    if let Some(scope) = r.binding["scope"].as_str() {
        out += &format!(" -- covers exactly: {}", flat(scope, 400));
    }
    if let Some(d) = &r.digest {
        out += &format!(", content digest {d}");
    }
    if let (true, Some(sha)) = (r.is_merge(), &r.sha) {
        out += &format!(" -- covers head {sha}");
    }
    out
}

/// The answers MUTHUR has not been told about, for the hook that tells it (`via`: watch | stop-hook), which are then marked as
/// told. None: there are none.
pub fn tell_mu(home: &Path, via: &str) -> Result<Option<String>, String> {
    let new = pending_for_mu(home)?;
    if new.is_empty() {
        return Ok(None);
    }
    let ids = mark_mu_notified(home, &new.iter().map(|r| r.id.clone()).collect::<Vec<_>>(), via)?;
    let part = |head: &str, news: bool| {
        let lines: Vec<String> = new.iter().filter(|r| ids.contains(&r.id) && r.is_news() == news).map(told).collect();
        (!lines.is_empty()).then(|| format!("{head}:\n{}", lines.join("\n")))
    };
    let parts: Vec<String> = [part("New responses from the user (mu help requests)", false), part("Already done, for your information", true)].into_iter().flatten().collect();
    Ok((!parts.is_empty()).then(|| parts.join("\n")))
}

// ---- shutdown ----

/// What MUTHUR needs to know to decide about its workers and to lose nothing.
const SHUTDOWN_FACTS: &str = "No worker starts until the next session. mu shutdown done stops the workers above; when one is busy, the app names it to the user first, who can cancel. The next mu startup lists the stopped ones, and mu agent start goes on with their conversation; after mu agent stop a new worker has only the task's notes and files. What only this session knows is lost with it, unless it is in a task or in state/handoff.md, which the next session is given. After the workers, this session is closed too, in the middle of its turn.";

/// The registered workers and what each one does now. `messages`: MUTHUR can reach it while it runs.
fn workers(home: &Path) -> Result<Vec<Value>, String> {
    let states = crate::agents::current_workers(home);
    let row = |w: crate::sessions::Session| {
        let messages = crate::adapters::agent(w.agent_id()).is_some_and(|a| a.abilities().messages);
        let state = states.get(&(w.project.clone(), w.task.clone())).map_or("gone", String::as_str);
        json!({"project": w.project, "task": w.task, "state": state, "messages": messages})
    };
    Ok(crate::sessions::load(home)?.into_iter().filter(|x| x.role == "worker" && !x.ended()).map(row).collect())
}

fn set_shutdown(home: &Path, to: &str) -> Result<(), String> {
    // only the user changes that, in the window
    if mu_state(home)["shutdown"] == crate::agents::closing::CLOSING {
        return Err(refuse("the user is closing the app: its window asks them, nothing was changed"));
    }
    set_mu_state(home, |m| drop(m.insert("shutdown".into(), json!(to))))
}

/// `mu shutdown begin`.
pub fn shutdown_begin(home: &Path) -> Result<Value, String> {
    set_shutdown(home, "requested")?;
    Ok(json!({"shutdown": "requested", "workers": workers(home)?, "next": SHUTDOWN_FACTS}))
}

/// `mu shutdown done`.
pub fn shutdown_done(home: &Path) -> Result<Value, String> {
    let workers = workers(home)?;
    set_shutdown(home, "ready")?;
    Ok(json!({"shutdown": "ready", "workers": workers}))
}

/// `mu shutdown clear`.
pub fn shutdown_clear(home: &Path) -> Result<Value, String> {
    set_shutdown(home, "")?;
    Ok(json!({"shutdown": ""}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_home(tag: &str) -> Option<std::path::PathBuf> {
        if std::env::var("MU_STATE_DIR").is_ok_and(|s| !s.is_empty()) {
            return None;
        }
        let home = std::env::temp_dir().join(format!("mu-ledger-{tag}-{}", std::process::id()));
        std::fs::remove_dir_all(&home).ok();
        std::fs::create_dir_all(state_dir(&home)).unwrap();
        Some(home)
    }

    fn rec(home: &Path, r: &str, resp: &str) -> Request {
        record(home, "decision", r, "p", Some("p-1"), resp, None).unwrap()
    }

    #[test]
    fn an_answer_from_a_channel_that_is_gone_stays_as_it_is() {
        let Some(home) = temp_home("gone") else { return };
        let id = "r1".to_string();
        update(&home, |st| {
            st.counter = 1;
            st.requests.push(Request {
                id: id.clone(),
                kind: "decision".into(),
                project: "p".into(),
                phase: Phase::Open,
                response: "User: B".into(),
                recorded_at: now(),
                recorded_by: Some(By::Channel("carrier-pigeon")),
                ..Default::default()
            });
            Ok(())
        })
        .unwrap();
        rec(&home, "p-2", "User: A");
        crate::store::flush(std::time::Duration::from_secs(10));
        crate::store::forget(&home);
        let r = get(&home, &id).unwrap();
        assert_eq!((r.response.as_str(), r.state(), r.to_json()["recorded_by"].as_str()), ("User: B", State::Answered, Some("carrier-pigeon")));
        assert_eq!(r.recorded_by.unwrap().place(), "in carrier-pigeon");
        assert_eq!(serde_json::from_value::<Request>(serde_json::to_value(&r).unwrap()).unwrap(), r);
        std::fs::remove_dir_all(home).ok();
    }

    #[test]
    fn a_phase_is_stored_by_a_key_that_no_rewording_changes() {
        for p in [Phase::Awaiting, Phase::Sending, Phase::Open, Phase::Done, Phase::Failed, Phase::Withdrawn] {
            assert_eq!(Phase::parse(p.key()), p);
            assert_eq!(Request::from_json(&Request { phase: p, ..Default::default() }.to_json()).phase, p);
        }
        // a phase nobody knows grants nothing and is not taken for an answer MUTHUR still has
        assert_eq!(Phase::parse("Reworded"), Phase::Failed);
        assert!(Request::from_json(&json!({"phase": "Reworded", "kind": "approval", "binding": {"operation": "merge", "approved": true}, "ref": "o/r#1", "sha": "a",
            "recorded_at": now()}))
        .merge_rule()
        .is_none());
    }

    #[test]
    fn a_request_only_moves_on_in_its_lifecycle() {
        let merge = |phase, note: &str| Request { binding: json!({"operation": "merge", "approved": true}), result_note: note.into(), ..act("r1", "approval", "o/r#1", None, phase, DAY) };
        for (r, want) in [
            (act("r1", "decision", "q", None, Phase::Awaiting, ""), State::Pending),
            (act("r1", "decision", "q", None, Phase::Withdrawn, ""), State::Withdrawn),
            (act("r1", "decision", "q", None, Phase::Sending, DAY), State::Answered),
            (act("r1", "decision", "q", None, Phase::Open, DAY), State::Answered),
            // a write that failed does not make the answer unsaid
            (act("r1", "decision", "q", None, Phase::Failed, DAY), State::Answered),
            (act("r1", "decision", "q", None, Phase::Done, DAY), State::Resolved),
            (cleared(act("r1", "decision", "q", None, Phase::Failed, DAY)), State::Resolved),
            (merge(Phase::Open, ""), State::Answered),
            (merge(Phase::Done, "merged"), State::Resolved),
        ] {
            assert_eq!(r.state(), want, "{r:?}");
            assert_eq!(r.to_json()["state"], want.key());
        }
        assert!(State::Pending < State::Answered && State::Answered < State::Resolved);
    }

    /// The rules hold for every writer: the store itself refuses a write that breaks one, and keeps what it has.
    #[test]
    fn the_store_refuses_to_change_or_reopen_a_request() {
        let Some(h) = temp_home("rules") else { return };
        let put = |r: Request| {
            update(&h, |st| {
                st.counter += 1;
                let id = format!("r{}", st.counter);
                st.requests.push(Request { id: id.clone(), project: "p".into(), subject: json!({"title": "Which colour?"}), ..r });
                Ok(id)
            })
            .unwrap()
        };
        let change = |id: &str, f: &dyn Fn(&mut Request)| {
            let was = get(&h, id).unwrap();
            let out = update(&h, |st| {
                f(st.requests.iter_mut().find(|r| r.id == id).unwrap());
                Ok(())
            });
            if out.is_err() {
                assert_eq!(get(&h, id).unwrap(), was, "a refused write changes nothing");
            }
            out
        };
        let asked = || put(Request { kind: "decision".into(), reference: "q".into(), phase: Phase::Awaiting, asked_at: DAY.into(), ..Default::default() });
        let answer = |r: &mut Request| (r.phase, r.response, r.recorded_at) = (Phase::Open, "User: blue".into(), DAY.into());

        let id = asked();
        for f in [
            (|r| r.subject = json!({"title": "Which shape?"})) as fn(&mut Request),
            |r| r.kind = "approval".into(),
            |r| r.reference = "q2".into(),
            |r| r.project = "x".into(),
            |r| r.asked_at = LATER.into(),
        ] {
            assert!(change(&id, &f).unwrap_err().contains("is a new request"));
        }
        assert!(
            update(&h, |st| {
                st.requests.clear();
                Ok(())
            })
            .unwrap_err()
            .contains("cannot be removed"),
            "a pending request does not vanish"
        );
        change(&id, &answer).unwrap();
        for f in [(|r| r.response = "User: red".into()) as fn(&mut Request), |r| r.sha = Some("a".into()), |r| r.binding = json!({"approved": true}), |r| r.recorded_at = LATER.into()] {
            assert!(change(&id, &f).unwrap_err().contains("response cannot be changed"));
        }
        assert!(change(&id, &|r| r.phase = Phase::Awaiting).unwrap_err().contains("is answered and cannot become pending"));
        assert!(change(&id, &|r| r.withdraw("late")).unwrap_err().contains("cannot become withdrawn"));
        // how it is carried out goes on beside the exchange
        change(&id, &|r| r.mu_notified_at = LATER.into()).unwrap();
        change(&id, &|r| r.end("Dealt with")).unwrap();
        for phase in [Phase::Awaiting, Phase::Sending, Phase::Open, Phase::Failed, Phase::Withdrawn] {
            assert!(change(&id, &|r| r.phase = phase).is_err(), "resolved is the end: {phase:?}");
        }
        // an answer that could not be delivered is not reopened either
        let id = asked();
        change(&id, &|r| {
            answer(r);
            r.phase = Phase::Failed
        })
        .unwrap();
        assert!(change(&id, &|r| r.phase = Phase::Open).is_err() && change(&id, &|r| r.phase = Phase::Awaiting).is_err());
        let id = asked();
        change(&id, &|r| r.withdraw("changed")).unwrap();
        assert!(change(&id, &answer).unwrap_err().contains("is withdrawn and cannot become answered"));
        std::fs::remove_dir_all(&h).ok();
    }

    #[test]
    fn a_recorded_request_is_told_to_mu_once() {
        let Some(h) = temp_home("rec") else { return };
        let a = rec(&h, "p-q1", "User: option A");
        assert_eq!((a.id.as_str(), a.status()), ("r1", "recorded"));
        assert_eq!(pending_for_mu(&h).unwrap().len(), 1);
        assert_eq!(mark_mu_notified(&h, &["r1".into()], "watch").unwrap(), ["r1"]);
        assert!(mark_mu_notified(&h, &["r1".into()], "terminal").unwrap().is_empty());
        assert!(pending_for_mu(&h).unwrap().is_empty());
        let r = get(&h, "r1").unwrap();
        assert_eq!((r.status(), r.mu_notified_via.as_str()), ("notified", "watch"));
        assert_eq!(open_for_task(&h, "p", "p-1").unwrap().len(), 1);
        assert!(get(&h, "r9").unwrap_err().contains("no request 'r9'"));
        std::fs::remove_dir_all(&h).ok();
    }

    #[test]
    fn approval_detection() {
        let r = |kind: &str, resp: &str| Request { kind: kind.into(), response: resp.into(), ..Default::default() };
        assert!(Request { binding: json!({"approved": true}), ..r("approval", "User: approved") }.is_approval());
        assert!(!r("approval", "User: approved").is_approval(), "what the text says grants nothing");
        assert!(!r("decision", "User: approved").is_approval());
        assert_eq!(answer_of("User (own words): why?"), Some("why?"));
        assert_eq!(answer_of("no prefix"), None);
    }

    #[test]
    fn every_revision_is_logged_and_history_survives_pruning() {
        let Some(h) = temp_home("history") else { return };
        rec(&h, "p-q1", "User: A");
        mark_mu_notified(&h, &["r1".into()], "watch").unwrap();
        let note = |h: &Path, text: &str| {
            update(h, |st| {
                st.requests[0].result_note = text.into();
                Ok(())
            })
            .unwrap()
        };
        note(&h, "third");
        let dir = state_dir(&h);
        let log = std::fs::read_to_string(dir.join(HISTORY_FILE)).unwrap();
        assert_eq!(log.lines().count(), 3);
        let hist = history(&h, "r1").unwrap();
        let revs: Vec<u64> = hist.as_array().unwrap().iter().map(|e| e["action"]["revision"].as_u64().unwrap()).collect();
        assert_eq!(revs, [1, 2, 3]);
        assert_eq!(hist[2]["action"]["result_note"], "third");
        assert_eq!(get(&h, "r1").unwrap().revision, 3);
        // an unchanged write appends nothing
        update(&h, |_| Ok(())).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join(HISTORY_FILE)).unwrap().lines().count(), 3);
        // a crash between the log and actions.json repeats a revision; a torn last line is skipped
        let dup = log.lines().last().unwrap();
        std::fs::write(dir.join(HISTORY_FILE), format!("{log}{dup}\n{{\"id\":\"r1\",\"rev")).unwrap();
        assert_eq!(history(&h, "r1").unwrap().as_array().unwrap().len(), 3);
        // the next append starts on a fresh line: the torn one stays skipped, the new revision is whole
        note(&h, "after a torn line");
        let hist = history(&h, "r1").unwrap();
        assert_eq!(hist.as_array().unwrap().len(), 4);
        assert_eq!(hist[3]["action"]["result_note"], "after a torn line");
        update(&h, |st| {
            st.requests.clear();
            Ok(())
        })
        .unwrap();
        assert!(get(&h, "r1").is_err());
        assert_eq!(history(&h, "r1").unwrap().as_array().unwrap().len(), 4, "history of a pruned action stays readable");
        assert!(history(&h, "r9").is_err(), "unknown everywhere: refused");
        std::fs::remove_dir_all(&h).ok();
    }

    #[test]
    fn interrupted_snapshot_replays_committed_ids_and_revisions() {
        let Some(h) = temp_home("interrupted") else { return };
        let dir = state_dir(&h);
        rec(&h, "q1", "A");
        crate::store::forget(&h);
        let stale = std::fs::read(dir.join(FILE)).unwrap();
        rec(&h, "q2", "B");
        mark_mu_notified(&h, &["r2".into()], "watch").unwrap();
        // ended before the snapshot followed the history
        crate::store::forget(&h);
        std::fs::write(dir.join(FILE), stale).unwrap();
        assert_eq!(get(&h, "r2").unwrap().mu_notified_via, "watch");
        assert_eq!(rec(&h, "q3", "C").id, "r3");
        std::fs::remove_dir_all(h).ok();
    }

    #[test]
    fn ids_are_never_reused_after_pruning() {
        let Some(h) = temp_home("counter") else { return };
        rec(&h, "p-q1", "User: A");
        rec(&h, "p-q2", "User: B");
        update(&h, |st| {
            st.requests.clear();
            Ok(())
        })
        .unwrap();
        assert!(load(&h).unwrap().is_empty());
        assert_eq!(rec(&h, "p-q3", "User: C").id, "r3");
        // writers cannot invent or reuse an ID
        assert!(update(&h, |st| {
            st.requests.push(Request { id: "r1".into(), ..Default::default() });
            Ok(())
        })
        .is_err());
        assert!(update(&h, |st| {
            let r = st.requests[0].clone();
            st.requests.push(r);
            st.requests[1].response = "x".into();
            Ok(())
        })
        .is_err());
        assert_eq!(load(&h).unwrap().len(), 1);
        std::fs::remove_dir_all(&h).ok();
    }

    #[test]
    fn concurrent_writers_lose_nothing() {
        let Some(h) = temp_home("concurrent") else { return };
        std::thread::scope(|s| {
            for t in 0..4 {
                let h = &h;
                s.spawn(move || {
                    for i in 0..15 {
                        record(h, "decision", &format!("p-q{t}-{i}"), "p", None, "User: x", None).unwrap();
                    }
                });
            }
        });
        let all = load(&h).unwrap();
        assert_eq!(all.len(), 60);
        let mut ids: Vec<String> = all.iter().map(|r| r.id.clone()).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), 60);
        assert_eq!(std::fs::read_to_string(state_dir(&h).join(HISTORY_FILE)).unwrap().lines().count(), 60);
        std::fs::remove_dir_all(&h).ok();
    }

    fn act(id: &str, kind: &str, reference: &str, task: Option<&str>, phase: Phase, at: &str) -> Request {
        Request {
            id: id.into(),
            kind: kind.into(),
            reference: reference.into(),
            project: "p".into(),
            task: task.map(String::from),
            phase,
            recorded_at: at.into(),
            closed_at: if phase == Phase::Done { at.into() } else { String::new() },
            failed_at: if phase == Phase::Failed { at.into() } else { String::new() },
            revision: 1,
            ..Default::default()
        }
    }
    fn cleared(mut r: Request) -> Request {
        r.binding = json!({crate::action::CLEARED: r.recorded_at});
        r
    }

    /// `open`: the pull requests whose cards are open.
    fn pruned(requests: Vec<Request>, seen: &Observed, open: &[&str]) -> Vec<String> {
        let cards: Vec<(String, String)> = open.iter().map(|spec| ("p".to_string(), spec.to_string())).collect();
        let mut gone = prune(&mut Store { counter: 99, requests }, seen, &Accepted::default(), &[], &cards, "2026-12-18T12:00:00Z".parse().unwrap(), &jiff::tz::TimeZone::UTC);
        gone.sort();
        gone
    }
    fn closed(ids: &[&str]) -> Observed {
        Observed { closed_tasks: ids.iter().map(|i| ("p".to_string(), i.to_string(), LATER.to_string())).collect(), ..Default::default() }
    }

    const DAY: &str = "2026-12-17T10:00:00Z";
    const LATER: &str = "2026-12-17T11:00:00Z";
    const OLD: &str = "2026-12-01T10:00:00Z";

    /// A no, or the user's own words, must never read like an approval.
    #[test]
    fn what_mu_is_told_covers_something_only_after_a_yes() {
        let r = |response: &str, approved: bool| Request {
            id: "r1".into(),
            kind: "approval".into(),
            project: "p".into(),
            reference: "p-1.1".into(),
            task: Some("p-1".into()),
            response: response.into(),
            digest: Some("d1".into()),
            subject: json!({"title": "Send it?"}),
            binding: json!({"scope": "mail: v3", "approved": approved}),
            ..Default::default()
        };
        assert_eq!(told(&r("User: approved", true)), "r1 p-1 approval (p) p-1.1, asked \"Send it?\": User: approved -- covers exactly: mail: v3, content digest d1");
        for no in ["User: rejected: too early", "User (own words): Yes, but not now"] {
            let t = told(&r(no, false));
            assert!(t.ends_with(&format!("{no} -- not a yes: it approves nothing")) && !t.contains("covers"), "{t}");
        }
    }

    #[test]
    fn an_open_request_is_done_when_its_task_is_seen_closed() {
        let told = |r: Request| Request { mu_notified_at: DAY.into(), ..r };
        let reqs = || {
            vec![
                told(act("r1", "decision", "p-1", Some("p-1"), Phase::Open, DAY)),
                told(act("r2", "decision", "p-2", Some("p-2"), Phase::Open, DAY)),
                act("r3", "comment", "o/r#3", Some("p-3"), Phase::Open, DAY),
                act("r4", "rework", "p-4", Some("p-4"), Phase::Open, DAY),
                Request { binding: json!({"operation": "merge", "approved": true}), ..act("r5", "approval", "o/r#5", Some("p-5"), Phase::Open, DAY) },
                act("r6", "decision", "p-1", Some("p-1"), Phase::Failed, DAY),
                // MUTHUR does not know these answers yet
                act("r7", "decision", "p-1", Some("p-1"), Phase::Open, DAY),
                act("r8", "approval", "p-1", Some("p-1"), Phase::Open, DAY),
            ]
        };
        let done = |seen: &Observed| {
            let mut st = Store { counter: 9, requests: reqs() };
            complete_closed(&mut st, seen, &jiff::tz::TimeZone::UTC);
            st.requests.iter().filter(|r| r.phase == Phase::Done).map(|r| r.id.clone()).collect::<Vec<_>>()
        };
        assert!(done(&Observed::default()).is_empty(), "nothing seen: nothing ends");
        assert_eq!(done(&closed(&["p-1", "p-3", "p-4", "p-5"])), ["r1", "r3", "r4", "r5"], "what failed stays failed, and an answer waits until MUTHUR was told");
        // closed before the send-back that reopened it: still in flight
        let early = Observed { closed_tasks: vec![("p".into(), "p-4".into(), "2026-12-17T09:00:00Z".into()), ("other".into(), "p-1".into(), LATER.into())], ..Default::default() };
        assert!(done(&early).is_empty());
    }

    #[test]
    fn what_is_over_leaves_with_its_task_or_after_14_days() {
        let all = || {
            vec![
                act("r1", "decision", "p-1", Some("p-1"), Phase::Done, DAY),
                act("r2", "rework", "p-2", Some("p-2"), Phase::Done, DAY),
                // failed and not dismissed: it stays whatever closes
                act("r3", "comment", "o/r#4", Some("p-4"), Phase::Failed, DAY),
                cleared(act("r4", "decision", "p-1", Some("p-1"), Phase::Failed, DAY)),
                // dismissed while MUTHUR still had it
                cleared(act("r5", "decision", "p-1", Some("p-1"), Phase::Open, DAY)),
                Request { binding: json!({"operation": "merge", "approved": true}), ..act("r6", "approval", "o/r#6", Some("p-6"), Phase::Done, DAY) },
                act("r7", "decision", "p-1", Some("p-1"), Phase::Open, DAY),
                act("r8", "start", "p-8", Some("p-8"), Phase::Sending, DAY),
            ]
        };
        assert!(pruned(all(), &Observed::default(), &[]).is_empty(), "nothing observed and nothing old: keep everything");
        let seen = closed(&["p-1", "p-2", "p-4", "p-6", "p-8"]);
        assert_eq!(pruned(all(), &seen, &[]), ["r1", "r2", "r4", "r5", "r6"]);
        assert_eq!(pruned(all(), &seen, &["o/r#6"]), ["r1", "r2", "r4", "r5"], "never while the PR is an open card");
        let merge = |id: &str, phase| Request { binding: json!({"operation": "merge", "approved": true}), ..act(id, "approval", "o/r#7", None, phase, DAY) };
        // an approval that is still usable stays, also when its task closed early
        assert!(pruned(vec![merge("r1", Phase::Open)], &closed(&["p-1"]), &[]).is_empty());
        // by age: only what is over
        let reqs = vec![
            act("r1", "decision", "p-q1", None, Phase::Done, OLD),
            act("r2", "decision", "p-q2", None, Phase::Done, "2026-12-10T10:00:00Z"),
            act("r3", "queue", "Old but failed", None, Phase::Failed, OLD),
            cleared(act("r4", "start", "p-4", Some("p-4"), Phase::Failed, OLD)),
            act("r5", "decision", "p-q5", None, Phase::Open, OLD),
            act("r6", "approval", "o/r#1", None, Phase::Done, OLD),
        ];
        assert_eq!(pruned(reqs, &Observed::default(), &[]), ["r1", "r4", "r6"]);
    }

    #[test]
    fn what_is_over_stays_as_long_as_its_task_is_open() {
        let reqs = || {
            vec![
                act("r1", "decision", "p-1", Some("p-1"), Phase::Done, OLD),
                act("r2", "decision", "p-2", Some("p-2"), Phase::Done, OLD),
                act("r3", "approval", "o/r#3", None, Phase::Done, OLD),
                act("r4", crate::permit::KIND, "s1", Some("p-1"), Phase::Done, DAY),
            ]
        };
        let read = Observed { projects: vec!["p".into()], open_tasks: vec![("p".into(), "p-1".into())], complete: vec![("p".into(), LATER.into())], ..Default::default() };
        assert_eq!(pruned(reqs(), &read, &[]), ["r2", "r3"], "no task, or one that a complete reading does not show");
        let failed = Observed { complete: vec![], open_tasks: vec![], ..read };
        assert_eq!(pruned(reqs(), &failed, &[]), ["r3"], "a failed reading says nothing about a task");
        // answered only after its task was closed: it belongs to that task all the same
        let late = Request { asked_at: DAY.into(), ..act("r1", "decision", "p-1", Some("p-1"), Phase::Done, "2026-12-17T12:00:00Z") };
        assert_eq!(pruned(vec![late], &closed(&["p-1"]), &[]), ["r1"]);
    }

    #[test]
    fn what_is_over_waits_for_the_user_to_accept_its_task_or_run() {
        use crate::rec::{Outcome, Run};
        let item = |id: &str, at: &str| crate::done::DoneItem { id: id.into(), project: "p".into(), title: String::new(), message: String::new(), closed_at: at.into(), key: format!("p/{id}@{at}") };
        let keys = |keys: &[&str]| Accepted { keys: std::sync::Arc::new(keys.iter().map(|k| (k.to_string(), json!({}))).collect()), ..Default::default() };
        let r = act("r1", "decision", "p-1", Some("p-1"), Phase::Done, DAY);
        let left = |accepted: &Accepted, done: &[crate::done::DoneItem], r: &Request| {
            let mut st = Store { counter: 1, requests: vec![r.clone()] };
            let seen = Observed { projects: vec!["p".into()], complete: vec![("p".into(), LATER.into())], ..closed(&["p-1"]) };
            prune(&mut st, &seen, accepted, done, &[], "2027-02-18T12:00:00Z".parse().unwrap(), &jiff::tz::TimeZone::UTC).len() == 1
        };
        assert!(!left(&keys(&[]), &[item("p-1", LATER)], &r), "it waits under To verify, also after months");
        assert!(left(&keys(&[]), &[item("p-10", LATER)], &r), "closed with nothing to accept");
        assert!(keys(&[&format!("p/p-1@{LATER}")]).gone(&r));
        assert!(!keys(&[&format!("p/p-1@{OLD}")]).gone(&r), "asked after that delivery: the task was sent back or reopened");
        assert!(!keys(&[&format!("p/p-10@{LATER}"), &format!("q/p-1@{LATER}")]).gone(&r));

        let run = |id: &str, outcome: Option<Outcome>, replaces: Option<&str>| Run {
            id: id.into(),
            project: "p".into(),
            task: "p-1".into(),
            date: "2026-12-17".into(),
            title: String::new(),
            started_at: DAY.into(),
            outcome,
            message: String::new(),
            replaces: replaces.map(String::from),
            feedback: None,
            finished_at: outcome.map(|_| LATER.into()),
        };
        let gone = |runs: Vec<Run>, key: &str| Accepted { runs: runs.into(), ..keys(&[key]) }.gone(&r);
        let delivered = || run("a", Some(Outcome::Delivered), None);
        assert!(!gone(vec![run("a", None, None)], "") && !gone(vec![delivered()], "") && gone(vec![delivered()], "p/p-1@a"));
        for nothing in [Outcome::NoWorkNeeded, Outcome::Skipped, Outcome::Cancelled] {
            assert!(gone(vec![run("a", Some(nothing), None)], ""), "{nothing:?}");
        }
        // sent back: the attempt that replaces it is the one to accept
        let again = |outcome| vec![delivered(), Run { started_at: LATER.into(), ..run("b", outcome, Some("a")) }];
        assert!(!gone(again(None), "") && !gone(again(Some(Outcome::Delivered)), "") && gone(again(Some(Outcome::Delivered)), "p/p-1@b"));
        // the recurring task itself was closed while its run waits
        assert!(!left(&Accepted { runs: vec![delivered()].into(), ..Default::default() }, &[item("p-1@a", LATER)], &r));
    }

    #[test]
    fn a_pending_request_is_withdrawn_with_its_task_or_its_card() {
        let withdrawn = |seen: &Observed| {
            let merge = |id: &str, spec: &str| Request { binding: json!({"operation": "merge"}), asked_at: DAY.into(), ..act(id, "approval", spec, None, Phase::Awaiting, "") };
            let seen = &Observed { projects: if seen.projects.is_empty() { vec!["p".into()] } else { seen.projects.clone() }, ..seen.clone() };
            let requests = vec![
                merge("r1", "o/r#1"),
                merge("r2", "o/r#2"),
                act("r3", "decision", "p-1", Some("p-1"), Phase::Awaiting, ""),
                act("r4", "approval", "p-2", Some("p-2"), Phase::Awaiting, ""),
                // only what waits: a real answer stays
                act("r5", "decision", "p-3", Some("p-3"), Phase::Open, DAY),
            ];
            let mut st = Store { counter: 9, requests };
            withdraw_gone(&mut st, seen, &[("p".to_string(), "o/r#1".to_string())], &jiff::tz::TimeZone::UTC);
            st.requests.iter().filter(|r| r.state() == State::Withdrawn).map(|r| r.id.clone()).collect::<Vec<_>>()
        };
        assert!(withdrawn(&Observed::default()).is_empty(), "a refresh with a failed lookup proves nothing");
        assert_eq!(withdrawn(&closed(&["p-2"])), ["r4"], "but a closed task is seen");
        let read = |project: &str, at: &str| withdrawn(&Observed { complete: vec![(project.into(), at.into())], ..Default::default() });
        assert_eq!(read("p", LATER), ["r2"], "a question is in no lookup, so none can miss it");
        assert!(read("p", DAY).is_empty() && read("p", OLD).is_empty(), "a reading that began before it was asked cannot know it");
        assert!(read("q", LATER).is_empty(), "another project says nothing");
        assert_eq!(withdrawn(&Observed { projects: vec!["q".into()], ..Default::default() }), ["r2"], "its project is no longer registered");
        // it stays as history like everything else that is over
        let old = |at| vec![Request { closed_at: String::from(at), ..act("r1", "decision", "p-1", None, Phase::Withdrawn, "") }];
        assert!(pruned(old(DAY), &Observed::default(), &[]).is_empty());
        assert_eq!(pruned(old(OLD), &Observed::default(), &[]), ["r1"]);
    }

    #[test]
    fn a_broken_current_file_is_rebuilt_and_a_missing_one_is_refused() {
        let Some(h) = temp_home("recover") else { return };
        rec(&h, "p-q1", "User: A");
        rec(&h, "p-q2", "User: B");
        mark_mu_notified(&h, &["r1".into(), "r2".into()], "watch").unwrap();
        update(&h, |st| {
            st.requests.retain(|r| r.id != "r2");
            Ok(())
        })
        .unwrap();
        let path = state_dir(&h).join(FILE);
        let log = std::fs::read_to_string(state_dir(&h).join(HISTORY_FILE)).unwrap();
        assert!(log.lines().last().unwrap().contains("\"removed\":true"), "{log}");
        assert_eq!(history(&h, "r2").unwrap().as_array().unwrap().len(), 2, "the marker is not a revision");
        // corrupt: rebuilt from the log without the removed r2; notifications already given are kept
        crate::store::forget(&h);
        std::fs::write(&path, "{\"counter\": 2, \"act").unwrap();
        let all = load(&h).unwrap();
        assert_eq!(all.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), ["r1"]);
        assert!(pending_for_mu(&h).unwrap().is_empty(), "MUTHUR is not told twice");
        assert!(std::fs::read_to_string(state_dir(&h).join("hook.log")).unwrap().contains("rebuilt"));
        crate::store::forget(&h);
        assert!(storage::parse(&std::fs::read_to_string(&path).unwrap()).is_ok(), "the rebuilt state is written back");
        // missing although the history holds actions: refused, never read as empty, and nothing is written
        crate::store::forget(&h);
        std::fs::remove_file(&path).unwrap();
        let log = std::fs::read_to_string(state_dir(&h).join(HISTORY_FILE)).unwrap();
        assert!(load(&h).unwrap_err().contains("is missing"));
        let e = update(&h, |st| {
            st.counter += 1;
            Ok(())
        })
        .unwrap_err();
        assert!(e.contains("actions.json is missing") && e.contains("restore"), "{e}");
        assert!(!path.exists());
        assert_eq!(std::fs::read_to_string(state_dir(&h).join(HISTORY_FILE)).unwrap(), log);
        std::fs::remove_dir_all(&h).ok();
    }

    #[test]
    fn updates_preserve_damaged_mu_state() {
        let Some(h) = temp_home("damaged-mu") else { return };
        let path = state_dir(&h).join(MU_FILE);
        for text in ["{", "[]", "null"] {
            std::fs::write(&path, text).unwrap();
            assert_eq!(mu_state(&h), json!({}));
            assert!(set_mu_state(&h, |m| drop(m.insert("rotate".into(), json!("ready")))).is_err());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        }
        std::fs::remove_dir_all(&h).ok();
    }

    #[test]
    fn mu_state_roundtrip() {
        let Some(h) = temp_home("mu") else { return };
        assert_eq!(mu_state(&h), json!({}));
        set_mu_state(&h, |m| {
            m.insert("rotate".into(), json!("requested"));
        })
        .unwrap();
        set_mu_state(&h, |m| {
            m.insert("context_tokens".into(), json!(5));
        })
        .unwrap();
        assert_eq!(mu_state(&h)["rotate"], "requested");
        assert_eq!(mu_state(&h)["context_tokens"], 5);
        std::fs::remove_dir_all(&h).ok();
    }

    #[test]
    fn a_refresh_ends_an_answer_with_its_task_and_then_removes_it() {
        let Some(h) = temp_home("sync") else { return };
        let c = crate::status::Ctx { home: h.clone(), cfg: json!({}), local: jiff::tz::TimeZone::UTC, now: Timestamp::now(), by: Default::default() };
        let a = record(&h, "decision", "web-7", "web", Some("web-7"), "User: A", None).unwrap();
        let b = record(&h, "decision", "web-8", "web", Some("web-8"), "User (own words): B", None).unwrap();
        let mut ib = crate::inbox::Inbox::default();
        ib.observed.closed_tasks.push(("web".into(), "web-7".into(), now()));
        sync(&mut ib, &c, &["web"]);
        assert_eq!(pending_for_mu(&h).unwrap().len(), 2, "closed before MUTHUR was told: it still hears the answer");
        mark_mu_notified(&h, std::slice::from_ref(&a.id), "test").unwrap();
        ib.actions.clear();
        sync(&mut ib, &c, &["web"]);
        let left: Vec<String> = load(&h).unwrap().into_iter().map(|r| r.id).collect();
        assert_eq!(left, std::slice::from_ref(&b.id), "web-8 was not seen closed: it stays, with nobody's receipt");
        assert_eq!(ib.actions.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), [b.id.as_str()]);
        let hist = history(&h, &a.id).unwrap();
        assert_eq!(hist.as_array().unwrap().last().unwrap()["action"]["phase"], "done");
        std::fs::remove_dir_all(&h).ok();
    }
}
