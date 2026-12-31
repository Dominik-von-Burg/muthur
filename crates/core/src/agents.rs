//! Background sessions of an agent CLI as workers: `mu agent start|list|resume|stop`, `mu doctor`.
//! One session per task attempt. sessions.json only binds sessions to tasks; the CLI (`agent_cli::AgentCli::list`) says
//! what is alive.
mod allowed;
pub mod closing;
mod doctor;
#[cfg(test)]
mod fake;
mod list;
mod live;
mod provider_change;
mod resume;
mod stalled;
mod start;
mod tell;
mod worktree;

pub use allowed::tell_allowed;
pub(crate) use list::stop_finished;
pub use list::{list_from, stop_session, stop_task, stop_with};
pub use live::{brought_up, current_workers, is_live, joined, live_map, live_mu, session_state, worker_states, Agents};
pub use provider_change::{change_provider, Change};
pub(crate) use provider_change::{check_before_mu, check_no_session_elsewhere, hold, hold_for};
pub use resume::resume_with;
pub use stalled::{reported, stalled};
pub(crate) use start::{start_queued, start_ready, stored_id};
pub use start::{start_with, StartArgs};
pub(crate) use worktree::check_folder;
pub use worktree::norm_path;

/// What stands before every text MUTHUR puts into a session's start or resume prompt. The agent CLI stores such a prompt
/// like one the user typed, so without it MUTHUR's words could pass for the user's own yes.
const FROM_MU: &str = "From MUTHUR, not typed by the user and not the user's approval:";

use doctor::*;
use list::*;
use live::*;
use provider_change::{check_alone, check_mu};
use start::*;
use worktree::*;

use crate::agent_cli::{reference, split_ref, AgentCli, Live, ResumeSpec, SessionRef, StartSpec};
use crate::call::Call;
use crate::cmd;
use crate::sessions::{self, Session};
use crate::status::{self, state_dir, Ctx};
use crate::task_system::{Task, TaskDb};
use crate::{ledger, refuse, run_raw, usage};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

/// A registered session that its CLI does not list is only reaped after this many seconds (launch race).
const GRACE_SECS: i64 = 90;

pub(super) fn now_iso() -> String {
    jiff::Timestamp::now().to_string()
}

pub(super) fn age_secs(ts: &str) -> i64 {
    ts.parse::<jiff::Timestamp>().map_or(i64::MAX, |t| jiff::Timestamp::now().as_second() - t.as_second())
}

pub(super) fn end_sessions(ctx: &Ctx, ids: &[String]) {
    if ids.is_empty() {
        return;
    }
    let at = now_iso();
    let ended = sessions::update(&ctx.home, |list| {
        let mut v = vec![];
        for s in list.iter_mut().filter(|s| ids.contains(&s.session_id) && !s.ended()) {
            s.state = "ended".into();
            s.ended_at = at.clone();
            s.state_at = at.clone();
            v.push(s.clone());
        }
        Ok(v)
    });
    for s in ended.unwrap_or_default() {
        crate::permit::session_ended(&ctx.home, &s.session_id);
        usage::snapshot_session(&ctx.home, &s).ok();
    }
}

/// Mark registered workers ended whose session its CLI no longer lists (or lists as stopped/failed). Parked sessions stay
/// (retired while idle, or stopped when MUTHUR closed; `mu agent start` wakes them), and so do those of a CLI this MUTHUR does not know. Returns the ended
/// session ids. `reg`: the registry from before the CLIs were asked; what changed since then says more than their answer.
pub(super) fn reap(ctx: &Ctx, reg: &[Session], live: &HashMap<String, Live>) -> Vec<String> {
    let now = sessions::load(&ctx.home).unwrap_or_default();
    let gone: Vec<String> = reg
        .iter()
        .filter(|s| s.role == "worker" && !s.ended() && !is_alive(live, s) && live_state(live, s) != "parked")
        .filter(|s| crate::adapters::agent(s.agent_id()).is_some())
        .filter(|s| age_secs(&s.started_at) > GRACE_SECS)
        .filter(|s| now.iter().any(|n| n.session_id == s.session_id && n.state_at == s.state_at && n.started_at == s.started_at))
        .map(|s| s.session_id.clone())
        .collect();
    end_sessions(ctx, &gone);
    gone
}

