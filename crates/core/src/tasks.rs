//! The task overview shared by mu-app and `mu inbox`: "MUTHUR tasks" (tasks MUTHUR created,
//! dispatched or adopted, see `status::is_mu`) and the Backlog (everything else open in the projects' task
//! systems that nobody else has, which the user can Adopt or Drop). Pure: built from `mu status` data.
use crate::ledger::{self, Request};
use crate::queue::Own;
use crate::refuse;
use crate::status::TaskState;
use crate::task_system::Task;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;

/// What keeps a task from going on, as far as it is recorded. The queue, the alarm, the briefing and the app all ask
/// `Recorded::waits`; a worker, and whether it works, is a fact beside this. The first one that holds is said.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "on", rename_all = "lowercase")]
pub enum Waits {
    /// The user's answer to a question about it.
    Question,
    /// The user's review of its pull request.
    Review,
    /// A free worker slot, for a start somebody asked for.
    Slot,
    /// Open tasks it depends on, or its subtasks with a question for the user.
    Tasks { ids: Vec<String> },
    /// A day `mu task wait` recorded, and what for.
    Day {
        until: String,
        #[serde(rename = "for")]
        what: String,
    },
    /// An answer of the user is on its way to MUTHUR. No reason not to work on it.
    Answer,
}

impl Waits {
    /// The user's turn.
    pub fn is_users(&self) -> bool {
        matches!(self, Waits::Question | Waits::Review)
    }
    /// What it waits for that is nobody's turn here: "for p-1, p-2", "until 2027-01-08 for the vendor".
    pub fn elsewhere(&self) -> Option<String> {
        match self {
            Waits::Tasks { ids } => Some(format!("for {}", ids.join(", "))),
            Waits::Day { until, what } => Some(format!("until {until} for {what}")),
            _ => None,
        }
    }
}

/// May a worker work on a task that waits for this? Then one is missed on a task in progress, and a Ready task starts.
pub fn may_go_on(waits: Option<&Waits>) -> bool {
    matches!(waits, None | Some(Waits::Answer))
}

/// The key in mu.json of what `mu task wait` recorded: {"<project>:<task>": {until, for}}.
const DAYS: &str = "waits";
/// The furthest `mu task wait` reaches: then somebody has to look again.
const WAIT_DAYS: i32 = 31;

/// What MUTHUR itself has recorded about tasks: the requests, the days of `mu task wait`, and which are its own.
pub struct Recorded {
    pub requests: Vec<Request>,
    days: Value,
    own: Result<BTreeMap<String, Own>, String>,
}

impl Recorded {
    pub fn new(home: &Path, requests: Vec<Request>) -> Recorded {
        Recorded { requests, days: ledger::mu_state(home)[DAYS].clone(), own: crate::queue::load(home).map(|q| q.own) }
    }

    #[cfg(test)]
    pub(crate) fn of(project: &str, own: &[&str]) -> Recorded {
        let own = own.iter().map(|id| id.to_string()).collect();
        Recorded { requests: vec![], days: Value::Null, own: Ok(BTreeMap::from([(project.to_string(), own)])) }
    }

    /// The project's tasks that are MUTHUR's (`queue::own`).
    pub fn own(&self, project: &str) -> Result<Own, String> {
        Ok(self.own.as_ref().map_err(String::clone)?.get(project).cloned().unwrap_or_default())
    }

    pub fn load(home: &Path) -> Result<Recorded, String> {
        Ok(Recorded::new(home, ledger::load(home)?))
    }

