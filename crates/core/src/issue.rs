//! `mu issue`: the tasks of a task system without a command line tool of its own. A code host has issues, but no field for
//! MUTHUR's notes, labels or subtasks, and those are nobody else's business: MUTHUR keeps them itself. These
//! commands are how the coordinator and the workers read and change such a task. A task system that has its own tool
//! (`TaskSystem::program`) is used with that tool, never through here.
use crate::cmd;
use crate::queue::{self, Own};
use crate::refuse;
use crate::status::{self, Ctx};
use crate::task_system::{NewTask, Task, TaskDb, Update, Write};
use serde_json::{json, Value};

/// `TaskSystem::program` of a system that is used through `mu issue`.
pub const PROGRAM: &str = "mu";

const STATUSES: [&str; 3] = ["open", "in_progress", "blocked"];

/// `<mu.exe> issue`, as a session types it from any folder.
pub fn command() -> String {
    status::mu_command("issue")
}

/// A word of a command line. A placeholder in an instruction (`<text>`) shows where the quotes go.
fn quote(s: &str) -> String {
    if s.is_empty() || s.starts_with('<') || s.contains(|c: char| c.is_whitespace() || "\"'&|;()$`<>*".contains(c)) {
        format!("\"{}\"", s.replace('"', "\\\""))
    } else {
        s.to_string()
    }
}

pub fn write_command(id: &str, w: &Write) -> String {
    let mut a = vec![];
    match w {
        Write::Update(u) => {
            a.push(format!("update {id}"));
            a.extend(u.status.iter().map(|s| format!("--status {s}")));
            if !u.metadata.is_empty() {
                let m: serde_json::Map<String, Value> = u.metadata.iter().map(|(k, v)| (k.to_string(), json!(v))).collect();
                a.push(format!("--metadata {}", quote(&Value::Object(m).to_string())));
            }
            let mut list = |flag: &str, l: &[String]| {
                if !l.is_empty() {
                    a.push(format!("{flag} {}", l.join(",")))
                }
            };
            list("--remove-label", &u.remove_labels);
            list("--add-label", &u.add_labels);
            a.extend(u.note.iter().map(|n| format!("--append-notes {}", quote(n))));
        }
        Write::Comment(text) => a.push(format!("comment {id} {}", quote(text))),
        Write::WaitFor(other) => a.push(format!("wait {id} --for {other}")),
        Write::Reopen => a.push(format!("reopen {id}")),
        Write::Close(reason) => a.push(format!("close {id} --reason {}", quote(reason))),
    }
    format!("{} {}", command(), a.join(" "))
}

/// The project that has `id` among its tasks that are read and changed here, and those.
fn holder(ctx: &Ctx, id: &str) -> Result<(String, TaskDb), String> {
    for p in ctx.cfg["projects"].as_array().into_iter().flatten().filter(|p| p["workspace"].is_string()) {
        let db = TaskDb::of(&ctx.cfg, p)?;
        let found = db.all().find(|(s, ws)| s.program() == PROGRAM && s.owns(ws, id)).map(|(s, ws)| TaskDb::only(s, ws.to_string()));
        if let Some(found) = found {
            return Ok((p["id"].as_str().unwrap_or("").into(), found));
        }
    }
    Err(refuse(format!("{id} is not an issue of a project here. A task of another task system is changed with that system's tool: mu help workers <project>")))
}

fn row(t: &Task, tasks: &[Task], own: &Own) -> Value {
    json!({"id": t.id, "title": t.title, "status": t.status, "kind": t.kind, "parent": t.parent, "labels": t.labels, "source": t.source.as_ref().map(|s| s.mark()),
        "somebody_elses": t.is_others(), "mu": status::is_mu(t, tasks, own)})
}

fn full(db: &TaskDb, t: Task, own: &Own) -> Result<Value, String> {
    let tasks = db.read()?.tasks;
    let children: Vec<Value> = tasks.iter().filter(|x| x.parent.as_ref() == Some(&t.id)).map(|x| row(x, &tasks, own)).collect();
    let comments = db.comments(&t.id);
    Ok(json!({"id": t.id, "source": t.source, "about_the_text": db.system.text_rule(), "title": t.title, "description": t.description, "acceptance": t.acceptance,
        "status": t.status, "kind": t.kind, "labels": t.labels, "metadata": t.metadata, "parent": t.parent, "waits_for": t.blocked_by, "notes": t.notes,
        "comments": comments.as_ref().ok(), "comments_error": comments.as_ref().err(), "children": children,
        "created_at": t.created_at, "updated_at": t.updated_at, "closed_at": t.closed_at, "close_reason": t.close_reason}))
}

