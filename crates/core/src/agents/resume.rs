//! Wake a parked worker, one its CLI retired while it was idle (chief#96), with its conversation: `mu agent start` does
//! it, and "Allow once" for a refused call. Only a parked session: a CLI may start a second copy of one that still runs.
use super::*;
use crate::agent_cli::AgentError;

/// The prompt a resumed worker wakes up with.
fn resume_prompt(cli: &dyn AgentCli, s: &Session) -> String {
    if !s.closed_at.is_empty() {
        return "MUTHUR resumed this session: it had been stopped because MUTHUR was closed. If you were waiting for an answer from MUTHUR, end your turn and wait for MUTHUR's message; otherwise look at what your last steps did, then continue your task.".into();
    }
    format!("MUTHUR resumed this session: {} had stopped it while it was idle. If you were waiting for an answer from MUTHUR, end your turn and wait for MUTHUR's message; otherwise continue your task from its notes.", cli.name())
}

/// How long a resume waits for the resumed session's process.
const RESUME_SECS: u64 = 30;

/// Wake the parked worker of a task, or refuse.
pub fn resume_with(agents: &Agents, ctx: &Ctx, project_id: &str, id: &str, note: Option<&str>) -> Result<Value, String> {
    let _start = crate::status::lock(&crate::status::state_dir(&ctx.home), "worker-launch")?;
    if !ledger::mu_state(&ctx.home)["shutdown"].as_str().unwrap_or("").is_empty() {
        return Err(refuse("a shutdown is in progress - no workers are resumed until `mu shutdown clear`"));
    }
    let p = project(ctx, project_id)?;
    let db = TaskDb::of(&ctx.cfg, p)?;
    let t = show_task(&db, id)?;
    if t.closed() {
        return Err(refuse(format!("{id} is closed - MUTHUR never resumes workers of closed tasks")));
    }
    let reg = sessions::load(&ctx.home)?;
    let live = live_map(agents).map_err(|e| format!("cannot check for running workers: {e}"))?;
    reap(ctx, &reg, &live);
    let reg = sessions::load(&ctx.home)?;
    let Some(s) = reg.iter().filter(|s| s.role == "worker" && s.project == project_id && s.task == id && !s.ended()).max_by(|a, b| a.started_at.cmp(&b.started_at)).cloned() else {
        return Err(refuse(format!("{id} has no registered worker to resume (it was stopped or never started) - start one with mu agent start {project_id} {id}")));
    };
    let cli = agents.of(&s)?;
    if !cli.abilities().resume {
        return Err(refuse(format!("{} cannot resume a session - mu agent start {project_id} {id} starts a new worker, which continues from the task's notes", cli.name())));
    }
    match live_state(&live, &s).as_str() {
        "parked" => {}
        st if is_alive(&live, &s) => {
            return Err(refuse(format!("the worker of {id} still runs ({st}) - {} (its name is {id}); a resume would start a second copy", crate::guide::reach(cli))));
        }
        st => return Err(refuse(format!("the worker of {id} is {st}, not parked - start a new one with mu agent start {project_id} {id} --restart"))),
    }
    let running = super::start::slots_taken(&reg, &live, project_id);
    let max = p["max_parallel"].as_u64().unwrap_or(1) as usize;
    if running >= max {
        return Err(refuse(format!("{project_id} has {running} live worker(s) and max_parallel is {max} - wait for one to finish or stop one")));
    }
    let draft = ledger::Request {
        kind: "resume".into(),
        project: project_id.into(),
        reference: id.into(),
        task: Some(id.into()),
        // `at`: each retirement may need its own resume of the same session (an identical subject counts as a repeat)
        subject: json!({"session": s.session_id, "at": now_iso()}),
        response: "Resume worker".into(),
        ..Default::default()
    };
    crate::action::submit(ctx, draft, true, || wake(agents, ctx, &db, &s, &live, note))
}

/// Resume the parked session `s` and wait until its process runs. The caller holds the launch lock and has checked the rest.
pub(super) fn wake(agents: &Agents, ctx: &Ctx, db: &TaskDb, s: &Session, live: &HashMap<String, Live>, note: Option<&str>) -> Result<Value, String> {
    let cli = agents.of(s)?;
    let short = if s.short_id.is_empty() { get_live(live, &s.session_id).map(|l| l.short_id.clone()).unwrap_or_default() } else { s.short_id.clone() };
    let cwd = PathBuf::from(if s.cwd.is_empty() { db.ws.as_str() } else { s.cwd.as_str() });
    // marked here, for every text and every caller
    let mut text = note.map(str::trim).filter(|n| !n.is_empty()).map_or_else(|| resume_prompt(cli, s), String::from);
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
