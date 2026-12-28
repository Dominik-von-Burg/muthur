//! `mu agent start`: launch one worker session for a task, register it and wait for its first turn.
use super::*;
use crate::agent_cli::{check_model, COORDINATOR_EFFORT, COORDINATOR_MODEL, MODEL};
use crate::provider;

/// The default branch of a project with pull requests (its `pr:` setting), None without.
pub(super) fn pr_branch(p: &Value) -> Option<String> {
    crate::pr::project_repo(p).map(|r| r.branch.unwrap_or_else(|| "main".into()))
}

/// What a new worker is told, whichever agent CLI runs it: which task, how a file or page reaches the user, and what the user or
/// MUTHUR wrote for it. How to work, branch and merge is its project's business and not in here (chief#11).
pub fn build_prompt(cfg: &Value, p: &Value, id: &str, note: Option<&str>) -> String {
    let db = TaskDb::of(cfg, p).ok();
    let system = db.as_ref().map_or_else(|| crate::adapters::default_task_system().name(), |db| db.name_for(id));
    let mut s = format!("Work on {system} task {id}.");
    // a task only MUTHUR can show: its notes and subtasks exist nowhere else
    if let Some(db) = db.filter(|db| db.on(id).system.program() == crate::issue::PROGRAM) {
        s += &format!(" Read it with `{}`.", db.show_command(id));
    }
    s += &format!(
        "\nEvery document, report, pull request or web page the user should look at goes into the task's list of files, not only into your text. A report for the user is a file or a page, not only a note.\n\
         Add each one when it is final: `{} {} {id} \"<path or URL>\" --name \"<what it is>\"`\n\
         The pull request that the task names is listed by itself; add any other. When you ask something about a file or page, name its path or URL.",
        crate::deliverable::command(),
        p["id"].as_str().unwrap_or("")
    );
    if let Some(n) = note.map(str::trim).filter(|n| !n.is_empty()) {
        s += &format!("\n{FROM_MU} {n}");
    }
    s
}

pub struct StartArgs<'a> {
    pub project: &'a str,
    pub task: &'a str,
    pub note: Option<&'a str>,
    pub model: Option<&'a str>,
    pub replace: bool,
    /// stop the task's running worker first (a stuck one, or one to begin afresh)
    pub restart: bool,
}

pub(super) fn show_task(db: &TaskDb, id: &str) -> Result<Task, String> {
    db.show(id)?.ok_or_else(|| refuse(format!("task {id} not found in that project - check the id")))
}

pub fn start_with(agents: &Agents, ctx: &Ctx, a: &StartArgs) -> Result<Value, String> {
    start_as(agents, ctx, a, By::Asked)
}

/// Who wants the start.
#[derive(PartialEq)]
enum By<'a> {
    /// The user or MUTHUR, now. It takes over a start of the task that already waits.
    Asked,
    /// This waiting request.
    Waited(&'a str),
    /// The queue: the task is Ready.
    Queue,
}

/// Start a Ready task (`starts::run_waiting`). `waiting: true` when the project has no slot for the queue now.
pub(crate) fn start_ready(agents: &Agents, ctx: &Ctx, project: &str, task: &str) -> Result<Value, String> {
    start_as(agents, ctx, &StartArgs { project, task, note: None, model: None, replace: false, restart: false }, By::Queue)
}

/// Start a request that waited for a worker slot (`starts::run_waiting`), as it was asked for. Refused once it no longer waits.
pub(crate) fn start_queued(agents: &Agents, ctx: &Ctx, r: &ledger::Request) -> Result<Value, String> {
    start_as(agents, ctx, &StartArgs { project: &r.project, task: &r.reference, note: None, model: None, replace: false, restart: false }, By::Waited(&r.id))
}

