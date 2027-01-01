//! The connection to Codex's server: one `codex app-server` for all sessions, a child of MUTHUR. It speaks JSON-RPC 2.0 without the
//! version field, one message a line. There is no port and no token: only MUTHUR holds the pipe, and when MUTHUR ends the server
//! ends too, with its sessions. Their conversations stay on disk.
//!
//! MUTHUR's own session is a Codex in the app's terminal. Before each start a second server runs for a moment, with the flags of that
//! command line: it says what they come to, and opens the conversation that the terminal then goes on with.
//!
//! What a session does arrives here: a turn that begins or ends, and a call that needs the user. MUTHUR hears of it through
//! `mu hook`, like from any other agent CLI, and only a yes from there is passed on, for that one call.
use crate::hooks::{self, Own};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

const START_SECS: u64 = 30;
const CALL_SECS: u64 = 60;
const CLOSE_SECS: u64 = 15;

/// What MUTHUR calls itself. Codex stores it with every session that MUTHUR starts (`originator`).
pub const CLIENT: &str = "muthur";
/// The same for its own session, which is not listed among the workers.
pub const TERMINAL: &str = "muthur-session";

pub type Version = (u32, u32, u32);

/// Why a call has no result.
#[derive(Debug)]
pub enum CallError {
    /// The server answered that it did not do it.
    Said(String),
    /// No answer: whether it was done is not known.
    Lost(String),
}

impl CallError {
    pub fn text(self) -> String {
        match self {
            CallError::Said(e) | CallError::Lost(e) => e,
        }
    }
}

/// A session this server runs.
#[derive(Clone, Debug, Default)]
pub struct Opened {
    pub name: String,
    pub cwd: PathBuf,
    /// Codex's log of it.
    pub log: String,
    pub own: Own,
    /// May it write in its folder?
    pub writes: bool,
    pub writable_roots: Vec<PathBuf>,
    /// The turn that runs.
    pub turn: Option<String>,
    /// The last one that ended, and why when it failed.
    pub ended: String,
    pub failed: String,
    /// It is being closed: MUTHUR hears nothing of its turns any more.
    pub closing: bool,
}

/// What MUTHUR is told, one after the other.
enum Told {
    /// A turn of the session began (true) or ended.
    Turn(bool, String, Box<Opened>),
    /// Everything before this was told.
    Mark(Sender<()>),
}

struct Wait {
    /// The session in which the call starts a turn.
    turn_of: Option<String>,
    tx: Sender<Result<Value, String>>,
}

