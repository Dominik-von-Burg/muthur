//! What its task system says about a task: MUTHUR's or not, its state, its PR; and its worker.
use serde_json::{json, Value};

use crate::queue::Own;
use crate::task_system::Task;

/// The label of a task whose pull request waits for the user.
pub const REVIEW_READY: &str = "review-ready";

/// The record of a decision, which some task systems keep beside the tasks: nothing to work on or to deliver.
pub fn is_decision(i: &Task) -> bool {
    i.kind == "decision"
}

/// MUTHUR's task: one of its `own`, or a child (at any depth) of one that is (subtasks a worker made, occurrences of a duty).
/// One that somebody else has is not, unless MUTHUR took it before.
pub fn is_mu(i: &Task, issues: &[Task], own: &Own) -> bool {
    let mut cur = i;
    for _ in 0..10 {
        if own.contains(&cur.id) {
            return true;
        }
        if cur.is_others() {
            return false;
        }
        match cur.parent.as_ref().and_then(|p| issues.iter().find(|x| x.id == *p)) {
            Some(parent) => cur = parent,
            None => return false,
        }
    }
    false
}

/// Where a task stands. Only its task system says so; what a worker does, a question to the user, a pull request and the
/// place in the queue are facts about the task beside this (`tasks::MuTask`), and none of them changes it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum TaskState {
    #[default]
    #[serde(rename = "open")]
    Open,
    #[serde(rename = "in progress")]
    InProgress,
    #[serde(rename = "waiting")]
    Waiting,
    #[serde(rename = "done")]
    Done,
}

impl TaskState {
    /// From the status its task system stores.
    pub fn of(status: &str) -> Self {
        match status {
            "in_progress" => Self::InProgress,
            "blocked" | "deferred" => Self::Waiting,
            "closed" => Self::Done,
            _ => Self::Open,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Open => "Open",
            Self::InProgress => "In progress",
            Self::Waiting => "Waiting",
            Self::Done => "Done",
        }
    }
}

/// Taken by MUTHUR, and work on it has not started, or it was put back (#37).
pub fn is_queued(i: &Task, own: &Own) -> bool {
    i.status == "open" && own.contains(&i.id)
}

/// Its pull request is up for review.
pub fn pr_ready(i: &Task) -> bool {
    i.has(REVIEW_READY)
}

/// Put each MUTHUR task's worker (`agents::worker_states`) into the `mu status` data: starting | busy | waiting (at a
/// permission prompt) | idle | parked, or what is wrong: `conflict` (another session than the task names, or it runs although it
/// ended), `lost` (in progress, nobody works on it and nothing recorded keeps it), `unknown` (the sessions could not be listed).
pub fn join_workers(data: &mut Value, workers: &std::collections::HashMap<(String, String), String>) {
    for (pid, p) in data["projects"].as_object_mut().into_iter().flatten() {
        let of = |id: &str| workers.get(&(pid.clone(), id.to_string()));
        for t in p["closed_since"].as_array_mut().into_iter().flatten() {
            if let Some(w) = t["id"].as_str().and_then(of) {
                t["worker"] = json!(w);
                t["close_reason"] = json!(format!("Its worker is still there ({w}). {}", t["close_reason"].as_str().unwrap_or("")));
            }
        }
        for t in p["mu_tasks"].as_array_mut().into_iter().flatten() {
            let id = t["id"].as_str().unwrap_or("");
            let bound = t["exec_thread"].as_str().and_then(crate::agent_cli::split_ref).map(|(_, id)| id);
            let needs_worker = t["state"] == json!(TaskState::InProgress) && crate::tasks::may_go_on(crate::tasks::waits_of(t).as_ref());
            let worker = match of(id) {
                _ if bound.zip(of(&format!("@{id}"))).is_some_and(|(b, live)| !live.starts_with(b)) => Some("conflict"),
                Some(w) => Some(w.as_str()),
                None if needs_worker => Some(if workers.contains_key(&(String::new(), String::new())) { "unknown" } else { "lost" }),
                None => None,
            };
            t["worker"] = json!(worker);
        }
    }
}

