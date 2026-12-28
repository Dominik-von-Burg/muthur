//! `mu agent list` and `mu agent stop`: the workers MUTHUR knows, what is wrong with them, and ending them.
use super::*;
use crate::agent_cli::AgentError;

pub(super) fn pending_requests(ctx: &Ctx, project: &str, task: &str) -> usize {
    ledger::open_for_task(&ctx.home, project, task).map_or(0, |v| v.len())
}

/// The workers, from what was read of the task systems and of `agents`. `only`: the workers of this project.
pub fn list_from(agents: &Agents, ctx: &Ctx, readings: &status::Readings, only: Option<&str>) -> Result<Value, String> {
    let listed = readings.sessions.clone().ok_or("the sessions were not listed yet")?;
    let (mut live, registered) = (listed.live?, listed.registered?);
    let reaped = reap(ctx, &registered, &live);
    let mut reg: Vec<Session> = registered.into_iter().filter(|s| s.role == "worker" && only.is_none_or(|p| s.project == p)).collect();
    reg.iter_mut().filter(|s| reaped.contains(&s.session_id)).for_each(|s| s.state = "ended".into());
    let (mut rows, mut problems, mut errors) = (BTreeMap::<(String, String), Value>::new(), vec![], vec![]);
    let mut issues_by: HashMap<String, &[Task]> = HashMap::new();
    // what could not be read: a whole project (true), or some of its tasks (false)
    let mut unread: HashMap<String, bool> = HashMap::new();
    for p in status::task_projects(ctx).into_iter().filter(|p| only.is_none_or(|o| p["id"] == o)) {
        let pid = p["id"].as_str().unwrap_or("");
        let read = readings.projects.get(pid).map_or_else(|| Err("its tasks were not read yet".into()), |r| r.tasks.as_ref().map_err(String::clone));
        match read.and_then(|r| Ok((r, TaskDb::of(&ctx.cfg, p)?))) {
            Ok((r, db)) => {
                // workers run for tasks of its task system, which has none at all: not the list they were started from
                let own = |t: &str| !db.others.iter().any(|(s, ws)| s.owns(ws, t));
                let lost = !db.system.unread(&db.ws) && !r.tasks.iter().any(|t| own(&t.id)) && reg.iter().any(|s| s.project == pid && !s.ended() && is_alive(&live, s) && own(&s.task));
                if lost {
                    unread.insert(pid.to_string(), true);
                    errors.push(json!({"project": pid, "error": "its task list came back empty while workers of it run"}));
                } else if r.partial {
                    unread.insert(pid.to_string(), false);
                }
                errors.extend(r.trouble.as_ref().map(|e| json!({"project": pid, "error": e})));
                issues_by.insert(pid.to_string(), &r.tasks);
            }
            Err(e) => {
                unread.insert(pid.to_string(), true);
                errors.push(json!({"project": pid, "error": e}));
            }
        }
    }
    // a task that is not in the lists says nothing while its list could not be read
    let unknown = |project: &str| unread.contains_key(project);
    // a task may name a session of a CLI nothing else uses any more
    let named = agents.and_named(issues_by.values().copied().flatten().filter(|i| ["in_progress", "blocked"].contains(&i.status.as_str())).filter_map(|i| i.meta("exec_thread")));
    if named.iter().count() > agents.iter().count() {
        live = live_map(&named)?;
    }
    let permits = crate::permit::open(&ctx.home);
    // A prompt can arrive after the CLI's last listing. The open request is evidence of the wait.
    for p in permits.iter().filter(|p| p.prompt) {
        if let Some(l) = live.get_mut(&p.session_id).filter(|l| l.alive) {
            l.waiting_for = "permission prompt".into();
        }
    }
    let issue = |project: &str, task: &str| issues_by.get(project).and_then(|v| v.iter().find(|i| i.id == task));
    let row = |project: &str, task: &str, s: Option<&Session>| {
        let i = issue(project, task);
        let l = s.and_then(|s| live_of(&live, s));
        json!({"project": project, "task": task, "title": i.map(|i| i.title.as_str()),
            "task_status": i.map(|i| i.status.as_str()),
            "session_id": s.map(|s| s.session_id.as_str()), "short_id": s.map(|s| s.short_id.as_str()),
            "live": s.map_or("gone".to_string(), |s| live_state(&live, s)), "alive": l.is_some_and(|l| l.alive),
            "waitingFor": l.map(|l| l.waiting_for.as_str()).filter(|w| !w.is_empty()),
            "started_at": s.map(|s| live.get(&s.session_id).map(|l| &l.started_at).filter(|x| !x.is_empty()).unwrap_or(&s.started_at)),
            "stopped_by_closing": s.is_some_and(|s| !s.closed_at.is_empty() && !is_alive(&live, s)),
            "pending_requests": pending_requests(ctx, project, task)})
    };
    for s in reg.iter().filter(|s| !s.ended()) {
        let r = row(&s.project, &s.task, Some(s));
        // a registered worker that was retired while its task is still in_progress (the loop below skips registered tasks)
        // one that was stopped when MUTHUR closed is no problem: `mu startup` names it
        if r["live"] == "parked" && r["task_status"] == "in_progress" && r["stopped_by_closing"] != true {
            problems.push(parked_problem(&s.project, &s.task, &s.session_id, s.agent_id(), true));
        }
        rows.insert((s.project.clone(), format!("{}#{}", s.task, s.session_id)), r);
    }
    for (pid, list) in &issues_by {
        for i in list.iter().filter(|i| i.status == "in_progress") {
            let (id, thread) = (i.id.as_str(), i.meta("exec_thread").unwrap_or(""));
            let Some((cli, uuid)) = split_ref(thread) else {
                continue;
            };
            if rows.keys().any(|(p, k)| p == pid && k.starts_with(&format!("{id}#"))) {
                continue;
            }
            let s = reg.iter().find(|s| s.session_id == uuid || (uuid.len() == 8 && s.session_id.starts_with(uuid)));
            let mut r = row(pid, id, s);
            if s.is_none() {
                r["session_id"] = json!(uuid);
                r["live"] = json!(get_live(&live, uuid).map_or("gone".to_string(), |l| l.state.clone()));
                r["alive"] = json!(get_live(&live, uuid).is_some_and(|l| l.alive));
            }
            let alive = r["alive"] == true;
            let state = r["live"].as_str().unwrap_or("").to_string();
            if !alive && state == "parked" {
                problems.push(parked_problem(pid, id, uuid, cli.id(), s.is_some()));
            } else if !alive {
                problems.push(json!({"kind": "dead", "project": pid, "task": id, "session_id": uuid, "detail": format!("task is in_progress but its session is {state}")}));
            }
            rows.insert((pid.clone(), format!("{id}#{uuid}")), r);
        }
    }
    let mut per_task: HashMap<(String, String), Vec<&Session>> = HashMap::new();
    for s in reg.iter().filter(|s| !s.ended() && is_alive(&live, s)) {
        per_task.entry((s.project.clone(), s.task.clone())).or_default().push(s);
    }
    for ((pid, task), v) in &per_task {
        let found = issue(pid, task);
        let open = found.is_some_and(|i| !i.closed());
        for s in v {
            // an orphan needs evidence: its task was read and is closed, or its project's tasks were read and it is not among them
            if found.is_none() && unknown(pid) {
                problems.push(json!({"kind": "unchecked", "project": pid, "task": task, "session_id": s.session_id,
                    "detail": "the project's tasks could not be read, so whether this worker's task is still open is unknown. It keeps running; nothing was stopped"}));
            } else if !open {
                problems.push(json!({"kind": "orphan", "project": pid, "task": task, "session_id": s.session_id, "detail": "live session whose task is closed or does not exist"}));
            }
            if age_secs(&s.started_at) > FIRST_TURN_SECS as i64 && agents.of(s).is_ok_and(|a| !first_turn_begun(a, None, None, &s.transcript)) && ["starting", "idle"].contains(&s.state.as_str()) {
                problems.push(json!({"kind": "not_started", "project": pid, "task": task, "session_id": s.session_id, "detail": format!("the session never began working on its prompt: mu agent start {pid} {task} --restart begins afresh")}));
            }
            if live_of(&live, s).is_some_and(|l| l.waiting_for.contains("permission")) {
                problems.push(json!({"kind": "waiting_permission", "project": pid, "task": task, "session_id": s.session_id, "detail": crate::permit::PROMPT_SENTENCE}));
            }
        }
        if v.len() > 1 {
            problems.push(json!({"kind": "duplicate", "project": pid, "task": task, "session_id": v.iter().map(|s| s.session_id.as_str()).collect::<Vec<_>>().join(","), "detail": "two live sessions for one task"}));
        }
    }
    // what its own safety check refused: the user's to allow, in the app or in the worker's terminal
    for p in permits.into_iter().filter(|p| !p.prompt) {
        if let Some(s) = reg.iter().find(|s| s.session_id == p.session_id && !s.ended()) {
            let cli = agents.of(s).map_or("its agent CLI", |a| a.name());
            problems.push(json!({"kind": "refused", "project": p.project, "task": p.task, "session_id": p.session_id, "detail": crate::permit::sentence(cli, &p)}));
        }
    }
    let recorded = crate::tasks::Recorded::load(&ctx.home)?;
    for (pid, issues) in &issues_by {
        for task in super::stalled::unasked(&ctx.home, pid, issues, &reg, &live, &recorded) {
            let session = rows.values().find(|r| r["project"] == pid.as_str() && r["task"] == task.as_str()).map(|r| r["session_id"].clone());
            problems.push(json!({"kind": "unasked", "project": pid, "task": task, "session_id": session,
                "detail": format!("the task is waiting, but nothing says for what: no question for the user is open (mu ask {pid} {task} ...), no other task and no date (mu task wait)")}));
        }
    }
    let named = live_mu(&live);
    if named.len() > 1 {
        let ids: Vec<String> = named.iter().map(|l| format!("{} ({}{})", l.session_id, l.kind, if l.short_id.is_empty() { String::new() } else { format!(" {}", l.short_id) })).collect();
        problems.push(json!({"kind": "duplicate_mu", "project": "", "task": "", "session_id": named.iter().map(|l| l.session_id.as_str()).collect::<Vec<_>>().join(","),
            "detail": format!("{} live sessions are named muthur, so workers' messages to MUTHUR may go to the wrong one: {}. Keep the one mu-app started (mu startup stops background ones; close other MUTHUR terminals)", named.len(), ids.join(", "))}));
    }
    let mut unread: Vec<&String> = unread.iter().filter(|(_, whole)| **whole).map(|(p, _)| p).collect();
    unread.sort();
    Ok(json!({"agents": rows.into_values().collect::<Vec<_>>(), "problems": problems, "reaped": reaped, "errors": errors, "unread": unread}))
}