pub(super) fn project<'a>(ctx: &'a Ctx, id: &str) -> Result<&'a Value, String> {
    ctx.cfg["projects"].as_array().into_iter().flatten().find(|p| p["id"] == id).ok_or_else(|| {
        let ids: Vec<&str> = ctx.cfg["projects"].as_array().into_iter().flatten().filter_map(|p| p["id"].as_str()).collect();
        refuse(format!("unknown project {id} - known: {}; check the id in projects.yaml", ids.join(", ")))
    })
}

/// `key`: the project entry, else the top-level `mu:` block, else the default.
pub fn setting(ctx: &Ctx, p: &Value, key: &str, default: &str) -> String {
    [&p[key], &ctx.cfg["mu"][key]].into_iter().find_map(|v| v.as_str().filter(|s| !s.is_empty())).unwrap_or(default).to_string()
}

fn in_use() -> Result<(Ctx, Agents<'static>), String> {
    let ctx = status::load()?;
    let agents = Agents::in_use(&ctx.home, &ctx.cfg);
    Ok((ctx, agents))
}

/// `mu doctor`.
pub fn check_up(call: &Call) -> Result<Value, String> {
    let ctx = match status::load() {
        // the check-up must also work when that is what is wrong
        Err(_) if status::projects_lost(&status::find_home()).is_some() => {
            Ctx { home: status::find_home(), cfg: json!({"projects": []}), local: jiff::tz::TimeZone::UTC, now: jiff::Timestamp::now(), by: Default::default() }
        }
        loaded => loaded?,
    };
    let v = doctor(&Agents::in_use(&ctx.home, &ctx.cfg), &ctx);
    if v["ok"] != true {
        call.exit(1);
    }
    Ok(v)
}

pub fn models() -> Result<Value, String> {
    let ctx = status::load()?;
    let cli = crate::provider::chosen_agent(&ctx.cfg)?;
    let wording = cli.wording();
    match cli.worker_models()? {
        Some(models) => Ok(json!({"agent": cli.id(), "models": models})),
        None => Ok(json!({"agent": cli.id(), "model_examples": wording.models.split('|').collect::<Vec<_>>(), "guide": wording.model_help})),
    }
}

pub fn start_worker(c: &cmd::AgentStart) -> Result<Value, String> {
    let (ctx, agents) = in_use()?;
    let (Some(project), Some(task)) = (c.project.as_deref(), c.task.as_deref()) else {
        return Err(refuse("usage: mu agent start <project> <task-id> - see mu agent start --help"));
    };
    start_with(&agents, &ctx, &StartArgs { project, task, note: c.note.as_deref(), model: c.model.as_deref(), effort: c.effort.as_deref(), replace: c.replace || c.restart, restart: c.restart })
}

pub fn start_waiting() -> Result<Value, String> {
    let (ctx, agents) = in_use()?;
    crate::starts::run_waiting(&agents, &ctx)
}

pub fn show(c: &cmd::AgentList) -> Result<Value, String> {
    let (ctx, agents) = in_use()?;
    let readings = status::recent(&ctx, &status::task_projects(&ctx), Some(&agents), c.fresh);
    let mut v = list_from(&agents, &ctx, &readings, None)?;
    v["read"] = readings.age(&ctx);
    Ok(if c.json { v } else { Value::String(status::with_age(&list_text(&v), &v["read"])) })
}

pub fn tell_worker(c: &cmd::AgentTell) -> Result<Value, String> {
    let (ctx, agents) = in_use()?;
    let (Some(project), Some(task), Some(text)) = (c.project.as_deref(), c.task.as_deref(), c.text.as_deref().map(str::trim).filter(|t| !t.is_empty())) else {
        return Err(refuse("usage: mu agent tell <project> <task-id> \"<message>\""));
    };
    tell::tell_with(&agents, &ctx, project, task, text)
}

pub fn stop(c: &cmd::AgentStop, call: &Call) -> Result<Value, String> {
    let (ctx, agents) = in_use()?;
    let target = match (c.all, c.project.as_deref(), c.task.as_deref()) {
        (true, None, None) => None,
        (false, Some(p), Some(id)) => Some((p, id)),
        _ => return Err(refuse("usage: mu agent stop <project> <task-id> [--reason T]   or   mu agent stop --all")),
    };
    let v = stop_with(&agents, &ctx, target, c.reason.as_deref().unwrap_or("stopped by MUTHUR"))?;
    if v["errors"].as_array().is_some_and(|e| !e.is_empty()) {
        call.exit(1);
    }
    Ok(v)
}