/// MUTHUR's own task or part of one: nothing else is changed or closed from here.
fn in_hand(db: &TaskDb, id: &str, own: &Own) -> Result<(), String> {
    let t = db.exactly(id)?.ok_or_else(|| refuse(format!("{id} not found - check the number")))?;
    if status::is_mu(&t, &db.read()?.tasks, own) {
        return Ok(());
    }
    Err(refuse(format!("{id} is not MUTHUR's yet, so nothing was changed. When the user wants it done: mu respond {id} --adopt")))
}

/// `--metadata`: a JSON object, each value as text.
fn metadata_of(c: &cmd::IssueUpdate) -> Result<Vec<(String, String)>, String> {
    let Some(m) = &c.metadata else { return Ok(vec![]) };
    let v: Value = serde_json::from_str(m).map_err(|e| refuse(format!("--metadata must be a JSON object: {e}")))?;
    let v = v.as_object().ok_or_else(|| refuse("--metadata must be a JSON object"))?;
    Ok(v.iter().map(|(k, v)| (k.clone(), v.as_str().map_or_else(|| v.to_string(), String::from))).collect())
}

fn update_of(c: &cmd::IssueUpdate) -> Result<Update, String> {
    let words = |v: &Option<String>| -> Vec<String> { v.as_deref().unwrap_or("").split(',').map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect() };
    let status = c
        .status
        .as_deref()
        .map(|s| STATUSES.iter().find(|x| **x == s).copied().ok_or_else(|| refuse(format!("--status is required to be one of {} (close and reopen are commands of their own)", STATUSES.join(", ")))))
        .transpose()?;
    let u = Update { status, metadata: metadata_of(c)?, add_labels: words(&c.add_label), remove_labels: words(&c.remove_label), note: c.append_notes.clone(), assign: false };
    if u == Update::default() {
        return Err(refuse("missing change - see mu issue update --help"));
    }
    Ok(u)
}

fn missing(cmd: &str) -> String {
    refuse(format!("missing arguments - see mu issue {cmd} --help"))
}

pub fn list(c: &cmd::IssueList) -> Result<Value, String> {
    let ctx = status::load()?;
    let ((project, db), parent) = match (c.parent.as_deref(), c.project.as_deref()) {
        (Some(id), _) => (holder(&ctx, id)?, Some(id)),
        (None, Some(p)) => {
            let db = crate::exec::tasks(&ctx, p)?;
            let Some((system, ws)) = db.all().find(|(s, _)| s.program() == PROGRAM).map(|(s, ws)| (s, ws.to_string())) else {
                return Err(refuse(format!(
                    "project {p} has no issues{}",
                    if db.notes.is_empty() { String::new() } else { format!(": {}", db.notes.iter().map(|n| n.full()).collect::<Vec<_>>().join("; ")) }
                )));
            };
            let db = TaskDb::only(system, ws);
            ((p.to_string(), db), None)
        }
        _ => return Err(missing("list")),
    };
    let (r, own) = (db.read()?, queue::own(&ctx.home, &project)?);
    let find: Vec<String> = c.search.as_deref().unwrap_or("").split_whitespace().map(str::to_lowercase).collect();
    let hit = |t: &Task| {
        let text = format!("{} {}", t.title, t.description).to_lowercase();
        parent.is_none_or(|p| t.parent.as_deref() == Some(p)) && find.iter().all(|w| text.contains(w.as_str()))
    };
    Ok(json!({"tasks": r.tasks.iter().filter(|t| hit(t)).map(|t| row(t, &r.tasks, &own)).collect::<Vec<_>>(), "warning": r.trouble}))
}

pub fn show(c: &cmd::IssueShow) -> Result<Value, String> {
    let ctx = status::load()?;
    let id = c.id.as_deref().ok_or_else(|| missing("show"))?;
    let (project, db) = holder(&ctx, id)?;
    let t = db.exactly(id)?.ok_or_else(|| refuse(format!("{id} not found - check the number")))?;
    full(&db, t, &queue::own(&ctx.home, &project)?)
}

