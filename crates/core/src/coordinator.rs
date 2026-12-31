//! The one lifecycle of the coordinator session (MUTHUR): start, renew, close, and what is left after a
//! crash. Only the core runs it, at the app's request (`desktop::Instruction`); the app hosts the terminal and reports facts.
//!
//! 1. `start` makes sure that no other MUTHUR runs, registers the new session as `starting` and returns its command line.
//! 2. The app runs that in its terminal and reports the process (`runs`). A refusal there means: end it again.
//! 3. The app reports that the terminal ended or shall end (`close`).
//!
//! A MUTHUR counts as ended only when that is confirmed: the operating system says its process is gone, or its CLI answers
//! and does not list it as running. Everything else is unknown, and then no MUTHUR is started or marked ended.
use crate::adapters::{self, default_agent};
use crate::agent_cli::{AgentCli, CoordinatorSpec, Live, SessionRef, COORDINATOR_EFFORT, COORDINATOR_MODEL};
use crate::cmd::platform::MU_TYPED;
use crate::ledger::{mu_state, now, set_mu_state};
use crate::process::{kill_tree, Liveness, Process};
use crate::provider::{self, Values};
use crate::sessions::{self, Session};
use crate::{agents, config, hook, platform, process, refuse, status};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::time::Duration;

const NAME: &str = "muthur";
const LOCK: &str = "coordinator";
const START_PROMPT: &str = "Session start: run {mu} startup.";
const RENEW_PROMPT: &str = "The previous session's context was full, this is a fresh one: run {mu} startup.";
const MOVE_PROMPT: &str = "MUTHUR now runs on another agent program and this is a fresh session: run {mu} startup.";
/// A session whose window died before it reported the process may still show up in the CLI's list for this long.
const LAUNCH_SECS: i64 = 15;
/// How often, and how far apart, MUTHUR looks whether a stopped session is gone.
const LOOKS: u32 = 10;
const PAUSE: Duration = Duration::from_millis(if cfg!(test) { 1 } else { 500 });

/// What the app runs in its terminal.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Launch {
    pub session_id: String,
    pub program: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub env: Vec<(String, String)>,
    /// The session starts, but not with the settings the user stored, and why.
    pub warning: Option<String>,
    /// No session yet: the user confirms something of the agent CLI in it, and this tells them what (`TerminalCommand::confirm`). The app
    /// asks `confirmed` meanwhile, ends it then and asks for the session again.
    #[serde(default)]
    pub confirm: Option<String>,
}

/// The agent CLI of the registered MUTHUR session, or of the next one when there is none.
pub fn cli(home: &Path) -> &'static dyn AgentCli {
    let now = sessions::mu(home).ok().flatten().and_then(|s| adapters::agent(s.agent_id()));
    now.or_else(|| provider::chosen_agent(&config::load(home).ok()?).ok()).unwrap_or(default_agent())
}

fn problem(values: &Values, field: &str) -> Option<String> {
    values.problems.iter().find(|(f, _)| *f == field).map(|(_, why)| format!("This setting cannot be used, so MUTHUR starts with the default: {why}"))
}

/// What the core wants from the window that hosts the session.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Signal {
    #[default]
    None,
    /// The handoff is written: ask for a fresh session.
    Renew,
    /// The shutdown is finished: stop the workers, then close it, unless the user cancels.
    Close,
    /// It was ended because its hooks did not report, so nothing guarded it.
    Unguarded,
}

/// Read-only.
pub fn signal(home: &Path, session_id: &str) -> Signal {
    let st = mu_state(home);
    if session_id.is_empty() || st["session_id"] != session_id {
        Signal::None
    } else if st["unguarded"] == session_id {
        Signal::Unguarded
    } else if st["shutdown"] == "ready" {
        Signal::Close
    } else if st["rotate"] == "ready" {
        Signal::Renew
    } else {
        Signal::None
    }
}

