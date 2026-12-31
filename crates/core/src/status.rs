//! `mu status` and the shared context every command loads: the projects registry, the clock and the time zone.
//! Split by responsibility: `home` (MUTHUR home, state folder, locks), `tasks` (task state, worker join, PR refs),
//! `schedule` (duty schedules, occurrences, reminders); the public API is re-exported here.
mod home;
mod schedule;
mod tasks;

pub use home::*;
pub use schedule::*;
pub use tasks::*;

use crate::agent_cli::Live;
use crate::agents::Agents;
use crate::cmd;
use crate::refuse;
use crate::sessions::Session;
use crate::task_system::{Reading, Task, TaskDb};
use crate::tasks::Recorded;
use jiff::tz::TimeZone;
use jiff::{Timestamp, ToSpan};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

const STALL_SECS: i64 = 3 * 86400;

pub fn parse_ts(s: &str, local: &TimeZone) -> Result<Timestamp, String> {
    if let Ok(t) = s.parse::<Timestamp>() {
        return Ok(t);
    }
    let dt: jiff::civil::DateTime = s.parse().map_err(|_| format!("bad timestamp: {s}"))?;
    dt.to_zoned(local.clone()).map(|z| z.timestamp()).map_err(|e| e.to_string())
}

pub struct Ctx {
    pub home: PathBuf,
    pub cfg: Value,
    pub local: TimeZone,
    pub now: Timestamp,
    /// Who records an answer of the user in this call: MUTHUR, unless the app asks.
    pub by: crate::ledger::By,
}

pub fn load() -> Result<Ctx, String> {
    load_in(&find_home())
}

pub fn load_in(home: &std::path::Path) -> Result<Ctx, String> {
    let home = home.to_path_buf();
    let cfg = crate::config::load(&home)?;
    let local = match (std::env::var("TZ").ok().filter(|s| !s.trim().is_empty()), cfg["timezone"].as_str()) {
        (Some(n), _) => TimeZone::get(&n).map_err(|_| format!("unknown time zone '{n}' in env TZ - use an IANA name such as America/Chicago, or unset TZ"))?,
        (None, Some(n)) => TimeZone::get(n).map_err(|_| format!("unknown timezone '{n}' in {} - use an IANA name such as America/Chicago", home.join("projects.yaml").display()))?,
        (None, None) => TimeZone::UTC,
    };
    Ok(Ctx { home, cfg, local, now: Timestamp::now(), by: Default::default() })
}

fn item(i: &Task, extra: Vec<(&str, Value)>) -> Value {
    let mut m = Map::new();
    m.insert("id".into(), json!(i.id));
    m.insert("title".into(), json!(i.title));
    for (k, v) in extra {
        m.insert(k.into(), v);
    }
    Value::Object(m)
}

fn str_list(v: &Value) -> Option<Vec<String>> {
    v.as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
}

