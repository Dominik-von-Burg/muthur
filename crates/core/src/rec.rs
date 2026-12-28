use crate::cmd;
use crate::exec::workspace;
use crate::status::{self, Ctx};
use crate::task_system::{NewTask, Task, TaskDb, Update, Write};
use crate::{queue, refuse};
use jiff::ToSpan;
use serde_json::{json, Value};

/// The project's own tasks: MUTHUR keeps its duties there, never among issues it only adds.
fn tasks(ctx: &Ctx, project: &str) -> Result<TaskDb, String> {
    crate::exec::tasks(ctx, project).map(|db| db.own())
}

fn projects<'a>(ctx: &'a Ctx, only: Option<&str>) -> Result<Vec<&'a Value>, String> {
    if let Some(p) = only {
        workspace(ctx, p)?;
    }
    Ok(ctx.cfg["projects"].as_array().into_iter().flatten().filter(|p| only.is_none_or(|o| p["id"] == o)).collect())
}

/// The tasks of each project's own task system, which holds the duties, read at the same time.
fn own_tasks<'a>(cfg: &Value, projects: Vec<&'a Value>) -> Vec<(&'a Value, Result<Vec<Task>, String>)> {
    std::thread::scope(|s| {
        let all: Vec<_> = projects.into_iter().map(|p| (p, s.spawn(|| TaskDb::of(cfg, p)?.own().list()))).collect();
        all.into_iter().map(|(p, h)| (p, h.join().unwrap_or_else(|_| Err("internal error while reading this project".into())))).collect()
    })
}

fn add(ctx: &Ctx, c: &cmd::RecurringAdd) -> Result<Value, String> {
    let project = c.project.as_deref().ok_or_else(|| refuse("missing <project> - see mu recurring add --help"))?;
    let req = |k: &str, v: &Option<String>| v.clone().filter(|v| !v.trim().is_empty()).ok_or_else(|| refuse(format!("{k} is required - see mu recurring add --help")));
    let (title, schedule, what) = (req("--title", &c.title)?, req("--schedule", &c.schedule)?, req("--what", &c.what)?.replace(['\r', '\n'], " "));
    let (title, schedule) = (title.as_str(), schedule.as_str());
    let db = tasks(ctx, project)?;
    let sched = status::parse_schedule(schedule).map_err(|e| refuse(format!("{e} - use 'weekly <Day>[,<Day>...] [HH:MM] [IANA tz]', 'weekdays [HH:MM] [IANA tz]' or 'daily [HH:MM] [IANA tz]'")))?;
    let prep = c.prepare_from.as_deref();
    if prep.is_some_and(|p| status::day_index(p).is_none()) {
        return Err(refuse("--prepare-from must be a weekday such as Mon"));
    }
    if prep.is_some() && !sched.weekly {
        return Err(refuse("--prepare-from applies to weekly schedules only; daily/weekdays prep opens on the due day"));
    }
    let issues = db.list()?;
    if status::duties(&issues, &queue::own(&ctx.home, project)?).iter().any(|d| d.title == title) {
        return Err(refuse(format!("an open duty titled '{title}' already exists in {project} - pick another title or edit the existing duty in {}", db.system.name())));
    }
    let model = c.model.as_deref().map(|m| crate::task::check_model(ctx, m)).transpose()?;
    let mut meta = json!({"schedule": schedule});
    for (k, v) in [("prepare_from", prep), ("method", c.method.as_deref()), ("model", model)] {
        if let Some(v) = v {
            meta[k] = json!(v);
        }
    }
    let id = db.create(&NewTask { title, description: Some(&what), labels: &["duty"], metadata: meta, ..Default::default() })?;
    queue::take(&ctx.home, project, &id)?;
    Ok(json!({"project": project, "id": id, "title": title, "schedule": schedule, "model": model}))
}

