//! Which tasks are MUTHUR's, and the queue: which of them wait to be started, in which order, which are on hold, and whether
//! anything starts by itself.
//!
//! MUTHUR owns this (`state/queue.json`). `own` has every task it created, adopted or started, whatever became of it; nothing
//! on the task itself says so, because others with a MUTHUR of their own may use the same task list. A waiting task that is
//! not in `ready` is On hold. When the file is lost, every task is in the Backlog and can be adopted again. The task system
//! keeps the task and who has it. `starts` makes the start decision.
use crate::limits::Window;
use crate::status::{self, state_dir, Ctx};
use crate::store;
use crate::task_system::Task;
use crate::tasks::MuTask;
use crate::{ledger, refuse};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

const FILE: &str = "queue.json";
/// Nothing starts by itself once this share of a plan window (5 hours or a week) is used.
const PLAN_FULL_PCT: f64 = 95.0;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub project: String,
    pub id: String,
    /// Failures in a row before anything was tried (the task system or the CLI did not answer).
    #[serde(default)]
    pub tries: u64,
}

impl Entry {
    fn new(project: &str, id: &str) -> Entry {
        Entry { project: project.into(), id: id.into(), tries: 0 }
    }
    fn is(&self, project: &str, id: &str) -> bool {
        self.project == project && self.id == id
    }
}

/// The IDs of a project's tasks that MUTHUR created, adopted or started. Their subtasks are not in it (`status::is_mu`).
pub type Own = BTreeSet<String>;

/// A task MUTHUR itself put on hold, and why.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Held {
    pub project: String,
    pub id: String,
    pub reason: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Queue {
    /// Nothing starts by itself; the tasks keep their place.
    #[serde(default)]
    pub paused: bool,
    /// Every project's Ready tasks; the order counts within a project.
    #[serde(default)]
    pub ready: Vec<Entry>,
    /// The task starting by itself right now. It left `ready` in the same write, so it cannot be started twice.
    #[serde(default)]
    pub starting: Option<Entry>,
    #[serde(default)]
    pub held: Vec<Held>,
    /// By project.
    #[serde(default)]
    pub own: BTreeMap<String, Own>,
}

impl Queue {
    pub fn is_ready(&self, project: &str, id: &str) -> bool {
        self.ready.iter().any(|e| e.is(project, id))
    }
    /// Place among the project's Ready tasks, from 0.
    fn place(&self, project: &str, id: &str) -> Option<usize> {
        self.ready.iter().filter(|e| e.project == project).position(|e| e.id == id)
    }
    fn reason(&self, project: &str, id: &str) -> &str {
        self.held.iter().find(|h| h.project == project && h.id == id).map_or("", |h| &h.reason)
    }
    fn drop_task(&mut self, project: &str, id: &str) {
        self.ready.retain(|e| !e.is(project, id));
        self.held.retain(|h| !(h.project == project && h.id == id));
    }
    fn add(&mut self, project: &str, id: &str) {
        if !self.is_ready(project, id) {
            self.drop_task(project, id);
            self.ready.push(Entry::new(project, id));
        }
    }
    /// Put a Ready task in front of `before`, or last.
    fn shift(&mut self, project: &str, id: &str, before: Option<&str>) -> Result<(), String> {
        let at = self.ready.iter().position(|e| e.is(project, id)).ok_or_else(|| refuse(format!("{id} is not Ready in {project}, so it has no place in the order")))?;
        if before == Some(id) {
            return Ok(());
        }
        if let Some(b) = before.filter(|b| !self.is_ready(project, b)) {
            return Err(refuse(format!("{b} is not Ready in {project}, so nothing can go before it")));
        }
        let e = self.ready.remove(at);
        let to = before.and_then(|b| self.ready.iter().position(|e| e.is(project, b))).unwrap_or(self.ready.len());
        self.ready.insert(to, e);
        Ok(())
    }
    fn not_starting(&self, project: &str, id: &str) -> Result<(), String> {
        if self.starting.as_ref().is_some_and(|e| e.is(project, id)) {
            return Err(refuse(format!("{id} is being started right now. Stop its worker if you do not want it.")));
        }
        Ok(())
    }
}

