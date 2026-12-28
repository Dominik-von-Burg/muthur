//! Answering inbox items: questions and PR reviews (`respond`), triage of other work (`triage`) and sending a
//! delivery back (`rework`). Everything goes through the action store first when the runner is the real one.
use super::{Action, Item, Kind, Real, Runner, Triage};
use crate::ask::files::State;
use crate::exec;
use crate::ledger::Request;
use crate::ledger::COMMENT_MARK;
use crate::status::{self, Ctx};
use crate::task_system::{Assignee, Task, TaskDb, Update, Write};
use crate::tasks::OtherTask;
use crate::{refuse, text};
use serde_json::{json, Value};

const MAX_TEXT: usize = 8000;

fn check_text(t: &str) -> Result<String, String> {
    let t = t.trim();
    if t.is_empty() {
        return Err(refuse("the text is empty"));
    }
    if t.chars().count() > MAX_TEXT {
        return Err(refuse(format!("the text is longer than {MAX_TEXT} characters")));
    }
    Ok(t.to_string())
}

pub fn find<'a>(items: &'a [Item], reference: &str) -> Result<&'a Item, String> {
    let want = reference.trim();
    let mut exact = items.iter().filter(|i| i.reference == want || format!("{}/{}", i.project, i.reference) == want);
    let first = exact.next();
    if exact.next().is_some() {
        return Err(refuse("Ambiguous subject. Use project/id, or the PR (owner/repo#n) for a task with several PRs."));
    }
    first
        .or_else(|| items.iter().find(|i| i.pr.as_deref().is_some_and(|p| p.eq_ignore_ascii_case(want))))
        .ok_or_else(|| refuse(format!("no open inbox item '{want}' - run mu inbox to list what is waiting")))
}

// Validate with live JSON reads. Buffer mutations until their exact intent commits.
#[derive(Default)]
struct Plan {
    writes: std::cell::RefCell<Vec<(TaskDb, String, Write)>>,
    draft: std::cell::RefCell<Option<crate::ledger::Request>>,
}
impl Runner for Plan {
    fn write(&self, db: &TaskDb, id: &str, w: &Write) -> Result<(), String> {
        self.writes.borrow_mut().push((db.clone(), id.into(), w.clone()));
        Ok(())
    }
    fn create(&self, _: &TaskDb, _: &crate::task_system::NewTask) -> Result<String, String> {
        Err("a response never creates a task".into())
    }
    fn record(&self, _: &Ctx, kind: &str, reference: &str, project: &str, task: Option<&str>, response: &str, sha: Option<&str>) -> Result<crate::ledger::Request, String> {
        let draft = crate::ledger::Request {
            kind: kind.into(),
            reference: reference.into(),
            project: project.into(),
            task: task.map(String::from),
            response: response.into(),
            sha: sha.map(String::from),
            ..Default::default()
        };
        self.draft.replace(Some(draft.clone()));
        Ok(draft)
    }
}
impl Plan {
    /// `answers`: the pending request it is for, when the caller knows it.
    fn commit(self, ctx: &Ctx, subject: Value, out: Value, answers: Option<&str>) -> Result<Value, String> {
        let mut draft = self.draft.into_inner().ok_or("Missing action payload")?;
        draft.subject = subject;
        if draft.subject["kind"] == Kind::PrReview.name() {
            draft.binding = json!({"operation": "merge", "approved": false});
            draft.id = answers.unwrap_or_default().into();
        }
        let reopened = (draft.kind == "rework").then(|| (draft.project.clone(), draft.reference.clone()));
        crate::action::submit(ctx, draft, false, || {
            for (step, (db, id, w)) in self.writes.into_inner().into_iter().enumerate() {
                Real.write(&db, &id, &w).map_err(|e| format!("{step} provider writes succeeded. Step {} failed: {e}", step + 1))?;
            }
            if let Some((project, id)) = reopened {
                let t = reread(&Real, &exec::tasks(ctx, &project)?, &id, &project)?;
                if t.id != id || !matches!(t.status.as_str(), "open" | "in_progress" | "blocked") {
                    return Err("Reopening the task could not be verified".into());
                }
            }
            Ok(out)
        })
    }
}
/// Run a response against a `Plan` (the live reads, buffered writes), then commit it through the action store.
fn via_plan(ctx: &Ctx, subject: Value, run: impl FnOnce(&Plan) -> Result<Value, String>) -> Result<Value, String> {
    let plan = Plan::default();
    let out = run(&plan)?;
    plan.commit(ctx, subject, out, None)
}