/// Start MUTHUR in the window of process `host`. `renew`: the session it hosts now, to be replaced by a fresh one; that one
/// is stopped only once it is certain that a new one may start.
pub fn start(home: &Path, host: u32, renew: Option<&str>) -> Result<Launch, String> {
    // MUTHUR must start when projects.yaml is damaged, to repair it
    let cfg = config::load(home);
    let cli = cfg.as_ref().map_or(Ok(default_agent()), provider::chosen_agent)?;
    cli.fit_to_coordinate().map_err(refuse)?;
    if let Ok(cfg) = &cfg {
        agents::check_before_mu(home, cfg, cli)?;
    }
    // without its settings (hooks and guard) MUTHUR never starts
    let settings = hook::write_settings(home, cli).map_err(|e| format!("MUTHUR's settings (hooks and guard) could not be written: {e}"))?.coordinator;
    let session_id = sessions::new_uuid();
    let moves = renew.is_some_and(|id| sessions::find(home, id).ok().flatten().is_some_and(|s| s.agent_id() != cli.id()));
    let prompt = if moves {
        MOVE_PROMPT
    } else if renew.is_some() {
        RENEW_PROMPT
    } else {
        START_PROMPT
    }
    .replace("{mu}", MU_TYPED);
    let prompt = prompt.as_str();
    // a stored value that cannot be used never keeps MUTHUR from starting
    let (values, warning) = match cfg {
        Ok(cfg) => {
            let v = provider::values(cli, &cfg, None);
            let problems: Vec<String> = [COORDINATOR_MODEL, COORDINATOR_EFFORT].into_iter().filter_map(|f| problem(&v, f)).collect();
            (v, (!problems.is_empty()).then(|| problems.join(". ")))
        }
        Err(e) => (provider::values(cli, &json!({}), None), Some(format!("MUTHUR started with the default model and thinking level: {}", e.trim_start_matches('\u{2}')))),
    };
    let spec = CoordinatorSpec { session_id: &session_id, name: NAME, cwd: home, settings: &settings, prompt, values: &values };
    let mut cmd = cli.coordinator(&spec)?;
    // Keep the change local to the terminal. Preserve the provider's PATH if it supplied one.
    let inherited = cmd.env.iter().rev().find(|(k, _)| k.eq_ignore_ascii_case("PATH"))
        .map(|(_, v)| std::ffi::OsString::from(v.as_str())).or_else(|| std::env::var_os("PATH"));
    let bin = home.join("bin");
    let path = std::env::join_paths(std::iter::once(bin).chain(inherited.iter().flat_map(|p| std::env::split_paths(p))))
        .map_err(|e| format!("Cannot add the MUTHUR bin directory to PATH: {e}"))?
        .into_string().map_err(|_| "The coordinator PATH is not valid UTF-8".to_string())?;
    cmd.env.retain(|(k, _)| !k.eq_ignore_ascii_case("PATH"));
    cmd.env.push(("PATH".into(), path));
    if let Some(why) = cmd.confirm {
        // its terminal would take the place of the session that runs
        if renew.is_some() {
            return Err(refuse(format!("{why} Close MUTHUR and start it again for that")));
        }
        return Ok(Launch { session_id: String::new(), program: cmd.program, args: cmd.args, cwd: home.to_path_buf(), env: cmd.env, warning: None, confirm: Some(why) });
    }
    let session_id = cmd.session_id.unwrap_or(session_id);
    let host = Process::of(host).ok_or_else(|| refuse("The window that asked for MUTHUR is gone"))?;
    // until the new session is registered: whoever changes the provider then sees it
    let _agent = agents::hold_for(home, cli)?;
    let _one = lock(home)?;
    if let Some(id) = renew {
        if signal(home, id) != Signal::Renew {
            return Err(refuse("MUTHUR's context is not ready to be renewed; the session keeps running"));
        }
    }
    clear_the_way(cli, home, &host)?;
    set_mu_state(home, |m| {
        m.insert("session_id".into(), json!(session_id));
        m.insert("rotate".into(), json!(""));
        m.insert("context_tokens".into(), json!(0));
        // it may run on another model: its status line tells them again
        m.remove("context_window");
        m.remove("context_limit");
        // an earlier shutdown must not close the new session; no worker starts until `mu startup` ends it. One that a
        // renewal falls into goes on
        if renew.is_none() && m.get("shutdown").is_some_and(|s| s != "") {
            m.insert("shutdown".into(), json!("over"));
        }
    })?;
    let at = now();
    sessions::upsert(
        home,
        Session {
            agent: crate::agents::stored_id(cli),
            session_id: session_id.clone(),
            name: NAME.into(),
            role: sessions::COORDINATOR.into(),
            cwd: home.display().to_string(),
            started_at: at.clone(),
            state: "starting".into(),
            state_at: at,
            host: Some(host),
            ..Default::default()
        },
    )?;
    // Python one-liners MUTHUR runs must print "✓" instead of crashing under cp1252
    let mut env = vec![("PYTHONUTF8".into(), "1".into()), ("PYTHONIOENCODING".into(), "utf-8".into())];
    env.extend(cmd.env);
    Ok(Launch { session_id, program: cmd.program, args: cmd.args, cwd: home.to_path_buf(), env, warning, confirm: None })
}