/// A note that MUTHUR wrote about a question or a deliverable: it does not say how the work stands, and a pull request in it is
/// not the task's own.
fn aside(line: &str) -> bool {
    line.contains(ASKED) || crate::done::unstamp(line).starts_with(crate::deliverable::NOTE)
}

/// The task's last note that says how the work stands.
pub fn last_line(i: &Task) -> Value {
    let line = i.notes.lines().map(str::trim).rfind(|l| !l.is_empty() && !aside(l));
    line.map_or(Value::Null, |l| json!(l.chars().take(200).collect::<String>()))
}

/// `owner/repo#n` (MUTHUR's name, see `pr`) for a PR address on any code host or an `owner/repo#n` token.
fn pr_ref(tok: &str) -> Option<String> {
    let t = tok.trim_matches(|c: char| !(c.is_alphanumeric() || c == '/' || c == '#' || c == '_' || c == '-' || c == '.'));
    if t.contains("://") {
        return crate::pr::in_url(t);
    }
    let (named, n) = t.split_once('#')?;
    (crate::pr::valid_repo(named) && !n.is_empty() && n.chars().all(|c| c.is_ascii_digit())).then(|| format!("{named}#{n}"))
}

/// How the note of a question and its answer goes on after its time; the request ID follows (`inbox::respond`).
pub const ASKED: &str = "asked the user (";

