//! Submitting what the user did. A request is saved before its write runs, an
//! interrupted or failed write is never repeated by itself, and no program can redeem a user response as permission
//! to perform an external effect.
use crate::{
    cmd,
    code_host::MergeOrder,
    ledger::{self, Phase, Request},
    refuse,
    status::{self, Ctx},
};
use serde_json::{json, Value};
use std::path::Path;

/// Inside the store's lock: the action is not in actions.json. `gone` turns it into what the caller reads.
const UNKNOWN: &str = "unknown action";
/// An action that is not in the store was either never there or left it meanwhile, as a refresh removes one that is over.
fn gone(home: &Path, id: &str, e: String) -> String {
    if e == UNKNOWN {
        refuse(ledger::not_listed(home, id))
    } else {
        e
    }
}

const INTERRUPTED: &str = "Interrupted operation. Check the result before proceeding.";
/// On an answer whose note on the task was not confirmed. The answer itself is saved.
const NOT_NOTED: &str = "The answer may be missing in the task's notes: add it there";
/// An approval older than this many days allows no merge any more: ask again.
pub const APPROVAL_DAYS: i64 = 7;
/// Set in the binding when the user took the entry off their list.
pub(crate) const CLEARED: &str = "cleared_at";

fn mark(r: &mut Request, key: &str, v: Value) {
    if !r.binding.is_object() {
        r.binding = json!({});
    }
    r.binding[key] = v;
}
fn fail(r: &mut Request, note: impl Into<String>) {
    r.phase = Phase::Failed;
    r.failed_at = ledger::now();
    r.result_note = note.into();
}

/// The approvals of `reference` that could still be used are over: another request about it takes their place.
fn end_approvals(st: &mut ledger::Store, reference: &str, why: &str) {
    for r in st.requests.iter_mut().filter(|r| r.is_merge() && r.phase == Phase::Open && r.reference.eq_ignore_ascii_case(reference)) {
        r.end(why);
    }
}
/// Put pull request `reference` before the user as a new request; `why` ends an earlier approval of it. One that waits
/// already is returned as it is.
fn ask_merge(st: &mut ledger::Store, reference: &str, project: &str, task: Option<&str>, why: &str) -> Request {
    if let Some(r) = st.requests.iter().find(|r| r.about(reference) && matches!(r.phase, Phase::Awaiting | Phase::Sending)) {
        return r.clone();
    }
    end_approvals(st, reference, why);
    let url = crate::pr::split_spec(reference).map(|(repo, n)| crate::pr::url(&repo, &n)).unwrap_or_default();
    let item = crate::inbox::pr_item_in(project, task, None, reference, reference, &url, "", "");
    ledger::ask_for_merge(st, &item, reference, json!({"operation": "merge", "approved": false, "requested": true}))
}
/// An approval that lapsed allows no merge (`merge_command`): its pull request goes back before the user.
pub(crate) fn expire(st: &mut ledger::Store) {
    let old: Vec<Request> = st.requests.iter().filter(|r| r.is_merge() && r.phase == Phase::Open && r.lapsed()).cloned().collect();
    for r in old {
        ask_merge(st, &r.reference, &r.project, r.task.as_deref(), &format!("It was not used within {APPROVAL_DAYS} days"));
    }
}
fn same_subject(a: &Request, b: &Request) -> bool {
    if a.kind == b.kind && matches!(a.kind.as_str(), "stop" | "resume") {
        return a.subject["session"] == b.subject["session"];
    }
    if a.is_merge_request() && b.is_merge_request() {
        // any response to the review that waits answers it
        return a.reference.eq_ignore_ascii_case(&b.reference) && (a.phase == Phase::Awaiting || a.sha == b.sha && a.response == b.response);
    }
    a.project == b.project
        && a.reference == b.reference
        && (a.kind == b.kind
            || matches!(
                (a.kind.as_str(), b.kind.as_str()),
                ("start", "remove") | ("remove", "start") | ("duty-start", "duty-skip") | ("duty-skip", "duty-start") | ("adopt", "drop") | ("drop", "adopt")
            ))
}

/// Refuse `draft` when the same thing was already submitted and may not be repeated:
/// - one that is being sent right now;
/// - a start, stop or queue change that failed with an unknown outcome, until the user dismissed it (`SAFE_START:`,
///   nothing was changed, may be tried again);
/// - the very same instruction or PR feedback twice.
pub(crate) fn admit(st: &ledger::Store, draft: &Request) -> Result<(), String> {
    let stands = |a: &&Request| {
        same_subject(a, draft)
            && !a.cleared()
            && match a.phase {
                Phase::Sending => true,
                Phase::Failed => a.local_execution() && !a.nothing_started(),
                Phase::Open if a.local_execution() => false,
                Phase::Open => a.kind == draft.kind && a.response == draft.response,
                Phase::Awaiting | Phase::Done | Phase::Withdrawn => false,
            }
    };
    match st.requests.iter().rev().find(stands) {
        Some(old) => Err(refuse(format!("Already submitted as {} ({}). Check the original action.", old.id, old.phase.label()))),
        None => Ok(()),
    }
}