fn project_status(p: &Value, read: &Reading, attention: &[String], since: &Timestamp, days: i64, ctx: &Ctx, recorded: &Recorded) -> Result<Value, String> {
    let Ctx { local, now, cfg, .. } = ctx;
    let pid = p["id"].as_str().unwrap_or("");
    let db = TaskDb::of(cfg, p)?;
    let issues = &read.tasks;
    let own = recorded.own(pid)?;
    let names = ["review_ready", "in_progress", "blocked", "stalled", "attention", "closed_since", "delivered_tasks", "created_since", "mu_tasks", "other_open"];
    let mut res: Map<String, Value> = names.iter().map(|k| (k.to_string(), json!([]))).collect();
    let mut add = |k: &str, v: Value| {
        if let Some(a) = res.get_mut(k).and_then(Value::as_array_mut) {
            a.push(v);
        }
    };
    for i in issues {
        let mu = is_mu(i, issues, &own);
        // somebody else's, or shown as the task that closes it
        if !mu && (i.is_others() || read.doubles.contains(&i.id)) {
            continue;
        }
        let status = i.status.as_str();
        let upd = json!(i.updated_at);
        let thread = i.metadata["exec_thread"].clone();
        let note = || last_line(i);
        let pr = find_pr(i);
        let waits = if i.closed() { None } else { recorded.waits(pid, i, issues) };
        if status != "closed" && !is_decision(i) && !(mu && crate::rec::is_scheduled(i) && status == "open" && crate::rec::active(&ctx.home, pid, &i.id)?.is_none()) {
            if mu {
                let since = i.updated_at.as_deref().and_then(|u| parse_ts(u, local).ok()).map(|u| u.to_zoned(local.clone()).date().to_string());
                add(
                    "mu_tasks",
                    item(
                        i,
                        vec![
                            ("state", json!(TaskState::of(status))),
                            ("worker", Value::Null),
                            ("waits", json!(waits)),
                            ("queued", json!(is_queued(i, &own))),
                            ("since", json!(since)),
                            ("last_note", note()),
                            ("pr", pr.clone()),
                            ("exec_thread", thread.clone()),
                            ("updated_at", upd.clone()),
                            ("duty", json!(crate::queue::is_duty(i))),
                        ],
                    ),
                );
            } else if !i.has("recurring") && i.kind != "epic" {
                let public = db.closes_publicly(&i.id).then(|| i.source.as_ref().map_or_else(|| db.name_for(&i.id).to_string(), |s| s.mark()));
                add("other_open", item(i, vec![("status", json!(status)), ("issue_type", json!(i.kind)), ("public", json!(public)), ("updated_at", upd.clone())]));
            }
        }
        if status != "closed" {
            if i.has(REVIEW_READY) {
                add("review_ready", item(i, vec![("mu", json!(mu)), ("last_note", note()), ("exec_thread", thread.clone()), ("pr", pr.clone()), ("updated_at", upd.clone())]));
            }
            if status == "in_progress" {
                let v = item(i, vec![("mu", json!(mu)), ("waits", json!(waits)), ("last_note", note()), ("exec_thread", thread.clone()), ("pr", pr.clone()), ("updated_at", upd.clone())]);
                add("in_progress", v.clone());
                if upd.as_str().and_then(|u| parse_ts(u, local).ok()).is_some_and(|u| now.as_second() - u.as_second() > STALL_SECS) {
                    add("stalled", v);
                }
            }
            if status == "blocked" {
                add("blocked", item(i, vec![("mu", json!(mu)), ("waits", json!(waits)), ("last_note", note()), ("exec_thread", thread.clone()), ("pr", pr.clone()), ("updated_at", upd.clone())]));
            }
            if i.labels.iter().any(|l| attention.contains(l)) {
                add("attention", item(i, vec![("waits", json!(waits)), ("labels", json!(i.labels)), ("updated", upd.clone())]));
            }
        }
        // Delivery acceptance has no reporting-window expiry. Closing the task is
        // technical delivery; MUTHUR's acceptance projection is independent.
        let recent = i.closed_at.as_deref().and_then(|c| parse_ts(c, local).ok()).is_some_and(|c| c >= *since);
        if recent || status == "closed" && mu {
            let delivered = item(
                i,
                vec![
                    ("status", json!(status)),
                    ("close_reason", json!(i.close_reason)),
                    ("closed_at", json!(i.closed_at)),
                    ("labels", json!(i.labels)),
                    ("issue_type", json!(i.kind)),
                    ("last_note", note()),
                    ("mu", json!(mu)),
                    ("scheduled", json!(crate::rec::is_scheduled(i))),
                    ("pr", pr.clone()),
                    ("updated_at", upd.clone()),
                ],
            );
            if recent {
                add("closed_since", delivered.clone());
            }
            if status == "closed" && mu {
                add("delivered_tasks", delivered);
            }
        }
        if i.created_at.as_deref().and_then(|c| parse_ts(c, local).ok()).is_some_and(|c| c >= *since) {
            add("created_since", item(i, vec![("updated_at", upd.clone())]));
        }
    }
    if let Some(e) = &read.trouble {
        res.insert("issues_error".into(), json!(e));
    }
    if read.partial {
        res.insert("issues_missing".into(), json!(true));
    }
    if !read.notes.is_empty() {
        res.insert("tasks_note".into(), json!(read.notes));
    }
    if crate::sources::in_use().iter().any(|s| s.publishes()) {
        let of: Map<String, Value> = issues.iter().filter(|i| !i.closed() || is_mu(i, issues, &own)).filter_map(|i| Some((i.id.clone(), json!(i.source.as_ref()?)))).collect();
        res.insert("sources".into(), json!({"name": db.system.name(), "tasks": of}));
    }
    let ds = duties(issues, &own);
    let history = crate::rec::runs(&ctx.home)?;
    let rec: Vec<Value> = ds
        .iter()
        .flat_map(|d| {
            let mut o = occurrences(d, issues, since, now, days, local);
            crate::rec::overlay(&mut o, &history, pid, &d.id);
            o
        })
        .collect();
    res.insert("recurring_runs".into(), json!(history.iter().filter(|r| r.project == pid).collect::<Vec<_>>()));
    res.insert("recurring".into(), json!(rec));
    let list: Vec<Value> = ds
        .iter()
        .map(|d| {
            let mut v = json!({"id": d.id, "title": d.title, "schedule": d.metadata["schedule"]});
            match crate::rec::next_in(&ctx.home, pid, now, local, d, issues) {
                Ok(next) => v["next"] = json!(next),
                Err(e) => v["error"] = json!(e),
            }
            v
        })
        .collect();
    res.insert("duties".into(), json!(list));
    // what `mu recurring due` shows for this project: one item per duty that needs the user now
    let due = crate::rec::due_in(&ctx.home, now, local, pid, issues, &own).map_or_else(|e| json!({"error": e}), |v| json!(v.iter().map(crate::rec::DueItem::to_json).collect::<Vec<_>>()));
    res.insert("due".into(), due);
    Ok(Value::Object(res))
}

