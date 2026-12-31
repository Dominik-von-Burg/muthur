//! The local connection between `mu` and MUTHUR: one request and one answer per connection, each as its length (4 bytes)
//! and JSON. Only programs of the same user on the same computer can connect (`ipc/windows.rs`, `ipc/linux.rs`).
//!
//! A caller must be able to tell "nothing happened" from "nobody knows": that is what `CallError` says. A request is never
//! sent twice.
use crate::Request;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[cfg(windows)]
#[path = "ipc/windows.rs"]
mod system;
#[cfg(not(windows))]
#[path = "ipc/linux.rs"]
mod system;

pub use system::{Caller, Connection, Listener};

/// Hooks carry the content of files.
pub const MAX_REQUEST: usize = 8 * 1024 * 1024;
pub const MAX_ANSWER: usize = 16 * 1024 * 1024;
/// How long a caller may take to hand over its request, and how long it may take to read its answer.
pub const REQUEST_TIME: Duration = Duration::from_secs(5);
pub const ANSWER_TIME: Duration = Duration::from_secs(30);

/// Both sides are built from the same sources, or they do not talk: the number changes with every change of the requests or
/// of this file, so nobody has to remember to raise it.
pub const PROTOCOL: u64 = hash(hash(FNV_START, include_bytes!("command.rs")), include_bytes!("ipc.rs"));
const FNV_START: u64 = 0xcbf2_9ce4_8422_2325;

const fn hash(mut h: u64, bytes: &[u8]) -> u64 {
    let mut i = 0;
    while i < bytes.len() {
        h = (h ^ bytes[i] as u64).wrapping_mul(0x0000_0100_0000_01b3);
        i += 1;
    }
    h
}

/// The workspace part of the endpoint's name. The same folder gives the same name however it is written.
fn workspace_key(home: &Path) -> String {
    let full = std::fs::canonicalize(home).unwrap_or_else(|_| home.to_path_buf());
    format!("{:016x}", hash(FNV_START, crate::platform::fold_case(&full.to_string_lossy()).as_bytes()))
}

/// One call of `mu`.
/// Set on provider processes that run workers and inherited by their commands.
pub const WORKER_MARKER: &str = "MU_WORKER_SESSION_ID";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Message {
    protocol: u64,
    pub request: Request,
    /// The caller's folder: relative paths start there.
    pub cwd: PathBuf,
    /// The caller's stdin, for the hooks.
    pub input: String,
    /// Tells this process from every other: a waiting hook that connects again says so with it. It claims nothing else.
    pub caller: String,
    /// The session the caller runs in, as its environment says: the provider session variables and the worker marker. The core knows from the
    /// agent CLI which one counts.
    pub sessions: BTreeMap<String, String>,
    /// The hook process’s ordered PATH entries. The service has its own environment.
    pub hook_path: Vec<PathBuf>,
}

impl Message {
    pub fn new(request: Request, cwd: PathBuf, input: String) -> Message {
        let sessions = std::env::vars_os().filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?))).filter(|(k, _)| k.ends_with("SESSION_ID") || k.ends_with("THREAD_ID")).collect();
        // a fresh `RandomState` is random in every process
        let random = std::hash::BuildHasher::hash_one(&std::collections::hash_map::RandomState::new(), std::time::SystemTime::now());
        let hook_path = if matches!(&request, Request::Hook(_)) {
            std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default()
        } else {
            Vec::new()
        };
        Message { protocol: PROTOCOL, request, cwd, input, caller: format!("{}-{random:016x}", std::process::id()), sessions, hook_path }
    }
}

/// What the caller prints, and its exit code.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Answer {
    pub out: String,
    pub err: String,
    pub code: i32,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
