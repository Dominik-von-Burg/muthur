//! Work that stands still while nobody is asked anything (chief-822): a started MUTHUR task without a working worker, and
//! nothing on its way to or from the user. The worker's Stop hook asks the worker (`hook`), `watch` wakes MUTHUR, again
//! and again while it lasts (chief-bz3): only what is recorded ends it, never a note or a chat message.
//! No model decides: the task system, the action store and the session list do.
use super::*;
use crate::tasks::Recorded;

/// How long a task must stand still before MUTHUR is woken.
const STALL_SECS: i64 = 600;
/// The same for a worker that ended its turn while something it started still runs (a build, a watched CI run): that wakes it.
const BACKGROUND_SECS: i64 = 3600;
/// A stall that lasts is told again after this long.
const REPEAT_SECS: i64 = 1800;
/// The key in mu.json: {"<project>:<task>": {since, turn_at, told_at}}.
const KEY: &str = "stalls";

/// One task that stands still right now.
#[derive(Clone, Debug, PartialEq)]
struct Still {
    key: String,
    /// When its worker last began a turn: a later one makes a new stall.
    turn_at: String,
    after: i64,
    row: Value,
}

/// A mu task that was started and is not put back, paused or done.
fn started(t: &Task, issues: &[Task], own: &crate::queue::Own) -> bool {
    ["in_progress", "blocked"].contains(&t.status.as_str()) && t.meta("exec_thread").is_some_and(|x| !x.is_empty()) && !status::is_decision(t) && status::is_mu(t, issues, own)
}

fn still(home: &Path, pid: &str, issues: &[Task], reg: &[Session], live: &HashMap<String, Live>, recorded: &Recorded) -> Vec<Still> {
    // A worker waiting on a native permission prompt already has a request.
    let prompts = crate::permit::open(home);
    let states = worker_states(reg, Some(live));
    // when it cannot be read, `mu status` says so
    let own = recorded.own(pid).unwrap_or_default();
    let mut out = vec![];
    for t in issues.iter().filter(|t| started(t, issues, &own) && recorded.waits(pid, t, issues).is_none()) {
        let own: Vec<&Session> = reg.iter().filter(|s| s.project == pid && s.task == t.id).collect();
        // a session of a CLI this MUTHUR does not know: nothing may be concluded
        if own.iter().any(|s| !s.ended() && crate::adapters::agent(s.agent_id()).is_none()) {
            continue;
        }
        let worker = match states.get(&(pid.to_string(), t.id.clone())) {
            Some(w) => w.clone(),
            None => match t.meta("exec_thread").and_then(split_ref) {
                Some((_, id)) => get_live(live, id).filter(|l| l.alive || l.state == "parked").map_or("gone".into(), |l| l.state.clone()),
                None if own.is_empty() => continue,
                None => "gone".into(),
            },
        };
        // `waiting` is a permission prompt (the app shows it), or a worker back at its own prompt after it asked something in its
        // chat: that one stands still
        let permission = |l: &Live| l.waiting_for.contains("permission");
        if prompts.iter().any(|p| own.iter().any(|s| s.session_id == p.session_id && !s.ended())) {
            continue;
        }
        let prompted = own.iter().filter_map(|s| live_of(live, s)).any(permission) || t.meta("exec_thread").and_then(split_ref).and_then(|(_, id)| get_live(live, id)).is_some_and(permission);
        let worker = if worker == "waiting" && !prompted { "idle".to_string() } else { worker };
        if !["idle", "parked", "gone"].contains(&worker.as_str()) {
            continue;
        }
        let newest = own.iter().max_by(|a, b| a.started_at.cmp(&b.started_at));
        let background = worker == "idle" && newest.is_some_and(|s| s.background);
        out.push(Still {
            key: format!("{pid}:{}", t.id),
            turn_at: own.iter().map(|s| s.turn_at.as_str()).max().unwrap_or("").into(),
            after: if background { BACKGROUND_SECS } else { STALL_SECS },
            row: json!({"project": pid, "task": t.id, "title": t.title, "task_status": t.status, "worker": worker}),
        });
    }
    out
}

/// The blocked tasks of project `pid` that stand still right now: blocked, and nothing says for what. `mu agent list`
/// calls them `unasked`, so startup and the briefing name them without waiting for `watch`.
pub(super) fn unasked(home: &Path, pid: &str, issues: &[Task], reg: &[Session], live: &HashMap<String, Live>, recorded: &Recorded) -> Vec<String> {
    still(home, pid, issues, reg, live, recorded).iter().filter(|s| s.row["task_status"] == "blocked").map(|s| s.row["task"].as_str().unwrap_or("").to_string()).collect()
}