/// The lock of whoever carries out the request `id`.
fn attempt(id: &str) -> String {
    format!("attempt {id}")
}

/// Save the intent before the first mutating command, run `write`, and record how it went. A dead process holds
/// no lock, but its claim stays: `recover` fails what it left behind. `local`: MUTHUR carries it out itself
/// (a start, a stop, a queue change), so nobody is told and nothing is left to do after it. Anything else is an answer of the
/// user, and `ctx.by` recorded it. An answer about a pull request that has an ID is for that pending request: when somebody
/// answered it meanwhile, this one is refused.
pub(crate) fn submit(ctx: &Ctx, mut draft: Request, local: bool, write: impl FnOnce() -> Result<Value, String>) -> Result<Value, String> {
    let home = &ctx.home;
    let state = status::state_dir(home);
    let admission = status::lock(&state, "submission")?;
    let id = ledger::update(home, |st| {
        admit(st, &draft)?;
        let answers = draft.is_merge_request() && !draft.id.is_empty();
        if answers && !st.requests.iter().any(|r| r.id == draft.id && r.phase == Phase::Awaiting) {
            return Err(refuse(format!("{} was answered or withdrawn meanwhile. Nothing was recorded.", draft.id)));
        }
        // a start that waited for a slot goes on under its own ID, and only while it still waits
        let waited = st.requests.iter().position(|r| r.waits_for_slot() && draft.kind == "start" && same_subject(r, &draft));
        if !answers && !draft.id.is_empty() && waited.is_none_or(|i| st.requests[i].id != draft.id) {
            return Err(refuse(crate::starts::WITHDRAWN));
        }
        if draft.kind == "remove" {
            for r in st.requests.iter_mut().filter(|r| r.waits_for_slot() && same_subject(r, &draft)) {
                crate::starts::withdraw(r, "The user removed the task from the queue.");
            }
        }
        if draft.is_merge() {
            end_approvals(st, &draft.reference, "The pull request was approved again");
        }
        // what failed before gives way to this try, and leaves the user's list
        let mut failed = None;
        for old in st.requests.iter_mut().filter(|old| old.phase == Phase::Failed && !old.cleared() && same_subject(old, &draft)) {
            mark(old, CLEARED, json!(ledger::now()));
            failed = Some(old.id.clone());
        }
        draft.replaces = failed;
        draft.phase = Phase::Sending;
        if let Some(i) = waited {
            let r = &mut st.requests[i];
            (r.phase, r.binding) = (Phase::Sending, draft.binding.clone());
            r.result_note.clear();
            return Ok(r.id.clone());
        }
        draft.recorded_at = ledger::now();
        draft.recorded_by = (!local).then_some(ctx.by);
        if let Some(r) = st.requests.iter_mut().find(|r| r.phase == Phase::Awaiting && same_subject(r, &draft)) {
            if r.project == draft.project && (r.task.is_none() || r.task == draft.task) {
                // only the answer is new; the reviewed head of a PR is in `sha`
                if r.binding["requested"] == true {
                    draft.binding["requested"] = json!(true);
                }
                *r = Request {
                    task: draft.task,
                    digest: draft.digest,
                    sha: draft.sha,
                    binding: draft.binding,
                    response: draft.response,
                    recorded_at: draft.recorded_at,
                    recorded_by: draft.recorded_by,
                    phase: draft.phase,
                    ..r.clone()
                };
                return Ok(r.id.clone());
            }
            // a pull request that was asked for on its own and is now answered for a task
            r.withdraw("It was answered for another task");
            draft.replaces = Some(r.id.clone());
        }
        st.counter += 1;
        draft.id = format!("r{}", st.counter);
        st.requests.push(draft.clone());
        Ok(draft.id)
    })?;
    // Acquire the per-action lease before releasing the admission lock. Recovery
    // can now distinguish a slow provider from a dead writer without blocking.
    let lease = status::lock(&state, &attempt(&id))?;
    drop(admission);
    let result = write();
    let recorded = ledger::update(home, |st| {
        let r = st.requests.iter_mut().find(|r| r.id == id && r.phase == Phase::Sending).ok_or("unknown attempt")?;
        match &result {
            Ok(v) if local => {
                r.phase = Phase::Done;
                r.closed_at = ledger::now();
                r.result_note = v.to_string();
            }
            // it happened: nothing is left to do, MUTHUR only has to hear of it
            Ok(_) if r.is_news() => r.end(""),
            Ok(_) => r.phase = Phase::Open,
            // verified that nothing was changed: it may be tried again
            Err(e) if e.starts_with("SAFE_START:") => {
                fail(r, e.trim_start_matches("SAFE_START:").trim_start_matches('\u{2}'));
                mark(r, "safe_restart", json!(true));
            }
            Err(e) => fail(r, format!("Outcome unverified. {e}")),
        }
        Ok(r.clone())
    });
    drop(lease);
    let r = recorded?;
    let mut out = result.map_err(|e| e.trim_start_matches("SAFE_START:").to_string())?;
    if local {
        // done and nobody has to hear of it: the history keeps it
        ledger::update(home, |st| {
            st.requests.retain(|r| r.id != id);
            Ok(())
        })?;
    }
    out["request"] = json!({"id": id, "status": r.status(), "phase": r.phase.key()});
    Ok(out)
}