/// Has the user confirmed what the last `Launch` asked for?
pub fn confirmed(home: &Path) -> Result<bool, String> {
    let cli = config::load(home).as_ref().map_or(Ok(default_agent()), provider::chosen_agent)?;
    cli.confirmed()
}

/// The app started the session's program as process `pid`. Err: it may not run (any more); the app then ends it.
pub fn runs(home: &Path, session_id: &str, pid: u32) -> Result<(), String> {
    let _one = lock(home)?;
    // None: it has ended already, which the app reports next
    let process = Process::of(pid);
    sessions::update(home, |list| {
        let s = list
            .iter_mut()
            .find(|s| s.session_id == session_id && s.role == sessions::COORDINATOR && !s.ended())
            .ok_or_else(|| refuse("This MUTHUR session was replaced or closed while it started"))?;
        s.process = process;
        Ok(())
    })?;
    if let Some(within) = cli(home).reports_within() {
        let (home, id) = (home.to_path_buf(), session_id.to_string());
        std::thread::spawn(move || {
            std::thread::sleep(within);
            end_unguarded(&home, &id).unwrap_or_else(|e| hook::log(&home, &format!("it is not certain that the hooks of MUTHUR's session {id} run: {e}")));
        });
    }
    // who records the user's answers is told apart by this; without it MUTHUR's commands may be refused, never somebody else's allowed
    if let Some(Err(e)) = process.map(|p| process::follow(&p)) {
        hook::log(home, &format!("MUTHUR's process {pid} cannot be followed, so its mu respond may be refused: {e}"));
    }
    Ok(())
}

/// What the window says of a session that `end_unguarded` ended.
pub fn unguarded(home: &Path) -> String {
    format!("MUTHUR was ended: {} did not run MUTHUR's hooks, so nothing checked its commands. Look for a setting there that turns hooks or plugins off, then start MUTHUR again", cli(home).name())
}

/// End the session if none of its hooks has reported yet.
fn end_unguarded(home: &Path, session_id: &str) -> Result<(), String> {
    let _one = lock(home)?;
    let Some(p) = sessions::find(home, session_id)?.filter(|s| open(s) && s.state == "starting").and_then(|s| s.process) else { return Ok(()) };
    hook::log(home, &format!("MUTHUR's session {session_id} was ended: no hook of it reported"));
    set_mu_state(home, |m| drop(m.insert("unguarded".into(), json!(session_id))))?;
    p.kill();
    Ok(())
}

/// The session's terminal ended, or its window closes: stop what is left of it and record the end once that is confirmed.
pub fn close(home: &Path, session_id: &str) -> Result<(), String> {
    let _one = lock(home)?;
    let Some(s) = sessions::find(home, session_id)?.filter(open) else { return Ok(()) };
    // without a process it never ran, says the window that would have run it
    if let Some(p) = s.process {
        p.kill();
        let mut looks = 0;
        loop {
            let left = p.liveness();
            if left == Liveness::Gone {
                break;
            }
            looks += 1;
            if looks > LOOKS {
                let why = if left == Liveness::Running { "did not stop" } else { &format!("may still run: {} does not say", platform::NAME) };
                return Err(format!("The MUTHUR session (process {}) {why}. End it {} before you start MUTHUR again", p.pid, platform::END_IT));
            }
            std::thread::sleep(PAUSE);
        }
    }
    end(home, &[session_id.to_string()])
}

fn lock(home: &Path) -> Result<status::Lock, String> {
    status::lock(&status::state_dir(home), LOCK).map_err(|e| format!("MUTHUR is being started or stopped just now, try again in a moment ({e})"))
}