/// Compare with what was seen before and return the stalls to report. One is reported again every `repeat` seconds while it
/// lasts; after its worker worked in between, or after it was gone (answered, reviewed, closed), it starts anew. `unread`:
/// projects whose tasks could not be read; what is known about them stays.
fn due(seen: &mut serde_json::Map<String, Value>, now: &[Still], unread: &[String], at: i64, after: Option<i64>, repeat: i64) -> Vec<Value> {
    seen.retain(|k, _| now.iter().any(|s| s.key == *k) || unread.iter().any(|p| k.starts_with(&format!("{p}:"))));
    let mut out = vec![];
    for s in now {
        let old = seen.get(&s.key).filter(|o| s.turn_at.as_str() <= o["turn_at"].as_str().unwrap_or(""));
        let Some(o) = old else {
            seen.insert(s.key.clone(), json!({"since": at, "turn_at": s.turn_at}));
            continue;
        };
        let age = at - o["since"].as_i64().unwrap_or(at);
        if age >= after.unwrap_or(s.after) && o["told_at"].as_i64().is_none_or(|t| at - t >= repeat) {
            let mut row = s.row.clone();
            row["minutes"] = json!(age / 60);
            out.push(row);
        }
    }
    out
}

/// The stalls MUTHUR has not been told about. Err: the sessions could not be listed, so nothing is concluded.
pub fn stalled(ctx: &Ctx) -> Result<Vec<Value>, String> {
    let (mut by, mut unread) = (vec![], vec![]);
    let projects = status::task_projects(ctx);
    let mut read = status::recent(ctx, &projects, None, false).projects;
    for pid in projects.iter().filter_map(|p| p["id"].as_str()) {
        let Some(tasks) = read.remove(pid) else { continue };
        let pid = pid.to_string();
        match &tasks.tasks {
            Ok(r) => {
                if r.partial {
                    unread.push(pid.clone());
                }
                by.push((pid, r.tasks.clone()));
            }
            Err(_) => unread.push(pid),
        }
    }
    let threads = by.iter().flat_map(|(_, i)| i).filter(|t| !t.closed()).filter_map(|t| t.meta("exec_thread"));
    let live = live_map(&Agents::in_use(&ctx.home, &ctx.cfg).and_named(threads))?;
    let reg = sessions::load(&ctx.home)?;
    let recorded = Recorded::load(&ctx.home)?;
    let now: Vec<Still> = by.iter().flat_map(|(pid, issues)| still(&ctx.home, pid, issues, &reg, &live, &recorded)).collect();
    // tests cannot wait ten minutes
    let secs = |name: &str| std::env::var(name).ok().and_then(|s| s.parse().ok());
    let (after, repeat) = (secs("MU_STALL_SECS"), secs("MU_STALL_REPEAT_SECS").unwrap_or(REPEAT_SECS));
    let mut out = vec![];
    ledger::set_mu_state(&ctx.home, |m| {
        let mut seen = m.get(KEY).and_then(Value::as_object).cloned().unwrap_or_default();
        out = due(&mut seen, &now, &unread, jiff::Timestamp::now().as_second(), after, repeat);
        m.insert(KEY.into(), Value::Object(seen));
    })?;
    Ok(out)
}

