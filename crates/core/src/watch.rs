//! What wakes the idle MUTHUR session: an answer of the user, or work that stands still. It runs inside a hook of that
//! session's agent CLI, in the background after each turn (`agent_cli::Event::AfterTurn`), so MUTHUR starts and restarts
//! nothing itself. For a CLI without such a hook (`AgentCli::hook_wakes`) the core does the same with `deliver`.
use crate::agent_cli::{AgentError, SessionRef};
use crate::call::{Caller, Presence};
use crate::ledger::{self, mu_state};
use crate::{agents, hook, sessions, status};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How long one watch lasts. Then it wakes MUTHUR for nothing, because only the end of a turn starts the next one.
pub const WATCH_SECS: u64 = 23 * 3600;
const NOTHING_NEW: &str = "Notice from MUTHUR's hook: nothing new. Nothing to do.\n";

/// A waiting time that the tests shorten.
pub(crate) fn env(var: &str, default: u64) -> u64 {
    std::env::var(var).ok().and_then(|s| s.parse().ok()).unwrap_or(default)
}

/// How often a worker stopped with nothing left that wakes it: a watch looks at once when this grew.
static STOPS: AtomicU64 = AtomicU64::new(0);

/// A worker really stopped.
pub(crate) fn look_soon() {
    STOPS.fetch_add(1, Relaxed);
}

/// The latest watch of each workspace.
static LATEST: Mutex<BTreeMap<PathBuf, u64>> = Mutex::new(BTreeMap::new());

fn latest(home: &Path, next: bool) -> u64 {
    let mut l = LATEST.lock().unwrap_or_else(|e| e.into_inner());
    let n = l.entry(home.into()).or_default();
    *n += u64::from(next);
    *n
}

/// Another session is MUTHUR's now, or none is. A file that cannot be read just now is read again.
fn replaced(home: &Path, session: &str) -> bool {
    sessions::mu(home).is_ok_and(|s| s.is_none_or(|s| s.session_id != session))
}

/// Wait until there is something to tell `session` and return it. None: a later watch does it now, or the session is not
/// MUTHUR's any more.
pub fn wait(home: &Path, session: &str, caller: &Caller) -> Option<String> {
    let replaced = || replaced(home, session);
    // a late hook of an earlier session does not end the watch of this one
    if replaced() {
        return None;
    }
    let mine = latest(home, true);
    let until = Instant::now() + Duration::from_secs(env("MU_WATCH_SECS", WATCH_SECS));
    let (poll, stall_every) = (Duration::from_millis(env("MU_WATCH_POLL_MS", 2000)), Duration::from_millis(env("MU_STALL_POLL_MS", 300_000)));
    let mut next_stall = Instant::now();
    let mut stops = STOPS.load(Relaxed);
    let mut looking = None::<Receiver<Result<agents::Stalled, String>>>;
    loop {
        if caller.presence() != Presence::There || latest(home, false) != mine || replaced() {
            return None;
        }
        // a session that is about to be renewed is told nothing more: the next one gets it at its start
        if mu_state(home)["rotate"].as_str().unwrap_or("").is_empty() {
            match ledger::tell_mu(home, "watch") {
                Ok(Some(text)) => return Some(text),
                Ok(None) => {}
                Err(e) => hook::log(home, &format!("watch: {e}")),
            }
        }
        // on its own thread: reading every project's tasks takes seconds, and the user's answers must not wait for it
        if looking.is_none() && (Instant::now() >= next_stall || STOPS.load(Relaxed) != stops) && mu_state(home)["shutdown"].as_str().unwrap_or("").is_empty() {
            stops = STOPS.load(Relaxed);
            let (tx, rx) = std::sync::mpsc::channel();
            // projects.yaml is read again each time: a watch runs for hours
            std::thread::spawn(move || tx.send(status::load().and_then(|c| agents::stalled(&c))));
            (looking, next_stall) = (Some(rx), Instant::now() + stall_every);
        }
        match looking.as_ref().map(Receiver::try_recv) {
            Some(Ok(found)) => {
                looking = None;
                let agents::Stalled { rows, again } = found.unwrap_or_else(|e| {
                    hook::log(home, &format!("watch: stalled tasks not checked: {e}"));
                    Default::default()
                });
                if let Some(secs) = again {
                    next_stall = next_stall.min(Instant::now() + Duration::from_secs(secs));
                }
                // told only when it is recorded as told, else it would be told again and again
                if !rows.is_empty() && agents::reported(home, &rows).is_ok() {
                    return Some(stalled_text(&rows));
                }
            }
            Some(Err(TryRecvError::Disconnected)) => looking = None,
            _ => {}
        }
        if Instant::now() >= until {
            return Some(NOTHING_NEW.into());
        }
        std::thread::sleep(poll);
    }
}

/// Wait like `wait` and give the text to the session with `send`. A text that did not arrive is sent again, with growing pauses,
/// while this is MUTHUR's session: its answers count as told already. It may then arrive twice, but it is not lost.
pub fn deliver(home: &Path, session: &str, send: impl Fn(&str) -> Result<(), AgentError>) {
    // it watches on after a message: one that starts no turn would else have been the last
    while let Some(text) = wait(home, session, &Caller::default()) {
        if text != NOTHING_NEW {
            send_until(home, session, &text, &send);
        }
    }
}