/// The user's answer to the question or approval `id`. It is saved before anything else happens, so nothing that goes wrong
/// later loses it or asks for it again; `note` then puts it on the task. MUTHUR is told once that was tried.
pub(crate) fn answer(ctx: &Ctx, id: &str, response: &str, approved: bool, note: impl FnOnce(&Request) -> Result<(), String>) -> Result<Request, String> {
    let home = &ctx.home;
    let state = status::state_dir(home);
    let admission = status::lock(&state, "submission")?;
    let saved = ledger::update(home, |st| {
        let r = st.requests.iter_mut().find(|r| r.id == id && r.open_question()).ok_or_else(|| refuse(format!("{id} is no longer waiting for the user (answered or withdrawn) - run mu inbox")))?;
        (r.phase, r.response, r.recorded_at, r.recorded_by) = (Phase::Sending, response.into(), ledger::now(), Some(ctx.by));
        if r.kind == "approval" {
            mark(r, "approved", json!(approved));
        }
        Ok(r.clone())
    })?;
    let lease = status::lock(&state, &attempt(id))?;
    drop(admission);
    let noted = note(&saved);
    let out = ledger::update(home, |st| {
        let r = st.requests.iter_mut().find(|r| r.id == id && r.phase == Phase::Sending).ok_or("unknown attempt")?;
        r.phase = Phase::Open;
        if let Err(e) = &noted {
            r.result_note = format!("{NOT_NOTED} ({})", e.trim_start_matches('\u{2}'));
        }
        Ok(r.clone())
    });
    drop(lease);
    out
}

/// The pull request of a request the user has not answered was merged or closed: nothing is left to approve. False for a
/// card that a task keeps up (`review-ready`): that one goes with the mark on the task.
fn pr_over(r: &mut Request, merged: bool) -> bool {
    let asked = r.is_merge_request() && r.phase == Phase::Awaiting && (r.binding["requested"] == true || r.replaces.is_some());
    if asked {
        r.withdraw(if merged { "The pull request was merged before the user answered" } else { "The pull request was closed without merging" });
    }
    asked
}

/// The app saw that `reference` is merged or closed.
pub(crate) fn pull_request_over(home: &Path, reference: &str, merged: bool) -> Result<bool, String> {
    crate::channel::pull_request(home, reference, None)?;
    ledger::update(home, |st| Ok(st.requests.iter_mut().filter(|r| r.reference.eq_ignore_ascii_case(reference)).fold(false, |any, r| pr_over(r, merged) || any)))
}

/// `mu action request merge`.
fn request_merge(home: &Path, reference: &str, project: &str, task: Option<&str>) -> Result<Request, String> {
    ledger::update(home, |st| Ok(ask_merge(st, reference, project, task, "A new approval was asked for")))
}

/// MUTHUR or its worker dealt with what the user answered. A question nobody needs answered any more is withdrawn.
fn handled(home: &Path, id: &str, note: Option<&str>) -> Result<Request, String> {
    ledger::update(home, |st| {
        let r = st.requests.iter_mut().find(|r| r.id == id).ok_or(UNKNOWN)?;
        if r.open_question() {
            r.withdraw(note.unwrap_or("Not needed any more"));
        } else if r.phase != Phase::Done {
            if r.phase != Phase::Open || r.local_execution() {
                return Err(refuse(format!("{id} is {}: only an answer that you or a worker has can be done", r.phase.label())));
            }
            r.end(note.unwrap_or("Dealt with"));
        }
        Ok(r.clone())
    })
    .map_err(|e| gone(home, id, e))
}

/// A request that is still Sending although nobody holds its lease was interrupted. How far it got is unknown, so it
/// fails and is never repeated by itself. An answer to a question is MUTHUR's all the same: only its note may be missing.
pub fn recover(home: &Path) -> Result<(), String> {
    let dir = status::state_dir(home);
    let Ok(_guard) = status::lock_wait(&dir, "submission", 0) else { return Ok(()) };
    ledger::update(home, |st| {
        for r in st.requests.iter_mut().filter(|r| r.phase == Phase::Sending) {
            if status::lock_wait(&dir, &attempt(&r.id), 0).is_ok() {
                if r.on_decision() {
                    (r.phase, r.result_note) = (Phase::Open, NOT_NOTED.into());
                } else {
                    fail(r, INTERRUPTED);
                }
            }
        }
        Ok(())
    })
}

/// An interrupted worker may have acted on any outstanding merge decision for its task.
/// We no longer inspect its shell: do not guess which one ran or automatically repeat it.
pub(crate) fn interrupted_approvals(home: &Path, session: &crate::sessions::Session, busy: bool) -> Result<(), String> {
    let legacy = session.acting.split_once(' ').map(|(id, _)| id);
    ledger::update(home, |st| {
        for r in st.requests.iter_mut().filter(|r| {
            r.is_merge() && r.phase == Phase::Open && (legacy == Some(r.id.as_str())
                || busy && r.project == session.project && r.task.as_deref() == Some(session.task.as_str()))
        }) {
            fail(r, "Result not known: MUTHUR stopped the worker before its outcome was confirmed. Check the host before retrying; if the merge did not happen, ask for a new approval.");
        }
        Ok(())
    })
}

