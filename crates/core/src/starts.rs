//! What happens by itself: workers that are finished end, then starts that wait for a free worker slot (chief-1he), then the queue's Ready tasks in order
//! (chief-gx9, `queue`). Also starts that no longer matter.
//!
//! `run_waiting` is the only place that decides it (`kick`: from the service's readings (`observe`) and a change to the
//! queue), one run at a time. A start asked for with `max_parallel` workers running is recorded as open with how to start it (`waits_for_slot`) and goes
//! once a slot is free. A Ready task goes while fewer than that run in its project. Either one leaves
//! its list in the same locked write that claims it, so two runs cannot start it twice, and a start that failed or whose
//! outcome is unknown is never repeated by itself.
use crate::action::CLEARED;
use crate::agents::{self, Agents};
use crate::ledger::{self, Observed, Phase, Request, Store};
use crate::sessions::Session;
use crate::status::{self, Ctx};
use crate::{hook, queue as line, refuse};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::mpsc::{channel, Sender};
use std::sync::OnceLock;

/// Technical failures (the task system or the CLI did not answer) before a waiting start is given back to the user.
const TRIES: u64 = 3;

impl Request {
    /// A start that waits for a free worker slot.
    pub fn waits_for_slot(&self) -> bool {
        self.kind == "start" && self.phase == Phase::Open && self.binding["queued"].is_object()
    }
    /// A start that failed before anything was started: it may be tried again.
    pub fn nothing_started(&self) -> bool {
        self.phase == Phase::Failed && self.binding["safe_restart"] == true
    }
    /// A start being carried out right now.
    pub fn starting(&self) -> bool {
        matches!(self.kind.as_str(), "start" | "duty-start") && self.phase == Phase::Sending
    }
}

pub(crate) fn find<'a>(all: &'a [Request], project: &str, task: &str) -> Option<&'a Request> {
    all.iter().find(|r| r.waits_for_slot() && r.project == project && r.reference == task)
}

fn busy_note(running: usize, max: usize) -> String {
    format!("{running} of {max} workers running. It starts by itself when one is free.")
}

/// Record that `draft` (a start) waits for a slot, or keep the one that already does. `how`: the note, model and replace flag.
pub(crate) fn queue(ctx: &Ctx, mut draft: Request, how: Value, running: usize, max: usize) -> Result<Value, String> {
    let _lock = status::lock(&status::state_dir(&ctx.home), "submission")?;
    let r = ledger::update(&ctx.home, |st| {
        let note = busy_note(running, max);
        if let Some(r) = st.requests.iter_mut().find(|r| r.waits_for_slot() && r.project == draft.project && r.reference == draft.reference) {
            r.result_note = note;
            r.binding["queued"] = how;
            return Ok(r.clone());
        }
        if !draft.id.is_empty() {
            return Err(refuse(WITHDRAWN));
        }
        crate::action::admit(st, &draft)?;
        st.counter += 1;
        draft.id = format!("r{}", st.counter);
        draft.phase = Phase::Open;
        draft.recorded_at = ledger::now();
        draft.result_note = note;
        draft.binding = json!({"queued": how});
        st.requests.push(draft.clone());
        Ok(draft)
    })?;
    Ok(json!({"task": r.reference, "project": r.project, "waiting": true, "reason": format!("waiting for a free worker slot: {running} of {max} workers running"),
        "request": {"id": r.id, "status": r.status(), "phase": r.phase.key()}}))
}

pub(crate) const WITHDRAWN: &str = "This start no longer waits for a worker slot (withdrawn or already started). Refresh.";

/// Take back the start of a task that waits for a worker slot. False: there is none.
pub(crate) fn take_back(home: &Path, project: &str, task: &str) -> Result<bool, String> {
    if find(&ledger::load(home)?, project, task).is_none() {
        return Ok(false);
    }
    ledger::update(home, |st| {
        let r = st.requests.iter_mut().find(|r| r.waits_for_slot() && r.project == project && r.reference == task).ok_or_else(|| refuse(WITHDRAWN))?;
        withdraw(r, "The task was put on hold before a worker was free.");
        Ok(true)
    })
}

