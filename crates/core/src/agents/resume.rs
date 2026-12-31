//! Wake a parked worker, one its CLI retired while it was idle (chief#96), with its conversation: `mu agent start` does
//! it. Only a parked session: a CLI may start a second copy of one that still runs.
use super::*;
use crate::agent_cli::AgentError;

/// Give the worker the reason for a resume, not instructions for how to continue.
fn resume_prompt(s: &Session) -> String {
    if !s.closed_at.is_empty() {
        "MUTHUR resumed this session after MUTHUR was closed.".into()
    } else {
        "MUTHUR resumed this session after it was stopped while idle.".into()
    }
}

/// How long a resume waits for the resumed session's process.
const RESUME_SECS: u64 = 30;

/// Resume the parked session `s` and wait until its process runs. The caller holds the launch lock and has checked the rest.
pub(super) fn wake(agents: &Agents, ctx: &Ctx, db: &TaskDb, s: &Session, live: &HashMap<String, Live>, note: Option<&str>) -> Result<Value, String> {
    let cli = agents.of(s)?;
    let short = if s.short_id.is_empty() { get_live(live, &s.session_id).map(|l| l.short_id.clone()).unwrap_or_default() } else { s.short_id.clone() };
    let cwd = PathBuf::from(if s.cwd.is_empty() { db.ws.as_str() } else { s.cwd.as_str() });
    // marked here, for every text and every caller
    let mut text = note.map(str::trim).filter(|n| !n.is_empty()).map_or_else(|| resume_prompt(s), String::from);
    if !s.closed_at.is_empty() {
        text += "\nA permission you had asked for and not used is over: if you still need it, ask again. Check the actual outcome of any interrupted approved action before retrying; ask MUTHUR for a new approval when needed.";
        text += &closing::unknown_result(s).map(|u| format!(" Of what you were doing the {u}: do not run it again unless MUTHUR tells you to.")).unwrap_or_default();
    }
    let prompt = format!("{FROM_MU} {text}");
    let settings = crate::hook::write_settings(&ctx.home, cli).map_err(AgentError::NothingChanged)?.worker;
    let values = crate::provider::values(cli, &ctx.cfg, project(ctx, &s.project).ok());
    // from here on its hooks speak for it again
    let set = |closed_at: &str, acting: &str| {
        sessions::update(&ctx.home, |list| {
            list.iter_mut().filter(|x| x.session_id == s.session_id).for_each(|x| (x.closed_at, x.acting) = (closed_at.into(), acting.into()));
            Ok(())
        })
    };
    set("", "")?;
    let resumed = cli.resume(&ResumeSpec {
        session: SessionRef { session_id: &s.session_id, short_id: &short },
        cwd: &cwd,
        prompt: &prompt,
        values: &values,
        settings: &settings,
        shared: &state_dir(&ctx.home).join("attachments"),
    });
    if resumed.is_err() {
        set(&s.closed_at, &s.acting)?;
    }
    resumed?;
    if !await_alive(agents, &s.session_id) {
        return Err(format!("the worker {short} was resumed but its process did not start within {RESUME_SECS} s - check mu agent list"));
    }
    let at = now_iso();
    sessions::update(&ctx.home, |list| {
        if let Some(x) = list.iter_mut().find(|x| x.session_id == s.session_id) {
            x.state = "busy".into();
            x.state_at = at.clone();
            x.waiting_for.clear();
        }
        Ok(())
    })?;
    db.note(&s.task, &format!("{} agent resumed: {}", crate::exec::stamp(ctx), reference(cli, &s.session_id)))?;
    Ok(json!({"task": s.task, "project": s.project, "session_id": s.session_id, "short_id": short, "resumed": true}))
}

/// Wait until its CLI lists a running process for the session.
fn await_alive(agents: &Agents, uuid: &str) -> bool {
    let tries = if cfg!(test) { 3 } else { RESUME_SECS };
    for n in 0..tries {
        if live_map(agents).is_ok_and(|m| get_live(&m, uuid).is_some_and(|l| l.alive)) {
            return true;
        }
        if n + 1 < tries {
            std::thread::sleep(std::time::Duration::from_millis(if cfg!(test) { 1 } else { 1000 }));
        }
    }
    false
}