enum Reply {
    Answer(Answer),
    /// Nothing was carried out, and why.
    Refused(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum CallError {
    /// Nobody listens: nothing was sent, so nothing happened.
    NotRunning,
    /// Nothing was carried out, and why.
    Refused(String),
    /// The request was sent and no answer came: it may have been carried out, wholly or in part.
    NoAnswer(String),
}

impl std::fmt::Display for CallError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            CallError::NotRunning => write!(f, "MUTHUR is not running. Start the app."),
            CallError::Refused(why) => write!(f, "{why}"),
            CallError::NoAnswer(why) => write!(f, "MUTHUR did not answer ({why}). The outcome is unknown: look what was done before you repeat it."),
        }
    }
}

/// Send one message to the MUTHUR of `home` and wait for its answer, at most `patience` (None: as long as it takes).
pub fn call(home: &Path, message: &Message, patience: Option<Duration>) -> Result<Answer, CallError> {
    let bytes = serde_json::to_vec(message).map_err(|e| CallError::Refused(e.to_string()))?;
    if bytes.len() > MAX_REQUEST {
        return Err(CallError::Refused(format!("The request is too large ({} MB, at most {} MB).", bytes.len() >> 20, MAX_REQUEST >> 20)));
    }
    let mut c = Connection::open(home)?;
    // cut off half way, the other side has no request and does nothing; but whether it was half way is not certain here
    let sent = c.within(Some(REQUEST_TIME), |c| write_frame(c, &bytes));
    match c.within(patience, |c| read_frame(c, MAX_ANSWER)).map(|b| serde_json::from_slice::<Reply>(&b)) {
        Ok(Ok(Reply::Answer(a))) => Ok(a),
        Ok(Ok(Reply::Refused(why))) => Err(CallError::Refused(why)),
        Ok(Err(_)) => Err(CallError::NoAnswer("its answer cannot be read".into())),
        Err(e) => Err(CallError::NoAnswer(sent.err().unwrap_or(e).to_string())),
    }
}

/// Be a caller that says nothing, so that a listener that waits for one looks up. It may miss one: repeat it.
pub fn knock(home: &Path) {
    drop(Connection::open(home));
}

/// Answer one connection: read its message, let `carry_out` do it and send back what it says. Err of `carry_out`: nothing was
/// done, and why. A message that is late, cut off, too large or of another release is never carried out.
pub fn serve(c: &mut Connection, carry_out: impl FnOnce(Message) -> Result<Answer, String>) -> std::io::Result<()> {
    let reply = match c.within(Some(REQUEST_TIME), |c| read_frame(c, MAX_REQUEST)) {
        Ok(bytes) => match understand(&bytes).and_then(carry_out) {
            Ok(a) => Reply::Answer(a),
            Err(why) => Reply::Refused(why),
        },
        // the caller hears why, if it still listens
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData => Reply::Refused(e.to_string()),
        Err(e) => return Err(e),
    };
    let mut bytes = serde_json::to_vec(&reply)?;
    if bytes.len() > MAX_ANSWER {
        // it was carried out: this must not read as a refusal
        let err = format!("mu: it was carried out, but its answer is too large ({} MB)\n", bytes.len() >> 20);
        bytes = serde_json::to_vec(&Reply::Answer(Answer { err, code: 1, ..Default::default() }))?;
    }
    c.within(Some(ANSWER_TIME), |c| write_frame(c, &bytes))
}

fn understand(bytes: &[u8]) -> Result<Message, String> {
    #[derive(Deserialize)]
    struct Version {
        protocol: u64,
    }
    // first, because a message of another release may look different otherwise too
    match serde_json::from_slice::<Version>(bytes) {
        Ok(v) if v.protocol != PROTOCOL => Err("mu and the app are from different releases. Install both from the same zip, then restart the app.".into()),
        Ok(_) => serde_json::from_slice(bytes).map_err(|e| format!("The request is not valid: {e}")),
        Err(_) => Err("The request is not valid.".into()),
    }
}