/// Feedback on the app's reviewed revision, with the same buffered task writes as CLI feedback. `answers`: as in `action::submit`.
pub fn feedback_reviewed(ctx: &Ctx, item: &Item, head: &str, a: &Action, answers: Option<&str>) -> Result<Value, String> {
    if item.kind != Kind::PrReview || !matches!(a, Action::Reject(_) | Action::Comment(_)) || !exec::is_sha40(head) {
        return Err(refuse("Invalid reviewed PR feedback"));
    }
    let mut item = item.clone();
    item.head_sha = head.to_lowercase();
    let plan = Plan::default();
    let out = respond(&plan, ctx, std::slice::from_ref(&item), &item.reference, a)?;
    plan.commit(ctx, item.to_json(), out, answers)
}

/// Answer one inbox item. The single entry point behind `mu respond`.
/// Returns {ref, kind, result, ...}. PRs: approval only, never a merge.
/// Whatever the user says answers the request, also in their own words (`Action::Comment`): when that is not enough,
/// MUTHUR asks a new one. Their own words never approve anything.
pub fn respond(r: &dyn Runner, ctx: &Ctx, items: &[Item], reference: &str, a: &Action) -> Result<Value, String> {
    let it = find(items, reference)?;
    if it.kind != Kind::PrReview {
        return respond_question(r, ctx, it, a);
    }
    if r.persistent() {
        return via_plan(ctx, it.to_json(), |plan| respond(plan, ctx, items, reference, a));
    }
    let mut out = respond_pr(r, ctx, it, a)?;
    let said = match a {
        Action::Reject(t) => format!("User: rejected{}", t.as_deref().map(str::trim).filter(|t| !t.is_empty()).map_or(String::new(), |t| format!(": {t}"))),
        Action::Comment(t) => format!("User{COMMENT_MARK}: {}", t.trim()),
        _ => return Ok(out),
    };
    let sha = Some(it.head_sha.as_str()).filter(|s| !s.is_empty());
    add_request(r, ctx, &mut out, "approval", it.pr.as_deref().unwrap_or(&it.reference), &it.project, it.task.as_deref(), &said, sha);
    Ok(out)
}

/// Record the ledger request after the write to the task succeeded; the answer stands even if the ledger write fails.
#[allow(clippy::too_many_arguments)]
fn add_request(r: &dyn Runner, ctx: &Ctx, out: &mut Value, kind: &str, reference: &str, project: &str, task: Option<&str>, response: &str, sha: Option<&str>) {
    match r.record(ctx, kind, reference, project, task, response, sha) {
        Ok(q) => out["request"] = json!({"id": q.id, "status": q.status()}),
        Err(e) => out["request_error"] = json!(format!("{} - tell the coordinator by hand", e.trim_start_matches('\u{2}'))),
    }
}

/// Re-read a task (it may have been answered or closed since the inbox was built).
fn reread(r: &dyn Runner, db: &TaskDb, id: &str, project: &str) -> Result<Task, String> {
    r.show(db, id)?.ok_or_else(|| refuse(format!("{id} not found in {project}")))
}

/// The user's answer in the words it is recorded with; refused when it is none for this question.
fn answer_words(it: &Item, a: &Action) -> Result<String, String> {
    Ok(match a {
        Action::Answer { choice, text } => {
            let text = text.as_deref().map(check_text).transpose()?;
            let picked = match choice.as_deref().map(str::trim).filter(|c| !c.is_empty()) {
                Some(c) => {
                    let (k, l) =
                        it.options.iter().find(|(k, _)| k.eq_ignore_ascii_case(c)).ok_or_else(|| refuse(format!("'{c}' is not an option of {} (options: {})", it.reference, option_keys(it))))?;
                    Some(format!("option {k} ({l})"))
                }
                None => None,
            };
            let answer = match (picked, text) {
                (Some(p), Some(t)) => format!("{p}: {t}"),
                (Some(p), None) => p,
                (None, Some(t)) => t,
                (None, None) => return Err(refuse("no answer given: pick an option or write the answer")),
            };
            format!("User: {answer}")
        }
        Action::Reject(_) if it.kind != Kind::Approval => {
            return Err(refuse(format!("{} is a question, not a yes/no approval - answer with an option key or free text", it.reference)));
        }
        Action::Approve { .. } => {
            let rec = it.recommended.as_deref().and_then(|k| it.options.iter().find(|(o, _)| o == k));
            match (rec, it.kind) {
                (Some((k, l)), _) => format!("User: approved: option {k} ({l})"),
                (None, Kind::Approval) => "User: approved".to_string(),
                (None, _) => return Err(refuse(format!("{} is a question without a recommended option - answer with an option key or free text", it.reference))),
            }
        }
        Action::Reject(t) => {
            let t = t.as_deref().map(check_text).transpose()?;
            t.map_or("User: rejected".to_string(), |t| format!("User: rejected: {t}"))
        }
        Action::Comment(t) => {
            let t = check_text(t)?;
            format!("User{}: {t}", if it.kind == Kind::Approval { COMMENT_MARK } else { "" })
        }
    })
}

