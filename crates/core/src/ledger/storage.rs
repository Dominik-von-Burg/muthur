//! The requests are held in memory (`store`); two files under one lock (`LOCK_FILE`) are their saved copy:
//! - `state/actions.json`: the current state, `{"counter": N, "actions": [latest revision of each retained action]}`.
//!   Rewritten whole, soon after a change.
//! - `state/actions.jsonl`: the history, one line `{"id","revision","at","body"}` per revision, and a marker
//!   `{"id","revision","at","removed":true}` when an action leaves actions.json (pruned). Append-only, never
//!   rewritten, read by `history` and to rebuild a damaged actions.json. A pruned action keeps its lines here.
//!
//! A change is made only once its new revisions are on disk in the history: that line is what keeps an answer of the
//! user. actions.json follows. So a start takes actions.json and everything the history knows beyond it.
use super::*;
use crate::store;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

pub const HISTORY_FILE: &str = "actions.jsonl";
pub const LOCK_FILE: &str = "actions";
/// How long a writer waits for another one.
const WAIT_SECS: u64 = 20;

fn bad(what: &str) -> String {
    format!("action store {}: {what}", FILE)
}

fn number(id: &str) -> Option<u64> {
    id.strip_prefix('r').and_then(|n| n.parse().ok()).filter(|n| *n > 0)
}

fn guard(home: &Path) -> Result<status::Lock, String> {
    lock_wait(&state_dir(home), LOCK_FILE, WAIT_SECS)
}

pub(super) fn parse(text: &str) -> Result<Store, String> {
    let v: Value = serde_json::from_str(text).map_err(|e| bad(&format!("invalid JSON ({e})")))?;
    let counter = v["counter"].as_u64().ok_or_else(|| bad("no counter"))?;
    let mut st = Store { counter, requests: vec![] };
    let mut seen = HashSet::new();
    for a in v["actions"].as_array().ok_or_else(|| bad("no actions list"))? {
        let r = Request::from_json(a);
        let n = number(&r.id).ok_or_else(|| bad("invalid action ID"))?;
        if n > counter || !seen.insert(r.id.clone()) || r.revision == 0 {
            return Err(bad("inconsistent action revision"));
        }
        st.requests.push(r);
    }
    Ok(st)
}