/// A missing file is an empty queue; an unreadable one is an error, and nothing starts by itself.
pub fn load(home: &Path) -> Result<Queue, String> {
    let path = state_dir(home).join(FILE);
    let held = store::read(&path, |t| {
        match t {
        None => Ok(Queue::default()),
        Some(t) => serde_json::from_str(t).map_err(|e| format!("{} is damaged ({e}), so nothing starts by itself and MUTHUR does not know which tasks are its own. Repair it by hand; without it, every task is in the Backlog and can be adopted again.", path.display())),
    }
    })?;
    Ok(Queue::clone(&held))
}

fn update<R>(home: &Path, f: impl FnOnce(&mut Queue) -> Result<R, String>) -> Result<R, String> {
    let dir = state_dir(home);
    let _lock = status::lock(&dir, "queue")?;
    let old = load(home)?;
    let mut q = old.clone();
    let r = f(&mut q)?;
    if q != old {
        let bytes = serde_json::to_string_pretty(&q).map_err(|e| e.to_string())?.into_bytes();
        crate::store::save(&dir.join(FILE), q, &bytes)?;
    }
    Ok(r)
}

// ---- what the user and mu ask for ----

/// The project's tasks that are MUTHUR's.
pub fn own(home: &Path, project: &str) -> Result<Own, String> {
    Ok(load(home)?.own.remove(project).unwrap_or_default())
}

/// From now on the task is MUTHUR's: it was created, adopted or started.
pub(crate) fn take(home: &Path, project: &str, id: &str) -> Result<(), String> {
    update(home, |q| {
        q.own.entry(project.into()).or_default().insert(id.into());
        Ok(())
    })
}

/// A new task goes last.
pub(crate) fn append(home: &Path, project: &str, id: &str) -> Result<(), String> {
    update(home, |q| {
        q.add(project, id);
        Ok(())
    })
}

/// The task left the queue: removed, or somebody starts it now.
pub(crate) fn forget(home: &Path, project: &str, id: &str) -> Result<(), String> {
    update(home, |q| {
        q.drop_task(project, id);
        Ok(())
    })
}

/// To the bottom of Ready. A task that is Ready already keeps its place.
pub fn make_ready(ctx: &Ctx, project: &str, id: &str) -> Result<Value, String> {
    let done = json!({"project": project, "id": id, "queue": "ready"});
    let issues = crate::exec::tasks(ctx, project)?.list_for(id)?;
    let t = issues.iter().find(|t| t.id == id).ok_or_else(|| refuse(format!("task {id} not found in {project} - check the id")))?;
    t.not_others()?;
    if let Some(why) = never_by_itself(t, &issues, &own(&ctx.home, project)?) {
        return Err(refuse(format!("{id} {why}")));
    }
    let requests = ledger::load(&ctx.home)?;
    if crate::starts::find(&requests, project, id).is_some() {
        return Ok(done); // it starts as soon as a worker is free
    }
    if let Some(r) = requests.iter().find(|r| r.kind == "start" && r.project == project && r.reference == id && !r.cleared() && r.phase == ledger::Phase::Failed && !r.nothing_started()) {
        return Err(refuse(format!(
            "nobody knows how the last start of {id} ended ({}: {}). Look whether a worker runs (mu agent list). When the user has seen it they dismiss it (Clear in the app), then it can start again",
            r.id, r.result_note
        )));
    }
    if crate::agents::current_workers(&ctx.home).contains_key(&(project.to_string(), id.to_string())) {
        return Err(refuse(format!("{id} has a worker already - see mu agent list")));
    }
    update(&ctx.home, |q| {
        q.not_starting(project, id)?;
        q.add(project, id);
        Ok(())
    })?;
    crate::starts::kick(&ctx.home, false);
    Ok(done)
}

/// To On hold: it does not start by itself. A start of it that waits for a worker is taken back.
pub fn hold(ctx: &Ctx, project: &str, id: &str) -> Result<Value, String> {
    let home = &ctx.home;
    load(home)?.not_starting(project, id)?;
    if !crate::starts::take_back(home, project, id)? && !load(home)?.is_ready(project, id) && !crate::exec::tasks(ctx, project)?.show(id).ok().flatten().is_some_and(|t| !t.closed()) {
        return Err(refuse(format!("{id} is not an open task in {project} - check the id")));
    }
    update(home, |q| {
        q.not_starting(project, id)?;
        q.drop_task(project, id);
        Ok(())
    })?;
    Ok(json!({"project": project, "id": id, "queue": "on hold"}))
}