/// The PR a task points at: metadata `pr`, else the last `owner/repo#n` or PR address in its notes. One that a question to
/// the user, their answer or a deliverable names is not the task's own.
pub fn find_pr(i: &Task) -> Value {
    // a task that is an issue may name itself in its notes, in the same form
    let itself = |spec: &String| i.source.as_ref().is_some_and(|s| spec.split_once('#').is_some_and(|(repo, n)| s.url.to_lowercase().ends_with(&format!("/{}/issues/{n}", repo.to_lowercase()))));
    let found = i.meta("pr").and_then(pr_ref).or_else(|| i.notes.lines().filter(|l| !aside(l)).flat_map(str::split_whitespace).filter_map(pr_ref).filter(|s| !itself(s)).next_back());
    found.map_or(Value::Null, |p| json!(p))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::task_system::task;

    #[test]
    fn the_last_note_is_no_answer_of_the_user() {
        let last = |notes: &str| last_line(&task(&json!({"notes": notes})));
        let asked = format!("2026-12-26 10:00 {ASKED}r12): \"Which?\" -> User: A");
        assert_eq!(last(&format!("built\nwaits for the board\n{asked}\n")), "waits for the board");
        assert_eq!(last(&asked), Value::Null);
        assert_eq!(last("merged, all checks passed\n2026-12-26 10:00 deliverable: Report - C:/w/report.md"), "merged, all checks passed");
    }

    #[test]
    fn finds_pr_refs() {
        let t = |notes: &str| find_pr(&task(&json!({"notes": notes, "metadata": {}})));
        assert_eq!(t("opened (example/web-dashboard#68), checks green"), "example/web-dashboard#68");
        assert_eq!(t("a o/r#1 then https://github.com/o/r2/pull/7."), "o/r2#7");
        assert_eq!(t("task x#1 and a/b/c#2 and foo#3"), Value::Null);
        assert_eq!(find_pr(&task(&json!({"notes": "o/r#1", "metadata": {"pr": "o/r#9"}}))), "o/r#9");
        assert_eq!(t("PR o/r#1\n2026-12-16 10:00 asked the user (r3): \"Wait for o/r#2?\" -> User: no, for o/r#4"), "o/r#1");
        assert_eq!(t("PR o/r#1\n2026-12-16 10:00 deliverable: What it replaces - https://github.com/o/r/pull/2"), "o/r#1");
    }

    #[test]
    fn the_list_says_which_tasks_are_mu() {
        let issues = vec![
            json!({"id": "p-1", "status": "open"}),
            json!({"id": "p-1.1", "status": "open", "parent": "p-1"}),
            json!({"id": "p-1.1.1", "status": "open", "parent": "p-1.1"}),
            json!({"id": "p-1.2", "parent": "p-1", "assignee": {"Other": "bob"}}),
            json!({"id": "p-1.2.1", "parent": "p-1.2"}),
            json!({"id": "p-2", "assignee": {"Other": "bob"}}),
            // what another MUTHUR on the same task list writes
            json!({"id": "p-3", "status": "in_progress", "metadata": {"exec_thread": "claude:abc"}, "notes": "2026-12-16 09:49 exec started: claude:abc"}),
            json!({"id": "p-4", "status": "open", "labels": ["duty"]}),
            json!({"id": "p-4.1", "status": "open", "labels": ["recurring"], "parent": "p-4"}),
            json!({"id": "p-5", "assignee": "User"}),
        ]
        .iter()
        .map(task)
        .collect::<Vec<_>>();
        let mu: Vec<&str> = issues.iter().filter(|i| is_mu(i, &issues, &["p-1", "p-2"].map(String::from).into())).map(|i| i.id.as_str()).collect();
        assert_eq!(mu, ["p-1", "p-1.1", "p-1.1.1", "p-2"], "one that MUTHUR took and somebody else has now stays in sight");
        assert!(is_decision(&task(&json!({"kind": "decision"}))) && !is_decision(&task(&json!({"labels": []}))));
    }

    #[test]
    fn the_task_system_alone_decides_the_state() {
        for (status, want) in [("open", "open"), ("in_progress", "in progress"), ("blocked", "waiting"), ("deferred", "waiting"), ("closed", "done")] {
            assert_eq!(json!(TaskState::of(status)), want);
        }
    }

    #[test]
    fn a_task_of_mu_is_queued_while_it_is_open() {
        let queued = |id: &str, status: &str| is_queued(&task(&json!({"id": id, "status": status, "metadata": {"exec_thread": "claude:old"}})), &["t-1".to_string()].into());
        assert!(queued("t-1", "open"), "#37: put back in the queue, with the session of its earlier run");
        assert!(!queued("t-2", "open") && !queued("t-1", "in_progress"));
    }

    #[test]
    fn a_worker_is_a_fact_beside_the_state() {
        let row = |id: &str, more: Value| {
            let mut t = json!({"id": id, "state": "in progress", "exec_thread": "claude:A"});
            t.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            t
        };
        let mut d = json!({"projects": {"p": {"closed_since": [{"id": "9"}], "mu_tasks": [row("1", json!({})), row("2", json!({"waits": {"on": "question"}})), row("3", json!({"waits": {"on": "day", "until": "9999-01-01", "for": "x"}})),
            row("4", json!({"state": "open"})), row("5", json!({})), row("6", json!({"waits": {"on": "question"}}))]}}});
        let key = |id: &str| ("p".to_string(), id.to_string());
        let mut workers = std::collections::HashMap::from([(key("5"), "busy".to_string()), (key("@5"), "A1".to_string()), (key("6"), "busy".to_string()), (key("9"), "idle".to_string())]);
        let of = |d: &Value| d["projects"]["p"]["mu_tasks"].as_array().unwrap().iter().map(|t| t["worker"].as_str().unwrap_or("-").to_string()).collect::<Vec<_>>();
        join_workers(&mut d, &workers);
        assert_eq!(of(&d), ["lost", "-", "-", "-", "busy", "busy"], "nobody has to work on a task that waits for something");
        assert!(d["projects"]["p"]["mu_tasks"].as_array().unwrap().iter().all(|t| t["state"] == if t["id"] == "4" { "open" } else { "in progress" }), "no worker and no question changes the state");
        assert!(d["projects"]["p"]["closed_since"][0]["close_reason"].as_str().unwrap().contains("still there (idle)"));
        workers.insert((String::new(), String::new()), "unknown".into());
        workers.insert(key("@5"), "B".into());
        join_workers(&mut d, &workers);
        assert_eq!(of(&d), ["unknown", "-", "-", "-", "conflict", "busy"], "not listed is not the same as gone");
    }
}
