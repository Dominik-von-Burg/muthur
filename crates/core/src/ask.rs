//! `mu ask`: puts a question, or the approval of an action, before the user. It is a pending request in MUTHUR's own store
//! (`ledger`) and nowhere else; its task gets one note with the question and the answer once there is one.
pub mod files;

use crate::call::Call;
use crate::cmd;
use crate::inbox::parse_options;
use crate::ledger::{self, Phase, Request};
use crate::refuse;
use crate::status;
use serde_json::{json, Value};

/// Validate the flags and build what is asked, the request's subject: kind, title and context, and as given options,
/// recommended, action, digest and files. How the question is worded is the asker's business.
pub fn subject(c: &cmd::Ask, given: &files::Given) -> Result<Value, String> {
    let question = c.question.as_deref().map(str::trim).filter(|q| !q.is_empty()).ok_or_else(|| refuse("--question is required - see mu ask --help"))?;
    let context = c.context.as_deref().map(str::trim).unwrap_or("");
    let approval = c.approval;
    let mut out = json!({"kind": if approval { "approval" } else { "question" }, "title": question, "context": context});
    let mut keys: Vec<String> = vec![];
    if let Some(raw) = &c.options {
        let v: Value = serde_json::from_str(raw).map_err(|e| refuse(format!("--options must be a JSON array of {{key,label}}: {e}")))?;
        let n = v.as_array().map(Vec::len).ok_or_else(|| refuse("--options must be a JSON array of {key,label}"))?;
        let opts = parse_options(&v);
        if opts.is_empty() || opts.len() != n {
            return Err(refuse("--options needs at least one entry, each with a distinct non-empty key (at most 32 characters) and a label"));
        }
        keys = opts.iter().map(|(k, _)| k.clone()).collect();
        out["options"] = opts.iter().map(|(k, l)| json!({"key": k, "label": l})).collect();
    }
    let recommended = match &c.recommend {
        Some(r) => Some(
            keys.iter()
                .find(|k| k.eq_ignore_ascii_case(r.trim()))
                .cloned()
                .ok_or_else(|| refuse(format!("--recommend '{r}' is not one of the option keys ({})", if keys.is_empty() { "no --options given".into() } else { keys.join(", ") })))?,
        ),
        None => None,
    };
    if let Some(r) = &recommended {
        out["recommended"] = json!(r);
    }
    if let Some(a) = c.action.as_deref().map(str::trim).filter(|a| !a.is_empty()) {
        out["action"] = json!(a);
    }
    if let Some(d) = &given.digest {
        out["digest"] = json!(d);
    }
    if !given.files.is_empty() {
        out["files"] = given.files.iter().map(files::AskFile::to_json).collect();
    }
    Ok(out)
}

/// Store the question; `old` is the earlier one it takes the place of, which is over then.
fn put(st: &mut ledger::Store, mut new: Request, old: Option<&str>) -> Result<Request, String> {
    new.id = format!("r{}", st.counter + 1);
    if let Some(id) = old {
        let none = || refuse(format!("--replaces needs the ID of an earlier question or approval of {} (mu action list), and {id} is none", new.project));
        let r = st.requests.iter_mut().find(|r| r.id == id && r.on_decision() && r.project == new.project).ok_or_else(none)?;
        let why = format!("Asked again as {}", new.id);
        if r.on_its_way() {
            return Err(refuse(format!(
                "the user has just answered {id}, and MUTHUR was not told yet: read the answer first (mu action show {id}). To ask again all the same, end it with mu action done {id}"
            )));
        }
        match r.phase {
            Phase::Awaiting => r.withdraw(&why),
            Phase::Open => r.end(&why),
            Phase::Sending | Phase::Done | Phase::Failed | Phase::Withdrawn => {}
        }
        new.replaces = Some(id.into());
    }
    st.counter += 1;
    st.requests.push(new.clone());
    Ok(new)
}