    /// What the open task `t` of `project` waits for; None: nothing that is recorded. `issues`: the project's tasks.
    pub fn waits(&self, project: &str, t: &Task, issues: &[Task]) -> Option<Waits> {
        let own: Vec<(&str, &Request)> = self.requests.iter().filter(|r| r.project == project).filter_map(|r| Some((r.task.as_deref()?, r))).collect();
        let about = |ok: fn(&Request) -> bool| own.iter().any(|(id, r)| *id == t.id && ok(r));
        if about(Request::open_question) {
            return Some(Waits::Question);
        }
        if crate::status::pr_ready(t) {
            return Some(Waits::Review);
        }
        if about(Request::waits_for_slot) {
            return Some(Waits::Slot);
        }
        // a blocker this project does not have counts as open
        let mut ids: Vec<String> = t.blocked_by.iter().filter(|b| !issues.iter().any(|x| x.id == **b && x.closed())).cloned().collect();
        for (id, _) in own.iter().filter(|(id, r)| r.open_question() && below(id, t, issues)) {
            if !ids.iter().any(|x| x == id) {
                ids.push(id.to_string());
            }
        }
        if !ids.is_empty() {
            return Some(Waits::Tasks { ids });
        }
        let day = &self.days[format!("{project}:{}", t.id)];
        if let Some(until) = day["until"].as_str().filter(|until| today().to_string().as_str() < *until) {
            return Some(Waits::Day { until: until.into(), what: text(&day["for"]) });
        }
        about(Request::on_its_way).then_some(Waits::Answer)
    }
}

/// Is the task `id` below `t`, at any depth?
fn below(id: &str, t: &Task, issues: &[Task]) -> bool {
    let parent = |id: &str| issues.iter().find(|i| i.id == id).and_then(|i| i.parent.as_deref());
    std::iter::successors(parent(id), |p| parent(p)).take(10).any(|p| p == t.id)
}

fn today() -> jiff::civil::Date {
    jiff::Zoned::now().date()
}

/// `mu task wait`: the task waits for something other than the user until `until`.
pub fn wait(home: &Path, project: &str, task: &str, until: &str, what: &str) -> Result<Value, String> {
    let date: jiff::civil::Date = until.parse().map_err(|_| refuse(format!("--until must be a date like 2027-01-31, got '{until}'")))?;
    let now = today();
    if date <= now || (date - now).get_days() > WAIT_DAYS {
        return Err(refuse(format!("--until must be a later day, at most {WAIT_DAYS} days ahead, got '{until}'")));
    }
    ledger::set_mu_state(home, |m| {
        let mut all = m.get(DAYS).and_then(Value::as_object).cloned().unwrap_or_default();
        all.retain(|_, w| w["until"].as_str().is_some_and(|u| u > now.to_string().as_str()));
        all.insert(format!("{project}:{task}"), json!({"until": date.to_string(), "for": what}));
        m.insert(DAYS.into(), Value::Object(all));
    })?;
    Ok(json!({"project": project, "task": task, "until": date.to_string(), "for": what}))
}

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct MuTask {
    pub id: String,
    pub project: String,
    pub title: String,
    pub state: TaskState,
    /// What is known about its worker (`status::join_workers`); None: none runs, and none is missed.
    pub worker: Option<String>,
    /// What it waits for (`Recorded::waits`).
    pub waits: Option<Waits>,
    /// A worker was started on it before.
    pub started: bool,
    /// It can be removed: MUTHUR's, and work on it has not started (`status::is_queued`).
    pub queued: bool,
    /// Local date of the last update (YYYY-MM-DD), or empty.
    pub since: String,
    pub pr: String,
    /// The newest line of the task's notes, without its time stamp (empty when it has none).
    pub last_note: String,
    /// Where it stands in the queue, whenever it waits to be started (`place`).
    pub queue: Option<crate::queue::Place>,
}

/// What a task of the `mu status` data waits for.
pub fn waits_of(t: &Value) -> Option<Waits> {
    serde_json::from_value(t["waits"].clone()).unwrap_or_default()
}

impl MuTask {
    /// Is it in the queue: no worker is on it, and it is not the user's turn?
    pub fn waits_to_start(&self) -> bool {
        self.state != TaskState::Done && !self.waits.as_ref().is_some_and(Waits::is_users) && self.worker.as_deref().is_none_or(|w| w == "lost")
    }

    /// Its place in the queue; none when it does not wait to be started. Without better knowledge it is on hold.
    pub fn place(&self) -> Option<crate::queue::Place> {
        self.waits_to_start().then(|| self.queue.clone().unwrap_or_default())
    }