/// The one note a task gets about a question: what was asked, the answer, and what a yes covers. One line, so that
/// `status::find_pr` can tell a pull request named in it from the task's own.
fn question_note(at: &str, q: &Request) -> String {
    let line = |t: &str| t.split_whitespace().collect::<Vec<_>>().join(" ");
    let scope = q.binding["scope"].as_str().filter(|_| q.is_approval()).map_or(String::new(), |s| format!(" (covers exactly: {})", line(s)));
    let by = q.recorded_by.map_or(String::new(), crate::ledger::By::noted);
    format!("{at} {}{}): \"{}\" -> {}{scope}{by}", status::ASKED, q.id, line(text(&q.subject["title"])), line(&q.response))
}

/// Answer a question or an approval: saved in its request, then noted on its task. A note that fails is reported (to MUTHUR
/// too) and takes nothing back.
fn respond_question(r: &dyn Runner, ctx: &Ctx, it: &Item, a: &Action) -> Result<Value, String> {
    let body = answer_words(it, a)?;
    let approved = it.kind == Kind::Approval && matches!(a, Action::Approve { .. });
    // nobody approves content they cannot see
    if approved {
        if let Some(f) = it.files.iter().find(|f| f.content && f.check(&ctx.home) == State::Lost) {
            return Err(refuse(format!("{}: {}", f.name, f.notice(State::Lost).unwrap_or_default())));
        }
    }
    let q = crate::action::answer(ctx, &it.reference, &body, approved, |q| {
        let Some(task) = &q.task else { return Ok(()) };
        r.write(&exec::tasks(ctx, &q.project)?, task, &Write::Update(Update { note: Some(question_note(&exec::stamp(ctx), q)), ..Default::default() }))
    })?;
    let next = match (it.kind, a) {
        (Kind::Approval, Action::Approve { .. }) => "approval recorded for exactly its scope; mu action done ends it once it was carried out",
        (Kind::Approval, Action::Comment(_)) => "answered in the user's own words, which approve nothing: ask a new approval when it is still needed (mu ask --replaces)",
        _ => "MUTHUR is told and passes it on (mu action list)",
    };
    let mut out = json!({"ref": it.reference, "kind": it.kind.name(), "approved": approved, "result": "answered", "recorded": body, "next": next,
        "request": {"id": q.id, "status": q.status(), "phase": q.phase.key()}});
    if !q.result_note.is_empty() {
        out["warning"] = json!(q.result_note);
    }
    Ok(out)
}

fn option_keys(it: &Item) -> String {
    if it.options.is_empty() {
        "none, free text only".into()
    } else {
        it.options.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>().join(", ")
    }
}

fn respond_pr(r: &dyn Runner, ctx: &Ctx, it: &Item, a: &Action) -> Result<Value, String> {
    let spec = it.pr.as_deref().unwrap_or("");
    crate::pr::split_spec(spec)?;
    let note = |what: String| -> Result<Value, String> {
        let id = it.task.as_deref().ok_or_else(|| refuse(format!("{spec} has no task to record this on - comment on the PR yourself or tell the coordinator")))?;
        let db = exec::tasks(ctx, &it.project)?;
        let line = format!("{} {what}", exec::stamp(ctx));
        // feedback means it is not ready: the same write takes it off the user's list
        r.write(&db, id, &Write::Update(Update { note: Some(line.clone()), remove_labels: vec![status::REVIEW_READY.into()], ..Default::default() }))?;
        Ok(json!({"ref": it.reference, "kind": "pr-review", "result": "noted", "recorded": line,
            "next": "the task is no longer review-ready; MUTHUR is told and passes it on (mu help requests)"}))
    };
    match a {
        Action::Approve { .. } => Err(refuse(format!("approve a PR with its reviewed head: mu respond {spec} --approve --sha <sha40> (or in the desktop)"))),
        Action::Reject(t) => {
            let why = t.as_deref().map(check_text).transpose()?.map_or(String::new(), |t| format!(": {t}"));
            note(format!("REJECTED {spec} head {} by the user{}{why}", it.head_sha, ctx.by.noted()))
        }
        Action::Comment(t) => {
            let t = check_text(t)?;
            note(format!("COMMENT on {spec} head {} by the user{}: {t}", it.head_sha, ctx.by.noted()))
        }
        Action::Answer { .. } => Err(refuse(format!("{} is a PR: use --approve --sha <sha40>, --reject or --comment", it.reference))),
    }
}

