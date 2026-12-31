use crate::cmd;
use crate::exec::workspace;
use crate::status::{self, Ctx};
use crate::task_system::{NewTask, Task, TaskDb, Update, Write};
use crate::{queue, refuse};
use jiff::ToSpan;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::Arc;

/// A schedule can refer to any of the project's task systems.
fn tasks(ctx: &Ctx, project: &str) -> Result<TaskDb, String> {
    crate::exec::tasks(ctx, project)
}

/// One authorized execution. Task status, worker sessions and execution evidence are distinct.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Delivered,
    NoWorkNeeded,
    Skipped,
    Cancelled,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Run {
    pub id: String,
    pub project: String,
    pub task: String,
    pub date: String,
    pub title: String,
    pub started_at: String,
    pub outcome: Option<Outcome>,
    pub message: String,
    #[serde(default)]
    pub replaces: Option<String>,
    #[serde(default)]
    pub feedback: Option<String>,
    /// Set only after resetting the ordinary task status (or recording a skip).
    pub finished_at: Option<String>,
}

const FILE: &str = "recurring-runs.json";

pub fn runs(home: &Path) -> Result<Arc<Vec<Run>>, String> {
    crate::store::read(&status::state_dir(home).join(FILE), |s| match s {
        None => Ok(vec![]),
        Some(s) => {
            let all: Vec<Run> = serde_json::from_str(s).map_err(|e| format!("Recurring execution history is damaged: {e}"))?;
            let mut ids = std::collections::HashSet::new();
            let mut active = std::collections::HashSet::new();
            for r in &all {
                if r.id.is_empty()
                    || r.project.is_empty()
                    || r.task.is_empty()
                    || !ids.insert(&r.id)
                    || r.date.parse::<jiff::civil::Date>().is_err()
                    || r.finished_at.is_some() && r.outcome.is_none()
                    || r.finished_at.is_none() && !active.insert((&r.project, &r.task))
                {
                    return Err("Recurring execution history contains invalid or overlapping records; restore it before continuing".into());
                }
            }
            Ok(all)
        }
    })
}

fn save(home: &Path, runs: Vec<Run>) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(&runs).map_err(|e| e.to_string())?;
    crate::store::save(&status::state_dir(home).join(FILE), runs, &bytes)
}

pub fn active(home: &Path, project: &str, task: &str) -> Result<Option<Run>, String> {
    Ok(runs(home)?.iter().find(|r| r.project == project && r.task == task && r.finished_at.is_none()).cloned())
}

pub fn latest(home: &Path, project: &str, task: &str) -> Result<Option<Run>, String> {
    Ok(runs(home)?.iter().rev().find(|r| r.project == project && r.task == task).cloned())
}

/// The run that `r` belongs to: the one of its task that was in progress when it was made; for one made between two runs
/// the next. A run that was sent back lives on in the one that replaces it. Times count in whole seconds, as requests have them.
pub(crate) fn run_of<'a>(runs: &'a [Run], r: &crate::ledger::Request) -> Option<&'a Run> {
    let secs = |t: &str| t.parse::<jiff::Timestamp>().ok().map(|t| t.as_second());
    let (task, made) = (r.task.as_deref()?, secs(r.made_at())?);
    let of_task: Vec<&Run> = runs.iter().filter(|run| run.project == r.project && run.task == task).collect();
    let until = |run: &Run| run.finished_at.as_deref().is_none_or(|t| secs(t).is_some_and(|t| t >= made));
    let during = |run: &Run| until(run) && secs(&run.started_at).is_some_and(|t| t <= made);
    let mut run = *of_task.iter().rfind(|run| during(run)).or_else(|| of_task.iter().find(|run| until(run)))?;
    // a replacement is always recorded after the run it replaces
    for next in &of_task {
        if next.replaces.as_ref() == Some(&run.id) {
            run = next;
        }
    }
    Some(run)
}

pub fn is_scheduled(t: &Task) -> bool {
    t.meta("schedule").is_some_and(|s| !s.is_empty()) && !t.has("recurring")
}

/// Refused, with the command that adopts it, unless the task is MUTHUR's.
pub(crate) fn adopted(ctx: &Ctx, db: &TaskDb, project: &str, t: &Task) -> Result<(), String> {
    let id = &t.id;
    if status::is_mu(t, &db.list_for(id)?, &queue::own(&ctx.home, project)?) {
        return Ok(());
    }
    Err(refuse(format!("{id} is not MUTHUR's yet - when the user wants it done, take it over first: mu respond {project}/{id} --adopt")))
}

impl Run {
    pub fn reference(&self) -> String {
        format!("{}@{}", self.task, self.id)
    }
    fn new(ctx: &Ctx, project: &str, t: &Task, date: &str) -> Self {
        Self {
            id: crate::sessions::new_uuid(),
            project: project.into(),
            task: t.id.clone(),
            title: t.title.clone(),
            date: date.into(),
            started_at: ctx.now.to_string(),
            outcome: None,
            message: String::new(),
            replaces: None,
            feedback: None,
            finished_at: None,
        }
    }
    pub fn prompt(&self) -> String {
        let mut prompt = format!("Recurring execution {} due {}. The task stays open between executions. The outcome of this execution is delivered or no_work_needed.", self.id, self.date);
        if let Some(feedback) = &self.feedback {
            prompt.push_str(&format!(" User sent the previous result back: {feedback}"));
        }
        prompt
    }
}