/// An idle worker without a process. `known`: the registry has its session, so `mu agent start` wakes that conversation. Otherwise
/// (a session MUTHUR does not know, e.g. after a move with fresh state) `mu agent start` starts a new worker in the same folder.
pub(super) fn parked_problem(project: &str, task: &str, session_id: &str, agent: &str, known: bool) -> Value {
    let cli = crate::adapters::agent(agent);
    let name = cli.map_or("its agent CLI", |a| a.name());
    let detail = if !known {
        format!("{name} ended the worker's process while it was idle, and MUTHUR does not know its session: `mu agent start {project} {task}` starts a new worker in the same folder. The files are kept, the old conversation is not; the new one continues from the task's notes")
    } else if cli.is_some_and(|a| a.abilities().resume) {
        format!("{name} ended the worker's process while it was idle and kept its conversation: {} goes on with it", crate::guide::wake(project, task))
    } else {
        format!("the worker's process ended while it was idle and {name} cannot resume it: `mu agent start {project} {task}` starts a new one, which continues from the task's notes")
    };
    json!({"kind": "parked", "project": project, "task": task, "session_id": session_id, "detail": detail})
}

pub(super) fn list_text(v: &Value) -> String {
    let mut out = String::new();
    for a in v["agents"].as_array().into_iter().flatten() {
        let w = a["waitingFor"].as_str().map(|w| format!(" ({w})")).unwrap_or_default();
        out += &format!(
            "{}:{}  {}{w}  session {}  task {}  requests {}  started {}\n",
            a["project"].as_str().unwrap_or(""),
            a["task"].as_str().unwrap_or(""),
            a["live"].as_str().unwrap_or(""),
            a["short_id"].as_str().filter(|s| !s.is_empty()).or(a["session_id"].as_str()).unwrap_or("-"),
            a["task_status"].as_str().unwrap_or("?"),
            a["pending_requests"],
            a["started_at"].as_str().unwrap_or("-")
        );
        if let Some(t) = a["title"].as_str() {
            out += &format!("    {t}\n");
        }
    }
    if out.is_empty() {
        out = "no workers\n".into();
    }
    for p in v["problems"].as_array().into_iter().flatten() {
        out += &format!("PROBLEM {} {}:{} - {}\n", p["kind"].as_str().unwrap_or(""), p["project"].as_str().unwrap_or(""), p["task"].as_str().unwrap_or(""), p["detail"].as_str().unwrap_or(""));
    }
    for e in v["errors"].as_array().into_iter().flatten() {
        out += &format!("error {}: {}\n", e["project"].as_str().unwrap_or(""), e["error"].as_str().unwrap_or(""));
    }
    out
}