/// MUTHUR has been told about these rows of `stalled`.
pub fn reported(home: &Path, rows: &[Value]) -> Result<(), String> {
    ledger::set_mu_state(home, |m| {
        for r in rows {
            let key = format!("{}:{}", crate::text(&r["project"]), crate::text(&r["task"]));
            if let Some(o) = m.get_mut(KEY).and_then(|s| s.get_mut(&key)) {
                o["told_at"] = json!(jiff::Timestamp::now().as_second());
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::task_system::task as of;

    fn started_task(extra: Value) -> Task {
        let mut v = json!({"id": "p-1", "title": "T", "status": "in_progress", "metadata": {"exec_thread": "claude:u1"}});
        v.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        of(&v)
    }

    fn live(state: &str, alive: bool) -> HashMap<String, Live> {
        HashMap::from([("u1".to_string(), Live { agent: "claude", session_id: "u1".into(), state: state.into(), alive, ..Default::default() })])
    }
    fn worker(turn: &str) -> Session {
        Session { session_id: "u1".into(), role: "worker".into(), project: "p".into(), task: "p-1".into(), state: "idle".into(), turn_at: turn.into(), ..Default::default() }
    }

    #[test]
    fn only_started_tasks_without_a_working_worker_stand_still() {
        let of = |t: Task, reg: &[Session], l: &HashMap<String, Live>| {
            still(Path::new("no-such-home"), "p", &[t], reg, l, &Recorded::of("p", &["p-1"])).first().map(|s| s.row["worker"].as_str().unwrap().to_string())
        };
        let t = || started_task(json!({}));
        let w = [worker("1")];
        for (state, alive, want) in [("idle", true, Some("idle")), ("parked", false, Some("parked")), ("stopped", false, Some("gone")), ("busy", true, None), ("waiting", true, Some("idle"))] {
            assert_eq!(of(t(), &w, &live(state, alive)).as_deref(), want, "{state}");
        }
        let mut asks = live("waiting", true);
        asks.get_mut("u1").unwrap().waiting_for = "permission prompt".into();
        assert_eq!((of(t(), &w, &asks), of(t(), &[], &asks)), (None, None), "a permission prompt is the user's, and shown");
        assert_eq!(of(t(), &[], &HashMap::new()).as_deref(), Some("gone"), "no session left at all");
        assert_eq!(of(t(), &[], &live("busy", true)), None, "a session only the task names");
        assert_eq!(of(started_task(json!({"status": "blocked"})), &w, &live("idle", true)).as_deref(), Some("idle"));
        for (what, extra) in [
            ("put back", json!({"status": "open"})),
            ("paused", json!({"status": "deferred"})),
            ("never started", json!({"metadata": {}})),
            ("not MUTHUR's", json!({"id": "p-2"})),
            ("another tool", json!({"metadata": {"exec_thread": "t3:x"}})),
        ] {
            assert_eq!(of(started_task(extra), &[], &HashMap::new()), None, "{what}");
        }
        let other = Session { agent: "unheard-of".into(), ..worker("1") };
        assert_eq!(of(t(), &[other], &HashMap::new()), None, "a CLI MUTHUR does not know");
        let busy_shell = Session { background: true, ..worker("1") };
        assert_eq!(still(Path::new("no-such-home"), "p", &[t()], std::slice::from_ref(&busy_shell), &live("idle", true), &Recorded::of("p", &["p-1"]))[0].after, BACKGROUND_SECS);
        assert_eq!(still(Path::new("no-such-home"), "p", &[t()], &[busy_shell], &live("parked", false), &Recorded::of("p", &["p-1"]))[0].after, STALL_SECS, "nothing runs in a parked session");
    }

    #[test]
    fn only_something_recorded_keeps_a_task_quiet() {
        let w = [worker("1")];
        let left = |t: Task| still(Path::new("no-such-home"), "p", &[t], &w, &live("idle", true), &Recorded::of("p", &["p-1"])).len();
        assert_eq!(left(started_task(json!({"status": "blocked", "notes": "kept open on purpose"}))), 1);
        assert_eq!(left(started_task(json!({"status": "blocked", "labels": ["review-ready"]}))), 0);
    }

    #[test]
    fn a_stall_is_reported_again_while_it_lasts() {
        let mut seen = serde_json::Map::new();
        let s = |turn: &str| vec![Still { key: "p:p-1".into(), turn_at: turn.into(), after: STALL_SECS, row: json!({"project": "p", "task": "p-1"}) }];
        let mut at = |now: &[Still], unread: &[&str], t: i64, tell: bool| {
            let r = due(&mut seen, now, &unread.iter().map(|x| x.to_string()).collect::<Vec<_>>(), t, None, REPEAT_SECS);
            if tell && !r.is_empty() {
                seen["p:p-1"]["told_at"] = json!(t);
            }
            r.len()
        };
        assert_eq!((at(&s("1"), &[], 0, true), at(&s("1"), &[], 599, true)), (0, 0));
        assert_eq!(at(&s("1"), &[], 600, false), 1);
        assert_eq!(at(&s("1"), &[], 900, true), 1, "not told yet: still due");
        assert_eq!((at(&s("1"), &[], 900 + REPEAT_SECS - 1, true), at(&s("1"), &[], 900 + REPEAT_SECS, true)), (0, 1), "and again, as long as it lasts");
        assert_eq!(at(&s(""), &[], 900 + 2 * REPEAT_SECS, true), 1, "also after its session left the registry");
        assert_eq!((at(&[], &["p"], 900_002, false), at(&s("1"), &[], 900_003, true)), (0, 1), "an unreadable project changes nothing");
        assert_eq!((at(&s("2"), &[], 900_100, true), at(&s("2"), &[], 900_700, true), at(&s("2"), &[], 901_400, true)), (0, 1, 0), "it worked again: a new stall");
        assert_eq!((at(&[], &[], 902_000, true), at(&s("2"), &[], 902_100, true), at(&s("2"), &[], 902_700, true)), (0, 0, 1), "it was over in between");
    }
}
