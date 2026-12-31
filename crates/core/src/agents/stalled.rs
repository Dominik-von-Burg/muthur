//! Work that stands still while nobody is asked anything (chief-822): a started MUTHUR task without a working worker, and
//! nothing on its way to or from the user. The worker's Stop hook asks the worker (`hook`), `watch` wakes MUTHUR, again
//! and again while it lasts (chief-bz3): only what is recorded ends it, never a note or a chat message.
//! No model decides: the task system, the action store and the session list do.
use super::*;
use crate::tasks::Recorded;

/// A stall of `Why::Unknown` that lasts is told again after this long.
const REPEAT_SECS: i64 = 1800;
/// The key in mu.json: {"<project>:<task>": {since, turn_at, told_at, told_as}}.
const KEY: &str = "stalls";

/// What is known about a worker that does not work.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Why {
    /// Its turn or its session is over, and nothing is left that wakes it.
    Stopped,
    /// Something it started or scheduled will wake it, unless that hangs.
    Waiting,
    Unknown,
}

impl Why {
    fn name(self) -> &'static str {
        match self {
            Why::Stopped => "stopped",
            Why::Waiting => "waiting",
            Why::Unknown => "unknown",
        }
    }

    /// How long a task stands still before MUTHUR is woken. Tests cannot wait that long.
    fn secs(self) -> i64 {
        let (var, secs) = match self {
            // a command that ends in the last moment of a turn starts the next one right after it
            Why::Stopped => ("MU_STALL_STOPPED_SECS", 10),
            // longer than a usual build or CI run
            Why::Waiting => ("MU_STALL_WAITING_SECS", 1800),
            Why::Unknown => ("MU_STALL_SECS", 600),
        };
        crate::watch::env(var, secs) as i64
    }
}

/// What a look found: the stalls to tell MUTHUR about, and in how many seconds to look again for a worker that just stopped.
/// Its CLI may still list such a one as busy, as long as the hook at the end of its turn runs, which asks for this look.
#[derive(Default)]
pub struct Stalled {
    pub rows: Vec<Value>,
    pub again: Option<u64>,
}

/// One task that stands still right now.
#[derive(Clone, Debug, PartialEq)]
struct Still {
    key: String,
    /// When its worker last began a turn: a later one makes a new stall.
    turn_at: String,
    why: Why,
    row: Value,
}

/// A mu task that was started and is not put back, paused or done.
fn started(t: &Task, issues: &[Task], own: &crate::queue::Own) -> bool {
    ["in_progress", "blocked"].contains(&t.status.as_str()) && t.meta("exec_thread").is_some_and(|x| !x.is_empty()) && !status::is_decision(t) && status::is_mu(t, issues, own)
}

/// `ending` is set for a worker whose turn is over and that its CLI still lists as busy: it does not stand still yet.
fn still(home: &Path, pid: &str, issues: &[Task], reg: &[Session], live: &HashMap<String, Live>, recorded: &Recorded, ending: &mut bool) -> Vec<Still> {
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
        // what its hooks said last; a CLI may list a session that waits for its own command as busy
        let newest = own.iter().max_by(|a, b| a.started_at.cmp(&b.started_at)).filter(|s| s.closed_at.is_empty());
        let runs = ["idle", "busy"].contains(&worker.as_str());
        let why = match newest.map(|s| (s.state.as_str(), s.background)) {
            Some(("idle", Some(true))) if runs => Why::Waiting,
            Some(("idle", Some(false)) | ("ended", _)) => Why::Stopped,
            _ => Why::Unknown,
        };
        let worker = match why {
            Why::Waiting => "waiting".to_string(),
            _ if ["idle", "parked", "gone"].contains(&worker.as_str()) => worker,
            _ => {
                *ending |= why == Why::Stopped && worker == "busy";
                continue;
            }
        };
        out.push(Still {
            key: format!("{pid}:{}", t.id),
            turn_at: own.iter().map(|s| s.turn_at.as_str()).max().unwrap_or("").into(),
            why,
            row: json!({"project": pid, "task": t.id, "title": t.title, "task_status": t.status, "worker": worker, "why": why.name()}),
        });
    }
    out
}

