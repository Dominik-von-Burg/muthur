use crate::inbox::{Real, Runner};
use crate::status::Ctx;
use crate::task_system::{Assignee, Task, TaskDb, Update, Write};
use crate::{pr, refuse};
use serde_json::{json, Value};

const METHODS: [&str; 3] = ["squash", "merge", "rebase"];

fn ids(ctx: &Ctx) -> String {
    let l: Vec<&str> = ctx.cfg["projects"].as_array().into_iter().flatten().filter_map(|p| p["id"].as_str()).collect();
    l.join(", ")
}

pub(crate) fn entry<'a>(ctx: &'a Ctx, project: &str) -> Result<&'a Value, String> {
    let p = ctx.cfg["projects"].as_array().into_iter().flatten().find(|p| p["id"] == project);
    p.ok_or_else(|| refuse(format!("unknown project {project} - known: {}; check the id in projects.yaml", ids(ctx))))
}

pub fn workspace(ctx: &Ctx, project: &str) -> Result<String, String> {
    entry(ctx, project)?["workspace"].as_str().map(String::from).ok_or_else(|| "project has no workspace".into())
}

/// The project's tasks, in whichever task system it uses.
pub fn tasks(ctx: &Ctx, project: &str) -> Result<TaskDb, String> {
    TaskDb::of(&ctx.cfg, entry(ctx, project)?)
}

fn show(db: &TaskDb, id: &str) -> Result<Task, String> {
    db.show(id)?.ok_or_else(|| format!("task {id} not found"))
}

pub fn stamp(ctx: &Ctx) -> String {
    ctx.now.to_zoned(ctx.local.clone()).strftime("%Y-%m-%d %H:%M").to_string()
}

pub fn is_sha40(s: &str) -> bool {
    s.len() == 40 && s.chars().all(|c| c.is_ascii_hexdigit())
}

/// For `mu agent start`: the task is MUTHUR's now, assigned to the user, in_progress and bound to `exec_ref`. A recorded `<agent CLI>:<session id>` ref
/// is live only while that session is; other refs count as live and need `replace`.
pub fn start(ctx: &Ctx, project: &str, id: &str, exec_ref: &str, replace: bool) -> Result<Value, String> {
    let db = tasks(ctx, project)?;
    let t = show(&db, id)?;
    let out = start_task(ctx, &db, id, &t, exec_ref, replace)?;
    crate::queue::take(&ctx.home, project, id)?;
    Ok(out)
}

fn start_task(ctx: &Ctx, db: &TaskDb, id: &str, t: &Task, new: &str, replace: bool) -> Result<Value, String> {
    let cur = t.meta("exec_thread").filter(|c| !c.is_empty());
    if t.closed() {
        return Err(refuse(format!("{id} is closed - reopen it in {} or create a new task; MUTHUR never starts closed tasks", db.name_for(id))));
    }
    t.not_others()?;
    // one the user sent back is open again and keeps its session
    if cur == Some(new) && t.status == "in_progress" {
        return Ok(json!({"id": id, "result": "noop", "exec_thread": new}));
    }
    let mut note = format!("{} exec started: {new}", stamp(ctx));
    if let Some(old) = cur.filter(|c| *c != new) {
        let live = match crate::agent_cli::split_ref(old) {
            Some((_, uuid)) => crate::agents::is_live(ctx, uuid),
            None => true,
        };
        if live && !replace {
            return Err(refuse(format!("exec_thread already set to {old} (a live session) - check it; use --replace only if it failed or is gone")));
        }
        note.push_str(&format!(" (replaced {old})"));
    }
    db.write(
        id,
        &Write::Update(Update { status: Some("in_progress"), metadata: vec![("exec_thread".into(), new.into())], assign: t.assignee == Assignee::Nobody, note: Some(note), ..Default::default() }),
    )?;
    Ok(json!({"id": id, "result": "started", "exec_thread": new}))
}

/// The approval as a note on the task, for its worker and the history.
fn note_approval(r: &dyn Runner, ctx: &Ctx, spec: &str, sha: &str, task: Option<(TaskDb, String)>) -> Result<Value, String> {
    if let Some((db, id)) = task {
        r.write(&db, &id, &Write::Update(Update { note: Some(format!("{} APPROVED {spec} head {sha} by the user{}", stamp(ctx), ctx.by.noted())), ..Default::default() }))?;
    }
    Ok(json!({"approved": spec, "head": sha}))
}

/// Record the approval of a pull request at the head the user reviewed. `answers`: as in `action::submit`.
pub(crate) fn approve_reviewed(ctx: &Ctx, item: &crate::inbox::Item, sha: &str, answers: Option<&str>) -> Result<Value, String> {
    let spec = item.pr.as_deref().ok_or_else(|| refuse("Not a PR request"))?;
    let (repo, _) = pr::split_spec(spec)?;
    if !is_sha40(sha) {
        return Err(refuse("the reviewed head must be the full 40-character commit"));
    }
    let sha = sha.to_lowercase();
    let method = configured_method_by(&ctx.cfg, &|r| r.eq_ignore_ascii_case(&repo))?.ok_or_else(|| refuse(no_method(&ctx.cfg, &repo)))?;
    let task = item.task.as_ref().map(|id| tasks(ctx, &item.project).map(|db| (db, id.clone()))).transpose()?;
    let mut reviewed = item.clone();
    reviewed.head_sha = sha.clone();
    let draft = crate::ledger::Request {
        id: answers.unwrap_or_default().into(),
        subject: reviewed.to_json(),
        kind: "approval".into(),
        project: item.project.clone(),
        reference: spec.into(),
        task: item.task.clone(),
        response: format!("User: approved {spec} head {sha}"),
        sha: Some(sha.clone()),
        binding: json!({"operation": "merge", "approved": true, "method": method, "scope": format!("merge: {spec}")}),
        ..Default::default()
    };
    let mut out = crate::action::submit(ctx, draft, false, || note_approval(&Real, ctx, spec, &sha, task))?;
    if let Some(id) = out["request"]["id"].as_str() {
        out["merge_command"] = json!(crate::ledger::get(&ctx.home, id)?.merge_command());
    }
    Ok(out)
}

