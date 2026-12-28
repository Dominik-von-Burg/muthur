//! Closing MUTHUR stops its workers, on every agent CLI in the same way: nobody could answer them, and they would use tokens
//! unwatched. `begin` lets no new worker start and says which ones run; the window asks the user about the busy ones; then
//! `stop_all`, or `stay` when the user changed their mind.
//!
//! A worker that was stopped here keeps its registry entry, marked with `Session::closed_at`. While its process is gone, such a
//! session counts as parked, whatever its CLI lists: `mu startup` names it, and `mu agent start` goes on with its conversation.
//! The mark is saved before the CLI is asked, so that neither the session's last hook nor a crash makes an ended worker of it.
use super::*;
use crate::agent_cli::AgentError;
use crate::watch::env;
use serde::{Deserialize, Serialize};
use std::sync::mpsc::{channel, Sender};
use std::time::{Duration, Instant};

/// `shutdown` in mu.json while the app closes: no worker starts.
pub(crate) const CLOSING: &str = "closing";
/// How long all of it may take.
const STOP_SECS: u64 = 40;
/// How long of that a start that is under way has to finish.
const START_SECS: u64 = 15;
/// How long a session may still be listed as running after its CLI said that it stopped it, or could not.
const GONE_SECS: u64 = 8;
/// How long an agent CLI has to list its sessions before the user is asked.
const LIST_SECS: u64 = 15;

/// A worker that runs.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Running {
    pub project: String,
    pub task: String,
    /// In a turn, at a permission prompt, or something it started still runs. Also one whose CLI does not answer.
    pub busy: bool,
}

/// A worker that did not end, or may still run.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Left {
    pub project: String,
    pub task: String,
    pub why: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Stopped {
    pub stopped: Vec<Running>,
    pub left: Vec<Left>,
}

type Listing = Result<HashMap<String, Live>, String>;

fn sessions_of(cli: &dyn AgentCli) -> Listing {
    Ok(cli.list()?.into_iter().filter(|l| !l.session_id.is_empty()).map(|l| (l.session_id.clone(), l)).collect())
}

/// MUTHUR's registered workers that have not ended, by the agent CLI they run on. Nobody else's session is in here.
fn own(home: &Path) -> Result<BTreeMap<String, Vec<Session>>, String> {
    let mut by = BTreeMap::<String, Vec<Session>>::new();
    for s in sessions::load(home)?.into_iter().filter(|s| s.role == "worker" && !s.ended()) {
        by.entry(s.agent_id().to_string()).or_default().push(s);
    }
    Ok(by)
}

/// What each of these CLIs lists, asked side by side. One that is slow or broken says nothing about the others.
fn listings(agents: &Agents<'static>, ids: impl Iterator<Item = String>) -> HashMap<String, Listing> {
    let (tx, rx) = channel();
    let mut out: HashMap<String, Listing> = HashMap::new();
    for id in ids {
        let known = agents.get(&id);
        out.insert(id.clone(), Err(if known.is_some() { "its agent CLI does not answer".into() } else { format!("this MUTHUR does not know the agent CLI '{id}'") }));
        if let Some(cli) = known {
            let tx = tx.clone();
            std::thread::spawn(move || tx.send((id, sessions_of(cli))));
        }
    }
    drop(tx);
    let until = Instant::now() + Duration::from_secs(env("MU_CLOSE_LIST_SECS", LIST_SECS));
    while let Ok((id, l)) = rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
        out.insert(id, l);
    }
    out
}

/// The app is about to close: from now on no worker starts. Answers which ones run.
pub fn begin(agents: &Agents<'static>, home: &Path) -> Result<Vec<Running>, String> {
    ledger::set_mu_state(home, |m| {
        if m.get("shutdown").and_then(Value::as_str).unwrap_or("").is_empty() {
            m.insert("shutdown".into(), json!(CLOSING));
        }
    })?;
    let own = own(home)?;
    let lists = listings(agents, own.keys().cloned());
    let mut out = vec![];
    for (id, list) in &own {
        for s in list {
            let busy = match &lists[id] {
                Ok(live) if !is_alive(live, s) => continue,
                Ok(live) => !at_rest(live, s),
                Err(_) => true,
            };
            out.push(Running { project: s.project.clone(), task: s.task.clone(), busy });
        }
    }
    Ok(out)
}

/// The user keeps MUTHUR open after all: workers may start again. A shutdown that MUTHUR has only begun goes on.
pub fn stay(agents: &Agents<'static>, home: &Path) -> Result<(), String> {
    unmark_running(agents, home)?;
    ledger::set_mu_state(home, |m| {
        if m.get("shutdown").is_some_and(|s| s == CLOSING || s == "ready") {
            m.insert("shutdown".into(), json!(""));
        }
    })
}