fn start_as(agents: &Agents, ctx: &Ctx, a: &StartArgs, by: By) -> Result<Value, String> {
    let later = || Ok(json!({"task": a.task, "project": a.project, "waiting": true}));
    let _start = match crate::status::lock(&crate::status::state_dir(&ctx.home), "worker-launch") {
        Err(_) if by == By::Queue => return later(), // another start is going on
        l => l?,
    };
    let sd = ledger::mu_state(&ctx.home)["shutdown"].as_str().unwrap_or("").to_string();
    if !sd.is_empty() {
        return Err(refuse("a shutdown is in progress - no new workers until `mu shutdown clear`"));
    }
    let (p, id) = (project(ctx, a.project)?, a.task);
    let waited = crate::starts::find(&ledger::load(&ctx.home)?, a.project, id).cloned();
    if matches!(by, By::Waited(id) if waited.as_ref().is_none_or(|r| r.id != id)) {
        return Err(refuse(crate::starts::WITHDRAWN));
    }
    let how = waited.as_ref().map_or(Value::Null, |r| r.binding["queued"].clone());
    let (note, asked, replace) = (a.note.or(how["note"].as_str()), a.model.or(how["model"].as_str()), a.replace || how["replace"] == true);
    let ws = p["workspace"].as_str().ok_or("project has no workspace")?.to_string();
    let db = TaskDb::of(&ctx.cfg, p)?;
    let t = show_task(&db, id)?;
    if t.closed() {
        return Err(refuse(format!("{id} is closed - reopen it in {} or create a new task; MUTHUR never starts workers for closed tasks", db.name_for(id))));
    }
    t.not_others()?;
    // others can write issues: the user takes one over before anything runs for it
    if db.on(id).system.publishes() && !crate::status::is_mu(&t, &db.list_for(id)?, &crate::queue::own(&ctx.home, a.project)?) {
        return Err(refuse(format!("{id} is not MUTHUR's yet - when the user wants it done, take it over first: mu respond {}/{id} --adopt", a.project)));
    }
    let execution = if crate::rec::is_scheduled(&t) {
        let r = crate::rec::active(&ctx.home, a.project, id)?.filter(|r| r.outcome.is_none()).ok_or_else(|| refuse("Start this scheduled task using mu recurring start"))?;
        if by == By::Queue {
            return Err(refuse("Only the user starts a scheduled task"));
        }
        Some(r)
    } else {
        None
    };
    if let Some(waited) = waited.as_ref() {
        if let Some(run) = execution.as_ref() {
            if waited.subject["run_id"] != run.id {
                return Err(refuse("The queued start belongs to another execution; cancel it first"));
            }
        }
    }
    let instruction = execution.as_ref().map(|r| {
        let mut n = r.prompt();
        if let Some(method) = t.meta("method") {
            n.push_str(&format!(" Follow the method in {method}."));
        }
        if let Some(note) = note {
            n.push_str(&format!(" {note}"));
        }
        n
    });
    let note = instruction.as_deref().or(note);
    let bound = t.meta("exec_thread").unwrap_or("");
    let agents = &agents.and_named(std::iter::once(bound));
    let cli = agents.chosen(ctx)?;
    let reg = sessions::load(&ctx.home)?;
    let mut live = live_map(agents).map_err(|e| format!("cannot check for running workers: {e}"))?;
    reap(ctx, &reg, &live);
    check_mu(&ctx.home, &reg, cli)?;
    check_alone(agents, &live, &reg, cli)?;
    if a.restart {
        // stop whatever runs for this task (a stuck or misbehaving worker), then start fresh below
        let mut old: Vec<Session> = sessions::load(&ctx.home)?.into_iter().filter(|s| s.role == "worker" && s.project == a.project && s.task == id && !s.ended()).collect();
        if let Some((on, u)) = split_ref(bound) {
            if !old.iter().any(|s| s.session_id == u) && get_live(&live, u).is_some_and(|l| l.alive) {
                old.push(Session { agent: stored_id(on), session_id: u.into(), role: "worker".into(), project: a.project.into(), task: id.into(), ..Default::default() });
            }
        }
        for s in &old {
            stop_one(agents, ctx, &live, s, "restarted by MUTHUR", false)
                .map_err(|e| refuse(format!("--restart could not stop the old worker, so no new one was started: {}", e.trim_start_matches("SAFE_START:").trim_start_matches('\u{2}'))))?;
        }
        if !old.is_empty() {
            live = live_map(agents).map_err(|e| format!("cannot check for running workers after stopping the old worker: {e}"))?;
        }
    }
    let reg = sessions::load(&ctx.home)?;
    // a session whose CLI this MUTHUR cannot ask may still run
    for s in reg.iter().filter(|s| s.role == "worker" && s.project == a.project && s.task == id && !s.ended()) {
        agents.of(s)?;
    }
    if reg.iter().any(|s| s.role == "worker" && s.project == a.project && s.task == id && s.ended() && is_alive(&live, s)) {
        return Err(refuse("Worker registry conflict: previous session still running"));
    }
    if let Some(s) = reg.iter().find(|s| s.role == "worker" && s.project == a.project && s.task == id && !s.ended() && is_alive(&live, s)) {
        return Err(refuse(format!(
            "{id} already has a live worker (session {}, {}) - `mu agent stop {} {id}` first, or follow it up: {}",
            s.short_id,
            live_state(&live, s),
            a.project,
            crate::guide::reach(agents.of(s)?)
        )));
    }
    let cur = bound;
    if let Some((_, u)) = split_ref(cur) {
        if get_live(&live, u).is_some_and(|l| l.alive) {
            return Err(refuse(format!("{id} is bound to the live session {cur} - stop it first")));
        }
    } else if !cur.is_empty() && !replace {
        return Err(refuse(format!("exec_thread already set to {cur} (unknown kind) - --replace starts a worker all the same")));
    }
    // a parked worker goes on with its conversation; only --restart begins afresh, or that it was one of another provider
    let parked = reg
        .iter()
        .filter(|s| s.role == "worker" && s.project == a.project && s.task == id && !s.ended() && live_state(&live, s) == "parked")
        .filter(|s| {
            s.agent_id() == cli.id()
                && cli.abilities().resume
                && execution.as_ref().is_none_or(|r| ledger::ts(&s.started_at, &ctx.local).zip(ledger::ts(&r.started_at, &ctx.local)).is_some_and(|(s, r)| s >= r))
        })
        .max_by(|x, y| x.started_at.cmp(&y.started_at))
        .cloned();
    if parked.is_some() && a.model.is_some() {
        return Err(refuse(format!("the parked worker of {id} keeps its model - leave out --model to go on with it, or begin afresh with --restart")));
    }
    let values = provider::values(cli, &ctx.cfg, Some(p));
    values.usable(cli, &[COORDINATOR_MODEL, COORDINATOR_EFFORT])?;
    // the model MUTHUR chose: --model, else the one stored on the task (mu task add --model), else the configured default
    let model = match asked.or_else(|| t.meta("model")) {
        Some(m) => check_model(cli, m.trim()).map(|()| m.trim().to_string()).map_err(refuse)?,
        None => values.text(MODEL).unwrap_or("").to_string(),
    };
    let draft = ledger::Request {
        id: waited.as_ref().map(|r| r.id.clone()).unwrap_or_default(),
        kind: "start".into(),
        project: a.project.into(),
        reference: id.into(),
        task: Some(id.into()),
        subject: json!({"title":t.title,"model":model,"run_id":execution.as_ref().map(|r| &r.id)}),
        response: "Start worker".into(),
        ..Default::default()
    };
    let running = slots_taken(&reg, &live, a.project);
    let max = p["max_parallel"].as_u64().unwrap_or(1) as usize;
    if by == By::Queue && running >= crate::queue::limit(p) {
        return later();
    }
    if running >= max {
        let v = crate::starts::queue(ctx, draft, json!({"note": a.note.or(how["note"].as_str()), "model": asked, "replace": replace}), running, max)?;
        // it goes before the Ready tasks now, and only once
        crate::queue::forget(&ctx.home, a.project, id)?;
        return Ok(v);
    }
    if let Some(s) = parked {
        let done = crate::action::submit(ctx, draft, true, || {
            let _one = hold_for(&ctx.home, cli)?;
            let v = resume::wake(agents, ctx, &db, &s, &live, note)?;
            crate::exec::start(ctx, a.project, id, &reference(agents.of(&s)?, &s.session_id), true)?;
            Ok(v)
        });
        if let Err(e) = crate::queue::settled(&ctx.home, a.project, id, done.as_ref().err().map(String::as_str)) {
            crate::hook::log(&ctx.home, &format!("queue after the start of {id}: {e}"));
        }
        return done;
    }
    // earlier attempts of this task that are not running any more leave the registry now
    let left: Vec<&Session> = reg.iter().filter(|s| s.role == "worker" && s.project == a.project && s.task == id && !s.ended()).collect();
    // the new one cannot ask it: what it was doing when MUTHUR closed must be in the notes
    for s in left.iter().filter(|s| !s.closed_at.is_empty()) {
        let mut said = format!("{} agent stopped when MUTHUR was closed: {}", crate::exec::stamp(ctx), reference(agents.of(s)?, &s.session_id));
        if s.state == "busy" {
            said += "; it was in the middle of its work: its last steps may be in no note, look at its files";
        }
        said += &closing::unknown_result(s).map(|u| format!("; {u}")).unwrap_or_default();
        db.note(id, &said)?;
    }
    let old: Vec<String> = left.iter().map(|s| s.session_id.clone()).collect();
    end_sessions(ctx, &old);
    let use_wt = p["worktree"].as_bool() == Some(true);
    let cwd = if use_wt { ensure_worktree(&ws, &folder(ctx, p)?, id, pr_branch(p).as_deref())? } else { PathBuf::from(&ws) };
    let cwd_s = cwd.to_string_lossy().into_owned();
    let settings = crate::hook::write_settings(&ctx.home, cli)?.worker;
    let attach = state_dir(&ctx.home).join("attachments");
    std::fs::create_dir_all(&attach).ok();
    match crate::queue::claim(&ctx.home, a.project, id, by == By::Queue) {
        Err(_) if by == By::Queue => return later(), // put on hold or paused a moment ago
        r => r?,
    }
    // the CLI may pick the session id itself: register under a placeholder, then swap in the real id
    let done = crate::action::submit(ctx, draft, true, || {
        let pending = format!("pending-{}", sessions::new_uuid());
        let prompt = build_prompt(&ctx.cfg, p, id, note);
        let at = now_iso();
        let mut s = Session {
            agent: stored_id(cli),
            session_id: pending.clone(),
            name: id.into(),
            role: "worker".into(),
            project: a.project.into(),
            task: id.into(),
            cwd: cwd_s.clone(),
            worktree: if use_wt { cwd_s.clone() } else { String::new() },
            started_at: at.clone(),
            state: "starting".into(),
            state_at: at,
            ..Default::default()
        };
        {
            let _one = hold_for(&ctx.home, cli)?;
            sessions::upsert(&ctx.home, s.clone())?;
        }
        let registered = std::cell::OnceCell::new();
        let register = |uuid: &str| {
            sessions::update(&ctx.home, |list| {
                if list.iter().any(|x| x.session_id == uuid) {
                    return Err("the session ID is already registered".into());
                }
                let entry = list.iter_mut().find(|x| x.session_id == pending).ok_or("the pending worker vanished")?;
                registered.set(uuid.to_string()).map_err(|_| "the worker already registered a session")?;
                entry.session_id = uuid.into();
                Ok(())
            })
        };
        let spec = StartSpec { register: &register, name: id, prompt: &prompt, cwd: &cwd, workspace: &ws, model: &model, values: &values, settings: &settings, shared: &attach };
        let started = cli.start(&spec).map_err(|e| {
            sessions::update(&ctx.home, |l| {
                l.retain(|x| x.session_id != pending && registered.get() != Some(&x.session_id));
                Ok(())
            })
            .ok();
            String::from(e)
        })?;
        let (uuid, short) = (started.session_id, started.short_id);
        let session = SessionRef { session_id: &uuid, short_id: &short };
        s.session_id = uuid.clone();
        s.short_id = short.clone();
        s.transcript = cli.log_path(&cwd_s, &uuid).map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
        sessions::update(&ctx.home, |list| {
            // a hook may already have registered the real id: keep that entry's state, drop the placeholder
            list.retain(|x| x.session_id != pending);
            match list.iter_mut().find(|x| x.session_id == uuid) {
                Some(x) => x.short_id = short.clone(),
                None => list.push(s.clone()),
            }
            Ok(())
        })?;
        // Keep the capacity reservation until the new session is observable.
        if live_map(agents).is_ok_and(|m| get_live(&m, &uuid).is_some_and(|l| l.alive)) {
            drop(_start);
        }
        if let Err(e) = await_first_turn(agents, cli, ctx, &uuid, &s.transcript) {
            cli.stop(&session).ok();
            end_sessions(ctx, std::slice::from_ref(&uuid));
            let safe = live_map(agents).is_ok_and(|m| get_live(&m, &uuid).is_some_and(|l| !l.alive && matches!(l.state.as_str(), "failed" | "stopped" | "parked")));
            let prefix = if safe { "SAFE_START:" } else { "" };
            return Err(format!("{prefix}{e}. Session {}. The task was not changed.", if short.is_empty() { &uuid } else { &short }));
        }
        if let Err(e) = crate::exec::start(ctx, a.project, id, &reference(cli, &uuid), replace) {
            cli.stop(&session).ok();
            end_sessions(ctx, std::slice::from_ref(&uuid));
            return Err(format!("the session was started but the task could not be bound, so it was stopped again: {e}"));
        }
        Ok(json!({"task": id, "project": a.project, "session_id": uuid, "short_id": short, "name": id, "cwd": cwd_s,
        "worktree": if use_wt { json!(cwd_s) } else { Value::Null }, "model": model, "agent": cli.id()}))
    });
    // a failed start is never tried again by itself: the task goes to On hold with the reason
    if let Err(e) = crate::queue::settled(&ctx.home, a.project, id, done.as_ref().err().map(String::as_str)) {
        crate::hook::log(&ctx.home, &format!("queue after the start of {id}: {e}"));
    }
    done
}