pub(super) fn stop_one(agents: &Agents, ctx: &Ctx, live: &HashMap<String, Live>, s: &Session, reason: &str, clean: bool) -> Result<String, String> {
    let cli = agents.of(s)?;
    let short = if s.short_id.is_empty() { live_of(live, s).map(|l| l.short_id.clone()).unwrap_or_default() } else { s.short_id.clone() };
    // only a session whose process runs needs stopping; a parked, stopped or gone one has nothing left to stop (chief#96)
    if is_alive(live, s) {
        let why = match cli.stop(&SessionRef { session_id: &s.session_id, short_id: &short }) {
            Ok(()) => String::new(),
            // not even asked: never record a stop that did not happen
            Err(e @ (AgentError::Refused(_) | AgentError::Unsupported(_))) => return Err(e.into()),
            Err(AgentError::NothingChanged(e) | AgentError::Failed(e)) => format!(": {e}"),
        };
        if !confirm_stopped(agents, s) {
            let help = Some(cli.stop_help()).filter(|h| !h.is_empty()).map(|h| format!("{h}, then retry")).unwrap_or("Retry".into());
            // SAFE_START: verified that nothing changed, so `mu agent stop` may be tried again (action::submit)
            return Err(format!(
                "SAFE_START:{}",
                refuse(format!("worker {} still runs{why}. Nothing was recorded. {help} `mu agent stop {} {}`", if short.is_empty() { &s.session_id } else { &short }, s.project, s.task))
            ));
        }
    }
    end_sessions(ctx, std::slice::from_ref(&s.session_id));
    let mut wt = String::new();
    if let Ok(ws) = crate::exec::workspace(ctx, &s.project) {
        let uses_wt = ctx.cfg["projects"].as_array().into_iter().flatten().any(|p| p["id"] == s.project.as_str() && p["worktree"].as_bool() == Some(true));
        if clean && uses_wt && !s.worktree.is_empty() {
            wt = remove_worktree(&ws, Path::new(&s.worktree));
        }
        let mut note = format!("{} agent stopped: {} ({reason})", crate::exec::stamp(ctx), reference(cli, &s.session_id));
        if live_state(live, s) == "busy" {
            note += "; it was in the middle of its work: its last steps may be in no note, look at its files";
        }
        if !wt.is_empty() {
            note += &format!("; {wt}");
        }
        crate::exec::tasks(ctx, &s.project)?.note(&s.task, &note)?;
    }
    Ok(wt)
}