/// Adopt or Drop a task in the Backlog, at once: Adopt makes it MUTHUR's and assigns it to the user, Drop closes it with the
/// user's reason, after stopping a worker that is on it. MUTHUR is then told that it happened. A change that fails stays as a
/// failed request and is never shown as done. `reference` is the task ID or `<project>/<id>`.
pub fn triage(r: &dyn Runner, ctx: &Ctx, other: &[(String, Vec<OtherTask>)], reference: &str, t: &Triage) -> Result<Value, String> {
    let want = reference.trim();
    let hits: Vec<&OtherTask> = other.iter().flat_map(|(_, l)| l.iter()).filter(|o| o.id == want || format!("{}/{}", o.project, o.id) == want).collect();
    let task = match hits.as_slice() {
        [one] => *one,
        [] => {
            held_by_others(r, ctx, want)?;
            return Err(refuse(format!("'{want}' is not in the Backlog - run mu inbox --json (other_open) to see it")));
        }
        _ => return Err(refuse(format!("'{want}' is in several projects - use <project>/<id>"))),
    };
    let db = exec::tasks(ctx, &task.project)?;
    let cur = reread(r, &db, &task.id, &task.project)?;
    cur.not_others()?;
    if cur.closed() || crate::queue::own(&ctx.home, &task.project)?.contains(&task.id) {
        return Err(refuse(format!("{} is no longer open other work (closed or already MUTHUR's) - run mu inbox", task.id)));
    }
    let (kind, result, body, write) = match t {
        Triage::Adopt => {
            let note = format!("{} adopted by MUTHUR at the user's request{}", exec::stamp(ctx), ctx.by.noted());
            let own = Update { assign: cur.assignee == Assignee::Nobody, note: Some(note), ..Default::default() };
            ("adopt", "adopted", "User: adopt this task".to_string(), Write::Update(own))
        }
        Triage::Drop(why) => {
            // one line: a task system's command line may cut a text at its first line break
            let why = why.as_deref().map(check_text).transpose()?.map(|w| w.split_whitespace().collect::<Vec<_>>().join(" "));
            let with = |head: &str| why.as_deref().map_or(head.to_string(), |w| format!("{head}: {w}"));
            // the close reason marks it as dropped, not as delivered (`done::closed_by_the_user`)
            ("drop", "dropped", with("User: drop this task"), Write::Close(with(crate::done::DROP_REASON)))
        }
    };
    let mut out = json!({"ref": task.id, "project": task.project, "kind": "triage", "result": result, "recorded": body});
    if !r.persistent() {
        r.write(&db, &task.id, &write)?;
        add_request(r, ctx, &mut out, kind, &task.id, &task.project, Some(&task.id), &body, None);
        return Ok(out);
    }
    let draft = Request { kind: kind.into(), reference: task.id.clone(), project: task.project.clone(), task: Some(task.id.clone()), response: body, subject: task.to_json(), ..Default::default() };
    crate::action::submit(ctx, draft, false, || {
        // before the close: a closed task never keeps a worker
        if kind == "drop" {
            stop_workers(ctx, &task.project, &task.id)?;
        }
        r.write(&db, &task.id, &write)?;
        let now = reread(r, &db, &task.id, &task.project)?;
        let done = if kind == "drop" { now.closed() } else { now.assignee == Assignee::User };
        if !done {
            return Err("The change could not be verified at the task".into());
        }
        if kind == "adopt" {
            crate::queue::take(&ctx.home, &task.project, &task.id)?;
        }
        Ok(out)
    })
}

