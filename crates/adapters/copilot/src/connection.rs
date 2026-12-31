//! The connection to Copilot's server: one `copilot --headless --stdio` for all sessions, a child of MUTHUR. It speaks JSON-RPC 2.0
//! with a `Content-Length` header before each message. There is no port and no token: only MUTHUR holds the pipe, and when MUTHUR
//! ends the server ends too, with its sessions. Their conversations stay on disk.
//!
//! A permission request of a session arrives here. It goes to MUTHUR through `mu hook permission` like that of any other agent CLI,
//! and only a yes from there is passed on, for that one request.
use crate::hooks::{self, Own};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

/// The first version this was tested with, and the protocol it speaks.
pub const MIN_VERSION: (u32, u32, u32) = (1, 0, 129);
const PROTOCOL: u64 = 4;

const START_SECS: u64 = 30;
const CALL_SECS: u64 = 60;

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
#[derive(Clone)]
pub struct Opened {
    pub name: String,
    pub cwd: PathBuf,
    pub own: Own,
}

type Waiting = HashMap<u64, Sender<Result<Value, String>>>;

pub struct Connection {
    pub version: String,
    pid: u32,
    child: Mutex<Child>,
    input: Mutex<ChildStdin>,
    next: AtomicU64,
    waiting: Mutex<Waiting>,
    gone: AtomicBool,
    /// The end of what it wrote to stderr: why it ended.
    said: Arc<Mutex<String>>,
    open: Mutex<HashMap<String, Opened>>,
    /// The session that only sends messages to MUTHUR's terminal session, once there is one.
    pub courier: Mutex<Option<String>>,
    /// The running hooks of open permission requests, by request, with their session.
    asking: Mutex<HashMap<String, (String, Child)>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn quiet(cmd: &mut Command) -> &mut Command {
    mu_core::platform::no_window(cmd);
    cmd
}

impl Connection {
    /// Start the server. `--sync-session=off`: no session is copied to the user's GitHub account.
    pub fn start((program, pre): (PathBuf, Vec<PathBuf>)) -> Result<Arc<Connection>, String> {
        let mut cmd = Command::new(&program);
        mu_core::agent_cli::worker_environment(&mut cmd)?;
        cmd.args(pre).args(["--headless", "--stdio", "--sync-session=off"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = quiet(&mut cmd).spawn().map_err(|e| format!("cannot start {}: {e}", program.display()))?;
        let (input, output, errors) = (child.stdin.take().expect("piped"), child.stdout.take().expect("piped"), child.stderr.take().expect("piped"));
        let said = Arc::new(Mutex::new(String::new()));
        let mut c = Connection {
            version: String::new(),
            pid: child.id(),
            child: Mutex::new(child),
            input: Mutex::new(input),
            next: AtomicU64::new(1),
            waiting: Mutex::default(),
            gone: AtomicBool::new(false),
            said: said.clone(),
            open: Mutex::default(),
            courier: Mutex::default(),
            asking: Mutex::default(),
        };
        std::thread::spawn(move || {
            for line in BufReader::new(errors).lines().map_while(Result::ok) {
                let mut s = lock(&said);
                *s = format!("{s} {line}").trim().chars().rev().take(500).collect::<Vec<_>>().into_iter().rev().collect();
            }
        });
        // the handshake, before anybody else can use the connection
        let mut output = BufReader::new(output);
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let first = read_message(&mut output);
            tx.send((first, output)).ok();
        });
        let begun = c
            .write(&json!({"jsonrpc": "2.0", "id": 0, "method": "connect", "params": {}}))
            .and_then(|()| rx.recv_timeout(Duration::from_secs(START_SECS)).map_err(|_| "it did not answer".to_string()));
        let checked = begun.and_then(|(first, output)| first.ok_or("it ended".to_string()).and_then(|m| fits(&m["result"])).map(|v| (v, output)));
        let (version, output) = match checked {
            Ok(x) => x,
            Err(e) => {
                c.end();
                std::thread::sleep(Duration::from_millis(100));
                let said = lock(&c.said).clone();
                return Err(format!("GitHub Copilot's server ({}) cannot be used: {e}{}", program.display(), if said.is_empty() { said } else { format!(" ({said})") }));
            }
        };
        c.version = version;
        let c = Arc::new(c);
        let reader = c.clone();
        std::thread::spawn(move || reader.read(output));
        Ok(c)
    }