/// Take a start off every list. It failed (it did not start anything itself); the history keeps the note.
fn settle_one(r: &mut Request, task: &str, why: &str) {
    let before = std::mem::take(&mut r.result_note);
    let before = before.trim_start_matches('\u{2}');
    r.result_note = if r.waits_for_slot() || before.is_empty() { why.into() } else { format!("{why} Before: {before}") };
    r.phase = Phase::Failed;
    r.task = Some(task.into());
    if r.failed_at.is_empty() {
        r.failed_at = ledger::now();
    }
    if !r.binding.is_object() {
        r.binding = json!({});
    }
    r.binding[CLEARED] = json!(ledger::now());
}

/// The user no longer wants a start that still waits: nothing was started, and the task can be started again later.
pub(crate) fn withdraw(r: &mut Request, why: &str) {
    let task = r.reference.clone();
    settle_one(r, &task, why);
    r.binding["safe_restart"] = json!(true);
}

/// The task a start is about: a duty's occurrence once it exists.
fn task_of(r: &Request, seen: &Observed) -> Option<String> {
    if r.kind == "start" {
        return Some(r.reference.clone());
    }
    if let Some(task) = &r.task {
        return Some(task.clone());
    }
    let day = r.subject["due"].as_str()?.get(..10)?;
    seen.occurrences.iter().find(|(p, duty, due, _)| *p == r.project && r.subject["duty_id"] == duty.as_str() && due.starts_with(day)).map(|o| o.3.clone()).or_else(|| r.task.clone())
}

fn number(r: &Request) -> u64 {
    r.id.trim_start_matches('r').parse().unwrap_or(0)
}

/// Starts that failed, or still wait, leave the user's list once their task was started another way or is closed. Only
/// positive evidence counts: a later start request of the task, a registered worker that began after it, or the closed task.
pub(crate) fn settle(st: &mut Store, seen: &Observed, sessions: &[Session], local: &jiff::tz::TimeZone) {
    let starts: Vec<(u64, String, String, String)> = st.requests.iter().filter(|r| r.kind == "start").map(|r| (number(r), r.project.clone(), r.reference.clone(), r.id.clone())).collect();
    for r in st.requests.iter_mut().filter(|r| matches!(r.kind.as_str(), "start" | "duty-start") && (r.phase == Phase::Failed || r.waits_for_slot()) && !r.cleared()) {
        let Some(task) = task_of(r, seen) else { continue };
        let began = |s: &&Session| {
            // a duty start hands over to the start of its occurrence: that one says how it went
            s.role == "worker"
                && s.project == r.project
                && s.task == task
                && !s.ended()
                && !s.session_id.starts_with("pending-")
                && (s.state != "starting" || r.kind == "duty-start")
                && ledger::ts(&s.started_at, local).zip(ledger::ts(&r.recorded_at, local)).is_some_and(|(a, b)| a >= b)
        };
        let later = starts.iter().filter(|(n, p, t, _)| r.kind == "duty-start" && *n > number(r) && *p == r.project && *t == task).next_back();
        let why = if let Some((_, _, _, id)) = later {
            format!("{task} was started as {id}, which shows how it went.")
        } else if ledger::closed_since(seen, r, &task, local) {
            format!("{task} is closed: no start is needed.")
        } else if let Some(s) = sessions.iter().find(began) {
            format!("A worker runs on {task} (session {}).", s.session_id.chars().take(8).collect::<String>())
        } else {
            continue;
        };
        settle_one(r, &task, &why);
    }
}

fn shutting_down(home: &Path) -> bool {
    !ledger::mu_state(home)["shutdown"].as_str().unwrap_or("").is_empty()
}