fn projects<'a>(ctx: &'a Ctx, only: Option<&str>) -> Result<Vec<&'a Value>, String> {
    if let Some(p) = only {
        workspace(ctx, p)?;
    }
    Ok(ctx.cfg["projects"].as_array().into_iter().flatten().filter(|p| only.is_none_or(|o| p["id"] == o)).collect())
}

/// Each project's tasks, from all its providers, read at the same time.
fn project_tasks<'a>(cfg: &Value, projects: Vec<&'a Value>) -> Vec<(&'a Value, Result<Vec<Task>, String>)> {
    std::thread::scope(|s| {
        let all: Vec<_> = projects.into_iter().map(|p| (p, s.spawn(|| TaskDb::of(cfg, p)?.list()))).collect();
        all.into_iter().map(|(p, h)| (p, h.join().unwrap_or_else(|_| Err("internal error while reading this project".into())))).collect()
    })
}

fn add(ctx: &Ctx, c: &cmd::RecurringAdd) -> Result<Value, String> {
    let project = c.project.as_deref().ok_or_else(|| refuse("missing <project> - see mu recurring add --help"))?;
    let req = |k: &str, v: &Option<String>| v.clone().filter(|v| !v.trim().is_empty()).ok_or_else(|| refuse(format!("{k} is required - see mu recurring add --help")));
    let schedule = req("--schedule", &c.schedule)?;
    let schedule = schedule.as_str();
    let db = tasks(ctx, project)?;
    let sched = status::parse_schedule(schedule).map_err(|e| refuse(format!("{e} - use 'weekly <Day>[,<Day>...] [HH:MM] [IANA tz]', 'weekdays [HH:MM] [IANA tz]' or 'daily [HH:MM] [IANA tz]'")))?;
    let prep = c.prepare_from.as_deref();
    if prep.is_some_and(|p| status::day_index(p).is_none()) {
        return Err(refuse("--prepare-from must be a weekday such as Mon"));
    }
    if prep.is_some() && !sched.weekly {
        return Err(refuse("--prepare-from applies to weekly schedules only; daily/weekdays prep opens on the due day"));
    }
    let model = c.model.as_deref().map(|m| crate::task::check_model(ctx, m)).transpose()?;
    let _launch = status::lock_wait(&status::state_dir(&ctx.home), "worker-launch", 120)?;
    let _lock = status::lock_wait(&status::state_dir(&ctx.home), "recurring", 120)?;
    let mut meta = json!({"schedule": schedule});
    for (k, v) in [("prepare_from", prep), ("method", c.method.as_deref()), ("model", model)] {
        if let Some(v) = v {
            meta[k] = json!(v);
        }
    }
    let (id, title) = if let Some(id) = c.task.as_deref() {
        let t = db.exactly(id)?.filter(|t| t.status == "open").ok_or_else(|| refuse("Link an existing open task"))?;
        t.not_others()?;
        if !queue::own(&ctx.home, project)?.contains(id) {
            return Err(refuse("Adopt the task before scheduling it"));
        }
        if active(&ctx.home, project, id)?.is_some() {
            return Err(refuse("An execution is still active"));
        }
        if is_scheduled(&t) {
            return Err(refuse("This task already has a schedule"));
        }
        if crate::sessions::load(&ctx.home)?.iter().any(|s| s.project == project && s.task == id && !s.ended()) {
            return Err(refuse("Stop its existing worker before scheduling this task"));
        }
        meta["recurring_since"] = json!(ctx.now.to_string());
        if queue::asked(&ctx.home, project, id)?.is_some() {
            return Err(refuse("Cancel its pending worker start first"));
        }
        queue::forget(&ctx.home, project, id)?;
        let metadata = meta.as_object().unwrap().iter().map(|(k, v)| (k.clone(), v.as_str().unwrap().to_string())).collect();
        db.write(id, &Write::Update(Update { metadata, ..Default::default() }))?;
        (t.id, t.title)
    } else {
        // Compatibility convenience: create an ordinary task, never a duty/child.
        let title = req("--title", &c.title)?;
        let what = req("--what", &c.what)?;
        let id = db.create(&NewTask { title: &title, description: Some(&what), metadata: meta, ..Default::default() })?;
        queue::take(&ctx.home, project, &id)?;
        (id, title)
    };
    Ok(json!({"project": project, "id": id, "title": title, "schedule": schedule, "model": model}))
}