/// `mu status`: JSON status across all registered projects, plus everything else a check-in needs
/// (`checkin::extras`). Both come from the same readings: every program outside is asked once.
pub fn run(c: &cmd::Status) -> Result<Value, String> {
    let ctx = load()?;
    let agents = Agents::in_use(&ctx.home, &ctx.cfg);
    let readings = recent(&ctx, &chosen(&ctx, c)?, Some(&agents), c.fresh);
    let extras = crate::checkin::extras(&ctx, &agents, &readings, c.project.as_deref());
    let mut out = put_together(&ctx, c, &readings)?;
    if let (Value::Object(m), Some(o)) = (extras, out.as_object_mut()) {
        o.extend(m);
    }
    out["read"] = readings.age(&ctx);
    Ok(out)
}

/// The days to look ahead.
fn days_of(c: &cmd::Status) -> Result<i64, String> {
    let Some(d) = &c.days else { return Ok(7) };
    d.parse::<i64>().ok().filter(|n| (0..=366).contains(n)).ok_or_else(|| refuse(format!("--days must be a whole number from 0 to 366, got '{d}'")))
}

/// What the programs outside of MUTHUR last said. Reading them takes seconds and may hang; `put_together` asks nobody.
#[derive(Clone, Default)]
pub struct Readings {
    /// Each project's tasks. A project that is not in here was not read yet: nothing is known about it.
    pub projects: HashMap<String, Arc<Read>>,
    /// The sessions of the agent CLIs. None: nobody asked.
    pub sessions: Option<Listed>,
    /// Whose answer in here is old because there is no newer one: project ids, and "" for the sessions.
    pub old: HashMap<String, Old>,
}

/// An answer that is not as things are now.
#[derive(Clone, Debug, PartialEq)]
pub struct Old {
    /// When it was first seen to be old. What it was read is `Read::at`.
    pub since: Timestamp,
    /// Why the last reading failed, for the window, which then shows an earlier one. None: the source has not answered yet.
    pub why: Option<String>,
}

impl Readings {
    /// How old they are, as every command that shows them says it: {tasks_at (the oldest), seconds, sessions_seconds, old: [sentences]}.
    pub fn age(&self, ctx: &Ctx) -> Value {
        let since = |t: Timestamp| (Timestamp::now().as_second() - t.as_second()).max(0);
        let oldest = self.projects.values().map(|r| r.at).min();
        let mut old: Vec<&String> = self.old.keys().filter(|id| !id.is_empty() || self.sessions.is_some()).collect();
        old.sort();
        let say = |id: &String| match self.projects.get(id) {
            Some(r) => format!("The tasks of {id} are as of {}: its task system does not answer now. Changes since then are missing.", clock(ctx, r.at)),
            None if !id.is_empty() => format!("The tasks of {id} are unknown: they were not read yet, and its task system does not answer now."),
            None => format!("What the workers do is as of {}: their CLI does not answer now.", self.sessions.as_ref().map(|s| clock(ctx, s.at)).unwrap_or_default()),
        };
        json!({"tasks_at": oldest.map(|t| fmt(&t.to_zoned(ctx.local.clone()))), "seconds": oldest.map(since),
            "sessions_seconds": self.sessions.as_ref().map(|s| since(s.at)), "old": old.into_iter().map(say).collect::<Vec<_>>()})
    }
}

/// A moment as the user's clock shows it.
fn clock(ctx: &Ctx, t: Timestamp) -> String {
    t.to_zoned(ctx.local.clone()).strftime("%H:%M:%S").to_string()
}