/// The user takes an entry off their list: any one that is not a card they still have to answer. Clearing proves
/// nothing and repeats nothing; the history keeps the outcome and its note. What it ends: an approval that was not
/// used yet can no longer be used (its PR goes back to the inbox), and a start that waits for a worker slot is
/// withdrawn. After it the same thing may be asked for again. `revision` is the one the user saw; a newer outcome refuses.
pub fn clear(home: &Path, id: &str, revision: u64) -> Result<Request, String> {
    ledger::update(home, |st| {
        let r = st.requests.iter_mut().find(|r| r.id == id).ok_or(UNKNOWN)?;
        if r.cleared() {
            return Ok(r.clone());
        }
        if r.revision != revision {
            return Err(refuse(format!("{id} changed. Refresh and read its outcome again.")));
        }
        if !r.clearable() {
            return Err(refuse(format!("{id} is {} and cannot be cleared yet", r.phase.label())));
        }
        if r.waits_for_slot() {
            crate::starts::withdraw(r, "The user withdrew the start before a worker slot was free.");
            return Ok(r.clone());
        }
        if r.phase == Phase::Open {
            r.end("Dismissed by the user");
        }
        mark(r, CLEARED, json!(ledger::now()));
        Ok(r.clone())
    })
    .map_err(|e| gone(home, id, e))
}

/// What the user answered, short enough to read a week of them: the weekly maintenance pass looks for rules in it.
fn answer_json(r: &Request) -> Value {
    json!({"id": r.id, "recorded_at": r.recorded_at, "recorded_by": r.recorded_by.map(ledger::By::key), "type": r.asks(), "kind": r.kind, "project": r.project, "ref": r.reference,
        "task": r.task, "title": r.subject["title"], "response": r.response})
}

fn rid(id: &Option<String>) -> Result<&str, String> {
    id.as_deref().filter(|r| r.starts_with('r')).ok_or_else(|| refuse("missing request id like r12 - run mu action list"))
}

/// The context, after what an interrupted call left behind was sorted out.
fn recovered() -> Result<Ctx, String> {
    let ctx = status::load()?;
    recover(&ctx.home)?;
    Ok(ctx)
}

pub fn clear_entry(c: &cmd::ActionClear) -> Result<Value, String> {
    let ctx = status::load()?;
    let revision = || c.revision.as_deref().and_then(|v| v.parse::<u64>().ok()).ok_or_else(|| refuse("--revision is required (from mu action show)"));
    Ok(clear(&ctx.home, rid(&c.id)?, revision()?)?.to_json())
}

pub fn request(c: &cmd::ActionRequest) -> Result<Value, String> {
    let ctx = recovered()?;
    let operation = c.operation.as_deref().ok_or_else(|| refuse("missing operation"))?;
    let target = c.target.as_deref().ok_or_else(|| refuse("missing target"))?;
    if operation != "merge" {
        return Err(refuse("Use mu ask --approval for task content approvals; supported resource adapter: merge"));
    }
    let (repo, n) = crate::pr::split_spec(target)?;
    let (project, task) = if let Some(t) = &c.task {
        let (p, id) = t.split_once(':').ok_or_else(|| refuse("--task needs project:id"))?;
        if !crate::exec::tasks(&ctx, p)?.exactly(id)?.is_some_and(|t| !t.closed()) {
            return Err(refuse("Task unavailable"));
        }
        (p.to_string(), Some(id.to_string()))
    } else {
        (repo.clone(), None)
    };
    Ok(request_merge(&ctx.home, &format!("{repo}#{n}"), &project, task.as_deref())?.to_json())
}

pub fn done(c: &cmd::ActionDone) -> Result<Value, String> {
    let ctx = recovered()?;
    Ok(handled(&ctx.home, rid(&c.id)?, c.note.as_deref())?.to_json())
}

pub fn list(c: &cmd::ActionList) -> Result<Value, String> {
    let ctx = recovered()?;
    let mut all = ledger::load(&ctx.home)?;
    if let Some(t) = &c.task {
        let (p, id) = t.split_once(':').filter(|(p, id)| !p.is_empty() && !id.is_empty()).ok_or_else(|| refuse("--task must look like <project>:<id>"))?;
        all.retain(|r| r.project == p && r.task.as_deref() == Some(id));
    }
    if c.pending {
        all.retain(Request::to_handle);
    }
    Ok(Value::Array(all.iter().map(Request::to_json).collect()))
}

pub fn show(c: &cmd::ActionShow) -> Result<Value, String> {
    let ctx = recovered()?;
    let r = ledger::get(&ctx.home, rid(&c.id)?)?;
    let pr = r.is_merge_request();
    let show = crate::exec::tasks(&ctx, &r.project).ok().map(|db| db.show_command(r.task.as_deref().filter(|_| pr).unwrap_or(&r.reference)));
    let mut out = r.to_json();
    out["read"] = if pr { json!({"pr": r.reference, "task": r.task, "show": show}) } else { json!({"show": show}) };
    Ok(out)
}