/// What happens by itself, one run at a time: end the workers that are finished, then start what may start as far as slots are
/// free, the waiting starts, oldest first, then the Ready tasks.
pub(crate) fn run_waiting(agents: &Agents, ctx: &Ctx) -> Result<Value, String> {
    let Ok(_one) = status::lock_wait(&status::state_dir(&ctx.home), "waiting-starts", 0) else {
        return Ok(json!({"started": [], "waiting": [], "failed": [], "note": "another run is starting them"}));
    };
    interrupted(&ctx.home)?;
    // first: each one frees a slot
    let stopped = if shutting_down(&ctx.home) { Ok(vec![]) } else { agents::stop_finished(agents, ctx) };
    let stopped = stopped.unwrap_or_else(|e| {
        hook::log(&ctx.home, &format!("workers of closed tasks not checked: {e}"));
        vec![]
    });
    let mut out = start_all(agents, ctx)?;
    if !stopped.is_empty() {
        out["stopped"] = json!(stopped);
    }
    Ok(out)
}

/// The starts of `run_waiting`; nothing while `queue::hold_back` names a reason.
fn start_all(agents: &Agents, ctx: &Ctx) -> Result<Value, String> {
    let (mut started, mut waiting, mut failed) = (vec![], vec![], vec![]);
    let queued: Vec<Request> = ledger::load(&ctx.home)?.into_iter().filter(Request::waits_for_slot).collect();
    if let Some(why) = line::hold_back(&ctx.home) {
        return Ok(json!({"started": started, "waiting": queued.iter().map(|r| r.id.clone()).collect::<Vec<_>>(), "failed": failed, "note": why}));
    }
    let mut full: Vec<String> = vec![];
    for r in queued {
        // a task system that does not answer holds up its own tasks only
        if full.contains(&r.project) || crate::observe::hangs(&r.project) || line::hold_back(&ctx.home).is_some() {
            waiting.push(r.id);
            continue;
        }
        match agents::start_queued(agents, ctx, &r) {
            Ok(v) if v["waiting"] == true => {
                full.push(r.project);
                waiting.push(r.id);
            }
            Ok(_) => started.push(r.id),
            Err(e) => {
                hook::log(&ctx.home, &format!("waiting start {} ({}): {}", r.id, r.reference, e.trim_start_matches('\u{2}')));
                // past this phase `submit` has recorded the outcome itself; before it nothing was started
                let gave_up = ledger::update(&ctx.home, |st| {
                    let Some(q) = st.requests.iter_mut().find(|q| q.id == r.id && q.waits_for_slot()) else { return Ok(true) };
                    if shutting_down(&ctx.home) {
                        return Ok(false);
                    }
                    let tries = q.binding["tries"].as_u64().unwrap_or(0) + 1;
                    let said = e.trim_start_matches('\u{2}');
                    if e.starts_with('\u{2}') || tries >= TRIES {
                        q.phase = Phase::Failed;
                        q.failed_at = ledger::now();
                        q.result_note = format!("Nothing was started. {said}");
                        q.binding = json!({"safe_restart": true});
                        line::settled(&ctx.home, &r.project, &r.reference, Some(said))?;
                        return Ok(true);
                    }
                    q.binding["tries"] = json!(tries);
                    q.result_note = format!("Could not start yet, MUTHUR tries again: {said}");
                    Ok(false)
                })?;
                if gave_up { &mut failed } else { &mut waiting }.push(r.id);
            }
        }
    }
    let note = run_ready(agents, ctx, &mut started, &mut failed);
    let mut out = json!({"started": started, "waiting": waiting, "failed": failed});
    if let Err(e) = note {
        hook::log(&ctx.home, &format!("queue not checked: {e}"));
        out["note"] = json!(e);
    }
    Ok(out)
}

/// A run that ended while it started a task (only one runs at a time, so it is not still going on): how that ended is
/// unknown, so the task is not started again by itself.
fn interrupted(home: &Path) -> Result<(), String> {
    if let Some(e) = line::load(home).ok().and_then(|q| q.starting) {
        line::settled(home, &e.project, &e.id, Some("MUTHUR was interrupted while it started a worker. Look whether one runs before you start it again."))?;
    }
    Ok(())
}