/// Has the session's process ended? A stop may return before the process is gone: look again for a few seconds.
fn confirm_stopped(agents: &Agents, s: &Session) -> bool {
    let tries = if cfg!(test) { 2 } else { 6 };
    for n in 0..tries {
        if live_map(agents).is_ok_and(|m| !is_alive(&m, s)) {
            return true;
        }
        if n + 1 < tries {
            std::thread::sleep(std::time::Duration::from_millis(if cfg!(test) { 1 } else { 1000 }));
        }
    }
    false
}

pub fn stop_with(agents: &Agents, ctx: &Ctx, target: Option<(&str, &str)>, reason: &str) -> Result<Value, String> {
    let live = live_map(agents)?;
    let mut list: Vec<Session> = sessions::load(&ctx.home)?.into_iter().filter(|s| s.role == "worker" && !s.ended()).collect();
    if let Some((p, t)) = target {
        list.retain(|s| s.project == p && s.task == t);
        if list.is_empty() {
            return Err(refuse(format!("no running worker for {p}:{t} - see mu agent list")));
        }
    }
    let (mut stopped, mut errors) = (vec![], vec![]);
    for s in &list {
        let draft = ledger::Request {
            kind: "stop".into(),
            project: s.project.clone(),
            reference: s.task.clone(),
            task: Some(s.task.clone()),
            response: reason.into(),
            subject: json!({"session":s.session_id}),
            ..Default::default()
        };
        match crate::action::submit(ctx, draft, true, || stop_one(agents, ctx, &live, s, reason, true).map(|wt| json!({"worktree":wt}))).map(|v| v["worktree"].clone()) {
            Ok(wt) => stopped.push(json!({"project": s.project, "task": s.task, "session_id": s.session_id, "worktree": wt})),
            Err(e) => errors.push(json!({"project": s.project, "task": s.task, "session_id": s.session_id, "error": e})),
        }
    }
    Ok(json!({"stopped": stopped, "errors": errors}))
}

