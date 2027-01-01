//! `mu task`: record a MUTHUR task, and the queue it waits in: Ready tasks start by themselves in order,
//! the ones On hold do not (`queue` has the order, `starts` starts them).
use crate::agents::{self, StartArgs};
use crate::call::Call;
use crate::cmd;
use crate::exec;
use crate::inbox::{Real, Runner};
use crate::queue;
use crate::refuse;
use crate::status::{self, Ctx};
use crate::task_system::{NewTask, Write};
use serde_json::{json, Value};

pub const REMOVE_REASON: &str = "Removed from the queue by the user.";
const MAX_TITLE: usize = 300;

fn new_task<'a>(title: &'a str, description: Option<&'a str>, acceptance: Option<&'a str>, parent: Option<&'a str>, model: Option<&str>, effort: Option<&str>) -> NewTask<'a> {
    let mut metadata = model.map_or(json!({}), |m| json!({"model": m}));
    if let Some(effort) = effort {
        metadata["effort"] = json!(effort);
    }
    NewTask { title, description, acceptance, parent, inherit_labels: true, metadata, ..Default::default() }
}

fn clean(v: Option<&str>) -> Option<&str> {
    v.map(str::trim).filter(|s| !s.is_empty())
}

/// A model name that the agent CLI of the workers accepts.
pub fn check_model<'a>(ctx: &Ctx, m: &'a str) -> Result<&'a str, String> {
    let m = m.trim();
    crate::agent_cli::check_model(crate::provider::chosen_agent(&ctx.cfg)?, m).map(|()| m).map_err(refuse)
}

/// Create the task. Returns {project, id}. `model`: the worker model MUTHUR chose for it (task metadata `model`).
#[allow(clippy::too_many_arguments)]
pub fn add_with(
    r: &dyn Runner,
    ctx: &Ctx,
    project: &str,
    title: &str,
    description: Option<&str>,
    acceptance: Option<&str>,
    parent: Option<&str>,
    model: Option<&str>,
    effort: Option<&str>,
) -> Result<Value, String> {
    let model = clean(model).map(|m| check_model(ctx, m)).transpose()?;
    let effort = effort.map(str::trim);
    if let Some(effort) = effort {
        if model.is_none() {
            return Err(refuse("--effort needs --model"));
        }
        crate::agent_cli::check_effort(crate::provider::chosen_agent(&ctx.cfg)?, effort).map_err(refuse)?;
    }
    let title = title.trim();
    if title.is_empty() {
        return Err(refuse("a task needs a title"));
    }
    if title.chars().count() > MAX_TITLE {
        return Err(refuse(format!("the title is longer than {MAX_TITLE} characters - put the detail in --description")));
    }
    let db = exec::tasks(ctx, project)?;
    let new = new_task(title, clean(description), clean(acceptance), clean(parent), model, effort);
    r.may_create(&db, &new)?;
    let create = || {
        let id = r.create(&db, &new)?;
        if r.persistent() {
            queue::take(&ctx.home, project, &id)?;
            let made = r.show(&db, &id)?;
            if !made.is_some_and(|t| t.id == id) {
                return Err(format!("Creation of {id} could not be verified. Inspect the task before retrying."));
            }
        }
        Ok(json!({"project": project, "id": id}))
    };
    if !r.persistent() {
        return create();
    }
    let draft = crate::ledger::Request {
        kind: "queue".into(),
        reference: title.into(),
        project: project.into(),
        response: title.into(),
        subject: json!({"title":title,"arguments":db.create_record(&new)}),
        ..Default::default()
    };
    crate::action::submit(ctx, draft, true, create)
}

/// Give a task just created its place in the queue. If this never happens, the task is on hold.
fn line_up(ctx: &Ctx, project: &str, out: &mut Value, hold: bool) -> Result<(), String> {
    if !hold {
        queue::append(&ctx.home, project, out["id"].as_str().unwrap_or(""))?;
        crate::starts::kick(&ctx.home, false);
    }
    out["queue"] = json!(if hold { "on hold" } else { "ready" });
    Ok(())
}

/// Start a worker for an existing (for example queued) task: the same checks as `mu agent start`
/// (shutdown, closed task, live worker, trust). With no free worker slot the start waits (`starts`). Uses the real agent CLI.
pub fn start_worker(ctx: &Ctx, project: &str, id: &str, note: Option<&str>) -> Result<Value, String> {
    agents::start_with(&agents::Agents::in_use(&ctx.home, &ctx.cfg), ctx, &StartArgs { project, task: id, note, model: None, effort: None, replace: false, restart: false })
}