    /// What is going on with it besides its state, the most important first.
    pub fn facts(&self) -> Vec<&'static str> {
        let (now, at_rest) = match self.worker.as_deref() {
            Some("conflict") => (Some("worker unclear"), None),
            Some("lost") => (Some("worker stopped"), None),
            Some("unknown") => (Some("worker not known"), None),
            Some("waiting") => (Some("needs a permission"), None),
            Some("starting") => (Some("worker starting"), None),
            Some("busy") => (Some("working"), None),
            Some(_) => (None, Some("worker idle")),
            None => (None, None),
        };
        let users = match self.waits {
            Some(Waits::Question) => Some("question for you"),
            Some(Waits::Review) => Some("PR ready"),
            _ => None,
        };
        [now, users, at_rest].into_iter().flatten().collect()
    }

    /// The state and its facts in one line: "In progress · working", "Waiting since 2026-12-14".
    pub fn label(&self) -> String {
        let mut out = self.state.label().to_string();
        if let Some(what) = self.waits.as_ref().and_then(Waits::elsewhere) {
            out += &format!("{} {what}", if self.state == TaskState::Waiting { "" } else { " · waits" });
        } else if self.state == TaskState::Waiting && !self.since.is_empty() {
            out += &format!(" since {}", self.since);
        }
        self.facts().iter().for_each(|f| out += &format!(" · {f}"));
        out
    }

    pub fn to_json(&self) -> Value {
        json!({"ref": self.id, "project": self.project, "title": self.title, "state": self.state, "worker": self.worker, "waits": self.waits,
            "since": self.since, "label": self.label(), "pr": self.pr, "queue": self.place().map(|q| if q.ready { "ready" } else { "on hold" })})
    }

    /// Most pressing first.
    fn rank(&self) -> usize {
        const ORDER: [&str; 9] = ["worker unclear", "worker stopped", "worker not known", "question for you", "needs a permission", "PR ready", "worker starting", "working", "worker idle"];
        let state = [TaskState::Waiting, TaskState::InProgress, TaskState::Open, TaskState::Done].iter().position(|s| *s == self.state).unwrap_or(0);
        self.facts().iter().filter_map(|f| ORDER.iter().position(|o| o == f)).min().unwrap_or(ORDER.len() + state)
    }
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct OtherTask {
    pub id: String,
    pub project: String,
    pub title: String,
    /// Its status: open, in_progress, blocked or deferred.
    pub status: String,
    /// Closing it shows to others (an issue): what the user reads before they confirm a Drop.
    pub public: Option<String>,
}

impl OtherTask {
    pub fn to_json(&self) -> Value {
        json!({"ref": self.id, "project": self.project, "title": self.title, "status": self.status, "public": self.public})
    }
}

fn text(v: &Value) -> String {
    crate::text(v).to_string()
}

/// Which system a task is from, for the small mark in the lists. None: every project uses only its own task system, so there
/// is nothing to tell apart.
pub fn source_of(data: &Value, project: &str, id: &str) -> Option<crate::task_system::Source> {
    let s = &data["projects"][project]["sources"];
    let name = s["name"].as_str()?;
    Some(serde_json::from_value(s["tasks"][id].clone()).unwrap_or_else(|_| crate::task_system::Source { name: name.into(), ..Default::default() }))
}

/// Open MUTHUR tasks across projects, most pressing first, then by project.
pub fn mu_tasks(data: &Value) -> Vec<MuTask> {
    let mut out = vec![];
    for (project, p) in data["projects"].as_object().into_iter().flatten() {
        for t in p["mu_tasks"].as_array().into_iter().flatten() {
            out.push(MuTask {
                id: text(&t["id"]),
                project: project.clone(),
                title: text(&t["title"]),
                state: serde_json::from_value(t["state"].clone()).unwrap_or_default(),
                worker: t["worker"].as_str().map(String::from),
                waits: waits_of(t),
                started: t["exec_thread"].as_str().is_some_and(|x| !x.is_empty()),
                queued: t["queued"] == true,
                since: text(&t["since"]),
                pr: text(&t["pr"]),
                last_note: crate::done::unstamp(&text(&t["last_note"])).to_string(),
                queue: serde_json::from_value(t["queue"].clone()).unwrap_or_default(),
            });
        }
    }
    out.sort_by_key(MuTask::rank);
    out
}