/// Start each project's Ready tasks, top first, while it has a free slot. A task that waits for something
/// (`tasks::Recorded::waits`) keeps its place and holds up nothing. Err: the sessions could not be listed, nothing was decided.
fn run_ready(agents: &Agents, ctx: &Ctx, started: &mut Vec<String>, failed: &mut Vec<String>) -> Result<(), String> {
    for p in ctx.cfg["projects"].as_array().into_iter().flatten().filter(|p| p["workspace"].is_string()) {
        let pid = p["id"].as_str().unwrap_or("");
        if crate::observe::hangs(pid) {
            continue;
        }
        let mut tried: Vec<String> = vec![];
        loop {
            // read again for every start: one takes up to 90 s, and the user may have changed the order meanwhile
            let q = line::load(&ctx.home)?;
            if !q.ready.iter().any(|e| e.project == pid && !tried.contains(&e.id)) || line::hold_back(&ctx.home).is_some() {
                break;
            }
            let workers = agents::worker_states(&crate::sessions::load(&ctx.home)?, Some(&agents::live_map(agents)?));
            if line::running(&workers, pid) >= line::limit(p) {
                break;
            }
            // is a task that is not in the lists known to be gone? Not while anything is missing, unchecked or switched off
            let (issues, complete) = match crate::task_system::TaskDb::of(&ctx.cfg, p).and_then(|db| db.read()) {
                Ok(r) => {
                    let complete = !r.partial && r.notes.is_empty();
                    (r.tasks, complete)
                }
                Err(e) => {
                    hook::log(&ctx.home, &format!("queue of {pid} not checked: {e}"));
                    break;
                }
            };
            // waiting tasks but none at all in the answer: that is not the project the queue was built from. Nothing is
            // forgotten or started from it.
            if issues.is_empty() {
                hook::log(&ctx.home, &format!("queue of {pid} not checked: its task list came back empty while tasks wait in the queue"));
                break;
            }
            let recorded = crate::tasks::Recorded::load(&ctx.home)?;
            let own = line::own(&ctx.home, pid)?;
            let find = |id: &str| issues.iter().find(|t| t.id == id);
            // a task that cannot be seen keeps its place
            line::tidy(&ctx.home, pid, |id| find(id).map_or(!complete, |t| line::never_by_itself(t, &issues, &own).is_none() && !workers.contains_key(&(pid.to_string(), id.to_string()))))?;
            let may = |id: &str| find(id).is_some_and(|t| !t.closed() && crate::tasks::may_go_on(recorded.waits(pid, t, &issues).as_ref()));
            let Some(id) = line::load(&ctx.home)?.ready.into_iter().find(|e| e.project == pid && !tried.contains(&e.id) && may(&e.id)).map(|e| e.id) else { break };
            tried.push(id.clone());
            match agents::start_ready(agents, ctx, pid, &id) {
                Ok(v) if v["waiting"] == true => break,
                Ok(_) => started.push(id),
                Err(e) => {
                    hook::log(&ctx.home, &format!("start of {id} from the queue: {}", e.trim_start_matches('\u{2}')));
                    // still Ready: it failed before anything was tried, and `start_ready` recorded nothing
                    if line::load(&ctx.home)?.is_ready(pid, &id) {
                        if line::hold_back(&ctx.home).is_some() {
                            break;
                        }
                        if !e.starts_with('\u{2}') && line::count_try(&ctx.home, pid, &id)? < TRIES {
                            continue;
                        }
                        line::settled(&ctx.home, pid, &id, Some(&e))?;
                    }
                    failed.push(id);
                }
            }
        }
    }
    Ok(())
}

/// Let the service look (`agents::start_waiting`) when something may start, or a worker may be `finished` with its closed task: launching a worker takes up to 90 s, and neither the
/// readings nor the user may wait for that.
pub(crate) fn kick(home: &Path, finished: bool) {
    let some = || line::load(home).is_ok_and(|q| !q.ready.is_empty() || q.starting.is_some()) || ledger::load(home).is_ok_and(|l| l.iter().any(Request::waits_for_slot));
    if cfg!(test) || !(finished && !shutting_down(home) || line::hold_back(home).is_none() && some()) {
        return;
    }
    if let Some(run) = HERE.get() {
        let _ = run.send(());
    }
}

/// Where the service does what `kick` asks for. Outside of a service nothing starts by itself.
static HERE: OnceLock<Sender<()>> = OnceLock::new();