fn list(ctx: &Ctx, c: &cmd::RecurringList) -> Result<Value, String> {
    let (mut out, mut errors) = (vec![], vec![]);
    let until = ctx.now.checked_add((60 * 86400).seconds()).map_err(|e| e.to_string())?;
    for (p, read) in own_tasks(&ctx.cfg, projects(ctx, c.project.as_deref())?) {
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
    }
    Ok(json!({"duties": out, "errors": errors}))
}

/// Create the occurrence of `duty` on `day` (YYYY-MM-DD), due at `due`.
fn create_occurrence(db: &TaskDb, duty: &Task, due: &str, day: &str, model: Option<&str>) -> Result<String, String> {
    let mut metadata = json!({});
    if let Some(m) = model {
        metadata["model"] = json!(m);
    }
    db.create(&NewTask {
        title: &format!("{} {day}", duty.title),
        description: Some(&format!("Due {due}. See parent {} for method and authorized prep.", duty.id)),
        labels: &["recurring"],
        parent: Some(&duty.id),
        due: Some(day),
        metadata,
        ..Default::default()
    })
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
    /// The occurrence issue, when it exists.
    pub issue_id: Option<String>,
    /// The occurrence task is in_progress (a worker is on it).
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
    let cur = cand.iter().find(|r| r["state"] != "missed").or(cand.last()).copied()?;
    let missed = cand.iter().filter(|r| r["state"] == "missed" && !std::ptr::eq(**r, cur)).filter_map(|r| r["due"].as_str().and_then(|d| d.get(..10)).map(String::from)).collect();
    Some((cur, missed))
}

/// Occurrences of a duty from 14 days back to the end of the prep look-ahead (a week).
fn occs_of(ctx: &Ctx, duty: &Task, issues: &[Task]) -> Result<Vec<Value>, String> {
    let since = ctx.now.checked_sub((14 * 86400).seconds()).map_err(|e| e.to_string())?;
    Ok(status::occurrences(duty, issues, &since, &ctx.now, 7, &ctx.local))
}

fn is_running(issues: &[Task], id: Option<&str>) -> bool {
    id.is_some_and(|id| issues.iter().any(|i| i.id == id && i.status == "in_progress"))
}

/// Due items of one project from its issues (pure).
fn due_items(ctx: &Ctx, project: &str, issues: &[Task], own: &queue::Own) -> Result<Vec<DueItem>, String> {
    let mut out = vec![];
    for d in status::duties(issues, own) {
        let occs = occs_of(ctx, d, issues)?;
        let Some((cur, missed)) = pick(&occs) else { continue };
        let due = cur["due"].as_str().unwrap_or("").to_string();
        let overdue = status::parse_ts(&due, &ctx.local).is_ok_and(|t| t < ctx.now);
        let issue_id = cur["issue_id"].as_str().map(String::from);
        let running = is_running(issues, issue_id.as_deref());
        out.push(DueItem { project: project.into(), duty_id: d.id.clone(), title: d.title.clone(), due, overdue, missed, issue_id, running });
    }
    Ok(out)
}

/// `due_items` for issues already read (mu status): no call to the task system.
pub fn due_in(now: &jiff::Timestamp, local: &jiff::tz::TimeZone, project: &str, issues: &[Task], own: &queue::Own) -> Result<Vec<DueItem>, String> {
    due_items(&Ctx { home: Default::default(), cfg: Value::Null, local: local.clone(), now: *now, by: Default::default() }, project, issues, own)
}