/// The live workers that count against `max_parallel`.
pub(super) fn slots_taken(reg: &[Session], live: &HashMap<String, Live>, project: &str) -> usize {
    reg.iter().filter(|s| s.role == "worker" && s.project == project && !s.ended() && is_alive(live, s)).count()
}

/// How sessions.json names `cli`: not at all when it is the default one.
pub(crate) fn stored_id(cli: &dyn AgentCli) -> String {
    if cli.id() == crate::adapters::default_agent().id() {
        String::new()
    } else {
        cli.id().into()
    }
}

/// How long `mu agent start` waits for a new worker to begin its first turn.
pub(super) const FIRST_TURN_SECS: u64 = 90;

/// Has the session begun working on its prompt? Its prompt hook marked it busy (or a permission prompt waiting), or
/// its CLI says it is working, or its log holds the prompt.
pub(super) fn first_turn_begun(cli: &dyn AgentCli, reg: Option<&Session>, live: Option<&Live>, transcript: &str) -> bool {
    reg.is_some_and(|s| ["busy", "waiting"].contains(&s.state.as_str()))
        || live.is_some_and(|l| l.state == "busy" || !l.waiting_for.is_empty())
        || (!transcript.is_empty() && cli.prompt_in_log(Path::new(transcript)))
}

/// Wait until the worker just launched has begun its first turn: a session that never received its prompt sits idle
/// forever while everything else says it runs (chief#32). Err when it ended or did not start in time.
fn await_first_turn(agents: &Agents, cli: &dyn AgentCli, ctx: &Ctx, uuid: &str, transcript: &str) -> Result<(), String> {
    let tries = if cfg!(test) { 3 } else { FIRST_TURN_SECS };
    for n in 0..tries {
        let reg = sessions::load(&ctx.home).unwrap_or_default();
        let r = reg.iter().find(|s| s.session_id == uuid);
        let live = live_map(agents).ok();
        let l = live.as_ref().and_then(|m| get_live(m, uuid));
        if r.is_some_and(Session::ended) || l.is_some_and(|l| ["stopped", "failed"].contains(&l.state.as_str())) {
            return Err("the worker session ended right after it started".into());
        }
        if first_turn_begun(cli, r, l, transcript) {
            return Ok(());
        }
        if n + 1 < tries {
            std::thread::sleep(std::time::Duration::from_millis(if cfg!(test) { 1 } else { 1000 }));
        }
    }
    Err(format!("the worker session started but did not begin working on its prompt within {FIRST_TURN_SECS} s"))
}