/// A MUTHUR whose end is not confirmed. A hook may have reported the end of a conversation whose process still runs.
fn open(s: &Session) -> bool {
    s.role == sessions::COORDINATOR && (!s.ended() || s.process.is_some())
}

fn end(home: &Path, ids: &[String]) -> Result<(), String> {
    if ids.is_empty() {
        return Ok(());
    }
    let at = now();
    sessions::update(home, |list| {
        for s in list.iter_mut().filter(|s| ids.contains(&s.session_id)) {
            s.process = None;
            s.state = "ended".into();
            if s.ended_at.is_empty() {
                s.ended_at = at.clone();
            }
        }
        Ok(())
    })
}

/// What is known about a registered MUTHUR whose end is not confirmed.
#[derive(Debug, PartialEq)]
enum Found {
    Gone,
    /// It runs and no other window hosts it: it is the asking window's own, or its window is gone.
    Stop,
    /// It belongs to another window that is open.
    Held,
    /// Its window died while starting it: it may still appear.
    Wait,
    Unknown,
}

/// `process`: None when it was never reported. `listed`: its CLI says it runs. `own`: the asking window hosts it.
fn judge(process: Option<Liveness>, listed: bool, host: Option<Liveness>, own: bool, age: i64) -> Found {
    let elsewhere = !own && host.is_some_and(|h| h != Liveness::Gone);
    match process {
        _ if listed && elsewhere => Found::Held,
        _ if listed => Found::Stop,
        Some(Liveness::Gone) => Found::Gone,
        _ if elsewhere => Found::Held,
        Some(Liveness::Running) => Found::Stop,
        Some(Liveness::Unknown) => Found::Unknown,
        None if own || !(0..LAUNCH_SECS).contains(&age) => Found::Gone,
        None => Found::Wait,
    }
}

/// Every session of the CLI, asked twice before giving up: one hiccup should not cost the user a click.
fn list(cli: &dyn AgentCli) -> Result<Vec<Live>, String> {
    cli.list().or_else(|_| {
        std::thread::sleep(PAUSE);
        cli.list()
    })
}

fn unknown(cli: &dyn AgentCli, e: &str) -> String {
    format!(
        "MUTHUR cannot tell whether an earlier MUTHUR session still runs, so no new one was started: {} did not list its sessions ({}). Run {} doctor in the workspace folder to see what is wrong, then start MUTHUR again",
        cli.name(),
        e.trim_start_matches('\u{2}').trim(),
        crate::cmd::platform::MU_LOCAL
    )
}