/// Method from projects.yaml: merge_method of the project whose pr: names the repo, else the top-level
/// merge_methods map (repo -> method, for repos that are not projects). None when neither is set.
#[cfg(test)]
fn configured_method(cfg: &Value, repo: &str) -> Result<Option<String>, String> {
    configured_method_by(cfg, &|r| r.eq_ignore_ascii_case(repo))
}

fn configured_method_by(cfg: &Value, is_repo: &dyn Fn(&str) -> bool) -> Result<Option<String>, String> {
    let valid = |m: &Value, what: String| m.as_str().filter(|m| METHODS.contains(m)).map(String::from).ok_or_else(|| refuse(format!("{what} in projects.yaml must be squash, merge or rebase")));
    let project = cfg["projects"].as_array().into_iter().flatten().find(|p| pr::project_repo(p).is_some_and(|r| is_repo(&r.repo)));
    if let Some(m) = project.and_then(|p| p.get("merge_method")).filter(|m| !m.is_null()) {
        let id = project.and_then(|p| p["id"].as_str()).unwrap_or("?");
        return valid(m, format!("merge_method of project {id}")).map(Some);
    }
    let entry = cfg["merge_methods"].as_object().and_then(|m| m.iter().find(|(r, _)| is_repo(r)));
    match entry {
        Some((r, m)) if !m.is_null() => valid(m, format!("merge_methods.{r}")).map(Some),
        _ => Ok(None),
    }
}

/// Why `repo` has no merge method: its project sets none, or no project's `pr:` names it (a renamed repo, usually).
fn no_method(cfg: &Value, repo: &str) -> String {
    let projects: Vec<(&str, String)> = cfg["projects"].as_array().into_iter().flatten().filter_map(|p| Some((p["id"].as_str().unwrap_or("?"), pr::project_repo(p)?.repo))).collect();
    if let Some((id, _)) = projects.iter().find(|(_, r)| r.eq_ignore_ascii_case(repo)) {
        return format!("Set a merge method before approval: mu config set --project {id} merge_method squash|merge|rebase");
    }
    let have = projects.iter().map(|(id, r)| format!("{r} ({id})")).collect::<Vec<_>>().join(", ");
    let have = if have.is_empty() { "none".to_string() } else { have };
    format!("Set a merge method before approval: PR repo {repo} matches no project's pr setting; projects.yaml has {have}. If one was renamed, fix it (mu config set --project <id> pr \"{}\"; mu doctor finds renames), else mu config set merge_methods.{repo} squash|merge|rebase", pr::setting(repo, "<branch>"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHA: &str = "55c7ebb0c1d2e3f4a5b6c7d8e9f0a1b2c3d4e5f6";

    #[test]
    fn sha_must_be_full() {
        assert!(is_sha40(SHA));
        assert!(!is_sha40("55c7ebb"));
        assert!(!is_sha40(&format!("{SHA}0")));
        assert!(!is_sha40(&SHA.replace('5', "g")));
    }

    #[test]
    fn missing_method_names_the_mismatch() {
        let cfg = json!({"projects": [{"id": "mu", "pr": "github old/muthur master"}]});
        let m = no_method(&cfg, "new/muthur");
        assert!(m.contains("PR repo new/muthur matches no project's pr setting") && m.contains("old/muthur (mu)"), "{m}");
        assert!(no_method(&cfg, "OLD/muthur").ends_with("--project mu merge_method squash|merge|rebase"));
    }

    #[test]
    fn merge_method_precedence() {
        let cfg = json!({
            "projects": [
                {"id": "a", "pr": "github o/a main", "merge_method": "squash"},
                {"id": "b", "pr": "github o/b main"},
                {"id": "c", "pr": "github o/c main", "merge_method": "fast"},
            ],
            "merge_methods": {"o/a": "rebase", "O/B": "merge", "o/x": "rebase", "o/bad": "nope"},
        });
        assert_eq!(configured_method(&cfg, "o/a").unwrap().as_deref(), Some("squash"));
        assert_eq!(configured_method(&cfg, "o/b").unwrap().as_deref(), Some("merge"));
        assert_eq!(configured_method(&cfg, "o/x").unwrap().as_deref(), Some("rebase"));
        assert_eq!(configured_method(&cfg, "o/none").unwrap(), None);
        assert!(configured_method(&cfg, "o/c").is_err());
        assert!(configured_method(&cfg, "o/bad").is_err());
        assert_eq!(configured_method(&json!({}), "o/a").unwrap(), None);
    }
}