/// Refused with the name when somebody else has the task `want` (its ID or `<project>/<id>`): no list here shows it.
fn held_by_others(r: &dyn Runner, ctx: &Ctx, want: &str) -> Result<(), String> {
    for p in status::task_projects(ctx) {
        let project = p["id"].as_str().unwrap_or("");
        let id = want.strip_prefix(project).and_then(|w| w.strip_prefix('/')).unwrap_or(want);
        if let Some(t) = exec::tasks(ctx, project).and_then(|db| r.show(&db, id)).ok().flatten().filter(|t| t.id == id) {
            t.not_others()?;
        }
    }
    Ok(())
}

/// Stop every worker registered for the task. Err: one may still run.
fn stop_workers(ctx: &Ctx, project: &str, task: &str) -> Result<(), String> {
    let any = crate::sessions::load(&ctx.home)?.iter().any(|s| s.role == "worker" && s.project == project && s.task == task && !s.ended());
    if !any {
        return Ok(());
    }
    let agents = crate::agents::Agents::in_use(&ctx.home, &ctx.cfg);
    crate::agents::stop_task(&agents, ctx, project, task, "the user dropped the task").map_err(|e| format!("Its worker could not be stopped, so the task stays open: {e}"))
}

/// Send a To-verify delivery back: the user is not happy with it. Reopens the task, records `User (sent back): <text>`
/// as a comment and a note and records a `rework` request in the ledger (so MUTHUR wakes up and the worker sees it).
/// The steps on the task are in this order; a failure stops before the later ones. A ledger failure is reported in the output
/// (`request_error`), the task is reopened anyway.
pub fn rework(r: &dyn Runner, ctx: &Ctx, item: &crate::done::DoneItem, text: &str) -> Result<Value, String> {
    let text = check_text(text)?;
    if r.persistent() && item.id.contains('@') {
        let run = crate::rec::rework(ctx, &item.project, &item.id, &text)?;
        let mut out = json!({"ref": item.id, "project": item.project, "result": "sent-back", "run_id": run.id,
            "next": format!("MUTHUR starts a worker on {} with your feedback", run.task)});
        add_request(r, ctx, &mut out, "rework", &item.id, &item.project, Some(&run.task), &text, None);
        return Ok(out);
    }
    let db = exec::tasks(ctx, &item.project)?;
    if r.persistent() {
        let current = reread(r, &db, &item.id, &item.project)?;
        if current.id != item.id || !current.closed() || current.closed_at.as_deref() != Some(&item.closed_at) {
            return Err(refuse("The delivery changed. Refresh and review again."));
        }
        return via_plan(ctx, item.to_json(), |plan| rework(plan, ctx, item, &text));
    }
    r.write(&db, &item.id, &Write::Reopen)?;
    let comment = format!("User (sent back): {text}");
    let w = Write::Comment(comment.clone());
    r.write(&db, &item.id, &w).map_err(|e| format!("{} reopened but the comment failed: {e} - add it with: {}", item.id, db.write_command(&item.id, &w)))?;
    let note = format!("{} SENT BACK by the user{}: {text}", exec::stamp(ctx), ctx.by.noted());
    r.write(&db, &item.id, &Write::Update(Update { note: Some(note), ..Default::default() })).map_err(|e| format!("{} reopened and commented but the note failed: {e}", item.id))?;
    let mut out = json!({"ref": item.id, "project": item.project, "result": "sent-back", "recorded": comment,
        "next": format!("MUTHUR starts a worker on {} with your feedback", item.id)});
    add_request(r, ctx, &mut out, "rework", &item.id, &item.project, Some(&item.id), &comment, None);
    Ok(out)
}