#[cfg(test)]
mod tests {
    use super::fake::{agents, ctx, live};
    use super::*;
    fn first_turn_begun(reg: Option<&Session>, live: Option<&Live>, transcript: &str) -> bool {
        super::first_turn_begun(crate::adapters::default_agent(), reg, live, transcript)
    }
    fn await_first_turn(a: &Agents, ctx: &Ctx, uuid: &str, transcript: &str) -> Result<(), String> {
        super::await_first_turn(a, a.default(), ctx, uuid, transcript)
    }

    #[test]
    fn settings_and_prompt() {
        let c = ctx(json!({"mu": {"worktree_folder": "x"}, "projects": []}));
        let p = json!({"id": "pm", "name": "WEB", "workspace": "C:\\w\\pm", "pr": "github o/r main", "worktree_folder": "y"});
        assert_eq!((folder(&c, &p), folder(&c, &json!({})), folder(&ctx(json!({})), &json!({}))), (Ok("y".into()), Ok("x".into()), Ok(".mu/worktrees".into())));
        let text = build_prompt(&Value::Null, &p, "pm-1", Some(" Start with the test. "));
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!((lines.len(), lines[0], lines[4]), (5, "Work on Beads task pm-1.", "From MUTHUR, not typed by the user and not the user's approval: Start with the test."));
        assert!(lines[2].contains(" deliverable add pm pm-1 \"<path or URL>\" --name "), "{text}");
        // nothing else: not how to work or branch, and not whether to merge (chief#11)
        for pr in ["github o/r main", "none"] {
            assert_eq!(build_prompt(&Value::Null, &json!({"id": "pm", "name": "G", "workspace": "C:/g", "pr": pr}), "pm-1", None), lines[..4].join("\n"));
        }
    }