/// Close a queued task (`status::is_queued`) without doing it.
pub fn remove_with(r: &dyn Runner, ctx: &Ctx, project: &str, id: &str) -> Result<Value, String> {
    let db = exec::tasks(ctx, project)?;
    let t = r.show(&db, id)?.ok_or_else(|| refuse(format!("task {id} not found in {project} - check the id")))?;
    t.not_others()?;
    if !status::is_queued(&t, &queue::own(&ctx.home, project)?) {
        return Err(refuse(format!("{id} is not in the queue: work on it has started, it is closed, or MUTHUR never took it. Nothing was removed")));
    }
    let remove = || {
        r.write(&db, id, &Write::Close(REMOVE_REASON.into()))?;
        if r.persistent() && !r.show(&db, id)?.is_some_and(|t| t.closed()) {
            return Err("Closure not confirmed".into());
        }
        Ok(json!({"project": project, "id": id, "result": "removed"}))
    };
    if !r.persistent() {
        return remove();
    }
    let draft =
        crate::ledger::Request { kind: "remove".into(), reference: id.into(), task: Some(id.into()), project: project.into(), response: REMOVE_REASON.into(), subject: t.record, ..Default::default() };
    let out = crate::action::submit(ctx, draft, true, remove)?;
    queue::forget(&ctx.home, project, id)?;
    Ok(out)
}

pub fn task_remove(ctx: &Ctx, project: &str, id: &str) -> Result<Value, String> {
    remove_with(&Real, ctx, project, id)
}

pub fn add(c: &cmd::TaskAdd, call: &Call) -> Result<Value, String> {
    let ctx = status::load()?;
    let (Some(project), Some(title)) = (c.project.as_deref(), c.title.as_deref()) else {
        return Err(refuse("usage: mu task add <project> --title T [--description D] [--acceptance A] [--parent ID] [--model M] [--hold | --start]"));
    };
    if c.start && c.hold {
        return Err(refuse("usage: --hold and --start exclude each other - see mu task add --help"));
    }
    let mut out = add_with(&Real, &ctx, project, title, c.description.as_deref(), c.acceptance.as_deref(), c.parent.as_deref(), c.model.as_deref(), c.effort.as_deref())?;
    if !c.start {
        line_up(&ctx, project, &mut out, c.hold)?;
        return Ok(out);
    }
    let id = out["id"].as_str().unwrap_or("").to_string();
    match start_worker(&ctx, project, &id, None) {
        Ok(v) => out["started"] = v,
        Err(e) => {
            // the task exists: say so, and that it is still to be started
            out["start_error"] = json!(e.trim_start_matches('\u{2}'));
            call.exit(1);
        }
    }
    Ok(out)
}

/// The project and task a command names, and the context.
fn named<'a>(project: &'a Option<String>, task: &'a Option<String>, usage: &str) -> Result<(Ctx, &'a str, &'a str), String> {
    let ctx = status::load()?;
    match (project.as_deref(), task.as_deref()) {
        (Some(p), Some(t)) => Ok((ctx, p, t)),
        _ => Err(refuse(format!("usage: mu task {usage}"))),
    }
}

pub fn remove(c: &cmd::TaskRemove) -> Result<Value, String> {
    let (ctx, project, id) = named(&c.project, &c.task, "remove <project> <task-id>")?;
    remove_with(&Real, &ctx, project, id)
}

pub fn hold(c: &cmd::TaskHold) -> Result<Value, String> {
    let (ctx, project, id) = named(&c.project, &c.task, "hold <project> <task-id>")?;
    exec::tasks(&ctx, project)?; // names an unknown project
    queue::hold(&ctx, project, id)
}

pub fn ready(c: &cmd::TaskReady) -> Result<Value, String> {
    let (ctx, project, id) = named(&c.project, &c.task, "ready <project> <task-id>")?;
    exec::tasks(&ctx, project)?;
    queue::make_ready(&ctx, project, id)
}

/// `mu task move`.
pub fn place(c: &cmd::TaskMove) -> Result<Value, String> {
    let (ctx, project, id) = named(&c.project, &c.task, "move <project> <task-id> --before OTHER-ID | --top | --bottom")?;
    exec::tasks(&ctx, project)?;
    match (c.before.as_deref(), c.top, c.bottom) {
        (Some(b), false, false) => queue::move_to(&ctx.home, project, id, Some(b)),
        (None, true, false) => queue::move_to_top(&ctx.home, project, id),
        (None, false, true) => queue::move_to(&ctx.home, project, id, None),
        _ => Err(refuse("usage: mu task move <project> <task-id> --before OTHER-ID | --top | --bottom")),
    }
}

pub fn wait(c: &cmd::TaskWait) -> Result<Value, String> {
    let ctx = status::load()?;
    let what = c.what.as_deref().map(str::trim).filter(|w| !w.is_empty());
    let (Some(project), Some(id), Some(until), Some(what)) = (c.project.as_deref(), c.task.as_deref(), c.until.as_deref(), what) else {
        return Err(refuse("usage: mu task wait <project> <task-id> --until YYYY-MM-DD --for \"what it waits for\""));
    };
    let task = exec::tasks(&ctx, project)?.show(id)?.filter(|t| !t.closed()).ok_or_else(|| refuse(format!("unknown or closed task {id} in {project}")))?;
    crate::tasks::wait(&ctx.home, project, &task.id, until, what)
}