/// Change the order: in front of `before`, or last.
pub fn move_to(home: &Path, project: &str, id: &str, before: Option<&str>) -> Result<Value, String> {
    let order = update(home, |q| {
        q.shift(project, id, before)?;
        Ok(q.ready.iter().filter(|e| e.project == project).map(|e| e.id.clone()).collect::<Vec<_>>())
    })?;
    Ok(json!({"project": project, "ready": order}))
}

pub(crate) fn move_to_top(home: &Path, project: &str, id: &str) -> Result<Value, String> {
    let first = load(home)?.ready.into_iter().find(|e| e.project == project).map(|e| e.id);
    move_to(home, project, id, first.as_deref())
}

/// "Pause all" and "Resume": every task keeps its place.
pub fn pause(home: &Path, on: bool) -> Result<Value, String> {
    update(home, |q| {
        q.paused = on;
        Ok(())
    })?;
    if !on {
        crate::starts::kick(home, false);
    }
    Ok(json!({"paused": on}))
}

// ---- for the start decision (`starts`, `agents::start`) ----

/// Take the task out of the queue because it is being started now. `by_itself`: refused when it was put on hold or
/// everything was paused in the meantime.
pub(crate) fn claim(home: &Path, project: &str, id: &str, by_itself: bool) -> Result<(), String> {
    update(home, |q| {
        if by_itself {
            if q.paused || !q.is_ready(project, id) {
                return Err(refuse("it is not Ready any more"));
            }
            q.starting = Some(Entry::new(project, id));
        }
        q.drop_task(project, id);
        Ok(())
    })
}

/// The start of a claimed task ended. A failed one is not tried again by itself: the task goes to On hold with the reason.
pub(crate) fn settled(home: &Path, project: &str, id: &str, failed: Option<&str>) -> Result<(), String> {
    update(home, |q| {
        q.starting.take_if(|e| e.is(project, id));
        if let Some(why) = failed {
            q.drop_task(project, id);
            q.held.push(Held { project: project.into(), id: id.into(), reason: reason(why) });
        }
        Ok(())
    })
}

/// One line the user reads in the queue.
fn reason(e: &str) -> String {
    let line = e.trim_start_matches("SAFE_START:").trim_start_matches('\u{2}').lines().next().unwrap_or("").trim();
    format!("Could not start: {}", line.chars().take(300).collect::<String>())
}

/// Count a failure from before anything was tried. The number of them in a row.
pub(crate) fn count_try(home: &Path, project: &str, id: &str) -> Result<u64, String> {
    update(home, |q| {
        Ok(q.ready.iter_mut().find(|e| e.is(project, id)).map_or(0, |e| {
            e.tries += 1;
            e.tries
        }))
    })
}

/// Forget the project's tasks that no longer wait: closed, deleted, or started another way.
pub(crate) fn tidy(home: &Path, project: &str, waits: impl Fn(&str) -> bool) -> Result<(), String> {
    update(home, |q| {
        q.ready.retain(|e| e.project != project || waits(&e.id));
        q.held.retain(|h| h.project != project || waits(&h.id));
        Ok(())
    })
}

/// How many workers the queue keeps busy in a project: `queue_parallel` (default 1: one task after the other), never more
/// than `max_parallel`, the limit for every start.
pub fn limit(p: &Value) -> usize {
    let max = p["max_parallel"].as_u64().unwrap_or(1);
    p["queue_parallel"].as_u64().unwrap_or(1).min(max) as usize
}

/// Why a task can never start by itself, whatever its place.
pub(crate) fn never_by_itself(t: &Task, issues: &[Task], own: &Own) -> Option<&'static str> {
    if t.closed() {
        Some("is closed: there is nothing to start")
    } else if is_duty(t) {
        Some("belongs to a recurring duty: only the user starts it (Start in the app; mu agent start on their word)")
    } else if status::is_decision(t) || !status::is_mu(t, issues, own) {
        Some("is not one of MUTHUR's tasks - mu respond <ref> --adopt takes one over")
    } else {
        None
    }
}

