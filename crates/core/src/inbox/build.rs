//! Building the inbox: the questions from MUTHUR's requests, the pull requests from the tasks in the `mu status` data.
use super::{Inbox, Item, Kind};
use crate::text;
use serde_json::{Map, Value};

const MAX_KEY: usize = 32;

/// Remove the Done items the user already dismissed; a broken dismissal file becomes a warning (everything shows).
pub fn drop_dismissed(ib: &mut Inbox, home: &std::path::Path) {
    match crate::done::pending(ib.done.clone(), home) {
        Ok(d) => ib.done = d,
        Err(e) => ib.warnings.push(e),
    }
}

/// The options of a question: a JSON array of {"key","label"}. Entries without a
/// usable key are skipped; keys are unique ignoring case; a missing label falls back to the key.
pub fn parse_options(v: &Value) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = vec![];
    for o in v.as_array().into_iter().flatten() {
        let raw = match &o["key"] {
            Value::String(s) => s.clone(),
            Value::Number(n) => n.to_string(),
            _ => continue,
        };
        let key = raw.trim();
        if key.is_empty() || key.chars().count() > MAX_KEY || key.chars().any(char::is_control) {
            continue;
        }
        let key = key.to_string();
        if out.iter().any(|(k, _)| k.eq_ignore_ascii_case(&key)) {
            continue;
        }
        let label = o["label"].as_str().map(str::trim).filter(|l| !l.is_empty()).unwrap_or(&key).to_string();
        out.push((key, label));
    }
    out
}

/// The question or approval `r` as the inbox shows it.
pub fn question_item(r: &crate::ledger::Request) -> Item {
    let q = &r.subject;
    let opt = |k: &str| q[k].as_str().filter(|v| !v.is_empty());
    let mut context = text(&q["context"]).to_string();
    for key in ["action", "digest"] {
        if let Some(v) = opt(key) {
            context += &format!("\n{key}: {v}");
        }
    }
    Item {
        reference: r.id.clone(),
        // an approval is yes/no: it needs no options (and then no recommendation)
        kind: if r.kind == "approval" { Kind::Approval } else { Kind::Question },
        project: r.project.clone(),
        title: text(&q["title"]).into(),
        context,
        options: parse_options(&q["options"]),
        recommended: opt("recommended").map(String::from),
        pr: None,
        task: r.task.clone(),
        head_sha: String::new(),
        url: String::new(),
        replaces: None,
        files: crate::ask::files::parse(q),
        group: r.task.as_ref().map(|t| (t.clone(), opt("task_title").unwrap_or("Untitled task").to_string())),
    }
}

/// A PR review is its own task: grouped under the task's title, or under the PR title when it has no task.
#[allow(clippy::too_many_arguments)]
pub(crate) fn pr_item_in(project: &str, task: Option<&str>, task_title: Option<&str>, spec: &str, title: &str, url: &str, head: &str, context: &str) -> Item {
    let group = Some((task.unwrap_or(spec).to_string(), task_title.filter(|t| !t.is_empty()).unwrap_or(title).to_string()));
    Item {
        reference: task.unwrap_or(spec).into(),
        kind: Kind::PrReview,
        project: project.into(),
        title: title.into(),
        context: context.into(),
        options: vec![],
        recommended: None,
        pr: Some(spec.into()),
        task: task.map(String::from),
        head_sha: head.to_lowercase(),
        url: url.into(),
        group,
        replaces: None,
        files: vec![],
    }
}