pub fn run(c: &cmd::Ask, call: &Call) -> Result<Value, String> {
    let (project, task) = match (c.project.as_deref(), c.task.as_deref()) {
        (Some(p), Some(t)) => (p, t),
        _ => return Err(refuse("usage: mu ask <project> <task-id> --question \"...\" - see mu ask --help")),
    };
    let ctx = status::load()?;
    let t = crate::exec::tasks(&ctx, project)?.exactly(task)?.ok_or_else(|| refuse(format!("{task} not found in {project}")))?;
    if t.closed() {
        return Err(refuse(format!("{task} is closed, and a question ends with its task: ask on an open one, or reopen it")));
    }
    if crate::rec::is_scheduled(&t) && crate::rec::active(&ctx.home, project, task)?.is_none_or(|r| r.outcome.is_some()) {
        return Err(refuse("There is no active recurring execution to ask about"));
    }
    let given = files::given(&c.files, &call.cwd)?;
    let mut subject = subject(c, &given)?;
    subject["task_title"] = json!(t.title);
    given.keep(&ctx.home)?;
    let approval = subject["kind"] == "approval";
    let new = Request {
        kind: if approval { "approval" } else { "decision" }.into(),
        project: project.into(),
        reference: task.into(),
        task: Some(task.into()),
        digest: given.digest.clone(),
        // what a yes covers
        binding: if approval { json!({"approved": false, "scope": subject.get("action").unwrap_or(&subject["title"]), "digest": given.digest}) } else { Value::Null },
        subject,
        asked_at: ledger::now(),
        phase: Phase::Awaiting,
        ..Default::default()
    };
    let r = ledger::update(&ctx.home, |st| put(st, new, c.replaces.as_deref()))?;
    Ok(
        json!({"id": r.id, "project": project, "task": task, "replaces": r.replaces, "digest": r.digest, "next": "continue other work; the answer arrives as a response (mu action list --task <project>:<task>)"}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn o(a: &[&str]) -> cmd::Ask {
        cmd::parse(a).unwrap().try_into().unwrap()
    }

    #[test]
    fn builds_what_is_asked() {
        let p = subject(
            &o(&["ask", "p", "p-1", "--question", "Which db?", "--context", "Two fit.", "--options", r#"[{"key":"A","label":"one"},{"key":"B","label":"two"}]"#, "--recommend", "b"]),
            &files::Given::default(),
        )
        .unwrap();
        assert_eq!(p["recommended"], "B");
        assert_eq!(p["options"][1]["label"], "two");
        assert!(p["kind"] == "question" && p.get("digest").is_none());
        let p = subject(&o(&["ask", "p", "p-1", "--question", "Post it?", "--approval", "--action", "jira-comment: X-1"]), &files::Given { digest: Some("abc".into()), ..Default::default() }).unwrap();
        assert_eq!((p["kind"].as_str(), p["digest"].as_str(), p["action"].as_str()), (Some("approval"), Some("abc"), Some("jira-comment: X-1")));
    }

    #[test]
    fn refusals() {
        let bad = |a: &[&str]| {
            let mut v = vec!["ask", "p", "p-1"];
            v.extend(a);
            let e = subject(&o(&v), &files::Given::default()).err().unwrap();
            assert!(e.starts_with('\u{2}'), "{e}");
            e
        };
        bad(&[]);
        bad(&["--question", "Q?", "--options", "not json"]);
        bad(&["--question", "Q?", "--options", r#"{"key":"A"}"#]);
        bad(&["--question", "Q?", "--options", r#"[{"key":"A"},{"key":"a"}]"#, "--recommend", "A"]);
        bad(&["--question", "Q?", "--options", r#"[{"key":"A"}]"#, "--recommend", "Z"]);
        bad(&["--question", "Q?", "--recommend", "A"]);
        bad(&["--question", "  "]);
    }

    #[test]
    fn wording_options_and_recommendation_are_free() {
        let long = "x".repeat(700);
        let ok = |a: &[&str]| {
            let mut v = vec!["ask", "p", "p-1"];
            v.extend(a);
            subject(&o(&v), &files::Given::default()).unwrap()
        };
        assert!(ok(&["--question", "Which one?"]).get("options").is_none());
        assert!(ok(&["--question", "Q?", "--options", r#"[{"key":"A"}]"#]).get("recommended").is_none());
        let p = ok(&["--question", "A? And what about each: 1. this 2. that?", "--context", &long]);
        assert_eq!((p["title"].as_str().unwrap(), p["context"].as_str().unwrap().len()), ("A? And what about each: 1. this 2. that?", 700));
        assert_eq!(ok(&["--question", &long, "--approval", "--context", "see notes in kb/x.md"])["title"], long);
    }

    #[test]
    fn asking_again_ends_the_earlier_question() {
        let mut st = ledger::Store::default();
        let ask = |st: &mut ledger::Store, old: Option<&str>| {
            put(st, Request { kind: "decision".into(), project: "p".into(), task: Some("p-1".into()), phase: Phase::Awaiting, ..Default::default() }, old).map(|r| r.id)
        };
        let state = |st: &ledger::Store, id: &str| st.requests.iter().find(|r| r.id == id).unwrap().state().key();
        ask(&mut st, None).unwrap();
        assert_eq!(ask(&mut st, Some("r1")).unwrap(), "r2");
        assert_eq!((state(&st, "r1"), st.requests[1].replaces.as_deref()), ("withdrawn", Some("r1")));
        st.requests[1].phase = Phase::Open;
        let e = ask(&mut st, Some("r2")).unwrap_err();
        assert!(e.contains("read the answer first (mu action show r2)") && state(&st, "r2") == "answered", "nobody has read it: {e}");
        st.requests[1].mu_notified_at = ledger::now();
        ask(&mut st, Some("r2")).unwrap();
        assert_eq!((state(&st, "r2"), state(&st, "r3")), ("resolved", "pending"), "answered, and over with the new question");
        st.requests[2].phase = Phase::Sending;
        for bad in ["r3", "r9", "p-1"] {
            assert!(ask(&mut st, Some(bad)).unwrap_err().starts_with('\u{2}'), "{bad}");
        }
        assert_eq!((st.counter, st.requests.len()), (3, 3), "a refused question is not stored");
    }
}