    pub fn runs(&self) -> bool {
        !self.gone.load(Ordering::SeqCst)
    }

    pub fn pid(&self) -> u64 {
        self.pid.into()
    }

    fn end(&self) {
        let mut child = lock(&self.child);
        child.kill().ok();
        child.wait().ok();
    }

    fn write(&self, message: &Value) -> Result<(), String> {
        let text = message.to_string();
        let mut input = lock(&self.input);
        write!(input, "Content-Length: {}\r\n\r\n{text}", text.len()).and_then(|()| input.flush()).map_err(|e| format!("the connection to its server broke: {e}"))
    }

    pub fn call(&self, method: &str, params: Value) -> Result<Value, CallError> {
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = channel();
        lock(&self.waiting).insert(id, tx);
        // after the entry: whoever ends the connection empties the list, before or after this
        let sent = if self.runs() { self.write(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})) } else { Err("its server has ended".into()) };
        let answer = match sent {
            Ok(()) => rx.recv_timeout(Duration::from_secs(CALL_SECS)).map_err(|e| match e {
                std::sync::mpsc::RecvTimeoutError::Timeout => format!("its server did not answer {method} within {CALL_SECS} s"),
                std::sync::mpsc::RecvTimeoutError::Disconnected => format!("its server ended before it answered {method}"),
            }),
            Err(e) => Err(e),
        };
        lock(&self.waiting).remove(&id);
        answer.map_err(CallError::Lost)?.map_err(CallError::Said)
    }

    fn read(self: Arc<Self>, mut output: BufReader<std::process::ChildStdout>) {
        while let Some(m) = read_message(&mut output) {
            match (m["id"].as_u64(), m["method"].as_str()) {
                (Some(id), None) => {
                    if let Some(tx) = lock(&self.waiting).remove(&id) {
                        let failed = m["error"].is_object().then(|| m["error"]["message"].as_str().unwrap_or("an error without a text").to_string());
                        tx.send(failed.map_or_else(|| Ok(m["result"].clone()), Err)).ok();
                    }
                }
                (None, Some("session.event")) => self.event(&m["params"]),
                // MUTHUR offers the server nothing it could call
                (_, Some(_)) if !m["id"].is_null() => {
                    self.write(&json!({"jsonrpc": "2.0", "id": m["id"], "error": {"code": -32601, "message": "not offered"}})).ok();
                }
                _ => {}
            }
        }
        self.gone.store(true, Ordering::SeqCst);
        lock(&self.waiting).clear();
        lock(&self.open).clear();
        // nobody is left to take an answer: MUTHUR then closes these requests as not answered
        lock(&self.asking).drain().for_each(|(_, (_, hook))| finish(hook));
        self.end();
    }

    fn event(self: &Arc<Self>, params: &Value) {
        let (session, data) = (params["sessionId"].as_str().unwrap_or(""), &params["event"]["data"]);
        let request = data["requestId"].as_str().unwrap_or("");
        match params["event"]["type"].as_str() {
            Some("permission.requested") => {
                let (c, session, request, asked) = (self.clone(), session.to_string(), request.to_string(), data["permissionRequest"].clone());
                std::thread::spawn(move || {
                    let answer = c.ask(&session, &request, &asked);
                    // refused by the server when the request is over
                    c.call("session.permissions.handlePendingPermissionRequest", json!({"sessionId": session, "requestId": request, "result": hooks::decision(&answer)})).ok();
                });
            }
            Some("permission.completed") => {
                if let Some((_, hook)) = lock(&self.asking).remove(request) {
                    finish(hook);
                }
            }
            _ => {}
        }
    }

    /// Ask MUTHUR and wait for what its hook prints. Empty when there is no answer.
    fn ask(&self, session: &str, request: &str, asked: &Value) -> String {
        let Some(o) = self.opened(session) else { return String::new() };
        let Some((exe, args)) = o.own.permission.split_first() else { return String::new() };
        let mut cmd = Command::new(exe);
        cmd.args(args).current_dir(&o.cwd).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
        let Ok(mut hook) = quiet(&mut cmd).spawn() else { return String::new() };
        // one that outlived MUTHUR would ask the next one again, for a call that is over
        mu_core::process::end_with_this_one(hook.id()).ok();
        let (input, output) = (hook.stdin.take(), hook.stdout.take());
        lock(&self.asking).insert(request.into(), (session.into(), hook));
        if !self.runs() {
            lock(&self.asking).remove(request).into_iter().for_each(|(_, h)| finish(h));
        }
        if let Some(mut i) = input {
            i.write_all(json!({"sessionId": session, "cwd": o.cwd.to_string_lossy(), "permissionRequest": asked}).to_string().as_bytes()).ok();
        }
        let mut text = String::new();
        output.map(|mut o| o.read_to_string(&mut text));
        // no longer there: it was ended because the request is over
        let ended = lock(&self.asking).remove(request);
        match ended.map(|(_, mut h)| h.wait()) {
            Some(Ok(s)) if s.success() => text,
            _ => String::new(),
        }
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
    pub fn forget(&self, session: &str) {
        lock(&self.open).remove(session);
        let mut asking = lock(&self.asking);
        let over: Vec<String> = asking.iter().filter(|(_, (s, _))| s == session).map(|(r, _)| r.clone()).collect();
        over.iter().filter_map(|r| asking.remove(r)).for_each(|(_, hook)| finish(hook));
    }

    pub fn asks(&self, session: &str) -> bool {
        lock(&self.asking).values().any(|(s, _)| s == session)
    }
}