/// A duty's next occurrence after now that does not need the user yet: neither due (`due_in`) nor done. None when there is
/// none within three weeks (the next ones are already closed).
pub fn next_in(now: &jiff::Timestamp, local: &jiff::tz::TimeZone, duty: &Task, issues: &[Task]) -> Result<Option<String>, String> {
    for o in status::occurrences(duty, issues, now, now, 21, local) {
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
    for (p, read) in own_tasks(&ctx.cfg, projects(ctx, None)?) {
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

/// An occurrence that exists (or was just created).
pub struct Occurrence {
    pub id: String,
    /// YYYY-MM-DD
    pub date: String,
    pub running: bool,
}

/// The occurrence issue of one duty for `date` (default: the current due occurrence), created when it is missing; the duty's
/// metadata `model` is copied onto it. Refuses when the duty is unknown, the occurrence does not exist or is already closed.
pub fn ensure_occurrence(ctx: &Ctx, project: &str, duty: &str, date: Option<&str>) -> Result<Occurrence, String> {
    let db = tasks(ctx, project)?;
    let _lock = status::lock_wait(&status::state_dir(&ctx.home), "ensure", 120)?;
    let issues = db.list()?;
    let d = *status::duties(&issues, &queue::own(&ctx.home, project)?)
        .iter()
        .find(|d| d.id == duty)
        .ok_or_else(|| refuse(format!("no open duty {duty} in {project} - check mu recurring list --project {project}")))?;
    let occs = occs_of(ctx, d, &issues)?;
    let occ = match date {
        Some(day) => occs.iter().find(|r| r.get("error").is_none() && r["due"].as_str().is_some_and(|x| x.starts_with(day))),
        None => pick(&occs).map(|(c, _)| c),
    };
    let occ = occ.ok_or_else(|| match date {
        Some(day) => refuse(format!("duty {duty} has no occurrence on {day} (look back 14 days, ahead 7) - see mu recurring due")),
        None => refuse(format!("duty {duty} has no occurrence that needs doing now - see mu recurring due")),
    })?;
    if let Some(e) = occ.get("error") {
        return Err(refuse(format!("duty {duty}: {e}")));
    }
    let (due, day) = (occ["due"].as_str().unwrap_or(""), occ["due"].as_str().and_then(|x| x.get(..10)).unwrap_or(""));
    if occ["state"] == "done" {
        return Err(refuse(format!("the occurrence of {duty} on {day} is already closed")));
    }
    let model = d.meta("model").filter(|m| !m.trim().is_empty());
    if let Some(id) = occ["issue_id"].as_str() {
        let have = issues.iter().find(|i| i.id == id).is_some_and(|i| i.meta("model").is_some());
        if let (Some(m), false) = (model, have) {
            db.write(id, &Write::Update(Update { metadata: vec![("model".into(), m.into())], ..Default::default() }))?;
        }
        return Ok(Occurrence { id: id.to_string(), date: day.to_string(), running: is_running(&issues, Some(id)) });
    }
    Ok(Occurrence { id: create_occurrence(&db, d, due, day, model)?, date: day.to_string(), running: false })
}

/// Start a worker for a duty's occurrence (the app's Start button). `due_date`: YYYY-MM-DD, default the current due occurrence.
/// Returns the `mu agent start` output plus `occurrence_id`.
pub fn start_due(ctx: &Ctx, project: &str, duty_id: &str, due_date: Option<&str>) -> Result<Value, String> {
    let occ = ensure_occurrence(ctx, project, duty_id, due_date)?;
    let title = tasks(ctx, project)?.list()?.into_iter().find(|i| i.id == duty_id).map(|i| i.title).unwrap_or_default();
    let note = format!("Recurring duty {title} due {}: follow the duty's description and method (see parent {duty_id}); close this occurrence with the result.", occ.date);
    let mut v = crate::task::start_worker(ctx, project, &occ.id, Some(&note))?;
    v["occurrence_id"] = json!(occ.id);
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

/// The close reason of a skipped occurrence.
fn skip_reason(reason: Option<&str>) -> String {
    match reason.map(str::trim).filter(|r| !r.is_empty()) {
        Some(r) => format!("Skipped by the user: {}.", r.trim_end_matches('.')),
        None => "Skipped by the user.".to_string(),
    }
}

fn missed_dates(ctx: &Ctx, db: &TaskDb, project: &str, duty_id: &str) -> Result<Vec<String>, String> {
    let issues = db.list()?;
    let Some(d) = status::duties(&issues, &queue::own(&ctx.home, project)?).into_iter().find(|d| d.id == duty_id) else { return Ok(vec![]) };
    Ok(pick(&occs_of(ctx, d, &issues)?).map(|(_, m)| m).unwrap_or_default())
}

/// Close a duty's occurrence without doing it (the app's Skip button); counts as nothing delivered. With `due_date` None the
/// row goes as a whole: the current occurrence and the missed dates folded into it (`also_skipped`).
pub fn skip_due(ctx: &Ctx, project: &str, duty_id: &str, due_date: Option<&str>, reason: Option<&str>) -> Result<Value, String> {
    let db = tasks(ctx, project)?;
    // without a date the whole row goes: the current occurrence and the missed dates folded into it
    let folded = if due_date.is_none() { missed_dates(ctx, &db, project, duty_id)? } else { vec![] };
    let occ = ensure_occurrence(ctx, project, duty_id, due_date)?;
    if occ.running {
        return Err(refuse(format!("a worker is running on {} - stop it first (mu agent stop {project} {})", occ.id, occ.id)));
    }
    let why = skip_reason(reason);
    db.close(&occ.id, &why)?;
    for day in &folded {
        let m = ensure_occurrence(ctx, project, duty_id, Some(day))?;
        db.close(&m.id, &why)?;
    }
    if !db.exactly(&occ.id)?.is_some_and(|t| t.closed()) {
        return Err(format!("Could not verify closure of {}", occ.id));
    }
    Ok(json!({"project": project, "duty_id": duty_id, "occurrence_id": occ.id, "date": occ.date, "also_skipped": folded, "result": "skipped"}))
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
            "created, not started"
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

    #[test]
    fn daily_duty_folds_missed_days_into_one_item() {
        // Wed 2026-12-16 12:00: today's 08:00 is overdue and not started; Mon and Tue were missed, Sun and earlier done
        let mut issues = vec![duty("daily 08:00", None)];
        for (n, d) in
            ["2026-12-02", "2026-12-03", "2026-12-04", "2026-12-05", "2026-12-06", "2026-12-07", "2026-12-08", "2026-12-09", "2026-12-10", "2026-12-11", "2026-12-12", "2026-12-13"].iter().enumerate()
        {
            issues.push(json!({"id": format!("x-1.{n}"), "title": format!("Check {d}"), "status": "closed"}));
        }
        let items = due_items(&ctx("2026-12-16T12:00:00Z"), "p", &issues).unwrap();
        assert_eq!(items.len(), 1);
        let i = &items[0];
        assert_eq!((i.project.as_str(), i.duty_id.as_str(), i.title.as_str()), ("p", "x-1", "Check"));
        assert!(i.due.starts_with("2026-12-16T08:00") && i.overdue && !i.running && i.issue_id.is_none(), "{i:?}");
        assert_eq!(i.missed, ["2026-12-14", "2026-12-15"]);
        assert_eq!(i.to_json()["issue_id"], Value::Null);
        assert!(due_text(&items).contains("(overdue)") && due_text(&items).contains("missed 2026-12-14, 2026-12-15"));
    }

    #[test]
    fn existing_occurrence_shows_and_running_is_flagged() {
        let kid = json!({"id": "x-1.9", "title": "Check 2026-12-16", "status": "in_progress"});
        let items = due_items(&ctx("2026-12-16T06:00:00Z"), "p", &[duty("daily 08:00", None), kid]).unwrap();
        let i = &items[0];
        assert!(!i.overdue && i.running && i.issue_id.as_deref() == Some("x-1.9"), "{i:?}");
    }

    #[test]
    fn nothing_shows_when_done_or_window_closed() {
        let done = json!({"id": "x-1.9", "title": "Check 2026-12-16", "status": "closed"});
        // a daily duty created today, today's occurrence closed: nothing to do
        let mut d = duty("daily 08:00", None);
        d["created_at"] = json!("2026-12-16T00:00:00Z");
        assert!(due_items(&ctx("2026-12-16T12:00:00Z"), "p", &[d, done]).unwrap().is_empty());
        // weekly Fri without prepare_from on a Wednesday: this Friday's window is not open, only last Friday's miss shows
        let items = due_items(&ctx("2026-12-16T12:00:00Z"), "p", &[duty("weekly Fri 10:00", None)]).unwrap();
        assert!(items.len() == 1 && items[0].overdue && items[0].due.starts_with("2026-12-11") && items[0].missed == ["2026-12-04"]);
        // once last Friday is closed, nothing shows
        let closed = |n: u8, d: &str| json!({"id": format!("x-1.{n}"), "title": format!("Check {d}"), "status": "closed"});
        assert!(due_items(&ctx("2026-12-16T12:00:00Z"), "p", &[duty("weekly Fri 10:00", None), closed(1, "2026-12-11"), closed(2, "2026-12-04")]).unwrap().is_empty());
        // with prepare_from Mon this Friday is open too: it is the item, earlier misses are folded in
        let items = due_items(&ctx("2026-12-16T12:00:00Z"), "p", &[duty("weekly Fri 10:00", Some("Mon"))]).unwrap();
        assert!(items.len() == 1 && !items[0].overdue && items[0].due.starts_with("2026-12-18") && items[0].missed == ["2026-12-04", "2026-12-11"], "{items:?}");
    }

    #[test]
    fn only_missed_occurrence_is_the_current_one() {
        // weekly Mon: Mondays 12-07 and 12-14 were missed (14-day look-back); the latest is the item
        let items = due_items(&ctx("2026-12-16T12:00:00Z"), "p", &[duty("weekly Mon 09:00", None)]).unwrap();
        assert_eq!(items.len(), 1);
        assert!(items[0].due.starts_with("2026-12-14") && items[0].overdue && items[0].missed == ["2026-12-07"], "{:?}", items[0]);
    }

    #[test]
    fn the_next_occurrence_is_the_first_one_that_is_neither_due_nor_done() {
        let next = |now: &str, d: Value, more: &[Value]| {
            let c = ctx(now);
            let issues: Vec<Task> = std::iter::once(&d).chain(more).map(crate::task_system::task).collect();
            next_in(&c.now, &c.local, &issues[0], &issues)
        };
        // Wed 2026-12-16: today's is due, so tomorrow's is next, also while today's time is still ahead
        assert_eq!(next("2026-12-16T06:00:00Z", duty("daily 07:00", None), &[]).unwrap().as_deref(), Some("2026-12-17T07:00:00+00:00"));
        // the prep window of this Friday is open: next Friday
        assert_eq!(next("2026-12-16T06:00:00Z", duty("weekly Fri 10:00", Some("Mon")), &[]).unwrap().as_deref(), Some("2026-12-25T10:00:00+00:00"));
        assert_eq!(next("2026-12-16T06:00:00Z", duty("weekly Fri 10:00", None), &[]).unwrap().as_deref(), Some("2026-12-18T10:00:00+00:00"));
        // done ahead of time
        let done = json!({"id": "x-1.1", "title": "Duty 2026-12-18", "status": "closed", "labels": ["recurring"]});
        assert_eq!(next("2026-12-16T06:00:00Z", duty("weekly Fri 10:00", None), &[done]).unwrap().as_deref(), Some("2026-12-25T10:00:00+00:00"));
        assert!(next("2026-12-16T06:00:00Z", duty("weekly Foo", None), &[]).unwrap_err().contains("Foo"));
    }

    #[test]
    fn skip_reason_text() {
        assert_eq!(skip_reason(None), "Skipped by the user.");
        assert_eq!(skip_reason(Some("  holiday. ")), "Skipped by the user: holiday.");
    }
}