fn list(ctx: &Ctx, c: &cmd::RecurringList) -> Result<Value, String> {
    let (mut out, mut not_adopted, mut errors) = (vec![], vec![], vec![]);
    let until = ctx.now.checked_add((60 * 86400).seconds()).map_err(|e| e.to_string())?;
    for (p, read) in project_tasks(&ctx.cfg, projects(ctx, c.project.as_deref())?) {
        let read = read.and_then(|i| Ok((i, queue::own(&ctx.home, p["id"].as_str().unwrap_or(""))?)));
        let (issues, own) = match read {
            Ok(r) => r,
            Err(e) => {
                errors.push(json!({"project": p["id"], "error": e}));
                continue;
            }
        };
        for d in status::duties(&issues, &own) {
            let m = &d.metadata;
            let next = status::parse_schedule(m["schedule"].as_str().unwrap_or("")).and_then(|s| status::due_dates(&s, &ctx.now, &until, &ctx.local));
            let mut v = json!({"project": p["id"], "id": d.id, "title": d.title, "schedule": m["schedule"],
                "prepare_from": m["prepare_from"], "method": m["method"], "model": m["model"]});
            match next {
                Ok(n) => v["next_due"] = json!(n.first().map(status::fmt)),
                Err(e) => v["error"] = json!(e),
            }
            out.push(v);
        }
        for t in status::unadopted_duties(&issues, &own) {
            not_adopted.push(json!({"project": p["id"], "id": t.id, "title": t.title, "schedule": t.metadata["schedule"]}));
        }
    }
    Ok(json!({"duties": out, "not_adopted": not_adopted, "errors": errors}))
}

/// One duty that needs the user now (see `due`).
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct DueItem {
    pub project: String,
    pub duty_id: String,
    /// The duty's title.
    pub title: String,
    /// ISO datetime of the current or next open occurrence.
    pub due: String,
    /// The due time has passed.
    pub overdue: bool,
    /// Dates (YYYY-MM-DD) of earlier occurrences that were missed, oldest first.
    pub missed: Vec<String>,
    /// The ordinary task ID.
    pub issue_id: Option<String>,
    /// The ordinary task is in_progress.
    pub running: bool,
}

impl DueItem {
    pub fn to_json(&self) -> Value {
        json!({"project": self.project, "duty_id": self.duty_id, "title": self.title, "due": self.due, "overdue": self.overdue,
            "missed": self.missed, "issue_id": self.issue_id, "running": self.running})
    }
}

/// From one duty's occurrences: the one to act on (the first open or missing one with its prep window open, else the
/// latest missed one) and the other missed dates. None when nothing needs the user.
fn pick(occs: &[Value]) -> Option<(&Value, Vec<String>)> {
    let cand: Vec<&Value> = occs.iter().filter(|r| r.get("error").is_none() && r["state"] != "done" && r["prep_window_open"] == true).collect();
    let cur = cand.iter().find(|r| r["state"] == "running").or_else(|| cand.iter().find(|r| r["state"] != "missed")).or(cand.last()).copied()?;
    let missed = cand.iter().filter(|r| r["state"] == "missed" && !std::ptr::eq(**r, cur)).filter_map(|r| r["due"].as_str().and_then(|d| d.get(..10)).map(String::from)).collect();
    Some((cur, missed))
}

/// Occurrences of a duty from 14 days back to the end of the prep look-ahead (a week).
fn occs_of(ctx: &Ctx, project: &str, duty: &Task) -> Result<Vec<Value>, String> {
    let since = ctx.now.checked_sub((14 * 86400).seconds()).map_err(|e| e.to_string())?;
    let mut occs = status::occurrences(duty, &since, &ctx.now, 7, &ctx.local);
    overlay(&mut occs, &runs(&ctx.home)?, project, &duty.id);
    Ok(occs)
}

/// Due items of one project from its issues (pure).
fn due_items(ctx: &Ctx, project: &str, issues: &[Task], own: &queue::Own) -> Result<Vec<DueItem>, String> {
    let mut out = vec![];
    for d in status::duties(issues, own) {
        let occs = occs_of(ctx, project, d)?;
        let Some((cur, missed)) = pick(&occs) else { continue };
        if active(&ctx.home, project, &d.id)?.is_some_and(|r| cur["due"].as_str().and_then(|x| x.get(..10)) != Some(r.date.as_str())) {
            continue;
        }
        let due = cur["due"].as_str().unwrap_or("").to_string();
        let overdue = status::parse_ts(&due, &ctx.local).is_ok_and(|t| t < ctx.now);
        let (issue_id, running) = (Some(d.id.clone()), d.status == "in_progress");
        out.push(DueItem { project: project.into(), duty_id: d.id.clone(), title: d.title.clone(), due, overdue, missed, issue_id, running });
    }
    Ok(out)
}

/// `due_items` for issues already read (mu status): no call to the task system.
pub fn due_in(home: &Path, now: &jiff::Timestamp, local: &jiff::tz::TimeZone, project: &str, issues: &[Task], own: &queue::Own) -> Result<Vec<DueItem>, String> {
    due_items(&Ctx { home: home.to_path_buf(), cfg: Value::Null, local: local.clone(), now: *now, by: Default::default() }, project, issues, own)
}