/// The Backlog, grouped by project (projects in data order, tasks most recently updated first).
pub fn other_open(data: &Value) -> Vec<(String, Vec<OtherTask>)> {
    let mut out = vec![];
    for (project, p) in data["projects"].as_object().into_iter().flatten() {
        let mut list: Vec<(String, OtherTask)> = p["other_open"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|t| {
                (
                    text(&t["updated_at"]),
                    OtherTask { id: text(&t["id"]), project: project.clone(), title: text(&t["title"]), status: text(&t["status"]), public: t["public"].as_str().map(String::from) },
                )
            })
            .collect();
        if list.is_empty() {
            continue;
        }
        list.sort_by(|a, b| b.0.cmp(&a.0));
        out.push((project.clone(), list.into_iter().map(|(_, t)| t).collect()));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mu_tasks_sorted_by_pressure() {
        let d = json!({"projects": {
            "a": {"mu_tasks": [{"id": "a-1", "title": "Later", "state": "waiting", "since": "2026-12-10"}, {"id": "a-2", "title": "Ask", "state": "in progress", "worker": "busy", "waits": {"on": "question"}, "since": "2026-12-16"}]},
            "b": {"mu_tasks": [{"id": "b-1", "title": "PR", "state": "in progress", "waits": {"on": "review"}, "pr": "o/r#1"}, {"id": "b-2", "title": "Gone", "state": "in progress", "worker": "lost"}]},
            "c": {"error": "boom"}}});
        let t = mu_tasks(&d);
        assert_eq!(t.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), ["b-2", "a-2", "b-1", "a-1"]);
        let labels: Vec<String> = t.iter().map(MuTask::label).collect();
        assert_eq!(labels, ["In progress · worker stopped", "In progress · working · question for you", "In progress · PR ready", "Waiting since 2026-12-10"]);
        assert_eq!((&t[1].to_json()["state"], &t[2].to_json()["pr"]), (&json!("in progress"), &json!("o/r#1")));
    }

    #[test]
    fn a_task_nobody_works_on_waits_to_be_started() {
        let t = |state, worker: Option<&str>| MuTask { state, worker: worker.map(String::from), ..Default::default() };
        for state in [TaskState::Open, TaskState::InProgress, TaskState::Waiting] {
            assert!(t(state, None).waits_to_start() && t(state, Some("lost")).waits_to_start());
            assert!(["busy", "idle", "parked", "unknown", "conflict"].iter().all(|w| !t(state, Some(w)).waits_to_start()));
        }
        let waits = |w| MuTask { waits: Some(w), ..Default::default() };
        assert!([Waits::Question, Waits::Review].into_iter().all(|w| !waits(w).waits_to_start()), "the user's turn");
        assert!([Waits::Slot, Waits::Answer, Waits::Tasks { ids: vec![] }].into_iter().all(|w| waits(w).waits_to_start()));
        let day = || Waits::Day { until: "2027-01-08".into(), what: "the vendor".into() };
        assert_eq!(waits(day()).label(), "Open · waits until 2027-01-08 for the vendor");
        assert_eq!(MuTask { state: TaskState::Waiting, ..waits(Waits::Tasks { ids: vec!["p-1".into(), "p-2".into()] }) }.label(), "Waiting for p-1, p-2");
        assert_eq!(json!(day()), json!({"on": "day", "until": "2027-01-08", "for": "the vendor"}), "as mu status prints it");
    }

    #[test]
    fn what_a_task_can_wait_for() {
        use crate::ledger::Phase;
        let task = |v: Value| crate::task_system::task(&v);
        let t = task(json!({"id": "p-1", "status": "in_progress"}));
        let child = |id: &str, parent: &str| task(json!({"id": id, "parent": parent, "status": "open"}));
        let all = [t.clone(), child("p-1.1", "p-1"), child("p-1.1.1", "p-1.1"), child("p-2.1", "p-2")];
        let none = Recorded::of("p", &[]);
        assert_eq!(none.waits("p", &t, &all), None);
        assert_eq!(none.waits("p", &task(json!({"id": "p-1", "status": "blocked"})), &all), None, "blocked says not for what");
        assert_eq!(none.waits("p", &task(json!({"id": "p-1", "status": "open", "labels": ["review-ready"]})), &all), Some(Waits::Review));

        let request =
            |about: &str, phase, kind: &str, told: &str| Request { project: "p".into(), phase, kind: kind.into(), task: Some(about.into()), mu_notified_at: told.into(), ..Default::default() };
        let one = |r: Request| Recorded { requests: vec![r], ..Recorded::of("p", &[]) }.waits("p", &t, &all);
        assert_eq!(one(request("p-1", Phase::Awaiting, "decision", "")), Some(Waits::Question));
        for sub in ["p-1.1", "p-1.1.1"] {
            assert_eq!(one(request(sub, Phase::Awaiting, "decision", "")), Some(Waits::Tasks { ids: vec![sub.into()] }), "a subtask's question");
        }
        assert_eq!((one(request("p-2.1", Phase::Awaiting, "decision", "")), one(request("p-1.1", Phase::Withdrawn, "decision", ""))), (None, None));
        assert_eq!(one(Request { project: "other".into(), ..request("p-1", Phase::Awaiting, "decision", "") }), None, "another project's task of that name");
        for r in [request("p-1", Phase::Open, "decision", ""), request("p-1", Phase::Sending, "approval", ""), request("p-1", Phase::Open, "approval", "")] {
            assert_eq!(one(r), Some(Waits::Answer), "on its way");
        }
        let told = request("p-1", Phase::Open, "decision", "2026-01-01T00:00:00Z");
        assert_eq!((one(told), one(request("p-1", Phase::Done, "decision", ""))), (None, None), "MUTHUR has the answer: that excuses nothing");
        assert_eq!(one(request("p-1", Phase::Open, "start", "")), None, "MUTHUR's own operation");
        assert_eq!(one(Request { binding: json!({"queued": {}}), ..request("p-1", Phase::Open, "start", "") }), Some(Waits::Slot));

        let dependent = Task { blocked_by: vec!["a".into(), "b".into(), "elsewhere".into()], ..t.clone() };
        let blockers = [task(json!({"id": "a", "status": "closed"})), task(json!({"id": "b", "status": "open"}))];
        assert_eq!(none.waits("p", &dependent, &blockers), Some(Waits::Tasks { ids: vec!["b".into(), "elsewhere".into()] }), "only open blockers");
        let until = |d: &str| Recorded { days: json!({"p:p-1": {"until": d, "for": "the vendor"}}), ..Recorded::of("p", &[]) }.waits("p", &t, &all);
        assert_eq!((until("2000-01-01"), until(&today().to_string())), (None, None));
        assert_eq!(until("9999-01-01"), Some(Waits::Day { until: "9999-01-01".into(), what: "the vendor".into() }), "until the day MUTHUR gave");
    }

    #[test]
    fn other_open_grouped_newest_first() {
        let d = json!({"projects": {
            "a": {"other_open": [{"id": "a-1", "title": "Old", "status": "open", "updated_at": "2026-12-01T00:00:00Z"},
                {"id": "a-2", "title": "New", "status": "in_progress", "updated_at": "2026-12-15T00:00:00Z", "public": "GitHub #2"}]},
            "b": {"other_open": []}}});
        let g = other_open(&d);
        assert_eq!(g.len(), 1, "projects without other work are left out");
        assert_eq!(g[0].1.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), ["a-2", "a-1"]);
        assert_eq!(g[0].1[0].public.as_deref(), Some("GitHub #2"));
    }
}
