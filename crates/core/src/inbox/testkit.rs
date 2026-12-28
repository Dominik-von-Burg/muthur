//! Test fixtures shared by the inbox tests: a fake `Runner` that records its calls, a context, and sample items.
use super::build::pr_item_in;
use super::*;
use crate::cmd;
use crate::done::DoneItem;
use crate::task_system::Update;
use jiff::tz::TimeZone;
use jiff::Timestamp;
use std::cell::RefCell;

pub(super) const SHA: &str = "55c7ebb0c1d2e3f4a5b6c7d8e9f0a1b2c3d4e5f6";

/// What was asked of the task system, about a task of `web`.
#[derive(Debug, PartialEq)]
pub(super) enum Call {
    Show(String),
    Write(String, Write),
}

/// The task for `Show`; what it says to a `Write` counts only when it is an error.
pub(super) type Reply = Box<dyn Fn(&Call) -> Result<Option<Task>, String>>;

pub(super) struct Fake {
    pub(super) calls: RefCell<Vec<Call>>,
    pub(super) requests: RefCell<Vec<String>>,
    reply: Reply,
}

impl Runner for Fake {
    fn show(&self, db: &TaskDb, id: &str) -> Result<Option<Task>, String> {
        self.call(db, Call::Show(id.into()))
    }
    fn write(&self, db: &TaskDb, id: &str, w: &Write) -> Result<(), String> {
        self.call(db, Call::Write(id.into(), w.clone())).map(|_| ())
    }
    fn record(&self, ctx: &Ctx, kind: &str, reference: &str, project: &str, task: Option<&str>, response: &str, sha: Option<&str>) -> Result<crate::ledger::Request, String> {
        assert!(test_home(ctx), "tests never write a real state dir");
        let mut l = self.requests.borrow_mut();
        l.push(format!("{kind} | {reference} | {project} | {} | {response} | {}", task.unwrap_or("-"), sha.unwrap_or("-")));
        Ok(crate::ledger::Request { id: format!("r{}", l.len()), ..Default::default() })
    }
}

impl Fake {
    fn call(&self, db: &TaskDb, c: Call) -> Result<Option<Task>, String> {
        assert_eq!(db.ws, "C:/w/web");
        let said = (self.reply)(&c);
        self.calls.borrow_mut().push(c);
        said
    }
}

/// `id` gets this note.
pub(super) fn noted(id: &str, note: &str) -> Call {
    Call::Write(id.into(), Write::Update(Update { note: Some(note.into()), ..Default::default() }))
}

pub(super) fn fake(reply: impl Fn(&Call) -> Result<Option<Task>, String> + 'static) -> Fake {
    Fake { calls: RefCell::new(vec![]), requests: RefCell::new(vec![]), reply: Box::new(reply) }
}

pub(super) fn ctx() -> Ctx {
    Ctx {
        home: ".".into(),
        cfg: json!({"projects": [{"id": "web", "workspace": "C:/w/web"}], "merge_methods": {"o/muthur": "merge"}}),
        local: TimeZone::UTC,
        now: "2026-12-16T10:00:00Z".parse::<Timestamp>().unwrap(),
        by: crate::ledger::By::App,
    }
}

/// A question about `web-1` that waits.
pub(super) fn q_request(id: &str, subject: Value) -> Request {
    Request {
        id: id.into(),
        kind: "decision".into(),
        project: "web".into(),
        reference: "web-1".into(),
        task: Some("web-1".into()),
        subject,
        phase: crate::ledger::Phase::Awaiting,
        asked_at: "2026-12-16T09:00:00Z".into(),
        ..Default::default()
    }
}

pub(super) fn q_item() -> Item {
    question_item(&q_request("r1", json!({"title": "T", "context": "ctx", "task_title": "Page", "options": [{"key": "A", "label": "one"}, {"key": "B", "label": "two"}], "recommended": "B"})))
}

/// A question with options but nothing recommended.
pub(super) fn plain_q() -> Item {
    question_item(&q_request("r1", json!({"title": "T", "options": [{"key": "A", "label": "one"}]})))
}

pub(super) fn approval(subject: Value) -> Item {
    question_item(&Request { kind: "approval".into(), ..q_request("r1", subject) })
}

pub(super) fn data() -> Value {
    json!({"projects": {
        "web": {
            "review_ready": [
                {"id": "web-1", "title": "T1", "pr": "o/r#1"},
                {"id": "web-2", "title": "T2", "pr": "o/r#2", "approval": format!("o/r#2 {SHA} 2026-12-16T10:00:00-06:00")},
                {"id": "web-3", "title": "T3", "pr": "o/r#3"},
                {"id": "web-4", "title": "T4", "pr": null},
                {"id": "web-5", "title": "T5", "pr": "o/r#1"}]},
        "bad": {"error": "boom"}}})
}

pub(super) fn pr_it(task: Option<&str>) -> Item {
    pr_item_in("web", task, None, "o/r#7", "T", "u", SHA, "")
}

fn test_home(ctx: &Ctx) -> bool {
    ctx.home.to_str() == Some(".") || ctx.home.starts_with(std::env::temp_dir())
}

/// The task system for PR responses.
pub(super) fn pr_runner() -> Fake {
    fake(|_| Ok(Some(Task { id: "web-1".into(), ..Default::default() })))
}

pub(super) fn opts(a: &[&str]) -> Result<cmd::Request, String> {
    cmd::parse(a)
}

pub(super) fn other() -> Vec<(String, Vec<OtherTask>)> {
    vec![("web".into(), vec![OtherTask { id: "web-7".into(), project: "web".into(), title: "Old idea".into(), status: "open".into(), public: None }])]
}

pub(super) fn done_items() -> Vec<DoneItem> {
    vec![DoneItem { id: "web-7".into(), project: "web".into(), title: "T".into(), message: "m".into(), closed_at: "2026-12-15T10:00:00Z".into(), key: "web/web-7@2026-12-15T10:00:00Z".into() }]
}