/// A duty's next occurrence after now that does not need the user yet: neither due (`due_in`) nor done. None when there is
/// none within three weeks (the next ones are already closed).
pub fn next_in(home: &Path, project: &str, now: &jiff::Timestamp, local: &jiff::tz::TimeZone, duty: &Task) -> Result<Option<String>, String> {
    let mut occs = status::occurrences(duty, now, now, 21, local);
    overlay(&mut occs, &runs(home)?, project, &duty.id);
    for o in occs {
        if let Some(e) = o["error"].as_str() {
            return Err(e.into());
        }
        if o["state"] != "done" && o["prep_window_open"] == false {
            return Ok(o["due"].as_str().map(String::from));
        }
    }
    Ok(None)
}

/// Duties that need the user now, one item per duty, in project order. A project whose tasks cannot be read is skipped;
/// when that leaves nothing to show, the first such error is returned.
pub fn due(ctx: &Ctx) -> Result<Vec<DueItem>, String> {
    Ok(due_with_errors(ctx)?.0)
}

fn due_with_errors(ctx: &Ctx) -> Result<(Vec<DueItem>, Vec<Value>), String> {
    let (mut out, mut errors) = (vec![], vec![]);
    for (p, read) in project_tasks(&ctx.cfg, projects(ctx, None)?) {
        let id = p["id"].as_str().unwrap_or("");
        match read.and_then(|i| due_items(ctx, id, &i, &queue::own(&ctx.home, id)?)) {
            Ok(mut v) => out.append(&mut v),
            Err(e) => errors.push(json!({"project": id, "error": e})),
        }
    }
    if out.is_empty() && !errors.is_empty() && errors.len() == projects(ctx, None)?.len() {
        return Err(errors[0]["error"].as_str().unwrap_or("").to_string());
    }
    Ok((out, errors))
}

/// Match executions by their explicit task and calendar date, never a title or result message.
pub fn overlay(occs: &mut [Value], runs: &[Run], project: &str, task: &str) {
    for o in occs {
        let date = o["due"].as_str().and_then(|d| d.get(..10)).unwrap_or("");
        if let Some(r) = runs.iter().rev().find(|r| r.project == project && r.task == task && r.date == date) {
            o["state"] = json!(if r.finished_at.is_some() { "done" } else { "running" });
            o["issue_id"] = json!(task);
            o["run_id"] = json!(r.id);
            o["outcome"] = json!(r.outcome);
            if r.finished_at.is_some() {
                o["prep_window_open"] = json!(false);
            }
        }
    }
}

fn selected(ctx: &Ctx, project: &str, task: &str, date: Option<&str>) -> Result<(Task, String, Vec<String>), String> {
    let db = tasks(ctx, project)?;
    let d = db.exactly(task)?.filter(|t| !t.closed() && is_scheduled(t)).ok_or_else(|| refuse("No open scheduled task"))?;
    d.not_others()?;
    adopted(ctx, &db, project, &d)?;
    let occs = occs_of(ctx, project, &d)?;
    let (o, missed) = match date {
        Some(day) => (occs.iter().find(|r| r["due"].as_str().and_then(|s| s.get(..10)) == Some(day)), vec![]),
        None => match pick(&occs) {
            Some((o, m)) => (Some(o), m),
            None => (None, vec![]),
        },
    };
    let o = o.filter(|o| o["prep_window_open"] == true && o["state"] != "done").ok_or_else(|| refuse("No authorized pending execution for that date"))?;
    let date = o["due"].as_str().and_then(|s| s.get(..10)).ok_or("Invalid date")?;
    Ok((d, date.into(), missed))
}

pub fn start_due(ctx: &Ctx, project: &str, duty_id: &str, due_date: Option<&str>) -> Result<Value, String> {
    let run = {
        let _lock = status::lock_wait(&status::state_dir(&ctx.home), "recurring", 120)?;
        let (t, date, _) = selected(ctx, project, duty_id, due_date)?;
        if let Some(r) = active(&ctx.home, project, duty_id)? {
            if r.date != date || r.outcome.is_some() {
                return Err(refuse("Another execution is unfinished"));
            }
            r
        } else {
            if t.status != "open" {
                return Err(refuse("The task must be open before starting another execution"));
            }
            let r = Run::new(ctx, project, &t, &date);
            let mut all = runs(&ctx.home)?.as_ref().clone();
            all.push(r.clone());
            save(&ctx.home, all)?;
            r
        }
    };
    let mut v = crate::task::start_worker(ctx, project, duty_id, None)?;
    v["run_id"] = json!(run.id);
    v["occurrence_id"] = json!(duty_id);
    Ok(v)
}