/// Stop the workers of one task. Err: one may still run.
pub fn stop_task(agents: &Agents, ctx: &Ctx, project: &str, task: &str, reason: &str) -> Result<(), String> {
    let v = stop_with(agents, ctx, Some((project, task)), reason)?;
    v["errors"][0]["error"].as_str().map_or(Ok(()), |e| Err(e.trim_start_matches("SAFE_START:").trim_start_matches('\u{2}').to_string()))
}

/// Stop the workers that have nothing left to do: their task was read and is closed, and they are at rest. Not one of two
/// workers of a task: `mu startup` sorts those out. Returns their tasks; one that could not be stopped is tried again next time.
pub(crate) fn stop_finished(agents: &Agents, ctx: &Ctx) -> Result<Vec<String>, String> {
    stop_resting(agents, ctx, |s| {
        if crate::observe::hangs(&s.project) {
            return false;
        }
        let Ok(db) = crate::exec::tasks(ctx, &s.project) else { return false };
        let Ok(Some(t)) = db.exactly(&s.task) else { return false };
        if t.closed() {
            return true;
        }
        t.status == "open"
            && crate::rec::latest(&ctx.home, &s.project, &s.task).is_ok_and(|r| {
                r.is_some_and(|r| r.finished_at.as_deref().and_then(|a| crate::ledger::ts(a, &ctx.local)).zip(crate::ledger::ts(&s.started_at, &ctx.local)).is_some_and(|(a, b)| a >= b))
            })
    })
}

fn stop_resting(agents: &Agents, ctx: &Ctx, closed: impl Fn(&Session) -> bool) -> Result<Vec<String>, String> {
    let live = live_map(agents)?;
    let running = || Ok::<Vec<Session>, String>(sessions::load(&ctx.home)?.into_iter().filter(|s| s.role == "worker" && !s.ended()).collect());
    let reg: Vec<Session> = running()?.into_iter().filter(|s| is_alive(&live, s)).collect();
    let mut stopped = vec![];
    for s in reg.iter().filter(|s| at_rest(&live, s) && reg.iter().filter(|o| o.project == s.project && o.task == s.task).count() == 1) {
        if !closed(s) {
            continue;
        }
        // reading the task and stopping the one before took a while: somebody may have given it work since
        let live = live_map(agents)?;
        let Some(s) = running()?.into_iter().find(|x| x.session_id == s.session_id && at_rest(&live, x)) else { continue };
        match stop_one(agents, ctx, &live, &s, "its work is finished", true) {
            Ok(_) => stopped.push(s.task),
            Err(e) => crate::hook::log(&ctx.home, &format!("worker of the closed task {} not stopped: {}", s.task, e.trim_start_matches("SAFE_START:").trim_start_matches('\u{2}'))),
        }
    }
    Ok(stopped)
}