/// `rework` for a ref (task ID or `<project>/<id>`) in the To-verify list; refused when it is not there.
pub fn rework_ref(r: &dyn Runner, ctx: &Ctx, items: &[crate::done::DoneItem], reference: &str, text: &str) -> Result<Value, String> {
    let item = crate::done::find(items, reference)?;
    rework(r, ctx, item, text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inbox::testkit::*;

    fn choice(key: &str) -> Action {
        Action::Answer { choice: Some(key.into()), text: None }
    }

    fn words(it: &Item, a: Action) -> String {
        answer_words(it, &a).unwrap()
    }

    #[test]
    fn answers_are_recorded_in_the_users_words() {
        let q = q_item();
        assert_eq!(words(&q, choice("b")), "User: option B (two)");
        assert_eq!(words(&q, Action::Answer { choice: None, text: Some("  go with C, but later ".into()) }), "User: go with C, but later");
        assert_eq!(words(&q, Action::Answer { choice: Some("A".into()), text: Some("fast".into()) }), "User: option A (one): fast");
        assert_eq!(words(&q, Action::Comment("what about C?".into())), "User: what about C?");
        assert_eq!(words(&q, Action::Approve { sha: None }), "User: approved: option B (two)");
        let ap = approval(json!({"title": "OK?"}));
        assert_eq!(words(&ap, Action::Approve { sha: None }), "User: approved");
        assert_eq!(words(&ap, Action::Reject(Some("too risky".into()))), "User: rejected: too risky");
        assert_eq!(words(&ap, Action::Reject(None)), "User: rejected");
        // chief-1sg: text typed under an approval is never the approval, whatever it says
        assert_eq!(words(&ap, Action::Comment("Yes, approved. Go ahead.".into())), "User (own words): Yes, approved. Go ahead.");
        let with_options = approval(json!({"title": "OK?", "options": [{"key": "Y", "label": "go"}], "recommended": "Y"}));
        assert_eq!(words(&with_options, Action::Approve { sha: None }), "User: approved: option Y (go)");
    }

    #[test]
    fn bad_answers_are_refused_without_writes() {
        let r = fake(|_| Ok(None));
        for a in [
            choice("Z"),
            Action::Answer { choice: None, text: None },
            Action::Answer { choice: None, text: Some("  ".into()) },
            Action::Answer { choice: None, text: Some("x".repeat(MAX_TEXT + 1)) },
            Action::Approve { sha: None },
            Action::Reject(None),
            Action::Comment(String::new()),
        ] {
            let it = if matches!(a, Action::Approve { .. }) { plain_q() } else { q_item() };
            let e = respond(&r, &ctx(), &[it], "r1", &a).unwrap_err();
            assert!(e.starts_with('\u{2}'), "{a:?}: {e}");
        }
        assert!(r.calls.borrow().is_empty(), "nothing was run");
        assert!(respond(&r, &ctx(), &[q_item()], "nope", &Action::Comment("x".into())).is_err());
    }

    /// The answer is saved once in its request, and its task gets one note with the question; nothing else is written.
    #[test]
    fn an_answer_is_saved_and_noted_on_its_task_once() {
        let c = Ctx { home: std::env::temp_dir().join(crate::sessions::new_uuid()), ..ctx() };
        let ask = |kind: &str, subject: Value| {
            crate::ledger::update(&c.home, |st| {
                st.counter += 1;
                let r = Request {
                    kind: kind.into(),
                    binding: if kind == "approval" { json!({"approved": false, "scope": "post: X-1"}) } else { Value::Null },
                    ..q_request(&format!("r{}", st.counter), subject)
                };
                st.requests.push(r.clone());
                Ok(crate::inbox::question_item(&r))
            })
            .unwrap()
        };
        let r = fake(|_| Ok(None));
        let q = ask("decision", json!({"title": "Which\ncolour?", "options": [{"key": "A", "label": "Blue"}]}));
        let v = respond(&r, &c, std::slice::from_ref(&q), "r1", &choice("A")).unwrap();
        assert_eq!((&v["result"], &v["request"], v.get("warning")), (&json!("answered"), &json!({"id": "r1", "status": "recorded", "phase": "open"}), None));
        assert!(respond(&r, &c, &[q], "r1", &choice("A")).unwrap_err().contains("no longer waiting"), "once");
        let ap = ask("approval", json!({"title": "Post it?"}));
        assert_eq!(respond(&r, &c, &[ap], "r2", &Action::Approve { sha: None }).unwrap()["approved"], true);
        let ap = ask("approval", json!({"title": "Post it?"}));
        assert_eq!(respond(&r, &c, &[ap], "r3", &Action::Comment("approved".into())).unwrap()["approved"], false);
        assert_eq!(
            *r.calls.borrow(),
            [
                "2026-12-16 10:00 asked the user (r1): \"Which colour?\" -> User: option A (Blue)",
                "2026-12-16 10:00 asked the user (r2): \"Post it?\" -> User: approved (covers exactly: post: X-1)",
                "2026-12-16 10:00 asked the user (r3): \"Post it?\" -> User (own words): approved",
            ]
            .map(|note| noted("web-1", note))
        );
        let yes = |id: &str| crate::ledger::get(&c.home, id).unwrap().is_approval();
        assert!(yes("r2") && !yes("r3"));
        // the task system fails: the answer is MUTHUR's all the same, and says that its note is missing
        let q = ask("decision", json!({"title": "Which shape?"}));
        let down = fake(|_| Err("database is locked".into()));
        let v = respond(&down, &c, &[q], "r4", &Action::Comment("round".into())).unwrap();
        assert!(v["warning"].as_str().unwrap().contains("database is locked"), "{v}");
        assert_eq!(crate::ledger::get(&c.home, "r4").unwrap().status(), "recorded");
        // from the chat: the note says so, after what a yes covers
        let ap = ask("approval", json!({"title": "Post it?"}));
        let chat = Ctx { by: crate::ledger::By::Muthur, home: c.home.clone(), ..ctx() };
        respond(&r, &chat, &[ap], "r5", &Action::Approve { sha: None }).unwrap();
        let chat_note = "2026-12-16 10:00 asked the user (r5): \"Post it?\" -> User: approved (covers exactly: post: X-1) (recorded by MUTHUR from the chat)";
        assert_eq!(r.calls.borrow().last(), Some(&noted("web-1", chat_note)));
        std::fs::remove_dir_all(&c.home).ok();
    }

    #[test]
    fn a_merge_approval_names_its_reviewed_head() {
        let r = pr_runner();
        assert!(respond(&r, &ctx(), &[pr_it(Some("web-1"))], "web-1", &Action::Approve { sha: Some(SHA.into()) }).is_err());
        assert!(r.calls.borrow().is_empty());
    }

    #[test]
    fn pr_reject_and_comment_are_task_notes_only() {
        let r = pr_runner();
        respond(&r, &ctx(), &[pr_it(Some("web-1"))], "web-1", &Action::Reject(Some("scope".into()))).unwrap();
        respond(&r, &ctx(), &[pr_it(Some("web-1"))], "web-1", &Action::Comment("rename it".into())).unwrap();
        let c = r.calls.borrow();
        assert_eq!(c.len(), 2);
        // the note, and nothing changed besides it and the label
        let note = |c: &Call| match c {
            Call::Write(id, Write::Update(u)) if id == "web-1" => {
                assert_eq!(*u, Update { remove_labels: vec!["review-ready".into()], note: u.note.clone(), ..Default::default() });
                u.note.clone().unwrap()
            }
            _ => panic!("{c:?}"),
        };
        let (rejected, comment) = (note(&c[0]), note(&c[1]));
        assert!(rejected.starts_with("2026-12-16 ") && rejected.contains(&format!("REJECTED o/r#7 head {SHA} by the user: scope")));
        assert!(comment.starts_with("2026-12-16 ") && comment.contains("COMMENT on o/r#7") && comment.ends_with("rename it"));
        let e = respond(&r, &ctx(), &[pr_it(None)], "o/r#7", &Action::Comment("x".into())).unwrap_err();
        assert!(e.starts_with('\u{2}') && e.contains("has no task"));
        assert!(respond(&r, &ctx(), &[pr_it(Some("web-1"))], "web-1", &Action::Answer { choice: None, text: Some("hi".into()) }).is_err());
    }

    /// Reads an open task that nobody has; the fake does not keep what is written.
    fn one_open() -> Fake {
        fake(|_| Ok(Some(Task { id: "web-7".into(), status: "open".into(), ..Default::default() })))
    }

    #[test]
    fn adopt_and_drop_change_the_task_at_once() {
        let r = one_open();
        let v = triage(&r, &ctx(), &other(), "web-7", &Triage::Adopt).unwrap();
        assert_eq!((&v["result"], &v["request"]["id"]), (&json!("adopted"), &json!("r1")));
        triage(&r, &ctx(), &other(), "web/web-7", &Triage::Drop(Some(" superseded\nby web-9 ".into()))).unwrap();
        triage(&r, &ctx(), &other(), "web-7", &Triage::Drop(None)).unwrap();
        assert_eq!(
            *r.calls.borrow(),
            vec![
                Call::Show("web-7".into()),
                Call::Write("web-7".into(), Write::Update(Update { assign: true, note: Some("2026-12-16 10:00 adopted by MUTHUR at the user's request".into()), ..Default::default() })),
                Call::Show("web-7".into()),
                Call::Write("web-7".into(), Write::Close("Dropped at the user's request: superseded by web-9".into())),
                Call::Show("web-7".into()),
                Call::Write("web-7".into(), Write::Close("Dropped at the user's request".into())),
            ]
        );
        assert_eq!(
            *r.requests.borrow(),
            vec![
                "adopt | web-7 | web | web-7 | User: adopt this task | -".to_string(),
                "drop | web-7 | web | web-7 | User: drop this task: superseded by web-9 | -".to_string(),
                "drop | web-7 | web | web-7 | User: drop this task | -".to_string(),
            ]
        );
    }

    #[test]
    fn responses_are_recorded_in_the_ledger() {
        let pr = pr_runner();
        let r2 = &pr;
        respond(r2, &ctx(), &[pr_it(Some("web-1"))], "o/r#7", &Action::Reject(Some("scope".into()))).unwrap();
        respond(r2, &ctx(), &[pr_it(Some("web-1"))], "o/r#7", &Action::Comment(" rename it ".into())).unwrap();
        assert_eq!(
            *pr.requests.borrow(),
            vec![format!("approval | o/r#7 | web | web-1 | User: rejected: scope | {SHA}"), format!("approval | o/r#7 | web | web-1 | User (own words): rename it | {SHA}"),]
        );
    }

    #[test]
    fn triage_refused_when_not_open_other_work() {
        let bobs = |id: &str| Task { id: id.into(), status: "open".into(), assignee: Assignee::Other("bob".into()), ..Default::default() };
        for (show, says) in [(Task { id: "web-7".into(), status: "closed".into(), ..Default::default() }, "no longer"), (bobs("web-7"), "assigned to bob")] {
            for t in [Triage::Adopt, Triage::Drop(None)] {
                let show = show.clone();
                let r = fake(move |_| Ok(Some(show.clone())));
                let e = triage(&r, &ctx(), &other(), "web-7", &t).unwrap_err();
                assert!(e.starts_with('\u{2}') && e.contains(says), "{e}");
                assert_eq!(r.calls.borrow().len(), 1, "only the re-read ran");
            }
        }
        let r = fake(move |_| Ok(Some(bobs("web-1"))));
        let cfg = json!({"projects": [{"id": "web", "workspace": "C:/w/web", "beads_prefix": "web"}]});
        assert!(triage(&r, &Ctx { cfg, ..ctx() }, &[], "web-1", &Triage::Adopt).is_err_and(|e| e.contains("assigned to bob")), "no list shows it, but it says who has it");
        let r = fake(|_| Ok(None));
        assert!(triage(&r, &ctx(), &other(), "web-1", &Triage::Adopt).is_err_and(|e| e.contains("not in the Backlog")));
    }

    #[test]
    fn rework_reopens_comments_notes_and_records() {
        let r = fake(|_| Ok(None));
        let v = rework_ref(&r, &ctx(), &done_items(), "web/web-7", "  the totals are wrong ").unwrap();
        assert_eq!(
            *r.calls.borrow(),
            vec![
                Call::Write("web-7".into(), Write::Reopen),
                Call::Write("web-7".into(), Write::Comment("User (sent back): the totals are wrong".into())),
                noted("web-7", "2026-12-16 10:00 SENT BACK by the user: the totals are wrong"),
            ]
        );
        assert_eq!(*r.requests.borrow(), vec!["rework | web-7 | web | web-7 | User (sent back): the totals are wrong | -".to_string()]);
        assert_eq!((v["result"].as_str(), v["ref"].as_str(), v["project"].as_str()), (Some("sent-back"), Some("web-7"), Some("web")));
        assert_eq!(v["request"]["id"], "r1");
        assert_eq!(v["next"], "MUTHUR starts a worker on web-7 with your feedback");
    }

    #[test]
    fn rework_refuses_empty_text_and_unknown_ref_without_writing() {
        let r = fake(|_| Ok(None));
        assert!(rework_ref(&r, &ctx(), &done_items(), "web-7", "   ").is_err_and(|e| e.starts_with('\u{2}')));
        assert!(rework_ref(&r, &ctx(), &done_items(), "web-99", "no").is_err_and(|e| e.starts_with('\u{2}') && e.contains("To verify")));
        assert!(r.calls.borrow().is_empty() && r.requests.borrow().is_empty());
    }

    #[test]
    fn rework_stops_when_reopen_fails() {
        let r = fake(|c| if matches!(c, Call::Write(_, Write::Reopen)) { Err("boom".into()) } else { Ok(None) });
        assert!(rework_ref(&r, &ctx(), &done_items(), "web-7", "x").is_err());
        assert_eq!(r.calls.borrow().len(), 1);
        assert!(r.requests.borrow().is_empty());
    }
}