/// Bind desktop clicks to the exact occurrence and folded dates shown in the row.
/// A new day must never silently change what a stale Skip button closes.
pub(crate) fn apply_due(ctx: &Ctx, shown: &DueItem, start: bool) -> Result<Value, String> {
    let project = &shown.project;
    let duty = &shown.duty_id;
    let current = due_items(ctx, project, &tasks(ctx, project)?.list()?, &queue::own(&ctx.home, project)?)?;
    if !current.iter().any(|d| d.duty_id == *duty && d.due == shown.due && d.missed == shown.missed && d.issue_id == shown.issue_id && !d.running) {
        return Err(refuse("The duty changed. Refresh before acting."));
    }
    let day = shown.due.get(..10).ok_or("Missing occurrence date")?;
    let draft = crate::ledger::Request {
        kind: if start { "duty-start" } else { "duty-skip" }.into(),
        project: project.clone(),
        reference: format!("{duty}@{day}"),
        task: Some(duty.clone()),
        response: if start { "Start occurrence" } else { "Skip occurrence" }.into(),
        subject: shown.to_json(),
        ..Default::default()
    };
    crate::action::submit(ctx, draft, true, || {
        if start {
            // a refusal is certain: nothing was started. What the worker launch itself reports is on the occurrence's own start
            return start_due(ctx, project, duty, Some(day)).map_err(|e| if e.starts_with('\u{2}') { format!("SAFE_START:{e}") } else { e });
        }
        let mut result = skip_due(ctx, project, duty, Some(day), None)?;
        for date in &shown.missed {
            skip_due(ctx, project, duty, Some(date), None).map_err(|e| format!("Skipped {day}. Check remaining dates from {date}: {e}"))?;
        }
        result["also_skipped"] = json!(shown.missed);
        Ok(result)
    })
}

/// Skip records the user's decision without changing the task's status or creating a child.
pub fn skip_due(ctx: &Ctx, project: &str, duty_id: &str, due_date: Option<&str>, reason: Option<&str>) -> Result<Value, String> {
    let _lock = status::lock_wait(&status::state_dir(&ctx.home), "recurring", 120)?;
    let (t, date, folded) = selected(ctx, project, duty_id, due_date)?;
    if t.status != "open" || active(&ctx.home, project, duty_id)?.is_some() {
        return Err(refuse("An execution is active; finish it before skipping another date"));
    }
    let mut all = runs(&ctx.home)?.as_ref().clone();
    let mut id = String::new();
    for day in std::iter::once(&date).chain(&folded) {
        let mut r = Run::new(ctx, project, &t, day);
        r.outcome = Some(Outcome::Skipped);
        r.message = reason.unwrap_or("").into();
        r.finished_at = Some(ctx.now.to_string());
        if day == &date {
            id = r.id.clone();
        }
        all.push(r);
    }
    save(&ctx.home, all)?;
    Ok(json!({"project": project, "duty_id": duty_id, "run_id": id, "date": date, "also_skipped": folded, "result": "skipped"}))
}

/// A sent-back delivery authorizes a new attempt of exactly that execution's date, not a new scheduled occurrence.
pub fn rework(ctx: &Ctx, project: &str, reference: &str, feedback: &str) -> Result<Run, String> {
    let _lock = status::lock_wait(&status::state_dir(&ctx.home), "recurring", 120)?;
    let mut all = runs(&ctx.home)?.as_ref().clone();
    let old = all
        .iter()
        .find(|r| r.project == project && r.reference() == reference && r.outcome == Some(Outcome::Delivered) && r.finished_at.is_some())
        .ok_or_else(|| refuse("Unknown execution delivery"))?;
    if all.iter().any(|r| r.project == project && r.task == old.task && (r.finished_at.is_none() || r.replaces.as_deref() == Some(&old.id))) {
        return Err(refuse("Another execution is unfinished or this delivery was already sent back"));
    }
    let t = tasks(ctx, project)?.exactly(&old.task)?.filter(|t| t.status == "open").ok_or_else(|| refuse("The task is not open; it will not be reopened"))?;
    t.not_others()?;
    let mut next = Run::new(ctx, project, &t, &old.date);
    next.replaces = Some(old.id.clone());
    next.feedback = Some(feedback.into());
    all.push(next.clone());
    save(&ctx.home, all)?;
    Ok(next)
}

pub fn delivery_key(home: &Path, project: &str, task: &str, id: Option<&str>, scheduled: bool) -> Result<String, String> {
    if !scheduled && id.is_none() {
        return Ok(task.into());
    }
    let r = active(home, project, task)?.filter(|r| r.outcome.is_none() && id == Some(r.id.as_str())).ok_or_else(|| refuse("Use the current recurring execution ID with --run"))?;
    Ok(r.reference())
}