pub(crate) fn is_duty(t: &Task) -> bool {
    t.has("recurring") || t.has("duty") || crate::rec::is_scheduled(t)
}

/// Why nothing may start by itself right now, for any task. None: go ahead.
pub(crate) fn hold_back(home: &Path) -> Option<String> {
    let now = jiff::Timestamp::now().as_second();
    let windows = crate::limits::load(home, now).map(|l| l.0).unwrap_or_default();
    match load(home) {
        Ok(q) => held_back(q.paused, &ledger::mu_state(home), &windows, now),
        Err(e) => Some(e),
    }
}

fn held_back(paused: bool, mu: &Value, windows: &[Window], now: i64) -> Option<String> {
    let set = |k: &str| !mu[k].as_str().unwrap_or("").is_empty();
    if paused {
        return Some("Paused".into());
    }
    if set("shutdown") {
        return Some("MUTHUR is shutting down".into());
    }
    // a new worker reports to MUTHUR: not to a session that is about to be replaced
    if set("rotate") {
        return Some("MUTHUR's context is full, its session is renewed first".into());
    }
    windows.iter().filter(|w| w.used_pct >= PLAN_FULL_PCT).find_map(|w| {
        let name = if w.name == "Weekly" { "weekly" } else { "5-hour" };
        Some(format!("{:.0}% of the {name} plan limit is used, it resets in {}", w.used_pct, w.resets_in(now)?))
    })
}

// ---- what everyone shows ----

/// A waiting task's place in the queue. The default: On hold.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Place {
    /// Ready (it starts by itself), else On hold.
    pub ready: bool,
    /// Among the project's Ready tasks, from 0.
    pub pos: usize,
    /// Somebody started it and it waits for a worker slot: it goes before the Ready tasks.
    pub asked: bool,
    /// Why MUTHUR put it on hold.
    pub reason: String,
    /// An occurrence of a recurring duty: only the user starts it.
    pub duty: bool,
}

/// Put each MUTHUR task's place into `mu status` data (`queue` on the task), and the queue's own state (`queue` at the
/// top). Every open task gets one, so that a reader who joins fresher worker states still knows it.
pub(crate) fn overlay(data: &mut Value, home: &Path, cfg: &Value, workers: &HashMap<(String, String), String>) {
    let loaded = load(home);
    let q = loaded.as_ref().ok().cloned().unwrap_or_default();
    let unknown = workers.contains_key(&(String::new(), String::new()));
    for (pid, p) in data["projects"].as_object_mut().into_iter().flatten() {
        for t in p["mu_tasks"].as_array_mut().into_iter().flatten() {
            let id = t["id"].as_str().unwrap_or("");
            let (at, asked) = (q.place(pid, id), t["waits"]["on"] == "slot");
            t["queue"] = json!(Place { ready: at.is_some() || asked, pos: at.unwrap_or(0), asked, reason: q.reason(pid, id).into(), duty: t["duty"] == true });
        }
    }
    let mut projects = serde_json::Map::new();
    for pid in data["projects"].as_object().into_iter().flatten().map(|(pid, _)| pid) {
        let entry = cfg["projects"].as_array().into_iter().flatten().find(|p| p["id"] == pid.as_str()).cloned().unwrap_or_default();
        projects.insert(pid.clone(), json!({"workers": if unknown { None } else { Some(running(workers, pid)) }, "limit": limit(&entry), "name": entry["name"]}));
    }
    data["queue"] = json!({"paused": q.paused, "held_back": hold_back(home), "projects": projects});
}

/// The live workers of a project in `agents::worker_states`: one `@<task>` entry each.
pub fn running(workers: &HashMap<(String, String), String>, project: &str) -> usize {
    workers.keys().filter(|(p, t)| p == project && t.starts_with('@')).count()
}

/// The waiting tasks of `tasks` in the order they start: asked for, Ready in order, then On hold.
pub fn in_order<'a>(tasks: impl IntoIterator<Item = &'a MuTask>) -> Vec<(&'a MuTask, Place)> {
    let mut v: Vec<_> = tasks.into_iter().filter_map(|t| Some((t, t.place()?))).collect();
    v.sort_by_key(|(_, q)| {
        if q.asked {
            (0, 0)
        } else if q.ready {
            (1, q.pos)
        } else {
            (2, 0)
        }
    });
    v
}

