//! MUTHUR's core service: the one process of a workspace that carries out requests, those of the window (`instruct`) and
//! those that come over the local connection (`cmd::ipc`). The app hosts it, and so does the test host without a window.
//!
//! The service holds `state/app.lock` as long as it lives, so there is one per workspace; the lock and the connection's
//! name go with the process. It reads MUTHUR's saved state at the start; from then on what it has in memory is the truth (`store`).
//!
//! Closing: the window has stopped the workers before (`agents::closing`). `finish` takes no new changes and lets the running ones
//! end, `stop` waits for them. Hooks
//! that wait for the user are sent away without an answer and connect again to the next service.
use crate::call::{self, Call, Caller, Presence};
use crate::channel::Channels;
use crate::cmd::{ipc, Request};
use crate::desktop::{self, Effect, Instruction};
use crate::observe::Observer;
use crate::{agents, checkin, config, deliverable, done, edit, hook, learn, ledger, limits, platform, queue, sessions, starts, status, usage};
use serde_json::Value;
use std::fs::File;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Callers served at the same time; the next ones wait for their turn.
const CALLERS: usize = 256;
const CLOSING: &str = "MUTHUR is closing. Nothing was done.";
/// How long closing waits for changes that are not on disk yet.
const SAVE_PATIENCE: Duration = Duration::from_secs(30);
const BROKEN: &str = "MUTHUR failed in the middle of this because of an error in its program (noted in state/hook.log). Look what was done before you repeat it";

#[derive(Debug, PartialEq)]
pub enum NotStarted {
    /// Another service has this workspace.
    Running,
    Failed(String),
}

#[derive(Default)]
struct State {
    /// Changes being carried out.
    changes: usize,
    callers: usize,
    closing: bool,
    over: bool,
}

struct Shared {
    home: PathBuf,
    state: Mutex<State>,
    changed: Condvar,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// None: the service is closing.
    fn begin(self: &Arc<Self>, while_closing: bool) -> Option<Change> {
        let mut s = self.state();
        if s.over || s.closing && !while_closing {
            return None;
        }
        s.changes += 1;
        Some(Change(self.clone()))
    }

    /// An error of the program ends this one request, not the service.
    fn contained<T>(&self, work: impl FnOnce() -> T) -> Result<T, String> {
        catch_unwind(AssertUnwindSafe(work)).map_err(|p| {
            let why = p.downcast_ref::<String>().cloned().or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default();
            hook::log(&self.home, &format!("service: error in the program: {why}"));
            BROKEN.to_string()
        })
    }
}

/// A change that is being carried out, until it is dropped.
struct Change(Arc<Shared>);

impl Drop for Change {
    fn drop(&mut self) {
        self.0.state().changes -= 1;
        self.0.changed.notify_all();
    }
}

pub struct Service {
    shared: Arc<Shared>,
    listener: Mutex<Option<JoinHandle<()>>>,
    observer: OnceLock<Observer>,
    channels: Channels,
    lock: Mutex<Option<File>>,
}

impl Service {
    pub fn start(home: &Path) -> Result<Service, NotStarted> {
        let lock = only_one(home)?;
        read_state(home);
        agents::closing::reopened(home);
        let failed = |e: std::io::Error| NotStarted::Failed(format!("The local connection for the mu command could not be opened: {e}"));
        let listener = ipc::Listener::bind(home).map_err(failed)?;
        let shared = Arc::new(Shared { home: home.to_path_buf(), state: Mutex::default(), changed: Condvar::new() });
        let s = shared.clone();
        starts::run_here(move || run_waiting(&s));
        let s = shared.clone();
        let listener = std::thread::spawn(move || listen(&s, &listener));
        let s = shared.clone();
        let channels = Channels::start(home, Box::new(move || s.begin(false).map(|c| Box::new(c) as _)));
        Ok(Service { shared, listener: Mutex::new(Some(listener)), observer: OnceLock::new(), channels, lock: Mutex::new(Some(lock)) })
    }

    /// What the service sees. It looks from the first call on.
    pub fn observe(&self) -> &Observer {
        self.observer.get_or_init(|| Observer::start(&self.shared.home))
    }

    /// Carry out what the user did in the window, or read what it shows.
    pub fn instruct(&self, what: Instruction) -> Result<Value, String> {
        let _change = match what.effect() {
            Effect::Reads => None,
            effect => Some(self.shared.begin(effect == Effect::Ends).ok_or_else(|| crate::refuse(CLOSING))?),
        };
        self.shared.contained(|| desktop::carry_out(what)).unwrap_or_else(Err)
    }