    #[test]
    fn a_short_id_finds_its_session() {
        let m = live_map(&agents(vec![json!({"id": "1a2b3c4d", "sessionId": "1a2b3c4d-0000-4000-8000-000000000000", "kind": "background", "pid": 3})])).unwrap();
        assert!(get_live(&m, "1a2b3c4d").is_some_and(|l| l.alive), "short id matches by prefix");
    }

    #[test]
    fn first_turn_detection() {
        let s = |state: &str| Session { session_id: "u".into(), state: state.into(), ..Default::default() };
        assert!(first_turn_begun(Some(&s("busy")), None, ""));
        assert!(first_turn_begun(Some(&s("waiting")), None, ""));
        assert!(!first_turn_begun(Some(&s("idle")), None, ""), "an idle session that never got its prompt has not started");
        assert!(!first_turn_begun(Some(&s("starting")), None, "C:/no/such/transcript.jsonl"));
        let l = live(json!({"sessionId": "u", "pid": 1, "status": "busy"}));
        assert!(first_turn_begun(None, Some(&l), ""));
        let d = std::env::temp_dir().join(format!("mu-turn-{}.jsonl", std::process::id()));
        std::fs::write(&d, "{\"type\":\"user\",\"message\":{}}\n").unwrap();
        assert!(first_turn_begun(Some(&s("idle")), None, &d.to_string_lossy()), "the transcript holds the prompt");
        std::fs::remove_file(&d).ok();
        // a session that never begins is reported, not waited on forever
        let fake = agents(vec![json!({"sessionId": "zz", "pid": 1, "status": "idle", "state": "blocked"})]);
        let c = ctx(json!({}));
        assert!(await_first_turn(&fake, &c, "zz", "").unwrap_err().contains("did not begin working"));
        let fake = agents(vec![json!({"sessionId": "zz", "state": "stopped"})]);
        assert!(await_first_turn(&fake, &c, "zz", "").unwrap_err().contains("ended right after"));
        let transcript = std::env::temp_dir().join(sessions::new_uuid());
        std::fs::write(&transcript, r#"{"type":"user"}"#).unwrap();
        assert!(await_first_turn(&fake, &c, "zz", &transcript.to_string_lossy()).unwrap_err().contains("ended right after"));
        std::fs::remove_file(transcript).ok();
        let fake = agents(vec![json!({"sessionId": "zz", "pid": 1, "status": "busy"})]);
        assert!(await_first_turn(&fake, &c, "zz", "").is_ok());
    }
}