fn finish(mut hook: Child) {
    hook.kill().ok();
    hook.wait().ok();
}

/// The next message. None: the connection is over, or what comes is not the protocol.
fn read_message(from: &mut impl BufRead) -> Option<Value> {
    let mut length = None;
    loop {
        let mut line = String::new();
        if from.read_line(&mut line).ok()? == 0 {
            return None;
        }
        match line.trim_end().split_once(':') {
            Some((k, v)) if k.eq_ignore_ascii_case("content-length") => length = v.trim().parse::<usize>().ok(),
            None if line.trim_end().is_empty() => break,
            _ => {}
        }
    }
    let mut body = vec![0; length?];
    from.read_exact(&mut body).ok()?;
    serde_json::from_slice(&body).ok()
}

/// The version of the server that really runs. Err: MUTHUR cannot work with it.
fn fits(hello: &Value) -> Result<String, String> {
    let version = hello["version"].as_str().unwrap_or("");
    let (a, b, c) = MIN_VERSION;
    if version_of(version).is_none_or(|v| v < MIN_VERSION) {
        return Err(format!("MUTHUR needs version {a}.{b}.{c} or newer and this is '{version}' - run `copilot update`"));
    }
    if hello["protocolVersion"].as_u64() != Some(PROTOCOL) {
        return Err(format!("version {version} speaks protocol {}, and MUTHUR knows only {PROTOCOL} - update MUTHUR", hello["protocolVersion"]));
    }
    Ok(version.into())
}

fn version_of(s: &str) -> Option<(u32, u32, u32)> {
    let mut n = s.split(['.', '-', '+']).map(|n| n.parse().ok());
    Some((n.next()??, n.next()??, n.next()??))
}

/// The file of Copilot's log of a session: `<Copilot's folder>/session-state/<session>/events.jsonl`.
pub fn log_file(home: &Path, session: &str) -> PathBuf {
    home.join("session-state").join(session).join("events.jsonl")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_are_read_by_their_length() {
        let mut two = "Content-Length: 11\r\n\r\n{\"a\":\"\u{e4}b\"}content-length: 2\r\nX: y\r\n\r\n{}Content-Length: 9\r\n\r\n{".as_bytes();
        assert_eq!([read_message(&mut two), read_message(&mut two), read_message(&mut two)], [Some(json!({"a": "\u{e4}b"})), Some(json!({})), None]);
    }

    #[test]
    fn only_a_known_server_is_used() {
        let hello = |v: &str, p: u64| fits(&json!({"ok": true, "version": v, "protocolVersion": p}));
        assert_eq!(hello("1.0.129", 4), Ok("1.0.129".into()));
        assert!(hello("1.1.0-2", 4).is_ok());
        assert!(hello("1.0.24", 4).unwrap_err().contains("copilot update"));
        assert!(hello("1.0.130", 5).unwrap_err().contains("update MUTHUR") && fits(&Value::Null).is_err());
    }
}