pub fn run_complete(c: &cmd::RecurringComplete) -> Result<Value, String> {
    let ctx = status::load()?;
    let (Some(project), Some(task), Some(id), Some(message)) = (c.project.as_deref(), c.task.as_deref(), c.run.as_deref(), c.message.as_deref()) else {
        return Err(refuse("usage: mu recurring complete <project> <task> --run ID --outcome delivered|no_work_needed --message TEXT"));
    };
    let outcome = match c.outcome.as_deref() {
        Some("delivered") => Outcome::Delivered,
        Some("no_work_needed") => Outcome::NoWorkNeeded,
        Some("cancelled") => Outcome::Cancelled,
        _ => return Err(refuse("--outcome must be delivered, no_work_needed or cancelled")),
    };
    if message.trim().is_empty() {
        return Err(refuse("--message is required"));
    }
    let _launch = status::lock_wait(&status::state_dir(&ctx.home), "worker-launch", 120)?;
    let _lock = status::lock_wait(&status::state_dir(&ctx.home), "recurring", 120)?;
    let mut all = runs(&ctx.home)?.as_ref().clone();
    let i = all.iter().position(|r| r.project == project && r.task == task && r.id == id).ok_or_else(|| refuse("Unknown execution"))?;
    let r = &all[i];
    if r.outcome.is_some_and(|o| o != outcome || r.message != message) {
        return Err(refuse("Execution already has a different outcome"));
    }
    if r.finished_at.is_some() {
        return Ok(json!({"run_id": id, "result": outcome}));
    }
    let db = tasks(&ctx, project)?;
    let t = db.exactly(task)?.ok_or("Task not found")?;
    if outcome == Outcome::Cancelled {
        // Cancellation is explicit, and only after the ordinary stop/cancel-start path made the worker inactive.
        let agents = crate::agents::Agents::in_use(&ctx.home, &ctx.cfg);
        let live = crate::agents::live_map(&agents)?;
        if crate::sessions::load(&ctx.home)?.iter().filter(|s| s.project == project && s.task == task).any(|s| !s.ended() || live.get(&s.session_id).is_some_and(|l| l.alive))
            || queue::asked(&ctx.home, project, task)?.is_some()
        {
            return Err(refuse("Stop the worker and cancel any queued start before cancelling this execution"));
        }
    } else if t.closed() {
        return Err(refuse("The task was closed externally; it will not be reopened"));
    }
    t.not_others()?;
    if outcome != Outcome::Cancelled && r.outcome.is_none() && t.status != "in_progress" {
        return Err(refuse("Execution is not in progress"));
    }
    if r.outcome.is_none() {
        if (!t.closed() && t.has(crate::status::REVIEW_READY))
            || crate::ledger::load(&ctx.home)?.iter().any(|q| {
                q.project == project && q.task.as_deref() == Some(task) && q.to_user() && matches!(q.phase, crate::ledger::Phase::Awaiting | crate::ledger::Phase::Open | crate::ledger::Phase::Sending)
            })
        {
            return Err(refuse("Resolve outstanding task questions and approvals before completing the execution"));
        }
    }
    // Durable decision before changing the task. A retry can finish resetting the same run, never change its outcome.
    all[i].outcome = Some(outcome);
    all[i].message = message.into();
    save(&ctx.home, all.clone())?;
    if !t.closed() {
        db.write(task, &Write::Update(Update { status: Some("open"), metadata: vec![("exec_thread".into(), String::new())], ..Default::default() }))?;
        if !db.exactly(task)?.is_some_and(|t| t.status == "open") {
            return Err("Could not verify task reset; retry the same completion".into());
        }
    }
    all[i].finished_at = Some(ctx.now.to_string());
    save(&ctx.home, all)?;
    Ok(json!({"project": project, "task": task, "run_id": id, "result": outcome}))
}

fn due_text(items: &[DueItem]) -> String {
    if items.is_empty() {
        return "Nothing due.".to_string();
    }
    let mut lines = vec![];
    for i in items {
        let (day, time) = (i.due.get(..10).unwrap_or(""), i.due.get(11..16).unwrap_or(""));
        let state = if i.running {
            "running"
        } else if i.issue_id.is_some() {
            "not started"
        } else {
            "not started"
        };
        let mut l = format!("{}/{} {}: due {day} {time}{}, {state}", i.project, i.duty_id, i.title, if i.overdue { " (overdue)" } else { "" });
        if !i.missed.is_empty() {
            l.push_str(&format!("; missed {}", i.missed.join(", ")));
        }
        lines.push(l);
    }
    lines.join("\n")
}

fn usage(what: &str) -> String {
    refuse(format!("usage: mu recurring {what} <project> <duty-id> [--date YYYY-MM-DD]"))
}

fn date_of(date: &Option<String>) -> Result<Option<&str>, String> {
    match date.as_deref() {
        Some(d) if d.len() != 10 || d.parse::<jiff::civil::Date>().is_err() => Err(refuse(format!("--date must be YYYY-MM-DD, got '{d}'"))),
        d => Ok(d),
    }
}

pub fn run_add(c: &cmd::RecurringAdd) -> Result<Value, String> {
    add(&status::load()?, c)
}

pub fn run_list(c: &cmd::RecurringList) -> Result<Value, String> {
    list(&status::load()?, c)
}

pub fn run_due(c: &cmd::RecurringDue) -> Result<Value, String> {
    let (items, errors) = due_with_errors(&status::load()?)?;
    Ok(if c.json { json!({"due": items.iter().map(DueItem::to_json).collect::<Vec<_>>(), "errors": errors}) } else { Value::String(due_text(&items)) })
}

pub fn run_start(c: &cmd::RecurringStart) -> Result<Value, String> {
    let ctx = status::load()?;
    let (Some(p), Some(d)) = (c.project.as_deref(), c.duty.as_deref()) else { return Err(usage("start")) };
    start_due(&ctx, p, d, date_of(&c.date)?)
}