/// `text` with the age of what it was made of: what is old first, so that nothing below is taken for the whole picture.
pub fn with_age(text: &str, age: &Value) -> String {
    let old: String = age["old"].as_array().into_iter().flatten().filter_map(Value::as_str).map(|l| format!("OLD: {l}\n")).collect();
    let when: Vec<String> = [("tasks", "seconds"), ("sessions", "sessions_seconds")].iter().filter_map(|(what, k)| Some(format!("{what} {} s ago", age[*k].as_i64()?))).collect();
    let read = if when.is_empty() { String::new() } else { format!("\nRead: {}. --fresh reads again.\n", when.join(", ")) };
    format!("{old}{}{read}", if text.is_empty() || text.ends_with('\n') { text.to_string() } else { format!("{text}\n") })
}

/// The last readings that the service holds; it reads first what changed since, and with `fresh` everything. For what only
/// shows something: whoever decides or changes something uses `read`.
pub fn recent(ctx: &Ctx, projects: &[&Value], agents: Option<&Agents>, fresh: bool) -> Readings {
    let ids: Vec<&str> = projects.iter().filter_map(|p| p["id"].as_str()).collect();
    if fresh {
        crate::sources::recheck();
    }
    let mut held = crate::observe::held(&ids, agents.is_some(), fresh).unwrap_or_else(|| read(ctx, projects, agents));
    // a worker that started or ended since then is known to the registry
    held.sessions = held.sessions.map(|s| crate::agents::brought_up(&ctx.home, &s));
    held
}

/// The tasks of one project, or why they could not be read.
pub struct Read {
    /// When the task system was asked: a change after that may be missing.
    pub at: Timestamp,
    pub tasks: Result<Reading, String>,
}

impl Read {
    /// Of the project with this entry in projects.yaml.
    pub fn now(cfg: &Value, p: &Value) -> Read {
        let at = Timestamp::now();
        let tasks = std::panic::catch_unwind(|| {
            crate::sources::refresh(cfg, p);
            TaskDb::of(cfg, p)?.read()
        })
        .unwrap_or_else(|_| Err("internal error while reading this project".into()));
        Read { at, tasks }
    }
}

/// The sessions the agent CLIs list, or why they could not, and MUTHUR's registry from before they and the task systems were
/// asked: a worker that started meanwhile is in neither, and does not look gone or without a task.
#[derive(Clone)]
pub struct Listed {
    /// When they were asked: what the registry says of a later moment is newer.
    pub at: Timestamp,
    pub registered: Result<Vec<Session>, String>,
    pub live: Result<HashMap<String, Live>, String>,
}

impl Listed {
    pub fn now(home: &std::path::Path, agents: &Agents) -> Listed {
        let (at, registered) = (Timestamp::now(), crate::sessions::load(home));
        let live = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| crate::agents::live_map(agents)));
        Listed { at, registered, live: live.unwrap_or_else(|_| Err("internal error while listing the sessions".into())) }
    }
}

/// Read the `projects` (entries of projects.yaml) and the sessions of `agents`, all at the same time and each once.
pub fn read(ctx: &Ctx, projects: &[&Value], agents: Option<&Agents>) -> Readings {
    let (at, registered) = (Timestamp::now(), agents.map(|_| crate::sessions::load(&ctx.home)));
    std::thread::scope(|s| {
        let listed = agents.map(|a| s.spawn(|| Listed::now(&ctx.home, a)));
        let all: Vec<_> = projects.iter().map(|p| (p["id"].as_str().unwrap_or("").to_string(), s.spawn(|| Read::now(&ctx.cfg, p)))).collect();
        Readings {
            projects: all.into_iter().filter_map(|(id, h)| Some((id, Arc::new(h.join().ok()?)))).collect(),
            // the registry from before any of them was asked
            sessions: listed.and_then(|h| h.join().ok()).zip(registered).map(|(l, registered)| Listed { at, registered, ..l }),
            old: HashMap::new(),
        }
    })
}

/// Everything read now, without the extras.
pub fn run_in(ctx: &Ctx, c: &cmd::Status) -> Result<Value, String> {
    put_together(ctx, c, &read(ctx, &chosen(ctx, c)?, Some(&Agents::in_use(&ctx.home, &ctx.cfg))))
}

/// Every entry of projects.yaml.
pub fn projects(ctx: &Ctx) -> Vec<&Value> {
    ctx.cfg["projects"].as_array().into_iter().flatten().collect()
}

/// Those whose tasks can be looked for.
pub fn task_projects(ctx: &Ctx) -> Vec<&Value> {
    projects(ctx).into_iter().filter(|p| p["workspace"].is_string()).collect()
}