/// Stop one worker session by id (the older of two duplicates). Its worktree stays: the task's other session uses it.
pub fn stop_session(agents: &Agents, ctx: &Ctx, session_id: &str, reason: &str) -> Result<(), String> {
    let live = live_map(agents)?;
    let s = sessions::load(&ctx.home)?.into_iter().find(|s| s.session_id == session_id && !s.ended()).ok_or_else(|| refuse(format!("no running worker session {session_id} - see mu agent list")))?;
    stop_one(agents, ctx, &live, &s, reason, false).map(|_| ()).map_err(|e| e.trim_start_matches("SAFE_START:").to_string())
}

#[cfg(test)]
mod tests {
    use super::super::fake::{agents, ctx, with};
    use super::*;
    use crate::claude_adapter::Cli;

    #[test]
    fn a_running_worker_without_short_id_is_not_recorded_as_stopped() {
        let full = "5e5e5e5e-0000-4000-8000-000000000000";
        // alive, but `claude agents` gives no short id and the registry has none either
        let fake = agents(vec![json!({"sessionId": full, "pid": 7, "status": "busy"})]);
        let live = live_map(&fake).unwrap();
        let s = Session { session_id: full.into(), role: "worker".into(), project: "p".into(), task: "p-1".into(), worktree: "C:/w/.claude/worktrees/p-1".into(), ..Default::default() };
        let c = ctx(json!({"projects": [{"id": "p", "workspace": "C:/w", "worktree": true}]}));
        let e = stop_one(&fake, &c, &live, &s, "test", true).unwrap_err();
        assert!(e.contains("short id is unknown"), "{e}");
    }

    /// `claude stop` fails and the process keeps running (chief#96: the background service was not running).
    struct Stuck(Vec<Value>);
    impl Cli for Stuck {
        fn agents(&self) -> Result<Vec<Value>, String> {
            Ok(self.0.clone())
        }
        fn launch(&self, _: &Path, _: &[String]) -> Result<String, String> {
            Err("no".into())
        }
        fn stop(&self, id: &str) -> Result<(), String> {
            Err(format!("couldn't confirm {id} was stopped - the background service may be restarting"))
        }
    }

    #[test]
    fn stop_needs_no_process_for_a_parked_worker_and_never_records_a_failed_one() {
        let c = ctx(json!({"projects": []}));
        let s = |id: &str| Session { session_id: id.into(), short_id: id[..8].into(), role: "worker".into(), project: "nowhere".into(), task: "p-1".into(), ..Default::default() };
        // parked: `claude stop` is not asked, so it cannot fail
        let parked = with(Stuck(vec![json!({"id": "aaaa1111", "sessionId": "aaaa1111-0000-4000-8000-000000000000", "kind": "background", "state": "blocked"})]));
        assert_eq!(stop_one(&parked, &c, &live_map(&parked).unwrap(), &s("aaaa1111-0000-4000-8000-000000000000"), "t", false), Ok(String::new()));
        // running and `claude stop` fails: refused, marked safe to retry, with the next step
        let running = with(Stuck(vec![json!({"id": "bbbb2222", "sessionId": "bbbb2222-0000-4000-8000-000000000000", "kind": "background", "pid": 5, "status": "idle", "state": "blocked"})]));
        let e = stop_one(&running, &c, &live_map(&running).unwrap(), &s("bbbb2222-0000-4000-8000-000000000000"), "t", false).unwrap_err();
        assert!(e.starts_with("SAFE_START:") && e.contains("still runs") && e.contains("background service may be restarting") && e.contains("claude daemon status"), "{e}");
    }