/// From now on `kick` lets a thread of this process do `run`, one at a time. The first call counts.
pub(crate) fn run_here(run: impl Fn() + Send + 'static) {
    let (tx, rx) = channel::<()>();
    if HERE.set(tx).is_ok() {
        std::thread::spawn(move || {
            while rx.recv().is_ok() {
                // asked for several times meanwhile: one run sees it all
                while rx.try_recv().is_ok() {}
                run();
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(id: &str, kind: &str, reference: &str, phase: Phase) -> Request {
        Request { id: id.into(), kind: kind.into(), reference: reference.into(), project: "p".into(), phase, recorded_at: "2026-12-22T07:00:00Z".into(), ..Default::default() }
    }

    fn duty(id: &str, phase: Phase) -> Request {
        Request {
            subject: json!({"duty_id": "p-8", "due": "2026-12-22T07:00:00-06:00"}),
            result_note: "Outcome unverified. \u{2}p has 2 live worker(s)".into(),
            ..req(id, "duty-start", "p-8@2026-12-22", phase)
        }
    }

    fn seen(closed: &[&str]) -> Observed {
        Observed {
            occurrences: vec![("p".into(), "p-8".into(), "2026-12-22T07:00:00-06:00".into(), "p-8.4".into())],
            closed_tasks: closed.iter().map(|id| ("p".to_string(), id.to_string(), "2026-12-22T09:00:00Z".to_string())).collect(),
            ..Default::default()
        }
    }

    fn settled(requests: Vec<Request>, seen: &Observed, sessions: &[Session]) -> Vec<bool> {
        let mut st = Store { counter: 99, requests };
        settle(&mut st, seen, sessions, &jiff::tz::TimeZone::UTC);
        assert!(st.requests.iter().filter(|r| r.cleared()).all(|r| r.phase == Phase::Failed && r.task.is_some()), "never reads as a success");
        st.requests.iter().map(Request::cleared).collect()
    }

    /// r409 of 2026-12-22: refused at max_parallel, then the same occurrence was started as r412.
    #[test]
    fn a_failed_duty_start_leaves_once_its_occurrence_was_started_or_closed() {
        assert_eq!(settled(vec![duty("r409", Phase::Failed)], &seen(&[]), &[]), [false], "no evidence: it stays");
        assert_eq!(settled(vec![duty("r409", Phase::Failed), req("r412", "start", "p-8.4", Phase::Done)], &seen(&[]), &[]), [true, false]);
        assert_eq!(settled(vec![duty("r409", Phase::Failed)], &seen(&["p-8.4"]), &[]), [true]);
        // an older start, another occurrence or another project proves nothing
        assert_eq!(settled(vec![req("r12", "start", "p-8.4", Phase::Done), duty("r409", Phase::Failed)], &seen(&["p-8.3"]), &[]), [false, false]);
    }

    #[test]
    fn a_failed_start_stays_until_a_worker_runs_or_the_task_closes() {
        let worker = |state: &str, at: &str| Session {
            session_id: "11112222-3".into(),
            role: "worker".into(),
            project: "p".into(),
            task: "p-1".into(),
            state: state.into(),
            started_at: at.into(),
            ..Default::default()
        };
        let r = || vec![req("r1", "start", "p-1", Phase::Failed)];
        assert_eq!(settled(r(), &seen(&[]), &[]), [false]);
        assert_eq!(settled(r(), &seen(&[]), &[worker("busy", "2026-12-22T07:00:05Z")]), [true]);
        assert_eq!(settled(r(), &seen(&[]), &[worker("busy", "2026-12-22T06:00:00Z")]), [false], "the worker before it");
        assert_eq!(settled(r(), &seen(&[]), &[worker("starting", "2026-12-22T07:00:05Z")]), [false]);
        assert_eq!(settled(r(), &seen(&[]), &[worker("ended", "2026-12-22T07:00:05Z")]), [false]);
        assert_eq!(settled(r(), &seen(&["p-1"]), &[]), [true]);
        assert_eq!(settled(vec![req("r1", "start", "p-1", Phase::Sending), req("r2", "stop", "p-1", Phase::Failed)], &seen(&["p-1"]), &[]), [false, false], "only starts that ended or wait");
    }
}