    /// Take no new changes from now on.
    pub fn finish(&self) {
        self.shared.state().closing = true;
    }

    /// How many changes are still being carried out.
    pub fn unfinished(&self) -> usize {
        self.shared.state().changes
    }

    /// Finish what runs, at most `patience` long, and answer nobody any more. False: something was still running.
    pub fn stop(&self, patience: Duration) -> bool {
        self.finish();
        let until = Instant::now() + patience;
        let mut s = self.shared.state();
        while s.changes > 0 {
            let Some(left) = until.checked_duration_since(Instant::now()).filter(|d| !d.is_zero()) else { break };
            s = self.shared.changed.wait_timeout(s, left).unwrap_or_else(|e| e.into_inner()).0;
        }
        s.over = true;
        let done = s.changes == 0;
        drop(s);
        if let Some(o) = self.observer.get() {
            o.stop();
        }
        self.channels.stop();
        self.shared.changed.notify_all();
        if !crate::store::flush(SAVE_PATIENCE) {
            crate::store::failures(&self.shared.home).iter().for_each(|e| hook::log(&self.shared.home, &format!("closing: {e}")));
        }
        if let Some(t) = self.listener.lock().unwrap_or_else(|e| e.into_inner()).take() {
            // it waits for the next caller: be that one. A caller that is gone before it looks goes unseen, hence again
            while !t.is_finished() {
                ipc::knock(&self.shared.home);
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        done
    }

    /// Stop, and let another MUTHUR have this workspace while this process still runs: it starts the updated one.
    pub fn release(&self) {
        self.stop(Duration::ZERO);
        *self.lock.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        self.stop(Duration::ZERO);
    }
}

/// Everything MUTHUR saved is read now, once: from here on memory is the truth (`store`). What cannot be read says why
/// when it is asked for, and is tried again then. The task systems' issues are read with their first tasks.
fn read_state(home: &Path) {
    let _ = config::held(home);
    let _ = (ledger::load(home), sessions::load(home), queue::load(home));
    let _ = (ledger::mu_state(home), deliverable::all(home), limits::load(home, 0), usage::snapshot_tokens(home));
    let _ = (learn::counts(home), checkin::last_briefing(home));
    let _ = crate::rec::runs(home);
    done::read_saved(home);
    edit::read_saved(home);
}

/// `state/app.lock`, held for as long as the service lives.
fn only_one(home: &Path) -> Result<File, NotStarted> {
    let dir = status::state_dir(home);
    let path = dir.join("app.lock");
    let failed = |e: std::io::Error| NotStarted::Failed(format!("{} cannot be opened: {e}", path.display()));
    std::fs::create_dir_all(&dir).map_err(failed)?;
    platform::keep_private(&dir);
    platform::hold(&path).map_err(failed)?.ok_or(NotStarted::Running)
}

fn listen(shared: &Arc<Shared>, listener: &ipc::Listener) {
    loop {
        let mut s = shared.state();
        while s.callers >= CALLERS && !s.over {
            s = shared.changed.wait(s).unwrap_or_else(|e| e.into_inner());
        }
        drop(s);
        let caller = listener.accept();
        let mut s = shared.state();
        if s.over {
            return;
        }
        match caller {
            Ok(c) => {
                s.callers += 1;
                drop(s);
                let shared = shared.clone();
                std::thread::spawn(move || {
                    // whatever becomes of the caller, it leaves its place
                    let _ = shared.contained(|| attend(&shared, c));
                    shared.state().callers -= 1;
                    shared.changed.notify_all();
                });
            }
            Err(e) => {
                drop(s);
                hook::log(&shared.home, &format!("service: a caller could not be connected: {e}"));
                std::thread::sleep(Duration::from_secs(1));
            }
        }
    }
}

/// One caller: its request, and its answer. A change counts as running until its answer is sent.
fn attend(shared: &Arc<Shared>, mut connection: ipc::Connection) {
    let peer = connection.caller();
    let mut change = None;
    let mut later = None;
    let served = ipc::serve(&mut connection, |m| {
        let ipc::Message { request, cwd, input, caller, sessions, hook_path, .. } = m;
        let ends = matches!(&request, Request::Hook(h) if h.event.as_deref() == Some("session-end"));
        // the other hooks go on while MUTHUR closes: its session is still there then. Some wait for hours, so none is waited for
        if ends || !matches!(request, Request::Hook(_) | Request::StatusLine(_)) {
            change = Some(shared.begin(ends).ok_or(CLOSING)?);
        }
        let peer = peer.map_err(|e| format!("The caller could not be identified: {e}"))?;
        let (pid, s) = (peer.pid(), shared.clone());
        let mut caller = Caller::new(caller, pid, move || match s.state().over {
            true => Presence::Closing,
            false if peer.there() => Presence::There,
            false => Presence::Gone,
        });
        caller.sessions = sessions;
        caller.hook_path = hook_path;
        let call = Call::new(cwd, input, caller);
        if ends {
            // the agent CLI gives all hooks of a session's end a second or two: it hears that this arrived, the work comes after
            later = Some((request, call));
            return Ok(ipc::Answer::default());
        }
        let done = shared.contained(|| call::answer(&request, &call)).unwrap_or_else(|why| call::answer_of(Err(why), &[]));
        if call.caller.sent_away() {
            Err(CLOSING.into())
        } else {
            Ok(done)
        }
    });
    if let Some((request, call)) = later {
        let _ = shared.contained(|| call::answer(&request, &call));
    }
    drop(change);
    if let Err(e) = served {
        hook::log(&shared.home, &format!("service: a caller got no answer: {e}"));
    }
}

/// What `starts::kick` asks for.
fn run_waiting(shared: &Arc<Shared>) {
    let Some(_change) = shared.begin(false) else { return };
    if let Err(e) = shared.contained(agents::start_waiting).and_then(|r| r) {
        hook::log(&shared.home, &format!("waiting starts not checked: {e}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home(tag: &str) -> PathBuf {
        let h = std::env::temp_dir().join(format!("mu-service-{tag}-{}", std::process::id()));
        std::fs::remove_dir_all(&h).ok();
        std::fs::create_dir_all(&h).unwrap();
        h
    }

    #[test]
    fn one_service_per_workspace_and_the_next_one_starts_at_once() {
        let h = home("one");
        let first = Service::start(&h).unwrap();
        assert_eq!(Service::start(&h).err(), Some(NotStarted::Running));
        assert!(first.stop(Duration::ZERO));
        drop(first);
        Service::start(&h).unwrap();
        std::fs::remove_dir_all(&h).ok();
    }

    /// Without the lock two could run: then none does.
    #[test]
    fn no_service_without_its_lock_or_its_connection() {
        let h = home("lock");
        std::fs::write(h.join("state"), "a file where the folder should be").unwrap();
        assert!(matches!(Service::start(&h), Err(NotStarted::Failed(_))));
        std::fs::remove_file(h.join("state")).unwrap();
        let other = ipc::Listener::bind(&h).unwrap();
        assert!(matches!(Service::start(&h), Err(NotStarted::Failed(_))));
        drop(other);
        Service::start(&h).unwrap();
        std::fs::remove_dir_all(&h).ok();
    }

    #[test]
    fn closing_waits_for_running_changes_and_takes_no_new_ones() {
        let h = home("closing");
        let s = Service::start(&h).unwrap();
        let running = s.shared.begin(false).unwrap();
        s.finish();
        assert!(s.shared.begin(false).is_none());
        assert_eq!(s.instruct(Instruction::PauseQueue(true)), Err(crate::refuse(CLOSING)));
        // the end of MUTHUR's session is still recorded
        assert!(s.shared.begin(true).is_some());
        assert_eq!(s.unfinished(), 1);
        std::thread::scope(|scope| {
            let stop = scope.spawn(|| s.stop(Duration::from_secs(20)));
            std::thread::sleep(Duration::from_millis(100));
            assert!(!stop.is_finished());
            drop(running);
            assert!(stop.join().unwrap());
        });
        let request = crate::cmd::parse(&["config", "get"]).unwrap();
        assert_eq!(ipc::call(&h, &ipc::Message::new(request, h.clone(), String::new()), None), Err(ipc::CallError::NotRunning));
        std::fs::remove_dir_all(&h).ok();
    }

    #[test]
    fn an_error_in_the_program_ends_one_request_only() {
        let h = home("panic");
        let s = Service::start(&h).unwrap();
        let shared = s.shared.clone();
        let change = shared.begin(false);
        assert_eq!(shared.contained(|| -> () { panic!("on purpose") }), Err(BROKEN.to_string()));
        drop(change);
        assert_eq!(s.unfinished(), 0);
        assert!(std::fs::read_to_string(h.join("state").join("hook.log")).unwrap().contains("on purpose"));
        std::fs::remove_dir_all(&h).ok();
    }
}