fn write_frame(w: &mut impl Write, bytes: &[u8]) -> std::io::Result<()> {
    let len = u32::try_from(bytes.len()).map_err(std::io::Error::other)?;
    w.write_all(&[&len.to_le_bytes(), bytes].concat())?;
    w.flush()
}

fn read_frame(r: &mut impl Read, max: usize) -> std::io::Result<Vec<u8>> {
    let mut len = [0; 4];
    r.read_exact(&mut len)?;
    let len = u32::from_le_bytes(len) as usize;
    if len > max {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, format!("The request is too large ({} MB, at most {} MB).", len >> 20, max >> 20)));
    }
    // grows with what arrives, not with what the length claims
    let mut bytes = vec![];
    r.take(len as u64).read_to_end(&mut bytes)?;
    if bytes.len() < len {
        Err(std::io::ErrorKind::UnexpectedEof.into())
    } else {
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn home(tag: &str) -> std::path::PathBuf {
        let h = std::env::temp_dir().join(format!("mu-ipc-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&h).unwrap();
        h
    }

    fn message(input: &str) -> Message {
        Message::new(crate::parse(&["inbox"]).unwrap(), "C:/x".into(), input.into())
    }

    /// Answer `n` connections, each on its own thread, with the input that came.
    fn echo(home: &Path, n: usize) -> std::thread::JoinHandle<()> {
        let l = Listener::bind(home).unwrap();
        std::thread::spawn(move || {
            let all: Vec<_> = (0..n)
                .map(|_| {
                    let mut c = l.accept().unwrap();
                    std::thread::spawn(move || {
                        let _ = serve(&mut c, |m| if m.input == "no" { Err("not now".into()) } else { Ok(Answer { out: m.input, code: 3, ..Default::default() }) });
                    })
                })
                .collect();
            all.into_iter().for_each(|t| t.join().unwrap());
        })
    }

    #[test]
    fn many_callers_at_once_each_get_their_own_answer() {
        let h = home("many");
        assert_eq!(call(&h, &message(""), None), Err(CallError::NotRunning));
        let server = echo(&h, 61);
        let callers: Vec<_> = (0..60)
            .map(|i| {
                let h = h.clone();
                std::thread::spawn(move || {
                    let text = format!("{i} ").repeat(if i % 10 == 0 { 100_000 } else { 1 });
                    assert_eq!(call(&h, &message(&text), None).unwrap(), Answer { out: text, code: 3, ..Default::default() });
                })
            })
            .collect();
        callers.into_iter().for_each(|t| t.join().unwrap());
        assert_eq!(call(&h, &message("no"), None), Err(CallError::Refused("not now".into())));
        server.join().unwrap();
        assert_eq!(call(&h, &message(""), None), Err(CallError::NotRunning), "the name goes with its listener");
        std::fs::remove_dir_all(&h).ok();
    }

    #[test]
    fn late_cut_off_and_oversized_requests_are_never_carried_out_and_hold_up_nobody() {
        let h = home("bad");
        let l = Listener::bind(&h).unwrap();
        let (accepted, came) = std::sync::mpsc::channel();
        let server = std::thread::spawn(move || {
            let all: Vec<_> = (0..4).map(|_| l.accept().unwrap()).inspect(|_| accepted.send(()).unwrap()).map(|mut c| std::thread::spawn(move || serve(&mut c, |_| panic!("carried out")))).collect();
            all.into_iter().map(|t| t.join().unwrap().map_err(|e| e.kind())).collect::<Vec<_>>()
        });
        // says nothing; says half; goes away; claims far too much
        let silent = Connection::open(&h).unwrap();
        let mut half = Connection::open(&h).unwrap();
        half.write_all(&[100, 0, 0, 0, b'{']).unwrap();
        let mut gone = Connection::open(&h).unwrap();
        gone.write_all(&[100, 0]).unwrap();
        // one that leaves before it was accepted is never seen by the service
        (0..3).for_each(|_| came.recv().unwrap());
        drop(gone);
        let mut large = Connection::open(&h).unwrap();
        large.write_all(&(MAX_REQUEST as u32 + 1).to_le_bytes()).unwrap();
        let answer = String::from_utf8(read_frame(&mut large, MAX_ANSWER).unwrap()).unwrap();
        assert!(answer.contains("too large"), "{answer}");
        assert_eq!(server.join().unwrap(), [Err(std::io::ErrorKind::TimedOut), Err(std::io::ErrorKind::TimedOut), Err(std::io::ErrorKind::UnexpectedEof), Ok(())]);
        drop((silent, half));
        std::fs::remove_dir_all(&h).ok();
    }

    #[test]
    fn the_service_knows_who_calls_and_when_they_leave() {
        let h = home("caller");
        let l = Listener::bind(&h).unwrap();
        let c = Connection::open(&h).unwrap();
        let served = l.accept().unwrap();
        let caller = served.caller().unwrap();
        assert_eq!((caller.pid(), caller.there()), (Some(std::process::id()), true));
        drop(c);
        assert!(!caller.there());
        std::fs::remove_dir_all(&h).ok();
    }

    #[test]
    fn no_answer_is_told_apart_from_nothing_sent() {
        let h = home("silent");
        let l = Listener::bind(&h).unwrap();
        let server = std::thread::spawn(move || {
            // takes the request and dies; then takes it and never answers
            let mut c = l.accept().unwrap();
            read_frame(&mut c, MAX_REQUEST).unwrap();
            drop(c);
            let mut c = l.accept().unwrap();
            read_frame(&mut c, MAX_REQUEST).unwrap();
            c.read_exact(&mut [0]).ok();
        });
        assert!(matches!(call(&h, &message(""), None), Err(CallError::NoAnswer(_))));
        assert!(matches!(call(&h, &message(""), Some(Duration::from_millis(200))), Err(CallError::NoAnswer(_))));
        server.join().unwrap();
        std::fs::remove_dir_all(&h).ok();
    }

    #[test]
    fn a_second_listener_is_refused() {
        let h = home("second");
        let first = Listener::bind(&h).unwrap();
        assert!(Listener::bind(&h).is_err());
        if cfg!(windows) {
            assert!(Listener::bind(Path::new(&h.to_string_lossy().to_uppercase())).is_err(), "the same folder, written differently");
        }
        drop(first);
        Listener::bind(&h).unwrap();
        std::fs::remove_dir_all(&h).ok();
    }

    #[test]
    fn frames_are_cut_off_or_too_large_or_whole() {
        let mut b = vec![];
        write_frame(&mut b, b"hello").unwrap();
        assert_eq!(read_frame(&mut &b[..], 5).unwrap(), b"hello");
        assert_eq!(read_frame(&mut &b[..], 4).unwrap_err().kind(), std::io::ErrorKind::InvalidData);
        assert_eq!(read_frame(&mut &b[..8], 5).unwrap_err().kind(), std::io::ErrorKind::UnexpectedEof);
        assert_eq!(read_frame(&mut &b[..2], 5).unwrap_err().kind(), std::io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn only_a_whole_message_of_this_release_is_understood() {
        let m = Message::new(crate::parse(&["inbox"]).unwrap(), "C:/x".into(), String::new());
        let v = serde_json::to_value(&m).unwrap();
        assert_eq!(understand(v.to_string().as_bytes()), Ok(m));
        let mut other = v.clone();
        other["protocol"] = 1.into();
        assert!(understand(other.to_string().as_bytes()).unwrap_err().contains("different releases"));
        // who asks is for the other side to find out, never for the caller to say
        let mut claims = v;
        claims["by"] = "app".into();
        assert!(understand(claims.to_string().as_bytes()).unwrap_err().contains("not valid"));
        assert!(understand(b"{}").is_err() && understand(b"hello").is_err());
    }
}