/// The blocked tasks of project `pid` that stand still right now: blocked, and nothing says for what. `mu agent list`
/// calls them `unasked`, so startup and the briefing name them without waiting for `watch`.
pub(super) fn unasked(home: &Path, pid: &str, issues: &[Task], reg: &[Session], live: &HashMap<String, Live>, recorded: &Recorded) -> Vec<String> {
    still(home, pid, issues, reg, live, recorded, &mut false).iter().filter(|s| s.why != Why::Waiting && s.row["task_status"] == "blocked").map(|s| s.row["task"].as_str().unwrap_or("").to_string()).collect()
}

/// Compare with what was seen before and return the stalls to report. A stop and a wait are
/// reported once; what is not known to be either again every `repeat` seconds while it lasts. After its worker worked in between, or after it was gone (answered, reviewed, closed), it starts anew. `unread`:
/// projects whose tasks could not be read; what is known about them stays.
fn due(seen: &mut serde_json::Map<String, Value>, now: &[Still], unread: &[String], at: i64, repeat: i64) -> Vec<Value> {
    seen.retain(|k, _| now.iter().any(|s| s.key == *k) || unread.iter().any(|p| k.starts_with(&format!("{p}:"))));
    let mut out = vec![];
    for s in now {
        let old = seen.get(&s.key).filter(|o| s.turn_at.as_str() <= o["turn_at"].as_str().unwrap_or(""));
        let Some(o) = old else {
            seen.insert(s.key.clone(), json!({"since": at, "turn_at": s.turn_at}));
            continue;
        };
        let age = at - o["since"].as_i64().unwrap_or(at);
        let is_due = match o["told_at"].as_i64() {
            None => age >= s.why.secs(),
            Some(_) if o["told_as"] == Why::Stopped.name() => false,
            Some(told) => s.why == Why::Stopped || s.why == Why::Unknown && at - told >= repeat,
        };
        if is_due {
            let mut row = s.row.clone();
            row["minutes"] = json!(age / 60);
            out.push(row);
        }
    }
    out
}