/// Make sure that no MUTHUR runs: end the entries of those that are gone, stop those without a window, and any other session
/// named muthur (chief#66: workers' messages to MUTHUR need exactly one target). Err: one runs, or may run.
fn clear_the_way(cli: &dyn AgentCli, home: &Path, host: &Process) -> Result<(), String> {
    let (live, stop) = loop {
        let left: Vec<Session> = sessions::load(home)?.into_iter().filter(open).collect();
        // an earlier one may run on another CLI
        let mut clis = vec![cli];
        clis.extend(adapters::agents().iter().copied().filter(|a| a.id() != cli.id() && left.iter().any(|s| s.agent_id() == a.id())));
        let mut live = vec![];
        for cli in clis {
            live.extend(list(cli).map_err(|e| unknown(cli, &e))?);
        }
        let (mut gone, mut stop, mut wait) = (vec![], vec![], false);
        for s in left {
            let age = s.started_at.parse::<jiff::Timestamp>().map_or(i64::MAX, |t| jiff::Timestamp::now().as_second() - t.as_second());
            let listed = live.iter().any(|l| l.alive && l.session_id == s.session_id);
            match judge(s.process.map(|p| p.liveness()), listed, s.host.map(|h| h.liveness()), s.host.as_ref() == Some(host), age) {
                Found::Gone => gone.push(s.session_id),
                Found::Stop => stop.push(s),
                Found::Wait => wait = true,
                Found::Held => return Err(refuse(format!("MUTHUR already runs in another MUTHUR window (process {}). Use that one, or close it and start MUTHUR here", s.host.map_or(0, |h| h.pid)))),
                Found::Unknown => {
                    return Err(format!(
                        "MUTHUR cannot tell whether an earlier MUTHUR session still runs, so no new one was started: {} does not say whether its process {} is still that session. End it {} if it is, then start MUTHUR again",
                        platform::NAME,
                        s.process.map_or(0, |p| p.pid),
                        platform::END_IT
                    ))
                }
            }
        }
        end(home, &gone)?;
        if !wait {
            break (live, stop);
        }
        std::thread::sleep(Duration::from_secs(1));
    };
    // whatever the CLI lists under one of these ids or under the name
    let wanted = |l: &&Live| l.alive && (l.name == NAME || stop.iter().any(|s| s.session_id == l.session_id));
    let named: Vec<&Live> = live.iter().filter(wanted).collect();
    if named.is_empty() && stop.is_empty() {
        return Ok(());
    }
    if let Some(l) = named.iter().find(|l| l.pid != 0 && [host.pid, std::process::id()].map(u64::from).contains(&l.pid)) {
        return Err(refuse(format!("The session named muthur ({}) is listed as this very window, so MUTHUR does not stop it. Close it, then start MUTHUR again", l.session_id)));
    }
    for l in named {
        match u32::try_from(l.pid) {
            Ok(pid) if pid != 0 && (l.kind != "background" || l.short_id.is_empty()) => kill_tree(pid),
            // what counts is whether it is gone afterwards
            _ => drop(cli.stop(&SessionRef { session_id: &l.session_id, short_id: &l.short_id })),
        }
    }
    stop.iter().filter_map(|s| s.process).for_each(|p| p.kill());
    let mut last = String::new();
    for look in 0..LOOKS {
        if look > 0 {
            std::thread::sleep(PAUSE);
        }
        // a list that fails proves nothing
        let live = match cli.list() {
            Ok(l) => l,
            Err(e) => {
                last = unknown(cli, &e);
                continue;
            }
        };
        let mut left: Vec<String> = live.iter().filter(wanted).map(|l| format!("{} ({})", if l.short_id.is_empty() { &l.session_id } else { &l.short_id }, l.kind)).collect();
        left.extend(stop.iter().filter_map(|s| s.process).filter(|p| p.liveness() != Liveness::Gone).map(|p| format!("process {}", p.pid)));
        if left.is_empty() {
            return end(home, &stop.iter().map(|s| s.session_id.clone()).collect::<Vec<_>>());
        }
        last = format!("Another session named muthur still runs: {}. Close it, then start MUTHUR again", left.join(", "));
    }
    Err(last)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::claude_adapter::{ClaudeCode, Cli};
    use serde_json::Value;
    use std::sync::Mutex;

    /// `claude agents` as a script: one answer per call, the last one repeated. `claude stop` changes nothing.
    struct Script(Mutex<Vec<Result<Vec<Value>, String>>>);
    impl Cli for Script {
        fn agents(&self) -> Result<Vec<Value>, String> {
            let mut l = self.0.lock().unwrap();
            if l.len() > 1 {
                l.remove(0)
            } else {
                l[0].clone()
            }
        }
        fn launch(&self, _: &Path, _: &[String]) -> Result<String, String> {
            unreachable!()
        }
        fn stop(&self, _: &str) -> Result<(), String> {
            Ok(())
        }
    }

    /// A scratch home with these registry entries. None when a state folder is forced from outside.
    fn home(entries: Vec<Session>) -> Option<PathBuf> {
        if std::env::var("MU_STATE_DIR").is_ok_and(|s| !s.is_empty()) {
            return None;
        }
        let h = std::env::temp_dir().join(sessions::new_uuid());
        sessions::update(&h, |l| {
            *l = entries;
            Ok(())
        })
        .unwrap();
        Some(h)
    }

    fn clear(answers: Vec<Result<Vec<Value>, String>>, h: &Path) -> Result<(), String> {
        clear_the_way(&ClaudeCode(Script(Mutex::new(answers))), h, &Process { pid: 1, started: 1 })
    }

    fn mu(id: &str) -> Session {
        Session { session_id: id.into(), role: sessions::COORDINATOR.into(), state: "idle".into(), ..Default::default() }
    }

    fn listed(id: &str, name: &str) -> Value {
        json!({"id": "aaaa1111", "sessionId": id, "name": name, "kind": "background", "status": "idle", "pid": 77})
    }

    #[test]
    fn every_doubt_keeps_a_second_mu_from_starting() {
        use Liveness::*;
        for (process, listed, host, own, age, want) in [
            // confirmed ends
            (Some(Gone), false, Some(Gone), false, 0, Found::Gone),
            (Some(Gone), false, Some(Running), false, 0, Found::Gone),
            (None, false, Some(Running), true, 0, Found::Gone),
            (None, false, Some(Gone), false, LAUNCH_SECS, Found::Gone),
            // orphans, and the asking window's own session
            (Some(Running), false, Some(Gone), false, 0, Found::Stop),
            (Some(Gone), true, Some(Gone), false, 0, Found::Stop),
            (None, true, None, false, 0, Found::Stop),
            (Some(Running), true, Some(Running), true, 0, Found::Stop),
            // another window
            (Some(Running), true, Some(Running), false, 0, Found::Held),
            (Some(Running), false, Some(Unknown), false, 0, Found::Held),
            (None, false, Some(Running), false, 99, Found::Held),
            // no answer
            (Some(Unknown), false, Some(Gone), false, 0, Found::Unknown),
            (Some(Unknown), false, None, true, 0, Found::Unknown),
            (None, false, Some(Gone), false, 0, Found::Wait),
        ] {
            assert_eq!(judge(process, listed, host, own, age), want, "{process:?} listed={listed} host={host:?} own={own} age={age}");
        }
    }

    #[test]
    fn a_failed_listing_ends_and_starts_nothing() {
        let Some(h) = home(vec![mu("a")]) else { return };
        let e = clear(vec![Err("daemon down".into())], &h).unwrap_err();
        assert!(e.contains("cannot tell") && e.contains("daemon down") && e.contains(&format!("{} doctor", crate::cmd::platform::MU_LOCAL)), "{e}");
        assert!(!sessions::load(&h).unwrap()[0].ended());
        // also with an empty registry: a MUTHUR nobody registered may run
        sessions::update(&h, |l| {
            l.clear();
            Ok(())
        })
        .unwrap();
        assert!(clear(vec![Err("daemon down".into())], &h).is_err());
        // one failure is retried
        assert_eq!(clear(vec![Err("busy".into()), Ok(vec![])], &h), Ok(()));
        std::fs::remove_dir_all(&h).ok();
    }

    #[test]
    fn a_stop_counts_only_when_the_list_confirms_it() {
        let Some(h) = home(vec![mu("a")]) else { return };
        // the list fails after the stop: not confirmed
        let e = clear(vec![Ok(vec![listed("a", "muthur")]), Err("daemon down".into())], &h).unwrap_err();
        assert!(e.contains("cannot tell"), "{e}");
        assert!(!sessions::load(&h).unwrap()[0].ended());
        // it does not stop
        let e = clear(vec![Ok(vec![listed("a", "muthur")])], &h).unwrap_err();
        assert!(e.contains("still runs: aaaa1111 (background)"), "{e}");
        assert!(!sessions::load(&h).unwrap()[0].ended());
        // one that nobody registered counts too
        assert!(clear(vec![Ok(vec![listed("stranger", "muthur")])], &h).unwrap_err().contains("still runs"));
        // other sessions do not; the CLI answered and does not know "a"
        assert_eq!(clear(vec![Ok(vec![listed("w", "muthur-12")])], &h), Ok(()));
        assert!(sessions::load(&h).unwrap()[0].ended());
        std::fs::remove_dir_all(&h).ok();
    }

    #[test]
    fn signals_belong_to_the_session_they_were_raised_for() {
        let Some(h) = home(vec![]) else { return };
        let set = |k: &str, v: &str| set_mu_state(&h, |m| drop(m.insert(k.into(), json!(v)))).unwrap();
        set("rotate", "ready");
        assert_eq!((signal(&h, "a"), signal(&h, "")), (Signal::None, Signal::None));
        set("session_id", "a");
        assert_eq!((signal(&h, "a"), signal(&h, "b")), (Signal::Renew, Signal::None));
        set("shutdown", "requested");
        assert_eq!(signal(&h, "a"), Signal::Renew);
        set("shutdown", "ready");
        assert_eq!(signal(&h, "a"), Signal::Close);
        std::fs::remove_dir_all(&h).ok();
    }
}