/// Build the inbox from the tasks and the pending requests. Resource details are presentation-only.
pub fn build(data: &Value, actions: &[crate::ledger::Request], _cfg: &Value) -> Inbox {
    let mut inbox = Inbox { done: crate::done::list(data), tasks: crate::tasks::mu_tasks(data), other: crate::tasks::other_open(data), ..Inbox::default() };
    inbox.items = actions.iter().filter(|r| r.open_question()).map(question_item).collect();
    let empty = Map::new();
    // project, task, spec, task title
    #[allow(clippy::type_complexity)]
    let mut review: Vec<(String, Option<String>, String, String)> = vec![];
    for (project, p) in data["projects"].as_object().unwrap_or(&empty) {
        inbox.observed.projects.push(project.clone());
        if p["reading"] == true {
            inbox.reading.push(project.clone());
        } else if p["error"].is_null() && p["issues_error"].is_null() && p["issues_missing"] != true {
            inbox.observed.complete.push((project.clone(), text(&p["read_at"]).into()));
        }
        if let Some(at) = p["old"].as_str() {
            inbox.old.push((project.clone(), at.into()));
        }
        for n in p["tasks_note"].as_array().into_iter().flatten().filter_map(|n| serde_json::from_value(n.clone()).ok()) {
            inbox.notes.push((project.clone(), n));
        }
        if !p["error"].is_null() {
            inbox.unread.push((project.clone(), p["error"].as_str().unwrap_or("its tasks could not be read").to_string()));
        }
        if let Some(e) = p["issues_error"].as_str() {
            // without even a saved copy, what waits there is unknown
            if p["issues_missing"] == true {
                inbox.unread.push((project.clone(), e.to_string()));
            } else {
                inbox.warnings.push(format!("{project}: {e}"));
            }
        }
        // `delivered_tasks`: MUTHUR's closed work without a date cutoff, so a request ends also when its task
        // was closed before this refresh's window
        for t in ["closed_since", "delivered_tasks"].iter().flat_map(|k| p[*k].as_array().into_iter().flatten()).filter(|t| t["status"] == "closed") {
            if let (Some(id), Some(at)) = (t["id"].as_str(), t["closed_at"].as_str()) {
                inbox.observed.closed_tasks.push((project.clone(), id.into(), at.into()));
            }
        }
        // a recurring task between two runs is in `duties` only
        for id in ["mu_tasks", "duties"].iter().flat_map(|k| p[*k].as_array().into_iter().flatten()).filter_map(|t| t["id"].as_str()) {
            inbox.observed.open_tasks.push((project.clone(), id.into()));
        }
        for o in p["recurring"].as_array().into_iter().flatten() {
            if let (Some(duty), Some(due), Some(id)) = (o["duty_id"].as_str(), o["due"].as_str(), o["issue_id"].as_str()) {
                inbox.observed.occurrences.push((project.clone(), duty.into(), due.into(), id.into()));
            }
        }
        for t in p["review_ready"].as_array().into_iter().flatten() {
            if let Some(spec) = t["pr"].as_str() {
                if !review.iter().any(|(_, _, s, _)| s.eq_ignore_ascii_case(spec)) {
                    review.push((project.clone(), Some(text(&t["id"]).into()), spec.into(), text(&t["title"]).into()));
                }
            }
        }
    }
    for (project, task, spec, task_title) in review {
        let (repo, n) = match crate::pr::split_spec(&spec) {
            Ok(x) => x,
            Err(e) => {
                inbox.warnings.push(format!("{}: {}", task.as_deref().unwrap_or(&spec), e.trim_start_matches('\u{2}')));
                continue;
            }
        };
        let spec = format!("{repo}#{n}");
        let url = crate::pr::url(&repo, &n);
        inbox.items.push(pr_item_in(&project, task.as_deref(), Some(&task_title), &spec, &task_title, &url, "", ""));
    }
    // what was asked for with `mu action request` (a task can have several pull requests)
    for r in actions.iter().rev().filter(|r| r.phase == crate::ledger::Phase::Awaiting && r.binding["requested"] == true) {
        let task_title = r.task.as_deref().and_then(|t| open_task_title(&inbox, &r.project, t));
        let spec = &r.reference;
        if inbox.items.iter().any(|i| i.pr.as_deref().is_some_and(|p| p.eq_ignore_ascii_case(spec))) {
            continue;
        }
        if let Ok((repo, n)) = crate::pr::split_spec(spec) {
            let url = crate::pr::url(&repo, &n);
            inbox.items.push(pr_item_in(&r.project, r.task.as_deref(), task_title.as_deref(), spec, task_title.as_deref().unwrap_or(spec), &url, "", ""));
        }
    }
    // a review that takes the place of an approval names it
    for it in inbox.items.iter_mut() {
        let waits = actions.iter().find(|r| r.phase == crate::ledger::Phase::Awaiting && r.is_merge_request() && it.pr.as_deref().is_some_and(|p| p.eq_ignore_ascii_case(&r.reference)));
        it.replaces = waits.and_then(|r| r.replaces.as_ref()).and_then(|id| actions.iter().find(|a| a.id == *id && a.is_merge())).map(|a| (a.id.clone(), a.sha.clone().unwrap_or_default()));
    }
    inbox
}