/// The entries of the projects `c` asks for.
fn chosen<'a>(ctx: &'a Ctx, c: &cmd::Status) -> Result<Vec<&'a Value>, String> {
    let all = projects(ctx);
    if let Some(p) = &c.project {
        if !all.iter().any(|x| x["id"] == p.as_str()) {
            let ids: Vec<&str> = all.iter().filter_map(|x| x["id"].as_str()).collect();
            return Err(refuse(format!("unknown project {p} - known: {}", ids.join(", "))));
        }
    }
    Ok(all.into_iter().filter(|p| c.project.as_deref().is_none_or(|x| p["id"] == x)).collect())
}

/// The status of the projects in `readings`, with MUTHUR's own state as it is now.
pub fn put_together(ctx: &Ctx, c: &cmd::Status, readings: &Readings) -> Result<Value, String> {
    let days = days_of(c)?;
    let Ctx { home, cfg, local, now, .. } = ctx;
    let since = match &c.since {
        Some(s) => parse_ts(s, local).map_err(|_| refuse(format!("--since must be an ISO date-time such as 2026-12-15T08:00:00-06:00, got '{s}'")))?,
        None => crate::checkin::last_briefing(home)
            .ok()
            .and_then(|t| t.lines().next().and_then(|l| l.trim().strip_prefix("Briefing-at:").map(|s| s.trim().to_string())))
            .and_then(|s| parse_ts(s.split_whitespace().next()?, local).ok())
            .unwrap_or_else(|| now.checked_sub(86400.seconds()).unwrap_or(*now)),
    };
    let default_attention = str_list(&cfg["attention_labels"]).unwrap_or_default();
    let requests = crate::ledger::load(home);
    let recorded = Recorded::new(home, requests.as_ref().cloned().unwrap_or_default());
    let row = |p: &Value| {
        let id = p["id"].as_str().unwrap_or("");
        let attention = str_list(&p["attention_labels"]).unwrap_or_else(|| default_attention.clone());
        // not read yet: it is listed, so that it never looks like one without tasks
        let Some(read) = readings.projects.get(id) else { return (id.to_string(), json!({"reading": true})) };
        let done = read.tasks.as_ref().map_err(String::clone).and_then(|r| project_status(p, r, &attention, &since, days, ctx, &recorded));
        let mut row = done.unwrap_or_else(|e| json!({"error": e.chars().take(300).collect::<String>()}));
        row["read_at"] = json!(read.at.to_string());
        if let Some(old) = readings.old.get(id) {
            row["old"] = json!(clock(ctx, read.at));
            row["old_since"] = json!(old.since.to_string());
            if let Some(why) = &old.why {
                row["old_reason"] = json!(why.chars().take(300).collect::<String>());
            }
        }
        (id.to_string(), row)
    };
    let projects: Map<String, Value> = chosen(ctx, c)?.into_iter().map(row).collect();
    let mut out = json!({"generated_at": fmt(&now.to_zoned(local.clone())), "since": fmt(&since.to_zoned(local.clone())),
        "projects": projects});
    match requests {
        Ok(_) => out["questions"] = recorded.requests.iter().filter(|r| r.open_question()).map(|r| crate::inbox::question_item(r).to_json()).collect(),
        Err(e) => out["requests_error"] = json!(e),
    }
    // which worker runs for which task: state/sessions.json (hooks) checked against what the agent CLIs list
    let workers = readings.sessions.as_ref().map(|s| crate::agents::joined(home, s)).unwrap_or_default();
    join_workers(&mut out, &workers);
    crate::queue::overlay(&mut out, home, cfg, &workers);
    let mut entries: Vec<(Value, Value)> = vec![];
    match crate::edit::load(ctx) {
        Ok(list) => entries.extend(list.into_iter().enumerate().map(|(i, r)| (json!(i + 1), r))),
        Err(e) => out["reminders_error"] = json!(e),
    }
    out["reminders"] = json!(reminders(&entries, now, days, local));
    let unsaved = crate::store::failures(home);
    if !unsaved.is_empty() {
        out["save_errors"] = json!(unsaved);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_are_a_whole_number_and_seven_when_not_given() {
        let days = |d: Option<&str>| days_of(&cmd::Status { days: d.map(String::from), ..Default::default() });
        assert_eq!((days(None), days(Some("0")), days(Some("366"))), (Ok(7), Ok(0), Ok(366)));
        for bad in ["x", "-1", "367", "1.5", ""] {
            assert!(days(Some(bad)).unwrap_err().contains("--days must be a whole number"), "{bad}");
        }
    }
}