/// A worker's turn is over: tell MUTHUR's session, if its CLI does not. Not one that is about to be replaced or closed: the next
/// one gets the list of workers at its start.
pub fn worker_stopped(home: &Path, worker: &sessions::Session) {
    let Some(s) = sessions::mu(home).ok().flatten() else { return };
    let Some(cli) = crate::adapters::agent(s.agent_id()).filter(|c| !c.hook_wakes()) else { return };
    let st = mu_state(home);
    if ["rotate", "shutdown"].iter().any(|k| !st[k].as_str().unwrap_or("").is_empty()) {
        return;
    }
    let text = format!("Notice from MUTHUR, not typed by the user: the worker of {} ({}) has ended its turn. What it did is in its task.", worker.task, worker.project);
    let home = home.to_path_buf();
    std::thread::spawn(move || {
        let session = SessionRef { session_id: &s.session_id, short_id: &s.short_id };
        send_until(&home, &s.session_id, &text, &|t| cli.send(&session, t));
    });
}

fn send_until(home: &Path, session: &str, text: &str, send: &impl Fn(&str) -> Result<(), AgentError>) {
    let mut pause = Duration::from_millis(env("MU_WAKE_RETRY_MS", 5000));
    while let Err(e) = send(text) {
        hook::log(home, &format!("watch: MUTHUR's session was not woken, it is tried again: {e:?}"));
        std::thread::sleep(pause);
        if replaced(home, session) {
            return;
        }
        pause = (pause * 2).min(Duration::from_secs(300));
    }
}

fn stalled_text(rows: &[Value]) -> String {
    let mut out = String::from("Notice from MUTHUR's hook: started tasks that nobody works on, or whose worker has waited long for something it started (worker waiting: it may still run, or hang), with no question for the user open (what a task can wait for: mu help workers).\n");
    for r in rows {
        let t = |k: &str| crate::text(&r[k]).split_whitespace().collect::<Vec<_>>().join(" ").chars().take(100).collect::<String>();
        out += &format!("stalled {} ({}): for {} min (worker {}, task {}): {}\n", t("task"), t("project"), r["minutes"], t("worker"), t("task_status"), t("title"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sessions::Session;
    use crate::status::state_dir;

    #[test]
    fn an_answer_wakes_mu_once_and_only_the_current_session_is_watched_for() {
        if std::env::var("MU_STATE_DIR").is_ok_and(|s| !s.is_empty()) {
            return;
        }
        let h = std::env::temp_dir().join(format!("mu-watch-{}", std::process::id()));
        std::fs::remove_dir_all(&h).ok();
        std::fs::create_dir_all(state_dir(&h)).unwrap();
        let wait = |h: &Path, s: &str| wait(h, s, &Caller::default());
        assert_eq!(wait(&h, "c1"), None, "no MUTHUR is registered");
        sessions::upsert(&h, Session { session_id: "c1".into(), role: sessions::COORDINATOR.into(), ..Default::default() }).unwrap();
        ledger::record(&h, "decision", "p-1", "p", Some("p-1"), "User: option A", None).unwrap();
        assert_eq!(wait(&h, "c0"), None, "a session that was replaced");
        let rotate = |to: &str| ledger::set_mu_state(&h, |m| drop(m.insert("rotate".into(), serde_json::json!(to)))).unwrap();
        rotate("ready");
        std::env::set_var("MU_WATCH_SECS", "0");
        assert_eq!(wait(&h, "c1").as_deref(), Some(NOTHING_NEW), "about to be renewed");
        std::env::remove_var("MU_WATCH_SECS");
        rotate("");
        let told = wait(&h, "c1").unwrap();
        assert!(told.starts_with("New responses from the user (mu help requests):\nr1 p-1 decision (p): User: option A"), "{told}");
        assert_eq!(ledger::tell_mu(&h, "stop-hook").unwrap(), None, "told once");
        // without a hook that wakes: what did not arrive is sent again, to this session only
        ledger::record(&h, "decision", "p-2", "p", Some("p-2"), "User: option B", None).unwrap();
        std::env::set_var("MU_WAKE_RETRY_MS", "1");
        let sent = std::cell::RefCell::new(vec![]);
        deliver(&h, "c0", |_| panic!("a session that was replaced"));
        deliver(&h, "c1", |t| {
            sent.borrow_mut().push(t.to_string());
            if sent.borrow().len() < 3 {
                return Err(AgentError::Failed("not there".into()));
            }
            // it watches on for as long as this session is MUTHUR's
            sessions::update(&h, |l| Ok(l.clear())).unwrap();
            Ok(())
        });
        sessions::upsert(&h, Session { session_id: "c1".into(), role: sessions::COORDINATOR.into(), ..Default::default() }).unwrap();
        std::env::remove_var("MU_WAKE_RETRY_MS");
        let sent = sent.into_inner();
        assert!(sent.len() == 3 && sent[0].contains("p-2 decision (p): User: option B") && sent.iter().all(|t| *t == sent[0]), "{sent:?}");
        // each turn starts a watch: the earlier one lets go, so an answer is told once
        let before = latest(&h, false);
        let first = std::thread::spawn({
            let h = h.clone();
            move || super::wait(&h, "c1", &Caller::default())
        });
        while latest(&h, false) == before {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(wait(&h, "c0"), None);
        assert_eq!(latest(&h, false), before + 1, "a session that was replaced ends nothing");
        latest(&h, true);
        assert_eq!(first.join().unwrap(), None);
        std::fs::remove_dir_all(&h).ok();
    }
}