/// A marked session that runs was not stopped: its hooks count again.
pub(crate) fn unmark_running(agents: &Agents<'static>, home: &Path) -> Result<(), String> {
    let mut own = own(home)?;
    own.values_mut().for_each(|l| l.retain(|s| !s.closed_at.is_empty()));
    own.retain(|_, l| !l.is_empty());
    let lists = listings(agents, own.keys().cloned());
    let running: Vec<String> = own.iter().flat_map(|(id, l)| l.iter().filter(|s| lists[id].as_ref().is_ok_and(|live| is_alive(live, s)))).map(|s| s.session_id.clone()).collect();
    if running.is_empty() {
        return Ok(());
    }
    sessions::update(home, |list| {
        list.iter_mut().filter(|s| running.contains(&s.session_id)).for_each(|s| s.closed_at.clear());
        Ok(())
    })
}

/// Wait for the starts that were under way when the closing began: cut off, they would be lost.
fn await_starts(home: &Path, until: Instant) {
    crate::action::recover(home).ok();
    let starting = || ledger::peek(home).iter().any(|r| r.phase == ledger::Phase::Sending && matches!(r.kind.as_str(), "start" | "resume" | "duty-start"));
    while starting() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// What a thread of `stop_all` found out about a session: its id, and was it busy when it ended, or why it may still run.
type Word = (String, Result<bool, String>);

/// Stop every worker of MUTHUR's that runs, all side by side, and look whether it is gone. Never waits longer than
/// `STOP_SECS`: whatever is not known to have ended by then is in `left`.
pub fn stop_all(agents: &Agents<'static>, home: &Path) -> Result<Stopped, String> {
    let begun = Instant::now();
    let total = Duration::from_secs(env("MU_CLOSE_SECS", STOP_SECS));
    let until = begun + total;
    await_starts(home, begun + total.min(Duration::from_secs(START_SECS)));
    let own = own(home)?;
    let (tx, rx) = channel::<Word>();
    let mut open: HashMap<String, Session> = HashMap::new();
    let mut out = Stopped::default();
    let left = |s: &Session, why: String| {
        crate::hook::log(home, &format!("closing: the worker of {} may still run: {why}", s.task));
        Left { project: s.project.clone(), task: s.task.clone(), why }
    };
    for (id, list) in own {
        let Some(cli) = agents.get(&id) else {
            out.left.extend(list.iter().map(|s| left(s, format!("this MUTHUR does not know its agent CLI '{id}'"))));
            continue;
        };
        open.extend(list.iter().map(|s| (s.session_id.clone(), s.clone())));
        let (home, tx) = (home.to_path_buf(), tx.clone());
        std::thread::spawn(move || stop_on(cli, &home, list, until, &tx));
    }
    drop(tx);
    // the threads end by themselves at `until`, but a program they called may not
    let last = until + Duration::from_secs(1);
    while let Ok((id, word)) = rx.recv_timeout(last.saturating_duration_since(Instant::now())) {
        let Some(s) = open.remove(&id) else { continue };
        match word {
            Ok(busy) => {
                over(home, &s);
                out.stopped.push(Running { project: s.project, task: s.task, busy });
            }
            Err(why) if why.is_empty() => {}
            Err(why) => out.left.push(left(&s, why)),
        }
    }
    out.left.extend(open.values().map(|s| left(s, "its agent CLI did not answer in time".into())));
    out.stopped.sort_by(|a, b| (&a.project, &a.task).cmp(&(&b.project, &b.task)));
    out.left.sort_by(|a, b| (&a.project, &a.task).cmp(&(&b.project, &b.task)));
    Ok(out)
}

/// Stop the sessions `list` of one CLI and say of each what became of it. An empty reason: it did not run.
fn stop_on(cli: &'static dyn AgentCli, home: &Path, list: Vec<Session>, until: Instant, tx: &Sender<Word>) {
    let tell = |s: &Session, word: Result<bool, String>| drop(tx.send((s.session_id.clone(), word)));
    let live = match sessions_of(cli) {
        Ok(l) => l,
        Err(e) => return list.iter().for_each(|s| tell(s, Err(format!("{} did not list its sessions: {e}", cli.name())))),
    };
    let (mut open, resting): (Vec<Session>, Vec<Session>) = list.into_iter().partition(|s| is_alive(&live, s));
    resting.iter().for_each(|s| tell(s, Err(String::new())));
    let ids: Vec<String> = open.iter().map(|s| s.session_id.clone()).collect();
    let busy: Vec<String> = open.iter().filter(|s| !at_rest(&live, s)).map(|s| s.session_id.clone()).collect();
    let marked = sessions::update(home, |all| {
        for s in all.iter_mut().filter(|s| ids.contains(&s.session_id)) {
            s.closed_at = now_iso();
            s.state = if busy.contains(&s.session_id) { "busy" } else { "idle" }.into();
        }
        Ok(())
    });
    if let Err(e) = marked {
        return open.iter().for_each(|s| tell(s, Err(format!("not stopped, because that could not be saved: {e}"))));
    }
    let (said, answers) = channel();
    for s in &open {
        let short = if s.short_id.is_empty() { live_of(&live, s).map(|l| l.short_id.clone()).unwrap_or_default() } else { s.short_id.clone() };
        let (id, said) = (s.session_id.clone(), said.clone());
        std::thread::spawn(move || {
            let r = cli.stop(&SessionRef { session_id: &id, short_id: &short });
            said.send((id, r))
        });
    }
    drop(said);
    // until when each may still be listed after its CLI answered, and what the CLI said when that was no yes
    let mut answered: HashMap<String, (Instant, String)> = HashMap::new();
    let patience = Duration::from_secs(env("MU_CLOSE_GONE_SECS", GONE_SECS));
    loop {
        for (id, r) in answers.try_iter() {
            let (at, why) = match r {
                Ok(()) => (Instant::now() + patience, String::new()),
                // it was not even asked to end: nothing to wait for
                Err(e @ (AgentError::Refused(_) | AgentError::Unsupported(_))) => (Instant::now(), String::from(e)),
                Err(e) => (Instant::now() + patience, String::from(e)),
            };
            answered.insert(id, (at, why.trim_start_matches('\u{2}').trim().to_string()));
        }
        // a list that fails proves nothing
        if let Ok(live) = sessions_of(cli) {
            open.retain(|s| {
                let runs = is_alive(&live, s);
                if !runs {
                    tell(s, Ok(busy.contains(&s.session_id)));
                }
                runs
            });
        }
        let now = Instant::now();
        open.retain(|s| {
            let give_up = now >= until || answered.get(&s.session_id).is_some_and(|(at, _)| now >= *at);
            if give_up {
                let why = answered.get(&s.session_id).map(|(_, w)| w.clone()).filter(|w| !w.is_empty()).unwrap_or_else(|| format!("{} did not end it in time", cli.name()));
                let help = Some(cli.stop_help()).filter(|h| !h.is_empty()).map(|h| format!(". {h}")).unwrap_or_default();
                tell(s, Err(format!("{why}{help}")));
            }
            !give_up
        });
        if open.is_empty() {
            return;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// The session `s` was stopped: nothing of it can be allowed any more, and an approval it was just using is used up.
fn over(home: &Path, s: &Session) {
    crate::permit::closed(home, &s.session_id);
    // what it was doing at the very end counts, not what was known before it was asked to stop
    let acting = sessions::find(home, &s.session_id).ok().flatten().map(|s| s.acting).unwrap_or_default();
    if let Some((id, _)) = acting.split_once(' ') {
        if let Err(e) = crate::action::result_unknown(home, id) {
            crate::hook::log(home, &format!("closing: {id}, which was being carried out, is not recorded as unknown: {e}"));
        }
    }
}

/// What a stopped session was doing with the user's approval, for MUTHUR and for the worker that goes on.
pub(super) fn unknown_result(s: &Session) -> Option<String> {
    let (id, what) = s.acting.split_once(' ')?;
    Some(format!("result not known: `{}`, which the user had allowed ({id}), may have been running. Look whether it happened; it is not repeated by itself", crate::permit::short(what)))
}

/// The workers that a closing stopped and nobody has started again, for `mu startup`: one line each. `rows`: of `mu agent list`.
pub(crate) fn lines(home: &Path, rows: &[Value]) -> Vec<String> {
    let reg = sessions::load(home).unwrap_or_default();
    let row = |s: &Session| rows.iter().find(|r| r["session_id"] == s.session_id.as_str() && r["alive"] != true && r["task_status"] != "closed");
    let line = |s: &Session, r: &Value| {
        let (project, task) = (&s.project, &s.task);
        let did = if s.state == "busy" { "in the middle of its work" } else { "idle" };
        let goes_on = if crate::adapters::agent(s.agent_id()).is_some_and(|a| a.abilities().resume) {
            "goes on with its conversation"
        } else {
            "starts a new worker, which continues from the task's notes and files"
        };
        let unknown = unknown_result(s).map(|u| format!(". {}{}", u[..1].to_uppercase(), &u[1..])).unwrap_or_default();
        format!("{task} ({project}) {}: {did}; mu agent start {project} {task} {goes_on}{unknown}", crate::text(&r["title"]))
    };
    reg.iter().filter(|s| !s.closed_at.is_empty() && !s.ended()).filter_map(|s| row(s).map(|r| line(s, r))).collect()
}

/// A new service: the closing that was under way when the one before ended is over. Workers start again after `mu startup`.
pub(crate) fn reopened(home: &Path) {
    if ledger::mu_state(home)["shutdown"] == CLOSING {
        ledger::set_mu_state(home, |m| drop(m.insert("shutdown".into(), json!("over")))).ok();
    }
}