    /// Reading the task systems takes seconds; a worker that is resumed or started in that time is not in the CLI's answer.
    #[test]
    fn what_happened_while_the_programs_were_read_is_not_undone() {
        if std::env::var("MU_STATE_DIR").is_ok_and(|s| !s.is_empty()) {
            return;
        }
        let home = std::env::temp_dir().join(format!("mu-read-meanwhile-{}", std::process::id()));
        std::fs::remove_dir_all(&home).ok();
        let c = Ctx { home: home.clone(), ..ctx(json!({"projects": [{"id": "p", "workspace": "C:/w", "beads_prefix": "p"}]})) };
        let worker = |id: &str| Session {
            session_id: id.into(),
            role: "worker".into(),
            project: "p".into(),
            task: id.into(),
            state: "busy".into(),
            started_at: "2026-01-01T00:00:00Z".into(),
            ..Default::default()
        };
        for id in ["gone", "resumed"] {
            sessions::upsert(&home, worker(id)).unwrap();
        }
        let listed = status::Listed { at: c.now, registered: sessions::load(&home), live: Ok(HashMap::new()) };
        sessions::upsert(&home, Session { state_at: now_iso(), ..worker("resumed") }).unwrap();
        sessions::upsert(&home, worker("new")).unwrap();

        // the project was not read: that is said, and no task of it counts as missing
        let v = list_from(&agents(vec![]), &c, &status::Readings { sessions: Some(listed), ..Default::default() }, None).unwrap();
        assert_eq!((&v["reaped"], &v["unread"]), (&json!(["gone"]), &json!(["p"])), "{v}");
        let ended: Vec<String> = sessions::load(&home).unwrap().into_iter().filter(Session::ended).map(|s| s.session_id).collect();
        assert_eq!(ended, ["gone"]);
        assert!(v["agents"].as_array().unwrap().iter().all(|a| a["task"] != "new"), "{v}");
        std::fs::remove_dir_all(&home).ok();
    }

    /// An idle worker that is in a turn again as soon as `WOKEN` is set.
    struct Wakes;
    static WOKEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    impl Cli for Wakes {
        fn agents(&self) -> Result<Vec<Value>, String> {
            let status = if WOKEN.load(std::sync::atomic::Ordering::SeqCst) { "busy" } else { "idle" };
            Ok(vec![json!({"id": "cccc3333", "sessionId": "cccc3333-0000-4000-8000-000000000000", "kind": "background", "pid": 5, "status": status})])
        }
        fn launch(&self, _: &Path, _: &[String]) -> Result<String, String> {
            Err("no".into())
        }
        fn stop(&self, _: &str) -> Result<(), String> {
            Err("asked to stop".into())
        }
    }

    #[test]
    fn a_worker_that_got_work_while_its_task_was_read_is_not_stopped() {
        if std::env::var("MU_STATE_DIR").is_ok_and(|s| !s.is_empty()) {
            return;
        }
        let home = std::env::temp_dir().join(format!("mu-stop-finished-{}", std::process::id()));
        std::fs::remove_dir_all(&home).ok();
        let c = Ctx { home: home.clone(), ..ctx(json!({"projects": []})) };
        let worker =
            Session { session_id: "cccc3333-0000-4000-8000-000000000000".into(), short_id: "cccc3333".into(), role: "worker".into(), project: "p".into(), task: "p-1".into(), ..Default::default() };
        sessions::upsert(&home, worker.clone()).unwrap();
        let cli = with(Wakes);
        // a stop that is asked for fails here, which the log then says
        let asked = || std::fs::read_to_string(status::state_dir(&home).join("hook.log")).unwrap_or_default().contains("asked to stop");
        let run = |meanwhile: &dyn Fn()| {
            stop_resting(&cli, &c, |_| {
                meanwhile();
                true
            })
            .unwrap()
        };
        assert!(run(&|| WOKEN.store(true, std::sync::atomic::Ordering::SeqCst)).is_empty() && !asked(), "a message began a turn");
        WOKEN.store(false, std::sync::atomic::Ordering::SeqCst);
        assert!(run(&|| sessions::upsert(&home, Session { background: true, ..worker.clone() }).unwrap()).is_empty() && !asked(), "something of it runs");
        sessions::upsert(&home, worker.clone()).unwrap();
        assert!(run(&|| ()).is_empty() && asked(), "still at rest: it is asked");
        std::fs::remove_dir_all(&home).ok();
    }
}