/// `mu task list`: the queue as the app shows it, from `mu status` data.
pub(crate) fn listing(data: &Value) -> Value {
    let tasks = crate::tasks::mu_tasks(data);
    let mut projects = vec![];
    for (pid, p) in data["projects"].as_object().into_iter().flatten() {
        let row = |(t, q): &(&MuTask, Place)| {
            let mut v = json!({"id": t.id, "title": t.title, "state": t.label()});
            for (k, on, x) in [("starts_when_a_worker_is_free", q.asked, json!(true)), ("reason", !q.reason.is_empty(), json!(q.reason)), ("recurring", q.duty, json!(true))] {
                if on {
                    v[k] = x;
                }
            }
            v
        };
        let (ready, hold): (Vec<_>, Vec<_>) = in_order(tasks.iter().filter(|t| t.project == *pid)).into_iter().partition(|(_, q)| q.ready);
        if !ready.is_empty() || !hold.is_empty() || !p["error"].is_null() {
            let s = &data["queue"]["projects"][pid];
            projects.push(json!({"project": pid, "workers": s["workers"], "limit": s["limit"], "error": p["error"],
                "ready": ready.iter().map(row).collect::<Vec<_>>(), "on_hold": hold.iter().map(row).collect::<Vec<_>>()}));
        }
    }
    json!({"paused": data["queue"]["paused"], "held_back": data["queue"]["held_back"], "projects": projects})
}

#[cfg(test)]
mod tests {
    use super::*;

    fn order(q: &Queue) -> Vec<&str> {
        q.ready.iter().filter(|e| e.project == "p").map(|e| e.id.as_str()).collect()
    }