/// The title of an open task (MUTHUR's own or other open work), None when the refresh did not see it open.
fn open_task_title(ib: &Inbox, project: &str, id: &str) -> Option<String> {
    ib.tasks
        .iter()
        .find(|t| t.project == project && t.id == id)
        .map(|t| t.title.clone())
        .or_else(|| ib.other.iter().flat_map(|(_, l)| l).find(|t| t.project == project && t.id == id).map(|t| t.title.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inbox::testkit::*;
    use serde_json::json;

    #[test]
    fn options_parsing() {
        let v = json!([{"key": "A", "label": "one"}, {"key": " b ", "label": ""}, {"label": "no key"}, {"key": "a", "label": "dup"}, {"key": 3, "label": "num"}, 7]);
        assert_eq!(parse_options(&v), vec![("A".into(), "one".into()), ("b".into(), "b".into()), ("3".into(), "num".into())]);
        assert!(parse_options(&json!("not json")).is_empty());
        assert!(parse_options(&Value::Null).is_empty());
        assert!(parse_options(&json!({"key": "A"})).is_empty());
    }

    #[test]
    fn a_question_shows_what_was_asked() {
        let it = q_item();
        assert_eq!((it.reference.as_str(), it.kind, it.recommended.as_deref(), it.options.len()), ("r1", Kind::Question, Some("B"), 2));
        assert_eq!((it.task.as_deref(), it.group), (Some("web-1"), Some(("web-1".into(), "Page".into()))));
        let ap = approval(json!({"title": "OK?", "context": "full text\nmore", "action": "post: X-1", "digest": "d1"}));
        assert_eq!((ap.kind, ap.context.as_str(), ap.options.len(), ap.recommended), (Kind::Approval, "full text\nmore\naction: post: X-1\ndigest: d1", 0, None));
    }

    /// The store alone says what is asked: a project whose tasks cannot be read hides no question.
    #[test]
    fn the_inbox_lists_the_questions_that_wait() {
        let waits = |id: &str, project: &str| crate::ledger::Request { project: project.into(), ..q_request(id, json!({"title": "Q?"})) };
        let answered = crate::ledger::Request { phase: crate::ledger::Phase::Open, ..waits("r3", "web") };
        let ib = build(&data(), &[waits("r1", "web"), waits("r2", "bad"), answered], &ctx().cfg);
        assert_eq!(ib.items.iter().filter(|i| i.pr.is_none()).map(|i| i.reference.as_str()).collect::<Vec<_>>(), ["r1", "r2"]);
    }

    #[test]
    fn build_inbox_from_task_and_durable_approval_references() {
        let request = crate::ledger::Request {
            kind: "approval".into(),
            reference: "o/muthur#8".into(),
            project: "o/muthur".into(),
            binding: json!({"operation":"merge","requested":true}),
            phase: crate::ledger::Phase::Awaiting,
            ..Default::default()
        };
        let ib = build(&data(), &[request], &ctx().cfg);
        let refs: Vec<_> = ib.items.iter().filter_map(|i| i.pr.as_deref()).collect();
        assert_eq!(refs, ["o/r#1", "o/r#2", "o/r#3", "o/muthur#8"]);
        assert!(ib.items.iter().all(|i| i.head_sha.is_empty()));
        assert!(ib.observed.complete.iter().all(|(p, _)| p != "bad"));
    }

    #[test]
    fn a_review_that_takes_the_place_of_an_approval_names_it() {
        let merge = |id: &str| crate::ledger::Request { id: id.into(), kind: "approval".into(), reference: "o/muthur#213".into(), project: "o/muthur".into(), ..Default::default() };
        let old =
            crate::ledger::Request { binding: json!({"operation": "merge", "approved": true}), phase: crate::ledger::Phase::Done, sha: Some("b80e951".repeat(6)[..40].to_string()), ..merge("r97") };
        let again = crate::ledger::Request {
            binding: json!({"operation": "merge", "approved": false, "requested": true}),
            phase: crate::ledger::Phase::Awaiting,
            replaces: Some("r97".into()),
            ..merge("r98")
        };
        let ib = build(&data(), &[old, again], &ctx().cfg);
        let it = ib.items.iter().find(|i| i.pr.as_deref() == Some("o/muthur#213")).expect("the PR is up for approval again");
        assert_eq!(it.replaces.as_ref().map(|(id, sha)| (id.as_str(), &sha[..7])), Some(("r97", "b80e951")));
        assert!(ib.items.iter().filter(|i| i.pr.as_deref() != Some("o/muthur#213")).all(|i| i.replaces.is_none()));
    }

    #[test]
    fn build_observes_only_positive_closure() {
        let mut d = data();
        d["projects"]["web"]["closed_since"] = json!([
        {"id":"web-9","status":"closed","closed_at":"2026-12-17T10:00:00Z"},
        {"id":"web-8","status":"open","closed_at":"2026-12-16T10:00:00Z"}]);
        let ib = build(&d, &[], &ctx().cfg);
        assert_eq!(ib.observed.closed_tasks, vec![("web".to_string(), "web-9".to_string(), "2026-12-17T10:00:00Z".to_string())]);
    }
}