pub fn run_skip(c: &cmd::RecurringSkip) -> Result<Value, String> {
    let ctx = status::load()?;
    let (Some(p), Some(d)) = (c.project.as_deref(), c.duty.as_deref()) else { return Err(usage("skip")) };
    skip_due(&ctx, p, d, date_of(&c.date)?, c.reason.as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn due_items(ctx: &Ctx, project: &str, issues: &[Value]) -> Result<Vec<DueItem>, String> {
        let issues: Vec<Task> = issues.iter().map(crate::task_system::task).collect();
        super::due_items(ctx, project, &issues, &issues.iter().map(|t| t.id.clone()).collect())
    }
    use jiff::tz::TimeZone;

    fn ctx(now: &str) -> Ctx {
        Ctx { home: std::env::temp_dir(), cfg: json!({"projects": []}), local: TimeZone::UTC, now: now.parse().unwrap(), by: Default::default() }
    }

    fn duty(sched: &str, prep: Option<&str>) -> Value {
        json!({"id": "x-1", "title": "Check", "status": "open", "labels": ["duty"], "created_at": "2026-01-01T00:00:00Z",
            "metadata": {"schedule": sched, "prepare_from": prep}})
    }

    /// `ctx` with a home of its own, where the executions of x-1 on `days` are over.
    fn done_on(name: &str, now: &str, days: &[&str]) -> Ctx {
        let c = Ctx { home: std::env::temp_dir().join(format!("mu-rec-{name}-{}", std::process::id())), ..ctx(now) };
        std::fs::remove_dir_all(&c.home).ok();
        std::fs::create_dir_all(status::state_dir(&c.home)).unwrap();
        let t = crate::task_system::task(&duty("daily 08:00", None));
        let over = |day: &&str| Run { outcome: Some(Outcome::Skipped), finished_at: Some(now.into()), ..Run::new(&c, "p", &t, day) };
        save(&c.home, days.iter().map(over).collect()).unwrap();
        c
    }

    #[test]
    fn daily_duty_folds_missed_days_into_one_item() {
        // Wed 2026-12-16 12:00: today's 08:00 is overdue and not started; Mon and Tue were missed, Sun and earlier done
        let c = done_on(
            "folds",
            "2026-12-16T12:00:00Z",
            &["2026-12-02", "2026-12-03", "2026-12-04", "2026-12-05", "2026-12-06", "2026-12-07", "2026-12-08", "2026-12-09", "2026-12-10", "2026-12-11", "2026-12-12", "2026-12-13"],
        );
        let items = due_items(&c, "p", &[duty("daily 08:00", None)]).unwrap();
        assert_eq!(items.len(), 1);
        let i = &items[0];
        assert_eq!((i.project.as_str(), i.duty_id.as_str(), i.title.as_str()), ("p", "x-1", "Check"));
        assert!(i.due.starts_with("2026-12-16T08:00") && i.overdue && !i.running && i.issue_id.as_deref() == Some("x-1"), "{i:?}");
        assert_eq!(i.missed, ["2026-12-14", "2026-12-15"]);
        assert_eq!(i.to_json()["issue_id"], "x-1");
        assert!(due_text(&items).contains("(overdue)") && due_text(&items).contains("missed 2026-12-14, 2026-12-15"));
    }

    #[test]
    fn running_is_flagged() {
        let mut d = duty("daily 08:00", None);
        d["status"] = json!("in_progress");
        let items = due_items(&ctx("2026-12-16T06:00:00Z"), "p", &[d]).unwrap();
        let i = &items[0];
        assert!(!i.overdue && i.running && i.issue_id.as_deref() == Some("x-1"), "{i:?}");
    }

    #[test]
    fn nothing_shows_when_done_or_window_closed() {
        let done = |days: &[&str]| done_on("nothing", "2026-12-16T12:00:00Z", days);
        // a daily duty created today, today's execution over: nothing to do
        let mut d = duty("daily 08:00", None);
        d["created_at"] = json!("2026-12-16T00:00:00Z");
        assert!(due_items(&done(&["2026-12-16"]), "p", &[d]).unwrap().is_empty());
        // weekly Fri without prepare_from on a Wednesday: this Friday's window is not open, only last Friday's miss shows
        let items = due_items(&ctx("2026-12-16T12:00:00Z"), "p", &[duty("weekly Fri 10:00", None)]).unwrap();
        assert!(items.len() == 1 && items[0].overdue && items[0].due.starts_with("2026-12-11") && items[0].missed == ["2026-12-04"]);
        // once last Friday is over, nothing shows
        assert!(due_items(&done(&["2026-12-11", "2026-12-04"]), "p", &[duty("weekly Fri 10:00", None)]).unwrap().is_empty());
        // with prepare_from Mon this Friday is open too: it is the item, earlier misses are folded in
        let items = due_items(&ctx("2026-12-16T12:00:00Z"), "p", &[duty("weekly Fri 10:00", Some("Mon"))]).unwrap();
        assert!(items.len() == 1 && !items[0].overdue && items[0].due.starts_with("2026-12-18") && items[0].missed == ["2026-12-04", "2026-12-11"], "{items:?}");
    }

    #[test]
    fn the_next_occurrence_is_the_first_one_that_is_neither_due_nor_done() {
        let next = |now: &str, d: Value, done: &[&str]| {
            let c = done_on("next", now, done);
            next_in(&c.home, "p", &c.now, &c.local, &crate::task_system::task(&d))
        };
        // Wed 2026-12-16: today's is due, so tomorrow's is next, also while today's time is still ahead
        assert_eq!(next("2026-12-16T06:00:00Z", duty("daily 07:00", None), &[]).unwrap().as_deref(), Some("2026-12-17T07:00:00+00:00"));
        // the prep window of this Friday is open: next Friday
        assert_eq!(next("2026-12-16T06:00:00Z", duty("weekly Fri 10:00", Some("Mon")), &[]).unwrap().as_deref(), Some("2026-12-25T10:00:00+00:00"));
        assert_eq!(next("2026-12-16T06:00:00Z", duty("weekly Fri 10:00", None), &[]).unwrap().as_deref(), Some("2026-12-18T10:00:00+00:00"));
        // done ahead of time
        assert_eq!(next("2026-12-16T06:00:00Z", duty("weekly Fri 10:00", None), &["2026-12-18"]).unwrap().as_deref(), Some("2026-12-25T10:00:00+00:00"));
        assert!(next("2026-12-16T06:00:00Z", duty("weekly Foo", None), &[]).unwrap_err().contains("Foo"));
    }

    #[test]
    fn outcomes_not_messages_determine_execution_state() {
        let ctx = ctx("2026-12-16T12:00:00Z");
        let t = crate::task_system::task(&duty("daily 08:00", None));
        let mut r = Run::new(&ctx, "p", &t, "2026-12-16");
        r.outcome = Some(Outcome::Delivered);
        r.message = "No errors".into();
        r.finished_at = Some(ctx.now.to_string());
        let mut occs = vec![json!({"due":"2026-12-16T08:00:00+00:00","state":"missing","prep_window_open":true})];
        overlay(&mut occs, &[r.clone()], "p", &t.id);
        assert_eq!(occs[0]["outcome"], "delivered");
        assert_eq!(occs[0]["state"], "done");
        let data = json!({"projects":{"p":{"recurring_runs":[r]}}});
        assert_eq!(crate::done::list(&data).len(), 1);
    }
    #[test]
    fn a_request_belongs_to_the_run_it_was_made_in() {
        let t = crate::task_system::task(&duty("daily 08:00", None));
        let run = |from: &str, to: Option<&str>| Run {
            started_at: format!("2026-12-16T{from}Z"),
            finished_at: to.map(|t| format!("2026-12-16T{t}Z")),
            outcome: to.map(|_| Outcome::Delivered),
            ..Run::new(&ctx("2026-12-16T08:00:00Z"), "p", &t, "2026-12-16")
        };
        let belongs = |runs: &[Run], task: &str, at: &str| {
            let r = crate::ledger::Request { project: "p".into(), task: Some(task.into()), asked_at: format!("2026-12-16T{at}Z"), recorded_at: "2026-12-16T23:00:00Z".into(), ..Default::default() };
            run_of(runs, &r).map(|run| runs.iter().position(|x| x.id == run.id).unwrap())
        };
        let runs = [run("08:00:00.5", Some("09:00:00.5")), run("09:00:00.7", Some("10:00:00")), run("12:00:00", Some("12:00:00"))];
        assert_eq!(belongs(&runs, "x-1", "08:30:00"), Some(0));
        assert_eq!(belongs(&runs, "x-1", "09:00:00"), Some(1), "the second began in the second in which the first ended");
        assert_eq!(belongs(&runs, "x-1", "07:00:00"), Some(0), "made before any run");
        assert_eq!(belongs(&runs, "x-1", "11:00:00"), Some(2), "made between two: it goes with the next, here a skipped day");
        assert_eq!((belongs(&runs, "x-1", "13:00:00"), belongs(&runs, "x-2", "08:30:00")), (None, None));
        assert_eq!(belongs(&[run("08:00:00", None)], "x-1", "08:30:00"), Some(0), "in progress");
        // sent back twice: the last attempt decides
        let again = Run { replaces: Some(runs[0].id.clone()), ..run("13:00:00", Some("14:00:00")) };
        let last = Run { replaces: Some(again.id.clone()), ..run("15:00:00", None) };
        let [a, b, c] = runs;
        assert_eq!(belongs(&[a, b, c, again, last], "x-1", "08:30:00"), Some(4));
    }
    #[test]
    fn only_explicit_delivery_enters_acceptance() {
        let ctx = ctx("2026-12-16T12:00:00Z");
        let t = crate::task_system::task(&duty("daily 08:00", None));
        let mut all = Vec::new();
        for outcome in [Outcome::Delivered, Outcome::NoWorkNeeded, Outcome::Skipped, Outcome::Cancelled] {
            let mut r = Run::new(&ctx, "p", &t, "2026-12-16");
            r.outcome = Some(outcome);
            r.finished_at = Some(ctx.now.to_string());
            r.message = "No work delivered".into();
            all.push(r);
        }
        let items = crate::done::list(&json!({"projects":{"p":{"recurring_runs":all}}}));
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id, all[0].reference());
        assert_eq!(items[0].message, "No work delivered");
    }
}