/// The lines of the history, oldest first; none when there is no file. One that does not parse is skipped.
fn lines(home: &Path) -> Result<Vec<Value>, String> {
    let path = state_dir(home).join(HISTORY_FILE);
    match std::fs::read_to_string(&path) {
        Ok(t) => Ok(t.lines().filter_map(|l| serde_json::from_str(l).ok()).collect()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(vec![]),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// `st` as the history leaves it: every revision it holds that is not older than the one in `st`, every action it holds
/// that `st` lacks, without those a removal marker names, and the highest ID as the counter. Of two lines of one revision
/// the last counts: the one before was written by a change that then failed. From an empty `st`: the state the history
/// describes. `true`: that is not what `st` held.
fn replay(home: &Path, mut st: Store) -> Result<(Store, bool), String> {
    let held = (st.counter, st.requests.clone());
    let mut last: HashMap<u64, (u64, Option<Request>)> = st.requests.drain(..).filter_map(|r| Some((number(&r.id)?, (r.revision, Some(r))))).collect();
    for v in lines(home)? {
        let Some(n) = v["id"].as_str().and_then(number) else { continue };
        st.counter = st.counter.max(n);
        let revision = v["revision"].as_u64().unwrap_or(0);
        if last.get(&n).is_some_and(|(have, _)| *have > revision) {
            continue;
        }
        let r = (v["removed"] != true).then(|| Request::from_json(&v["body"]));
        if r.as_ref().is_some_and(|r| r.id != v["id"].as_str().unwrap_or("") || r.revision == 0 || r.revision != revision) {
            continue;
        }
        last.insert(n, (revision, r));
    }
    let mut ids: Vec<u64> = last.keys().copied().collect();
    ids.sort_unstable();
    st.requests = ids.iter().filter_map(|n| last.remove(n)?.1).collect();
    let differs = held != (st.counter, st.requests.clone());
    Ok((st, differs))
}

/// The saved state: actions.json with what the history knows beyond it (`true`: write it back). Missing with an empty
/// history: a new, empty store. Missing although the history holds actions: an error, because reading it as empty would
/// drop what the user answered. Unreadable as a store: rebuilt from the history, with a line in hook.log.
fn read(home: &Path) -> Result<(Store, bool), String> {
    let empty = || Store { counter: 0, requests: vec![] };
    let path = state_dir(home).join(FILE);
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if replay(home, empty())?.0.counter > 0 {
                return Err(format!("{} is missing although {HISTORY_FILE} holds actions - nothing was changed; restore it from a backup", path.display()));
            }
            return Ok((empty(), false));
        }
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    match parse(&text) {
        Ok(st) => replay(home, st),
        Err(e) => {
            crate::hook::log(home, &format!("{e} - rebuilt the current state from {HISTORY_FILE}"));
            Ok((replay(home, empty())?.0, true))
        }
    }
}

fn render(st: &Store) -> Vec<u8> {
    let doc = json!({"counter": st.counter, "actions": st.requests.iter().map(Request::to_json).collect::<Vec<_>>()});
    serde_json::to_string_pretty(&doc).unwrap_or_default().into_bytes()
}

fn held(home: &Path) -> Result<Arc<Store>, String> {
    let path = state_dir(home).join(FILE);
    store::get_repaired(&path, || {
        let (st, behind) = read(home)?;
        let bytes = behind.then(|| render(&st));
        Ok((st, bytes))
    })
}

/// The current requests for hooks that look often, empty when unreadable. Decide nothing on it that `access` does not
/// check again.
pub(super) fn peek(home: &Path) -> Vec<Request> {
    load(home).unwrap_or_default()
}

pub(super) fn load(home: &Path) -> Result<Vec<Request>, String> {
    Ok(held(home)?.requests.clone())
}

/// The parts of a request's binding that belong to what was asked and answered. The rest (`queued`, `cleared_at`, ...) is
/// about carrying it out.
const AGREED: [&str; 6] = ["operation", "approved", "method", "scope", "digest", "requested"];

/// May `new` be the next revision of `old`? The one place that keeps the rules of the lifecycle, whoever writes: what was
/// asked never changes, nor does the response once it is given, and a request only moves on. A changed question or another
/// answer is a new request.
fn follows(old: &Request, new: &Request) -> Result<(), String> {
    let (was, is) = (old.state(), new.state());
    // a detail that was not known yet may be filled in
    let kept = |a: &Option<String>, b: &Option<String>| a.is_none() || a == b;
    let asked = |r: &Request| (r.kind.clone(), r.reference.clone(), r.project.clone(), r.replaces.clone(), r.asked_at.clone());
    if asked(old) != asked(new) || old.subject != new.subject || !kept(&old.task, &new.task) || !kept(&old.digest, &new.digest) {
        return Err("cannot be changed: a changed question is a new request".into());
    }
    if was != is && (is < was || is == State::Withdrawn && was != State::Pending || was == State::Withdrawn) {
        return Err(format!("is {} and cannot become {}", was.key(), is.key()));
    }
    // done and failed are how carrying out the answer ended
    if matches!(old.phase, Phase::Done | Phase::Failed) && new.phase != old.phase {
        return Err(format!("is {} and cannot become {}", old.phase.key(), new.phase.key()));
    }
    if is == State::Withdrawn && !new.response.is_empty() {
        return Err("was answered and cannot be withdrawn".into());
    }
    let answered = |r: &Request| (r.response.clone(), r.sha.clone(), r.digest.clone(), r.recorded_at.clone(), r.recorded_by, AGREED.map(|k| r.binding[k].clone()));
    if !old.unanswered() && answered(old) != answered(new) {
        return Err("was answered: its response cannot be changed".into());
    }
    Ok(())
}

/// Read-modify-write under the lock. Every request `f` added or changed gets the next revision and one history line; a
/// change that `follows` does not allow fails the whole write.
pub(super) fn access<T>(home: &Path, f: impl FnOnce(&mut Store) -> Result<T, String>) -> Result<T, String> {
    let _lock = guard(home)?;
    let old = held(home)?;
    let mut st = Store::clone(&old);
    let before: HashMap<String, Request> = st.requests.iter().map(|r| (r.id.clone(), r.clone())).collect();
    let counter = st.counter;
    let out = f(&mut st)?;
    if st.counter < counter {
        return Err(bad("counter went back"));
    }
    let mut ids = HashSet::new();
    let mut lines = String::new();
    for r in st.requests.iter_mut() {
        if !ids.insert(r.id.clone()) {
            return Err(bad("duplicate action ID"));
        }
        match before.get(&r.id) {
            Some(old) if old == r => continue,
            Some(old) if old.revision != r.revision => return Err(bad("inconsistent action revision")),
            Some(old) => follows(old, r).map_err(|what| bad(&format!("{} {what}", r.id)))?,
            // a new action takes a number nobody had before, even one since pruned
            None if r.revision != 0 || !number(&r.id).is_some_and(|n| n > counter && n <= st.counter) => return Err(bad("invalid new action ID")),
            None => {}
        }
        r.revision += 1;
        lines.push_str(&json!({"id": r.id, "revision": r.revision, "at": now(), "body": r.to_json()}).to_string());
        lines.push('\n');
    }
    // a removal is logged too, so a rebuild from the history does not bring the action back
    let mut gone: Vec<&Request> = before.values().filter(|r| !ids.contains(&r.id)).collect();
    gone.sort_by_key(|r| number(&r.id));
    for r in &gone {
        lines.push_str(&json!({"id": r.id, "revision": r.revision + 1, "at": now(), "removed": true}).to_string());
        lines.push('\n');
    }
    // the user still has to answer it: it ends as withdrawn, it does not vanish
    if let Some(r) = gone.iter().find(|r| r.state() == State::Pending) {
        return Err(bad(&format!("{} is pending and cannot be removed", r.id)));
    }
    if lines.is_empty() && st.counter == counter {
        return Ok(out);
    }
    let dir = state_dir(home);
    if !lines.is_empty() {
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        // a history without actions.json reads as a lost file: it is there before the first line is
        if old.counter == 0 {
            store::save(&dir.join(FILE), Store::clone(&old), &render(&old))?;
        }
        store::append_now(&dir.join(HISTORY_FILE), lines.as_bytes())?;
    }
    let bytes = render(&st);
    store::later(&dir.join(FILE), st, bytes);
    Ok(out)
}

/// The last revision of an action that is no longer in actions.json (pruned). None: it is still there, or never existed.
pub(in crate::ledger) fn departed(home: &Path, id: &str) -> Option<Request> {
    let all = history(home, id).ok()?;
    if load(home).ok()?.iter().any(|r| r.id == id) {
        return None;
    }
    all.as_array()?.last().map(|v| Request::from_json(&v["action"]))
}

/// Every request the history knows, as of its last revision: (when that was written, has it left actions.json, the request).
fn latest(home: &Path) -> Result<Vec<(String, bool, Request)>, String> {
    latest_matching(home, |_| true)
}

/// Keep only the revisions of interest to a projection. Stream the log: the sidebar need
/// not allocate one entry (or even one line buffer) for every historical request.
fn latest_matching(home: &Path, keep: impl Fn(&Value) -> bool) -> Result<Vec<(String, bool, Request)>, String> {
    use std::io::{BufRead, BufReader};
    let _lock = guard(home)?;
    let path = state_dir(home).join(HISTORY_FILE);
    let file = match std::fs::File::open(&path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    let mut last: HashMap<String, (Value, bool)> = HashMap::new();
    for line in BufReader::new(file).lines() {
        let line = line.map_err(|e| format!("{}: {e}", path.display()))?;
        let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
        let Some(id) = v["id"].as_str().map(String::from) else { continue };
        if v["removed"] == true {
            last.entry(id).and_modify(|x| x.1 = true);
        } else if keep(&v["body"]) && last.get(&id).is_none_or(|(old, _)| old["revision"].as_u64() <= v["revision"].as_u64()) {
            last.insert(id, (v, false));
        }
    }
    Ok(last.into_values().map(|(v, removed)| (v["at"].as_str().unwrap_or("").to_string(), removed, Request::from_json(&v["body"]))).collect())
}

/// The last `max` requests to the user that are over (resolved or withdrawn), newest first, each as it ended. Also those
/// that left actions.json.
pub fn ended(home: &Path, max: usize) -> Result<Vec<Request>, String> {
    let mut out: Vec<(String, Request)> = latest(home)?
        .into_iter()
        // one that left the list while it was answered is over too: its task or pull request was gone
        .filter(|(_, removed, r)| r.to_user() && (matches!(r.state(), State::Resolved | State::Withdrawn) || *removed && r.state() == State::Answered))
        .map(|(at, _, r)| (at, r))
        .collect();
    out.sort_by(|a, b| b.0.cmp(&a.0).then(number(&b.1.id).cmp(&number(&a.1.id))));
    out.truncate(max);
    Ok(out.into_iter().map(|(_, r)| r).collect())
}

/// The completed answers still relevant to open or unaccepted tasks. This is a read-only
/// projection of the journal, not work for MUTHUR to carry out again. No history limit applies
/// to these tasks.
pub(crate) fn retained_answers(home: &Path, snapshot: &crate::snapshot::Snapshot) -> Result<Vec<Request>, String> {
    let ib = &snapshot.inbox;
    let mut tasks: HashSet<(&str, &str)> = ib.tasks.iter().map(|t| (t.project.as_str(), t.id.as_str())).collect();
    tasks.extend(ib.other.iter().flat_map(|(_, list)| list.iter().map(|t| (t.project.as_str(), t.id.as_str()))));
    tasks.extend(ib.done.iter().map(|d| (d.project.as_str(), d.id.as_str())));
    // Recurring deliveries have an occurrence reference, and the underlying task remains open
    // between executions. Only the active or unaccepted occurrences keep their answers visible.
    let runs: Vec<crate::rec::Run> = snapshot.data["projects"].as_object().into_iter().flatten()
        .flat_map(|(_, p)| serde_json::from_value::<Vec<crate::rec::Run>>(p["recurring_runs"].clone()).unwrap_or_default())
        .collect();
    for run in &runs {
        tasks.remove(&(run.project.as_str(), run.task.as_str()));
    }
    let pending_runs: Vec<_> = runs.iter().filter(|run| {
        run.finished_at.is_none() || ib.done.iter().any(|d| d.project == run.project && d.id == run.reference())
    }).collect();
    if tasks.is_empty() && pending_runs.is_empty() {
        return Ok(vec![]);
    }
    let records = latest_matching(home, |body| {
        let Some(project) = body["project"].as_str() else { return false };
        let Some(task) = body["task"].as_str() else { return false };
        tasks.contains(&(project, task)) || pending_runs.iter().any(|run| run.project == project && run.task == task)
    })?;
    Ok(retained_from(records, &tasks, &pending_runs))
}

fn retained_from(
    records: Vec<(String, bool, Request)>,
    tasks: &HashSet<(&str, &str)>,
    runs: &[&crate::rec::Run],
) -> Vec<Request> {
    records.into_iter()
        .map(|(_, _, r)| r)
        .filter(|r| {
            let Some(task) = r.task.as_deref() else { return false };
            r.to_user() && !r.response.is_empty() && r.state() == State::Resolved
                && (tasks.contains(&(r.project.as_str(), task))
                    || runs.iter().any(|run| {
                        let Ok(answered) = r.recorded_at.parse::<Timestamp>() else { return false };
                        run.project == r.project && run.task == task
                            && run.started_at.parse::<Timestamp>().is_ok_and(|start| answered >= start)
                            && run.finished_at.as_ref().is_none_or(|end| end.parse::<Timestamp>().is_ok_and(|end| answered <= end))
                    }))
        })
        .collect()
}

/// What the user answered or told MUTHUR at or after `from`, oldest first, whatever became of it: the answers to what was
/// asked, and their send-backs, adopts and drops.
pub fn answered_since(home: &Path, from: jiff::Timestamp) -> Result<Vec<Request>, String> {
    let mut out: Vec<(jiff::Timestamp, Request)> = latest(home)?
        .into_iter()
        .map(|(_, _, r)| r)
        .filter(|r| (r.to_user() || matches!(r.kind.as_str(), "rework" | "adopt" | "drop")) && !r.response.is_empty())
        .filter_map(|r| Some((r.recorded_at.parse::<jiff::Timestamp>().ok().filter(|t| *t >= from)?, r)))
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0).then(number(&a.1.id).cmp(&number(&b.1.id))));
    Ok(out.into_iter().map(|(_, r)| r).collect())
}

/// Every revision of one action, oldest first: `[{at, action}]`. Also for an action already pruned from actions.json.
pub fn history(home: &Path, id: &str) -> Result<Value, String> {
    let (current, lines) = {
        let _lock = guard(home)?;
        (held(home)?.requests.iter().any(|r| r.id == id), lines(home)?)
    };
    let mut revs: Vec<(u64, Value)> = vec![];
    for v in lines {
        // the removal marker is not a revision of the action
        let Some(rev) = v["revision"].as_u64().filter(|_| v["id"] == id && v["removed"] != true) else { continue };
        let entry = json!({"at": v["at"], "action": v["body"]});
        match revs.iter_mut().find(|(r, _)| *r == rev) {
            Some(slot) => slot.1 = entry,
            None => revs.push((rev, entry)),
        }
    }
    if revs.is_empty() && !current {
        return Err(refuse(format!("no request '{id}' - run mu action list")));
    }
    revs.sort_by_key(|(r, _)| *r);
    Ok(Value::Array(revs.into_iter().map(|(_, v)| v).collect()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retained_answers_are_only_for_unaccepted_work_and_have_no_history_limit() {
        let tasks = HashSet::from([("p", "open"), ("p", "verify")]);
        let answer = |id: usize, task: &str, phase: Phase| Request {
            id: format!("r{id}"), project: "p".into(), task: Some(task.into()), kind: "decision".into(),
            response: "User: yes".into(), phase, ..Default::default()
        };
        let mut records: Vec<_> = (1..=60).map(|id| (String::new(), true, answer(id, "open", Phase::Done))).collect();
        records.push((String::new(), true, answer(61, "verify", Phase::Done)));
        records.push((String::new(), true, answer(62, "accepted", Phase::Done)));
        records.push((String::new(), false, answer(63, "open", Phase::Open)));
        records.push((String::new(), true, answer(64, "open", Phase::Withdrawn)));
        records.push((String::new(), true, Request { project: "other".into(), ..answer(65, "open", Phase::Done) }));
        let ids: Vec<_> = retained_from(records, &tasks, &[]).into_iter().map(|r| r.id).collect();
        assert_eq!(ids, (1..=61).map(|id| format!("r{id}")).collect::<Vec<_>>());
    }

    #[test]
    fn recurring_answers_belong_to_the_unaccepted_occurrence_only() {
        let run = crate::rec::Run {
            id: "current".into(), project: "p".into(), task: "duty".into(), date: "2026-12-21".into(), title: "Duty".into(),
            started_at: "2026-12-21T10:00:00Z".into(), outcome: Some(crate::rec::Outcome::Delivered),
            message: String::new(), replaces: None, feedback: None, finished_at: Some("2026-12-21T11:00:00Z".into()),
        };
        let answer = |id: &str, at: &str| (String::new(), true, Request {
            id: id.into(), project: "p".into(), task: Some("duty".into()), kind: "decision".into(), response: "User: yes".into(),
            recorded_at: at.into(), phase: Phase::Done, ..Default::default()
        });
        let records = vec![answer("r1", "2026-12-20T10:30:00Z"), answer("r2", "2026-12-21T10:30:00Z"), answer("r3", "2026-12-22T10:30:00Z")];
        let kept = retained_from(records.clone(), &HashSet::new(), &[&run]);
        assert_eq!(kept.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), ["r2"]);
        assert!(retained_from(records, &HashSet::new(), &[]).is_empty());
    }

    #[test]
    fn of_two_lines_of_one_revision_the_last_counts() {
        let home = std::env::temp_dir().join(format!("mu-replay-{}", std::process::id()));
        std::fs::remove_dir_all(&home).ok();
        std::fs::create_dir_all(state_dir(&home)).unwrap();
        let request = |id: &str, revision: u64, response: &str| Request { id: id.into(), revision, response: response.into(), ..Default::default() };
        let line = |r: &Request| json!({"id": r.id, "revision": r.revision, "body": r.to_json()}).to_string();
        let st = Store { counter: 2, requests: vec![request("r1", 1, ""), request("r2", 1, "")] };
        // an answer that was reported as failed, then the one that was confirmed; a change that failed, then the removal
        let history = [line(&request("r1", 2, "failed")), line(&request("r1", 2, "confirmed")), line(&request("r2", 2, "failed")), json!({"id": "r2", "revision": 2, "removed": true}).to_string()];
        std::fs::write(state_dir(&home).join(HISTORY_FILE), history.join("\n") + "\n").unwrap();
        let (now, differs) = replay(&home, st).unwrap();
        assert!(differs);
        assert_eq!(now.requests.iter().map(|r| (r.id.as_str(), r.response.as_str())).collect::<Vec<_>>(), [("r1", "confirmed")]);
        // the next start finds the same: nothing to write
        assert!(!replay(&home, now).unwrap().1);
        std::fs::remove_dir_all(&home).ok();
    }
}