/// One change of the issue `id`, if it is MUTHUR's. `write` gets the context and the issue's project.
fn change(cmd: &str, id: &Option<String>, result: &str, write: impl FnOnce(&Ctx, &str) -> Result<Write, String>) -> Result<Value, String> {
    let ctx = status::load()?;
    let id = id.as_deref().ok_or_else(|| missing(cmd))?;
    let (project, db) = holder(&ctx, id)?;
    let w = write(&ctx, &project)?;
    in_hand(&db, id, &queue::own(&ctx.home, &project)?)?;
    db.write(id, &w)?;
    Ok(json!({"id": id, "result": result}))
}

pub fn update(c: &cmd::IssueUpdate) -> Result<Value, String> {
    change("update", &c.id, "written", |_, _| Ok(Write::Update(update_of(c)?)))
}

pub fn comment(c: &cmd::IssueComment) -> Result<Value, String> {
    change("comment", &c.id, "written", |_, _| Ok(Write::Comment(c.text.clone().ok_or_else(|| missing("comment"))?)))
}

pub fn close(c: &cmd::IssueClose) -> Result<Value, String> {
    let reason = c.reason.as_deref().map(str::trim).filter(|r| !r.is_empty());
    change("close", &c.id, "closed", |_, _| Ok(Write::Close(reason.ok_or_else(|| refuse("--reason is required: what the user reads about the result"))?.into())))
}

pub fn reopen(c: &cmd::IssueReopen) -> Result<Value, String> {
    change("reopen", &c.id, "reopened", |_, _| Ok(Write::Reopen))
}

pub fn wait(c: &cmd::IssueWait) -> Result<Value, String> {
    change("wait", &c.id, "written", |ctx, project| {
        let other = c.other.as_deref().ok_or_else(|| missing("wait"))?;
        if c.id.as_deref() == Some(other) || !crate::exec::tasks(ctx, project)?.exactly(other).ok().flatten().is_some_and(|t| t.id == other) {
            return Err(refuse(format!("{other} is not another task of {project} - check the id")));
        }
        Ok(Write::WaitFor(other.into()))
    })
}

pub fn add(c: &cmd::IssueAdd) -> Result<Value, String> {
    let ctx = status::load()?;
    let id = c.parent.as_deref().ok_or_else(|| missing("add"))?;
    let (project, db) = holder(&ctx, id)?;
    let title = c.title.as_deref().map(str::trim).filter(|t| !t.is_empty()).ok_or_else(|| refuse("--title is required"))?;
    in_hand(&db, id, &queue::own(&ctx.home, &project)?)?;
    let new = db.create(&NewTask { title, description: c.description.as_deref(), acceptance: c.acceptance.as_deref(), parent: Some(id), metadata: json!({}), ..Default::default() })?;
    Ok(json!({"id": new, "parent": id}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_read_as_they_are_typed() {
        let c = |w: &Write| write_command("o.r-7", w).split_once(" issue ").unwrap().1.to_string();
        let u = Update {
            status: Some("blocked"),
            metadata: vec![("a".into(), "x y".into())],
            add_labels: vec!["n".into(), "m".into()],
            remove_labels: vec!["o".into()],
            note: Some("say \"hi\"".into()),
            ..Default::default()
        };
        assert_eq!(c(&Write::Update(u)), r#"update o.r-7 --status blocked --metadata "{\"a\":\"x y\"}" --remove-label o --add-label n,m --append-notes "say \"hi\"""#);
        assert_eq!(c(&Write::Close("<why>".into())), "close o.r-7 --reason \"<why>\"");
        assert_eq!(c(&Write::WaitFor("o.r-8".into())), "wait o.r-7 --for o.r-8");
    }

    #[test]
    fn metadata_is_a_json_object() {
        let c = |m: &str| -> cmd::IssueUpdate { cmd::parse(&["issue", "update", "o.r-7", "--metadata", m]).unwrap().try_into().unwrap() };
        assert!(metadata_of(&c("[1]")).unwrap_err().starts_with('\u{2}'));
        let c = c("{\"pr\":\"o/r#1\"}");
        assert_eq!(update_of(&c).unwrap().metadata, [("pr".to_string(), "o/r#1".to_string())]);
    }
}