/// `mu task pause` and `mu task resume`.
pub fn pause(on: bool) -> Result<Value, String> {
    queue::pause(&status::load()?.home, on)
}

pub fn list(fresh: bool) -> Result<Value, String> {
    let ctx = status::load()?;
    let readings = crate::snapshot::recent(&ctx, fresh);
    let mut out = queue::listing(&crate::snapshot::data_of(&ctx, &readings)?);
    out["read"] = readings.age(&ctx);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::task_system::{task, Task, TaskDb};
    use std::cell::RefCell;

    /// What was written, and the task there is.
    #[derive(Default)]
    struct Fake {
        made: RefCell<Vec<(String, Option<String>)>>,
        written: RefCell<Vec<(String, Write)>>,
        task: Option<Task>,
    }
    impl Runner for Fake {
        fn show(&self, _: &TaskDb, _: &str) -> Result<Option<Task>, String> {
            Ok(self.task.clone())
        }
        fn write(&self, _: &TaskDb, id: &str, w: &Write) -> Result<(), String> {
            self.written.borrow_mut().push((id.into(), w.clone()));
            Ok(())
        }
        fn create(&self, _: &TaskDb, t: &NewTask) -> Result<String, String> {
            self.made.borrow_mut().push((t.title.into(), t.description.map(String::from)));
            Ok("p-9".into())
        }
    }

    fn ctx() -> Ctx {
        Ctx { home: std::env::temp_dir(), cfg: json!({"projects": [{"id": "p", "workspace": "C:/w/p"}]}), local: jiff::tz::TimeZone::UTC, now: jiff::Timestamp::now(), by: Default::default() }
    }

    #[test]
    fn what_a_new_task_says() {
        let a = new_task("Do it", Some("why"), Some("done when"), Some("p-1"), None, None);
        assert_eq!((a.title, a.description, a.acceptance, a.parent, a.labels.len(), a.inherit_labels), ("Do it", Some("why"), Some("done when"), Some("p-1"), 0, true));
        assert_eq!(a.metadata, json!({}), "nothing on the task says that it is MUTHUR's");
        let b = new_task("T", None, None, None, Some("haiku"), Some("low"));
        assert_eq!(b.metadata, json!({"model": "haiku", "effort": "low"}));
        let check = |m| check_model(&ctx(), m);
        assert_eq!(check(" sonnet "), Ok("sonnet"));
        assert_eq!(check("claude-haiku-5-5"), Ok("claude-haiku-5-5"));
        assert_eq!(check("account/custom-model"), Ok("account/custom-model"));
        assert!(check("invalid model").is_err() && check("opus; rm").is_err() && check("--help").is_err());
    }

    #[test]
    fn add_returns_the_id_and_refuses_empty_titles() {
        let f = Fake::default();
        let v = add_with(&f, &ctx(), "p", "  Title ", Some("  "), None, None, None, None).unwrap();
        assert_eq!(v["id"], "p-9");
        assert_eq!(*f.made.borrow(), [("Title".to_string(), None)], "trimmed title, blank description left out");
        assert!(add_with(&f, &ctx(), "p", " ", None, None, None, None, None).is_err());
        assert!(add_with(&f, &ctx(), "nope", "T", None, None, None, None, None).is_err());
    }

    #[test]
    fn only_queued_tasks_can_be_removed() {
        let ctx = Ctx { home: std::env::temp_dir().join(format!("mu-remove-{}", std::process::id())), ..ctx() };
        ["p-1", "p-2", "p-3"].iter().for_each(|id| queue::take(&ctx.home, "p", id).unwrap());
        let queued = Fake { task: Some(task(&json!({"id": "p-1", "status": "open"}))), ..Default::default() };
        assert_eq!(remove_with(&queued, &ctx, "p", "p-1").unwrap()["result"], "removed");
        assert_eq!(*queued.written.borrow(), [("p-1".to_string(), Write::Close(REMOVE_REASON.into()))]);
        for t in [json!({"id": "p-2", "status": "in_progress"}), json!({"id": "p-3", "status": "open", "assignee": {"Other": "bob"}}), json!({"id": "p-4", "status": "open"})] {
            let f = Fake { task: Some(task(&t)), ..Default::default() };
            assert!(remove_with(&f, &ctx, "p", t["id"].as_str().unwrap()).is_err() && f.written.borrow().is_empty(), "{t}");
        }
        std::fs::remove_dir_all(&ctx.home).ok();
    }
}