pub struct Connection {
    pub version: Version,
    /// Codex's folder, as it says itself.
    pub home: PathBuf,
    pub on_windows: bool,
    pid: u32,
    child: Mutex<Child>,
    input: Mutex<ChildStdin>,
    next: AtomicU64,
    waiting: Mutex<HashMap<u64, Wait>>,
    gone: AtomicBool,
    open: Mutex<HashMap<String, Opened>>,
    /// The open permission requests with their session, from the moment they arrive until they are over, and the hook that asks
    /// the user once it runs. Only the reader adds one.
    asking: Mutex<HashMap<String, (String, Option<Child>)>>,
    /// What the file changes that run would change, by call, with their session: a request for one does not say it.
    changes: Mutex<HashMap<String, (String, Value)>>,
    told: Sender<Told>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A hook of MUTHUR in the folder of a session, not started yet.
fn hook(args: &[String], o: &Opened) -> Command {
    let mut cmd = Command::new(&o.own.exe);
    cmd.args(args).current_dir(&o.cwd).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    mu_core::platform::no_window(&mut cmd);
    cmd
}

fn payload(session: &str, o: &Opened, item: Value) -> Vec<u8> {
    json!({"session_id": session, "transcript_path": o.log, "cwd": o.cwd.to_string_lossy(), "item": item}).to_string().into_bytes()
}

fn tell(begins: bool, session: &str, o: &Opened) {
    let Ok(mut h) = hook(if begins { &o.own.prompt } else { &o.own.stop }, o).spawn() else { return };
    if let Some(mut i) = h.stdin.take() {
        i.write_all(&payload(session, o, Value::Null)).ok();
    }
    h.wait_with_output().ok();
}

impl Connection {
    /// `flags` come before the command.
    pub fn start((program, pre): (PathBuf, Vec<PathBuf>), client: &str, flags: &[String], worker: bool) -> Result<Arc<Connection>, String> {
        let mut cmd = Command::new(&program);
        if worker {
            mu_core::agent_cli::worker_environment(&mut cmd)?;
        }
        cmd.args(pre).args(flags).arg("app-server").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        mu_core::platform::no_window(&mut cmd);
        let mut child = cmd.spawn().map_err(|e| format!("cannot start {}: {e}", program.display()))?;
        let (mut input, output, errors) = (child.stdin.take().expect("piped"), child.stdout.take().expect("piped"), child.stderr.take().expect("piped"));
        // the end of what it wrote there: why it ended
        let said = Arc::new(Mutex::new(String::new()));
        let last = said.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(errors).lines().map_while(Result::ok) {
                let mut s = lock(&last);
                let all = format!("{s} {line}");
                *s = all.trim().chars().skip(all.trim().chars().count().saturating_sub(500)).collect();
            }
        });
        // the handshake, before anybody else can use the connection
        let hello = json!({"id": 0, "method": "initialize", "params": {"clientInfo": {"name": client, "title": "MUTHUR", "version": env!("CARGO_PKG_VERSION")},
            // messages for a session that another Codex runs
            "capabilities": {"experimentalApi": client == TERMINAL}}});
        let mut output = BufReader::new(output);
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let answer = std::iter::from_fn(|| read_message(&mut output)).find(|m| m["id"] == 0 && m["method"].is_null());
            tx.send((answer, output)).ok();
        });
        let begun = writeln!(input, "{hello}").and_then(|()| input.flush()).map_err(|e| e.to_string());
        let answered = begun.and_then(|()| rx.recv_timeout(Duration::from_secs(START_SECS)).map_err(|_| "it did not answer".to_string()));
        let checked = answered.and_then(|(first, output)| {
            let r = first.ok_or("it ended")?["result"].take();
            let agent = r["userAgent"].as_str().unwrap_or("");
            let version = version_in(agent).ok_or_else(|| format!("it does not say its version ('{agent}')"))?;
            writeln!(input, "{}", json!({"method": "initialized"})).and_then(|()| input.flush()).map_err(|e| e.to_string())?;
            Ok((version, r, output))
        });
        let (version, r, output) = match checked {
            Ok(x) => x,
            Err(e) => {
                child.kill().ok();
                child.wait().ok();
                std::thread::sleep(Duration::from_millis(100));
                let said = lock(&said).clone();
                return Err(format!("Codex's server ({}) cannot be used: {e}{}", program.display(), if said.is_empty() { said } else { format!(" ({said})") }));
            }
        };
        let (told, all) = channel::<Told>();
        std::thread::spawn(move || {
            all.iter().for_each(|t| match t {
                Told::Turn(begins, session, o) => tell(begins, &session, &o),
                Told::Mark(tx) => drop(tx.send(())),
            })
        });
        let c = Arc::new(Connection {
            version,
            home: r["codexHome"].as_str().unwrap_or("").into(),
            on_windows: r["platformOs"] == "windows",
            pid: child.id(),
            child: Mutex::new(child),
            input: Mutex::new(input),
            next: AtomicU64::new(1),
            waiting: Mutex::default(),
            gone: AtomicBool::new(false),
            open: Mutex::default(),
            asking: Mutex::default(),
            changes: Mutex::default(),
            told,
        });
        let reader = c.clone();
        std::thread::spawn(move || reader.read(output));
        Ok(c)
    }

    pub fn runs(&self) -> bool {
        !self.gone.load(Ordering::SeqCst)
    }

    /// End the server.
    pub fn quit(&self) {
        lock(&self.child).kill().ok();
    }

    pub fn pid(&self) -> u64 {
        self.pid.into()
    }

    fn write(&self, message: &Value) -> Result<(), String> {
        let mut input = lock(&self.input);
        writeln!(input, "{message}").and_then(|()| input.flush()).map_err(|e| format!("the connection to its server broke: {e}"))
    }

    pub fn call(&self, method: &str, params: Value) -> Result<Value, CallError> {
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = channel();
        let turn_of = (method == "turn/start").then(|| params["threadId"].as_str().unwrap_or("").to_string());
        lock(&self.waiting).insert(id, Wait { turn_of, tx });
        // after the entry: whoever ends the connection empties the list, before or after this
        let sent = if self.runs() { self.write(&json!({"id": id, "method": method, "params": params})) } else { Err("its server has ended".into()) };
        let answer = sent.and_then(|()| {
            rx.recv_timeout(Duration::from_secs(CALL_SECS)).map_err(|e| match e {
                RecvTimeoutError::Timeout => format!("its server did not answer {method} within {CALL_SECS} s"),
                RecvTimeoutError::Disconnected => format!("its server ended before it answered {method}"),
            })
        });
        lock(&self.waiting).remove(&id);
        answer.map_err(CallError::Lost)?.map_err(CallError::Said)
    }

    fn read(self: Arc<Self>, mut output: BufReader<std::process::ChildStdout>) {
        while let Some(m) = read_message(&mut output) {
            match (&m["id"], m["method"].as_str()) {
                (Value::Null, Some(method)) => self.heard(method, &m["params"]),
                (Value::Null, None) => {}
                (_, Some(method)) => self.asked(&m["id"], method, &m["params"]),
                (id, None) => {
                    let Some(w) = id.as_u64().and_then(|id| lock(&self.waiting).remove(&id)) else { continue };
                    let failed = m["error"].is_object().then(|| m["error"]["message"].as_str().unwrap_or("an error without a text").to_string());
                    if let (None, Some(session), Some(turn)) = (&failed, &w.turn_of, m["result"]["turn"]["id"].as_str()) {
                        self.runs_turn(session, turn);
                    }
                    w.tx.send(failed.map_or_else(|| Ok(m["result"].clone()), Err)).ok();
                }
            }
        }
        self.gone.store(true, Ordering::SeqCst);
        lock(&self.waiting).clear();
        lock(&self.open).clear();
        // nobody is left to take an answer: MUTHUR then closes these requests as not answered
        lock(&self.asking).drain().filter_map(|(_, (_, hook))| hook).for_each(finish);
        let mut child = lock(&self.child);
        child.kill().ok();
        child.wait().ok();
    }

    fn tell_turn(&self, begins: bool, session: &str, o: &Opened) {
        if !o.closing {
            self.told.send(Told::Turn(begins, session.into(), Box::new(o.clone()))).ok();
        }
    }

    /// Wait until MUTHUR was told of every turn up to now.
    fn all_told(&self) {
        let (tx, rx) = channel();
        self.told.send(Told::Mark(tx)).ok();
        rx.recv_timeout(Duration::from_secs(CLOSE_SECS)).ok();
    }

    /// `turn` runs in `session`: the server said so with its answer or on its own, whichever came first.
    fn runs_turn(&self, session: &str, turn: &str) {
        let mut open = lock(&self.open);
        let Some(o) = open.get_mut(session).filter(|o| o.ended != turn && o.turn.as_deref() != Some(turn)) else { return };
        o.turn = Some(turn.into());
        o.failed.clear();
        self.tell_turn(true, session, o);
    }

    fn heard(&self, method: &str, p: &Value) {
        let session = p["threadId"].as_str().unwrap_or("");
        match method {
            "turn/started" => self.runs_turn(session, p["turn"]["id"].as_str().unwrap_or("")),
            "turn/completed" => {
                let mut open = lock(&self.open);
                let Some(o) = open.get_mut(session) else { return };
                o.turn = None;
                o.ended = p["turn"]["id"].as_str().unwrap_or("").into();
                if p["turn"]["status"] == "failed" {
                    o.failed = p["turn"]["error"]["message"].as_str().unwrap_or("Codex gives no reason").into();
                }
                self.tell_turn(false, session, o);
                drop(open);
                lock(&self.changes).retain(|_, (s, _)| s != session);
            }
            "item/started" if p["item"]["type"] == "fileChange" => {
                lock(&self.changes).insert(p["item"]["id"].as_str().unwrap_or("").into(), (session.into(), p["item"]["changes"].clone()));
            }
            // answered, or over without an answer
            "serverRequest/resolved" => {
                if let Some((_, Some(hook))) = lock(&self.asking).remove(&p["requestId"].to_string()) {
                    finish(hook);
                }
            }
            "thread/closed" => self.forget(session),
            "thread/status/changed" if p["status"]["type"] == "notLoaded" => self.forget(session),
            _ => {}
        }
    }

    /// The server asks MUTHUR for something. Only a permission for one call goes to the user; everything else is refused.
    fn asked(self: &Arc<Self>, id: &Value, method: &str, p: &Value) {
        let session = p["threadId"].as_str().unwrap_or("").to_string();
        let change = lock(&self.changes).get(p["itemId"].as_str().unwrap_or("")).filter(|(s, _)| *s == session).map(|(_, c)| c.clone());
        let item = hooks::asked(method, p, change.as_ref());
        let (Some(item), Some(o)) = (item, self.opened(&session)) else {
            self.write(&json!({"id": id, "error": {"code": -32601, "message": "not offered by MUTHUR"}})).ok();
            return;
        };
        let (c, id) = (self.clone(), id.clone());
        // here and not in the thread: the next message may already say that it is over
        self.note(&id.to_string(), &session);
        std::thread::spawn(move || {
            let free = item["network"] != true && item["command"].as_str().is_some_and(|l| hooks::needs_nobody(l, &o.own.allow));
            let decision = if free {
                lock(&c.asking).remove(&id.to_string());
                Some("accept")
            } else {
                // over: nobody waits for an answer
                let Some(said) = c.ask(&session, &o, &id.to_string(), item) else { return };
                hooks::decision(&said)
            };
            let answer = match decision {
                Some(d) => json!({"id": id, "result": {"decision": d}}),
                None => json!({"id": id, "error": {"code": -32000, "message": "Nobody answered this permission request. That is no approval."}}),
            };
            c.write(&answer).ok();
        });
    }

    /// A permission request arrived.
    fn note(&self, request: &str, session: &str) {
        lock(&self.asking).insert(request.into(), (session.into(), None));
    }

    /// Ask MUTHUR and wait for what its hook prints: empty when there is no answer. None: the request is over.
    fn ask(&self, session: &str, o: &Opened, request: &str, item: Value) -> Option<String> {
        // the end of the turn before, told late, would take this request away
        self.all_told();
        let (input, output) = {
            // in one step: a request that ends before this gets no hook, one that ends after it finds the hook to end
            let mut asking = lock(&self.asking);
            let (_, waits) = asking.get_mut(request)?;
            match hook(&o.own.permission, o).spawn() {
                Ok(h) => {
                    // one that outlived MUTHUR would ask the next one again, for a call that is over
                    mu_core::process::end_with_this_one(h.id()).ok();
                    let h = waits.insert(h);
                    (h.stdin.take(), h.stdout.take())
                }
                Err(_) => {
                    asking.remove(request);
                    return Some(String::new());
                }
            }
        };
        if let Some(mut i) = input {
            i.write_all(&payload(session, o, item)).ok();
        }
        let mut text = String::new();
        output.map(|mut o| o.read_to_string(&mut text));
        // no longer there: it was ended because the request is over
        let (_, hook) = lock(&self.asking).remove(request)?;
        let ended = hook.map(|mut h| h.wait());
        Some(if matches!(ended, Some(Ok(s)) if s.success()) { text } else { String::new() })
    }

    pub fn opened(&self, session: &str) -> Option<Opened> {
        lock(&self.open).get(session).cloned()
    }

    pub fn all_opened(&self) -> Vec<(String, Opened)> {
        lock(&self.open).iter().map(|(k, v)| (k.clone(), v.clone())).collect()
    }

    pub fn open(&self, session: &str, o: Opened) {
        lock(&self.open).insert(session.into(), o);
    }

    /// The session does not run here any more.
    fn forget(&self, session: &str) {
        lock(&self.open).remove(session);
        lock(&self.changes).retain(|_, (s, _)| s != session);
        let mut asking = lock(&self.asking);
        let over: Vec<String> = asking.iter().filter(|(_, (s, _))| s == session).map(|(r, _)| r.clone()).collect();
        over.iter().filter_map(|r| asking.remove(r)?.1).for_each(finish);
    }

    /// Does the session wait for the user's answer?
    pub fn asks(&self, session: &str) -> bool {
        lock(&self.asking).values().any(|(s, hook)| s == session && hook.is_some())
    }

    /// End a session with everything it started. An interrupted turn alone would leave its background processes. Ok: it is closed.
    pub fn close(&self, session: &str) -> Result<(), CallError> {
        // a turn told late would say that a session goes on which MUTHUR has written down as ended
        let mut busy = false;
        if let Some(o) = lock(&self.open).get_mut(session) {
            (o.closing, busy) = (true, o.turn.is_some());
        }
        self.end(session).inspect_err(|_| {
            // it may go on: MUTHUR hears of its turns again, and of what changed meanwhile
            if let Some(o) = lock(&self.open).get_mut(session) {
                o.closing = false;
                if o.turn.is_some() != busy {
                    self.tell_turn(!busy, session, o);
                }
            }
        })
    }

    fn end(&self, session: &str) -> Result<(), CallError> {
        self.all_told();
        if let Some(turn) = self.opened(session).and_then(|o| o.turn) {
            // it may have just ended
            match self.call("turn/interrupt", json!({"threadId": session, "turnId": turn})) {
                Err(e @ CallError::Lost(_)) => return Err(e),
                Ok(_) | Err(CallError::Said(_)) => {}
            }
        }
        self.call("thread/unsubscribe", json!({"threadId": session}))?;
        let until = Instant::now() + Duration::from_secs(CLOSE_SECS);
        while self.opened(session).is_some() {
            if Instant::now() > until {
                return Err(CallError::Lost(format!("Codex did not say within {CLOSE_SECS} s that the session is closed")));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Ok(())
    }
}

fn finish(mut hook: Child) {
    hook.kill().ok();
    hook.wait().ok();
}

/// The next message. None: the connection is over, or what comes is not the protocol.
fn read_message(from: &mut impl BufRead) -> Option<Value> {
    loop {
        let mut line = vec![];
        if from.read_until(b'\n', &mut line).ok()? == 0 {
            return None;
        }
        if !line.trim_ascii().is_empty() {
            return serde_json::from_slice(&line).ok().filter(Value::is_object);
        }
    }
}

/// `muthur/0.175.0 (Windows ..)`: the client's name, then Codex's version.
fn version_in(agent: &str) -> Option<Version> {
    let mut n = agent.split_once('/')?.1.split([' ', '.', '-', '+']).map(|n| n.parse().ok());
    Some((n.next()??, n.next()??, n.next()??))
}

/// Codex's folder where no server says it: `CODEX_HOME`, else `~/.codex`.
pub fn home() -> Option<PathBuf> {
    let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    var("CODEX_HOME").or_else(|| Some(var("USERPROFILE").or_else(|| var("HOME"))?.join(".codex")))
}

pub fn text_of(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_are_lines() {
        let mut some = "{\"a\":\"\u{e4}\"}\r\n\n{}\nno json\n{}\n".as_bytes();
        assert_eq!([read_message(&mut some), read_message(&mut some), read_message(&mut some)], [Some(json!({"a": "\u{e4}"})), Some(json!({})), None]);
        assert_eq!(read_message(&mut "".as_bytes()), None);
    }

    #[test]
    fn the_version_is_the_one_that_runs() {
        assert_eq!(version_in("muthur/0.175.0 (Windows 10.0.26300; x86_64) xterm (muthur; 1)"), Some((0, 175, 0)));
        assert_eq!(version_in("muthur/1.2.3-alpha.4 (x)"), Some((1, 2, 3)));
        assert!(version_in("muthur/x").is_none() && version_in("").is_none());
    }

    /// A connection whose server says nothing, and what MUTHUR would be told. The test program itself is the server and the hook.
    fn silent() -> (Arc<Connection>, std::sync::mpsc::Receiver<Told>, Opened) {
        let me = std::env::current_exe().unwrap();
        let mut child = Command::new(&me).arg("--list").stdin(Stdio::piped()).stdout(Stdio::null()).spawn().unwrap();
        let input = child.stdin.take().unwrap();
        child.wait().unwrap();
        let (told, all) = channel();
        let c = Connection {
            version: (0, 0, 0),
            home: PathBuf::new(),
            on_windows: false,
            pid: child.id(),
            child: Mutex::new(child),
            input: Mutex::new(input),
            next: AtomicU64::new(1),
            waiting: Mutex::default(),
            gone: AtomicBool::new(true),
            open: Mutex::default(),
            asking: Mutex::default(),
            changes: Mutex::default(),
            told,
        };
        let own = Own { exe: text_of(&me), permission: vec!["--list".into()], ..Default::default() };
        (Arc::new(c), all, Opened { cwd: std::env::temp_dir(), own, ..Default::default() })
    }

    #[test]
    fn a_request_that_ends_before_its_hook_runs_asks_nobody() {
        let (c, told, o) = silent();
        c.open("s", o.clone());
        let over: [(&str, Value); 3] = [("", Value::Null), ("serverRequest/resolved", json!({"requestId": 7, "threadId": "s"})), ("thread/closed", json!({"threadId": "s"}))];
        for (what, p) in over {
            c.note("7", "s");
            assert!(!c.asks("s"), "nobody is asked yet");
            let (asker, data) = (c.clone(), o.clone());
            let t = std::thread::spawn(move || asker.ask("s", &data, "7", Value::Null));
            // it waits until MUTHUR was told of the turns before
            let Ok(Told::Mark(go)) = told.recv() else { panic!("it does not wait") };
            c.heard(what, &p);
            go.send(()).unwrap();
            let said = t.join().unwrap();
            // the hook ran exactly when the request was still open: its output is there
            assert_eq!(said.is_some_and(|s| !s.is_empty()), what.is_empty(), "{what}");
            assert!(!c.asks("s") && lock(&c.asking).is_empty(), "{what}");
        }
    }

    #[test]
    fn a_session_that_could_not_be_closed_is_told_of_again() {
        let (c, told, o) = silent();
        c.open("s", Opened { turn: Some("t1".into()), ..o });
        let closer = c.clone();
        let t = std::thread::spawn(move || closer.close("s"));
        let Ok(Told::Mark(go)) = told.recv() else { panic!("it does not wait") };
        // its turn ends meanwhile: kept back
        c.heard("turn/completed", &json!({"threadId": "s", "turn": {"id": "t1", "status": "interrupted"}}));
        assert!(told.try_recv().is_err());
        go.send(()).unwrap();
        assert!(matches!(t.join().unwrap(), Err(CallError::Lost(_))));
        assert!(matches!(told.try_recv(), Ok(Told::Turn(false, ..))), "MUTHUR hears of it after all");
        c.heard("turn/started", &json!({"threadId": "s", "turn": {"id": "t2"}}));
        assert!(matches!(told.try_recv(), Ok(Told::Turn(true, ..))), "and of the next one");
    }
}