/// The stalls MUTHUR has not been told about. Err: the sessions could not be listed, so nothing is concluded.
pub fn stalled(ctx: &Ctx) -> Result<Stalled, String> {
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
    let mut ending = false;
    let now: Vec<Still> = by.iter().flat_map(|(pid, issues)| still(&ctx.home, pid, issues, &reg, &live, &recorded, &mut ending)).collect();
    let repeat = crate::watch::env("MU_STALL_REPEAT_SECS", REPEAT_SECS as u64) as i64;
    let mut out = Stalled::default();
    ledger::set_mu_state(&ctx.home, |m| {
        let mut seen = m.get(KEY).and_then(Value::as_object).cloned().unwrap_or_default();
        out.rows = due(&mut seen, &now, &unread, jiff::Timestamp::now().as_second(), repeat);
        let untold = now.iter().any(|s| s.why == Why::Stopped && seen[&s.key]["told_as"] != Why::Stopped.name());
        out.again = (ending || untold).then(|| Why::Stopped.secs() as u64);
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
                o["told_as"] = r["why"].clone();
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
            still(Path::new("no-such-home"), "p", &[t], reg, l, &Recorded::of("p", &["p-1"]), &mut false).first().map(|s| s.row["worker"].as_str().unwrap().to_string())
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
    }

    #[test]
    fn a_worker_that_stopped_is_told_from_one_that_waits_and_from_one_nobody_knows_about() {
        let why = |background: Option<bool>, session: &str, l: &HashMap<String, Live>| {
            let w = Session { background, state: session.into(), ..worker("1") };
            still(Path::new("no-such-home"), "p", &[started_task(json!({}))], &[w], l, &Recorded::of("p", &["p-1"]), &mut false).first().map(|s| (s.why, s.row["worker"].as_str().unwrap().to_string()))
        };
        let is = |w: Why, worker: &str| Some((w, worker.to_string()));
        // Claude Code lists a session that waits for its own command as busy
        assert_eq!(why(Some(true), "idle", &live("busy", true)), is(Why::Waiting, "waiting"));
        assert_eq!(why(Some(true), "idle", &live("idle", true)), is(Why::Waiting, "waiting"));
        assert_eq!(why(Some(true), "idle", &live("parked", false)), is(Why::Unknown, "parked"), "nothing runs in a parked session");
        assert_eq!(why(Some(false), "idle", &live("idle", true)), is(Why::Stopped, "idle"));
        assert_eq!(why(Some(false), "idle", &live("busy", true)), None, "not yet listed as stopped");
        let mut ending = false;
        let w = Session { background: Some(false), ..worker("1") };
        still(Path::new("no-such-home"), "p", &[started_task(json!({}))], &[w], &live("busy", true), &Recorded::of("p", &["p-1"]), &mut ending);
        assert!(ending, "looked at again soon");
        assert_eq!(why(None, "ended", &live("stopped", false)), is(Why::Stopped, "gone"));
        assert_eq!(why(None, "busy", &live("stopped", false)), is(Why::Unknown, "gone"), "it crashed: its CLI may start it again");
        assert_eq!(why(None, "idle", &live("idle", true)), is(Why::Unknown, "idle"), "a CLI that does not say");
        assert_eq!(why(None, "busy", &live("busy", true)), None);
    }

    #[test]
    fn a_stop_is_reported_soon_and_once_and_a_wait_late_and_once() {
        let mut seen = serde_json::Map::new();
        let mut at = |why: Why, turn: &str, t: i64| {
            let now = [Still { key: "p:p-1".into(), turn_at: turn.into(), why, row: json!({}) }];
            let told = !due(&mut seen, &now, &[], t, REPEAT_SECS).is_empty();
            if told {
                seen["p:p-1"]["told_at"] = json!(t);
                seen["p:p-1"]["told_as"] = json!(why.name());
            }
            told
        };
        assert_eq!((at(Why::Stopped, "1", 0), at(Why::Stopped, "1", 9), at(Why::Stopped, "1", 10)), (false, false, true));
        assert!(!at(Why::Stopped, "1", 90_000) && !at(Why::Unknown, "1", 99_000), "the same stop, also after its session left the registry");
        assert_eq!((at(Why::Waiting, "2", 100_000), at(Why::Waiting, "2", 101_799), at(Why::Waiting, "2", 101_800)), (false, false, true));
        assert!(!at(Why::Waiting, "2", 190_000), "the same wait");
        assert!(at(Why::Stopped, "2", 190_001), "then it ended");
        assert!(!at(Why::Stopped, "3", 200_000) && at(Why::Stopped, "3", 200_010), "another turn, another stop");
    }

    #[test]
    fn only_something_recorded_keeps_a_task_quiet() {
        let w = [worker("1")];
        let left = |t: Task| still(Path::new("no-such-home"), "p", &[t], &w, &live("idle", true), &Recorded::of("p", &["p-1"]), &mut false).len();
        assert_eq!(left(started_task(json!({"status": "blocked", "notes": "kept open on purpose"}))), 1);
        assert_eq!(left(started_task(json!({"status": "blocked", "labels": ["review-ready"]}))), 0);
    }

    #[test]
    fn a_stall_is_reported_again_while_it_lasts() {
        let mut seen = serde_json::Map::new();
        let s = |turn: &str| vec![Still { key: "p:p-1".into(), turn_at: turn.into(), why: Why::Unknown, row: json!({"project": "p", "task": "p-1"}) }];
        let mut at = |now: &[Still], unread: &[&str], t: i64, tell: bool| {
            let r = due(&mut seen, now, &unread.iter().map(|x| x.to_string()).collect::<Vec<_>>(), t, REPEAT_SECS);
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