    #[test]
    fn an_empty_file_is_damaged_and_not_read_as_nothing() {
        let home = std::env::temp_dir().join(format!("mu-empty-{}", std::process::id()));
        std::fs::remove_dir_all(&home).ok();
        std::fs::create_dir_all(state_dir(&home)).unwrap();
        for file in [FILE, "sessions.json"] {
            std::fs::write(state_dir(&home).join(file), "").unwrap();
        }
        assert!(load(&home).unwrap_err().contains("damaged"));
        assert!(crate::sessions::load(&home).unwrap_err().contains("not valid JSON"));
        std::fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn ready_tasks_keep_their_order_and_move_within_their_project() {
        let mut q = Queue::default();
        for (p, id) in [("p", "a"), ("other", "x"), ("p", "b"), ("p", "c"), ("p", "a")] {
            q.add(p, id);
        }
        assert_eq!(order(&q), ["a", "b", "c"], "Ready again changes nothing");
        q.shift("p", "c", Some("a")).unwrap();
        assert_eq!(order(&q), ["c", "a", "b"]);
        q.shift("p", "c", None).unwrap();
        q.shift("p", "b", Some("b")).unwrap();
        assert!(q.shift("p", "a", Some("x")).is_err() && q.shift("p", "z", None).is_err(), "never next to another project's task");
        assert_eq!((order(&q), q.place("other", "x")), (vec!["a", "b", "c"], Some(0)));
        q.drop_task("p", "b");
        q.add("p", "b");
        assert_eq!(order(&q), ["a", "c", "b"], "made ready: at the bottom");
    }

    #[test]
    fn a_claim_leaves_ready_at_once_and_respects_hold_and_pause() {
        let h = std::env::temp_dir().join(format!("mu-queue-{}", std::process::id()));
        std::fs::remove_dir_all(&h).ok();
        assert_eq!(load(&h).unwrap(), Queue::default(), "no file: everything is on hold");
        for id in ["a", "b", "c"] {
            append(&h, "p", id).unwrap();
        }
        claim(&h, "p", "a", true).unwrap();
        assert!(claim(&h, "p", "a", true).is_err(), "never twice");
        assert!(load(&h).unwrap().not_starting("p", "a").is_err());
        settled(&h, "p", "a", Some("SAFE_START:\u{2}no trust\nmore")).unwrap();
        let q = load(&h).unwrap();
        assert_eq!((order(&q), q.starting.is_none(), q.reason("p", "a")), (vec!["b", "c"], true, "Could not start: no trust"));
        append(&h, "p", "a").unwrap();
        assert_eq!(load(&h).unwrap().reason("p", "a"), "", "ready again: the old reason is gone");
        forget(&h, "p", "b").unwrap();
        assert!(claim(&h, "p", "b", true).is_err());
        claim(&h, "p", "b", false).expect("the user may start any task");
        assert_eq!(((count_try(&h, "p", "c")), count_try(&h, "p", "c")), (Ok(1), Ok(2)));
        pause(&h, true).unwrap();
        assert!(claim(&h, "p", "c", true).is_err() && load(&h).unwrap().is_ready("p", "c"), "paused: it keeps its place");
        store::forget(&h);
        std::fs::write(state_dir(&h).join(FILE), "{").unwrap();
        assert!(append(&h, "p", "d").is_err() && hold_back(&h).unwrap().contains("damaged"), "a damaged file is not overwritten and starts nothing");
        std::fs::remove_dir_all(&h).ok();
    }

    #[test]
    fn the_queue_runs_one_task_after_the_other_unless_told_otherwise() {
        assert_eq!(limit(&json!({"max_parallel": 10})), 1, "max_parallel alone never makes the queue start more");
        assert_eq!(limit(&json!({"max_parallel": 10, "queue_parallel": 3})), 3);
        assert_eq!(limit(&json!({"max_parallel": 2, "queue_parallel": 3})), 2);
        assert_eq!(limit(&json!({})), 1);
    }

    #[test]
    fn nothing_starts_while_paused_shutting_down_or_at_a_limit() {
        let w = |name: &'static str, used: f64| Window { name, used_pct: used, resets_at: Some(7200), len_secs: 18000 };
        let ok = json!({"context_tokens": 100, "rotate": "", "shutdown": ""});
        assert_eq!(held_back(false, &ok, &[w("Session", 94.9), w("Weekly", 10.0)], 0), None);
        assert_eq!(held_back(true, &ok, &[], 0).unwrap(), "Paused");
        assert!(held_back(false, &json!({"shutdown": "requested"}), &[], 0).unwrap().contains("shutting down"));
        assert!(held_back(false, &json!({"rotate": "requested"}), &[], 0).unwrap().contains("context"));
        assert_eq!(held_back(false, &ok, &[w("Weekly", 96.0)], 0).unwrap(), "96% of the weekly plan limit is used, it resets in 2h 0m");
    }

    #[test]
    fn places_come_from_the_list_and_everything_else_is_on_hold() {
        let task = |id: &str, more: Value| json!({"id": id, "title": id, "state": "open", "waits": more["waits"], "worker": more["worker"]});
        let mut d = json!({"projects": {"p": {"mu_tasks": [task("a", json!({})), task("b", json!({})), task("c", json!({})), task("d", json!({"waits": {"on": "question"}})), task("e", json!({})), task("f", json!({"worker": "busy"}))]}}});
        d["projects"]["p"]["mu_tasks"][4]["waits"] = json!({"on": "slot"});
        d["projects"]["p"]["mu_tasks"][0]["waits"] = json!({"on": "tasks", "ids": ["c"]});
        let h = std::env::temp_dir().join(format!("mu-queue-places-{}", std::process::id()));
        std::fs::remove_dir_all(&h).ok();
        for id in ["b", "d", "a"] {
            append(&h, "p", id).unwrap();
        }
        let workers = HashMap::from([(("p".to_string(), "f".to_string()), "busy".to_string()), (("p".to_string(), "@f".to_string()), "u".to_string())]);
        overlay(&mut d, &h, &json!({"projects": [{"id": "p", "max_parallel": 3}]}), &workers);
        let l = listing(&d);
        let ids = |k: &str| l["projects"][0][k].as_array().unwrap().iter().map(|t| t["id"].as_str().unwrap()).collect::<Vec<_>>();
        assert_eq!((ids("ready"), ids("on_hold")), (vec!["e", "b", "a"], vec!["c"]), "a question and a running task are not in the queue: {l}");
        assert_eq!((&l["projects"][0]["workers"], &l["projects"][0]["limit"], &l["projects"][0]["ready"][2]["state"]), (&json!(1), &json!(1), &json!("Open · waits for c")));
        std::fs::remove_dir_all(&h).ok();
    }
}