pub fn history(c: &cmd::ActionHistory) -> Result<Value, String> {
    let ctx = recovered()?;
    let Some(since) = &c.since else {
        return match c.id {
            None => Ok(Value::Array(ledger::ended(&ctx.home, 20)?.iter().map(Request::to_json).collect())),
            Some(_) => ledger::history(&ctx.home, rid(&c.id)?),
        };
    };
    if c.id.is_some() {
        return Err(refuse("--since lists answers and takes no request id - run mu action history --help"));
    }
    let since = since.parse::<jiff::civil::Date>().map_err(|_| refuse("--since must be YYYY-MM-DD"))?;
    let from = since.to_zoned(ctx.local.clone()).map_err(|e| e.to_string())?.timestamp();
    Ok(Value::Array(ledger::answered_since(&ctx.home, from)?.iter().map(answer_json).collect()))
}
impl Request {
    /// The user took it off their list (`clear`), or it gave way to a new try (`submit`).
    pub fn cleared(&self) -> bool {
        self.binding[CLEARED].is_string()
    }
    /// The user may take it off their list: everything they answered that is still listed.
    pub fn clearable(&self) -> bool {
        !self.cleared() && !self.unanswered() && self.phase != Phase::Sending
    }
    /// Dealt with: nothing is left to do for it.
    pub(crate) fn end(&mut self, note: &str) {
        self.phase = Phase::Done;
        self.closed_at = ledger::now();
        self.result_note = note.into();
    }
    /// An open approval that no longer counts: older than `APPROVAL_DAYS`.
    fn lapsed(&self) -> bool {
        !self.recorded_at.parse::<jiff::Timestamp>().is_ok_and(|t| jiff::Timestamp::now().as_second() - t.as_second() <= APPROVAL_DAYS * 86400)
    }
    /// What the agent that merges is told while the approval of this pull request can be used: only the reviewed head,
    /// by a method of its own choice. It is guidance, not a tool-permission grant.
    pub fn merge_rule(&self) -> Option<String> {
        if !self.is_merge() || self.phase != Phase::Open || self.lapsed() {
            return None;
        }
        let (spec, number) = crate::pr::split_spec(&self.reference).ok()?;
        let (host, repo) = crate::pr::host_of(&spec).ok()?;
        let sha = self.sha.clone()?.to_lowercase();
        let pinned = host.merge_at_head(&MergeOrder { repo: repo.into(), number, sha: sha.clone() });
        Some(format!(
            "Merge {} only at the approved head {sha}. You choose the merge method: follow the project's rules (e.g. AGENTS.md), what the repository allows and how earlier PRs were merged. Pin the head, e.g. `{pinned}` plus your method. Required checks, branch protection and reviews still apply. Note on the task which method you used.",
            self.reference
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn ctx() -> Ctx {
        Ctx { home: std::env::temp_dir().join(crate::sessions::new_uuid()), cfg: Value::Null, local: jiff::tz::TimeZone::UTC, now: jiff::Timestamp::now(), by: Default::default() }
    }
    const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa1";
    const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb2";
    const SPEC: &str = "org/repo#1";
    fn draft() -> Request {
        Request {
            kind: "approval".into(),
            reference: SPEC.into(),
            project: "p".into(),
            task: Some("p-1".into()),
            sha: Some(A.into()),
            response: "User: approved".into(),
            binding: json!({"operation":"merge","approved":true}),
            ..Default::default()
        }
    }
    #[test]
    fn interrupted_approvals_preserve_history_and_only_affect_the_busy_task() {
        let c = ctx();
        ledger::update(&c.home, |st| {
            for (i, task, phase) in [(1, "p-1", Phase::Open), (2, "p-1", Phase::Done), (3, "p-2", Phase::Open)] {
                st.requests.push(Request { id: format!("r{i}"), task: Some(task.into()), phase, recorded_at: ledger::now(), ..draft() });
            }
            st.counter = 3;
            Ok(())
        }).unwrap();
        let session = crate::sessions::Session { project: "p".into(), task: "p-1".into(), ..Default::default() };
        interrupted_approvals(&c.home, &session, false).unwrap();
        assert_eq!(phase(&c, "r1"), Phase::Open);
        interrupted_approvals(&c.home, &session, true).unwrap();
        let interrupted = get(&c, "r1");
        assert_eq!(interrupted.phase, Phase::Failed);
        assert!(interrupted.merge_rule().is_none());
        assert_eq!(interrupted.response, "User: approved");
        assert_eq!(interrupted.sha.as_deref(), Some(A));
        assert_eq!(phase(&c, "r2"), Phase::Done);
        assert_eq!(phase(&c, "r3"), Phase::Open);
        std::fs::remove_dir_all(&c.home).ok();
    }

    /// A question that waits for the user.
    fn question(c: &Ctx) -> String {
        ledger::update(&c.home, |st| {
            st.counter += 1;
            let id = format!("r{}", st.counter);
            st.requests.push(Request {
                id: id.clone(),
                kind: "decision".into(),
                reference: "p-1".into(),
                project: "p".into(),
                task: Some("p-1".into()),
                subject: json!({"kind": "question", "title": "Which colour?"}),
                phase: Phase::Awaiting,
                asked_at: ledger::now(),
                ..Default::default()
            });
            Ok(id)
        })
        .unwrap()
    }
    fn answered(c: &Ctx) -> String {
        answer(c, &question(c), "User: A", false, |_| Ok(())).unwrap().id
    }
    fn get(c: &Ctx, id: &str) -> Request {
        ledger::get(&c.home, id).unwrap()
    }
    fn phase(c: &Ctx, id: &str) -> Phase {
        get(c, id).phase
    }
    fn sent(c: &Ctx, d: Request) -> String {
        submit(c, d, false, || Ok(json!({}))).unwrap()["request"]["id"].as_str().unwrap().to_string()
    }
    fn clear_now(c: &Ctx, id: &str) -> Request {
        clear(&c.home, id, get(c, id).revision).unwrap();
        get(c, id)
    }
    /// One refresh that saw these tasks closed.
    fn refresh(c: &Ctx, closed: &[&str]) -> crate::inbox::Inbox {
        let mut ib = crate::inbox::Inbox::default();
        ib.observed.closed_tasks = closed.iter().map(|id| ("p".into(), id.to_string(), "2099-01-01T00:00:00Z".into())).collect();
        ledger::sync(&mut ib, c, &["p"]);
        ib
    }
    fn stored(c: &Ctx, id: &str) -> bool {
        ledger::load(&c.home).unwrap().iter().any(|r| r.id == id)
    }
    /// chief-xuo: an answer says who recorded it, and nobody can change that afterwards.
    #[test]
    fn an_answer_says_who_recorded_it_for_good() {
        use ledger::By;
        let mut c = ctx();
        let chat = answered(&c);
        assert!(get(&c, &chat).from_chat());
        assert_eq!(get(&c, &chat).to_json()["recorded_by"], "muthur");
        c.by = By::App;
        let (click, merge) = (answered(&c), sent(&c, draft()));
        assert_eq!((get(&c, &click).recorded_by, get(&c, &merge).recorded_by), (Some(By::App), Some(By::App)));
        for by in [None, Some(By::Muthur)] {
            let changed = ledger::update(&c.home, |st| {
                st.requests.iter_mut().find(|r| r.id == merge).unwrap().recorded_by = by;
                Ok(())
            });
            assert!(changed.unwrap_err().contains("its response cannot be changed"));
        }
        // a pull request that was put before the user, then answered
        request_merge(&c.home, "org/repo#2", "p", Some("p-1")).unwrap();
        c.by = By::Muthur;
        let asked = sent(&c, Request { reference: "org/repo#2".into(), ..draft() });
        assert!(get(&c, &asked).from_chat());
        assert!(ledger::history(&c.home, &asked).unwrap().as_array().unwrap().len() > 1, "the same request, answered");
        // what MUTHUR carries out itself is no answer of the user
        let failed = submit(&c, Request { kind: "stop".into(), reference: "p-9".into(), project: "p".into(), ..Default::default() }, true, || Err("no".into()));
        assert!(failed.is_err());
        assert!(ledger::load(&c.home).unwrap().iter().find(|r| r.kind == "stop").unwrap().recorded_by.is_none());
    }
    /// r802: an action that a refresh completed and removed meanwhile was answered with "unknown action", read as a typing mistake.
    #[test]
    fn an_action_that_left_the_list_says_so() {
        let c = ctx();
        let id = answered(&c);
        assert_eq!(refresh(&c, &["p-1"]).actions.len(), 1, "MUTHUR was not told yet");
        ledger::mark_mu_notified(&c.home, std::slice::from_ref(&id), "test").unwrap();
        assert_eq!(refresh(&c, &["p-1"]).actions.len(), 0);
        assert!(!stored(&c, &id), "done with its task, and gone in the same refresh");
        let e = ledger::get(&c.home, &id).unwrap_err();
        assert!(e.contains(&format!("{id} is Done and no longer in the list")) && e.contains("Its task is closed") && e.contains(&format!("mu action history {id}")), "{e}");
        assert!(e.starts_with('\u{2}') && !crate::cmd::help::is_usage_error(e.trim_start_matches('\u{2}')), "a refusal, no typing mistake: {e}");
        assert_eq!(clear(&c.home, &id, 1).unwrap_err(), e);
        assert!(handled(&c.home, &id, None).unwrap_err().contains("no longer in the list"));
        assert!(clear(&c.home, "r99", 1).unwrap_err().contains("no request 'r99'"));
    }

    #[test]
    fn a_start_stop_or_queue_change_is_saved_first_and_leaves_the_list_when_it_worked() {
        let c = ctx();
        let start = || Request { kind: "start".into(), reference: "p-1".into(), project: "p".into(), ..Default::default() };
        let free = || status::lock_wait(&status::state_dir(&c.home), &attempt("r1"), 0).is_ok();
        let out = submit(&c, start(), true, || {
            assert!(get(&c, "r1").starting() && !free(), "saved before anything runs");
            // a slow operation is not taken for a dead one, and holds up nothing else
            answered(&c);
            recover(&c.home)?;
            assert_eq!(phase(&c, "r1"), Phase::Sending);
            Ok(json!({"session": "s"}))
        })
        .unwrap();
        assert_eq!(out["request"], json!({"id": "r1", "status": "done", "phase": "done"}));
        assert!(!stored(&c, "r1") && free(), "nothing is left to do: only the history keeps it");
        let hist = ledger::history(&c.home, "r1").unwrap();
        let phases: Vec<&str> = hist.as_array().unwrap().iter().map(|h| h["action"]["phase"].as_str().unwrap()).collect();
        assert_eq!(phases, ["sending", "done"]);
        // a failure with an unknown outcome stays, and nothing repeats it until the user dismissed it
        assert!(submit(&c, start(), true, || Err("connection lost".into())).is_err());
        let r = get(&c, "r3");
        assert_eq!((r.phase, r.result_note.as_str()), (Phase::Failed, "Outcome unverified. connection lost"));
        assert!(submit(&c, start(), true, || panic!("repeated")).unwrap_err().contains("Already submitted as r3 (Failed)"));
        clear_now(&c, "r3");
        // verified that nothing was changed: it may be tried again, and gives way to the new try
        assert_eq!(submit(&c, start(), true, || Err("SAFE_START:no trust".into())).unwrap_err(), "no trust");
        assert!(get(&c, "r4").nothing_started() && !get(&c, "r4").cleared());
        submit(&c, start(), true, || Ok(json!({}))).unwrap();
        assert!(get(&c, "r4").cleared() && !stored(&c, "r5"));
    }

    #[test]
    fn an_interrupted_operation_fails_and_nobody_is_told_to_carry_it_out() {
        let c = ctx();
        ledger::update(&c.home, |st| {
            for kind in ["start", "adopt", "decision"] {
                st.counter += 1;
                st.requests.push(Request { id: format!("r{}", st.counter), phase: Phase::Sending, kind: kind.into(), reference: "x".into(), response: "User: A".into(), ..Default::default() });
            }
            Ok(())
        })
        .unwrap();
        recover(&c.home).unwrap();
        for id in ["r1", "r2"] {
            assert_eq!((phase(&c, id), get(&c, id).result_note.as_str()), (Phase::Failed, INTERRUPTED));
        }
        // the answer to a question was saved first: a crash while it was noted on the task loses nothing
        let left = ledger::pending_for_mu(&c.home).unwrap();
        assert_eq!(left.iter().map(|r| (r.id.as_str(), r.response.as_str())).collect::<Vec<_>>(), [("r3", "User: A")]);
        assert!(ledger::told(&left[0]).ends_with(NOT_NOTED));
    }

    /// M3: a task-system write that failed left the answer stuck and its question unanswerable.
    #[test]
    fn an_answer_is_saved_before_its_note_and_only_once() {
        let c = ctx();
        let (id, other) = (question(&c), question(&c));
        let r = answer(&c, &id, "User: A", false, |_| {
            let r = get(&c, &id);
            assert_eq!((r.response.as_str(), r.phase), ("User: A", Phase::Sending), "saved before the note");
            assert!(ledger::pending_for_mu(&c.home)?.is_empty(), "MUTHUR is told once the note was tried");
            Err("database is locked".into())
        })
        .unwrap();
        assert_eq!((r.phase, r.state()), (Phase::Open, ledger::State::Answered));
        assert!(ledger::told(&r).contains("database is locked"), "{}", ledger::told(&r));
        assert_eq!(refresh(&c, &[]).actions.iter().map(|r| r.id.clone()).collect::<Vec<_>>(), [id.clone()]);
        assert!(answer(&c, &id, "User: B", false, |_| panic!("twice")).unwrap_err().contains("no longer waiting"));
        assert_eq!(phase(&c, &other), Phase::Awaiting, "another question of the same task still waits");
        // a question nobody needs any more is taken back, and cannot be answered then
        assert_eq!(handled(&c.home, &other, None).unwrap().state(), ledger::State::Withdrawn);
        assert!(answer(&c, &other, "User: B", false, |_| panic!("withdrawn")).is_err());
    }

    #[test]
    fn the_user_can_dismiss_anything_they_answered() {
        let c = ctx();
        let id = answered(&c);
        let r = get(&c, &id);
        assert!(clear(&c.home, &id, r.revision + 1).unwrap_err().contains("changed"), "only what they saw");
        let r = clear_now(&c, &id);
        assert!(r.cleared() && r.phase == Phase::Done && !r.clearable());
        assert!(clear(&c.home, &id, 0).is_ok(), "twice is once");
        assert!(refresh(&c, &[]).actions.is_empty() && stored(&c, &id), "off the list at once; it leaves the file with its task");
        refresh(&c, &["p-1"]);
        assert!(!stored(&c, &id));
        // an approval that was not used can no longer be used, and its PR comes back for review
        let id = sent(&c, draft());
        let r = clear_now(&c, &id);
        assert!(r.phase == Phase::Done && r.merge_rule().is_none());
        assert!(inbox(&c, SPEC).is_some());
        // a card they have not answered is no entry of theirs
        let req = ask(&c, "org/repo#2");
        assert!(clear(&c.home, &req.id, get(&c, &req.id).revision).unwrap_err().contains("cannot be cleared"));
    }

    fn ask(c: &Ctx, spec: &str) -> Request {
        request_merge(&c.home, spec, "p", Some("p-1")).unwrap()
    }
    /// The card of pull request `spec` after a refresh; its task `p-1` is ready for review and names `SPEC`.
    fn inbox(c: &Ctx, spec: &str) -> Option<crate::inbox::Item> {
        let data = json!({"projects": {"p": {"review_ready": [{"id": "p-1", "title": "Skills", "pr": SPEC}]}}});
        let mut ib = crate::inbox::build(&data, &ledger::load(&c.home).unwrap(), &Value::Null);
        ledger::sync(&mut ib, c, &["p"]);
        ib.items.into_iter().find(|i| i.pr.as_deref() == Some(spec))
    }

    #[test]
    fn an_approval_allows_its_reviewed_head_until_it_is_done() {
        let c = ctx();
        assert!(inbox(&c, SPEC).is_some());
        let id = sent(&c, draft());
        assert!(inbox(&c, SPEC).is_none(), "answered");
        let rule = get(&c, &id).merge_rule().unwrap();
        assert!(rule.contains(&format!("`gh pr merge 1 -R org/repo --match-head-commit {A}`")), "{rule}");
        assert!(submit(&c, draft(), false, || panic!("twice")).unwrap_err().contains("Already submitted"));
        let r = handled(&c.home, &id, Some("merged")).unwrap();
        assert_eq!((r.state(), r.result_note.as_str()), (ledger::State::Resolved, "merged"));
        assert!(r.merge_rule().is_none() && r.is_approval(), "what the user said stays");
        assert!(handled(&c.home, &ask(&c, "org/repo#2").id, None).unwrap_err().contains("only an answer"));
    }

    #[test]
    fn an_approval_whose_record_failed_grants_nothing_and_can_be_given_again() {
        let c = ctx();
        assert!(submit(&c, draft(), false, || Err("connection lost".into())).is_err());
        assert!(phase(&c, "r1") == Phase::Failed && get(&c, "r1").merge_rule().is_none());
        assert_eq!(sent(&c, draft()), "r2");
        assert!(get(&c, "r1").cleared() && get(&c, "r2").merge_rule().is_some());
    }

    /// The pull request changed after the approval (chief#91): it is asked for again, as a new request.
    #[test]
    fn a_changed_pull_request_gets_a_new_request_and_the_old_approval_is_over() {
        let c = ctx();
        let old = sent(&c, draft());
        let req = ask(&c, SPEC);
        assert_eq!((req.replaces.as_deref(), req.phase), (Some(old.as_str()), Phase::Awaiting));
        assert_eq!(ask(&c, SPEC).id, req.id, "asking again returns the same request");
        let was = get(&c, &old);
        assert!(was.phase == Phase::Done && was.merge_rule().is_none() && was.sha.as_deref() == Some(A));
        assert_eq!(inbox(&c, SPEC).expect("back for approval").replaces, Some((old.clone(), A.into())));
        let new = sent(&c, Request { sha: Some(B.into()), ..draft() });
        assert_eq!(new, req.id, "the approval answers the request");
        assert!(get(&c, &new).merge_rule().unwrap().contains(B));
        assert!(inbox(&c, SPEC).is_none());
    }

    /// chief-bnx: an approval that nobody used within 7 days allows no merge, and its pull request is asked for again.
    #[test]
    fn an_approval_older_than_seven_days_gives_way_to_a_new_request() {
        for (days, over) in [(6, false), (8, true)] {
            let c = ctx();
            let id = sent(&c, draft());
            let at = c.now.checked_sub(jiff::SignedDuration::from_hours(24 * days)).unwrap().strftime("%Y-%m-%dT%H:%M:%SZ").to_string();
            let file = status::state_dir(&c.home).join(ledger::FILE);
            crate::store::forget(&c.home);
            let v: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
            let was = v["actions"][0]["recorded_at"].as_str().unwrap().to_string();
            // in both files: of one revision the history's line counts
            for f in [&file, &file.with_extension("jsonl")] {
                let aged = std::fs::read_to_string(f).unwrap().replace(&was, &at);
                std::fs::write(f, aged).unwrap();
            }
            assert_eq!(get(&c, &id).merge_rule().is_none(), over, "{days}");
            assert_eq!(inbox(&c, SPEC).is_some(), over, "{days}: asked again in the same refresh");
            let card = inbox(&c, SPEC);
            assert_eq!(card.and_then(|i| i.replaces).map(|r| r.0), over.then(|| id.clone()), "{days}");
        }
    }
}
