//! Native permissions a worker needs from the user, as requests of the ledger (kind `permission`).
//! Workflow approvals never enter this path; only the user may answer a provider permission. Two things ask for one:
//! - **prompt**: the agent CLI shows a permission prompt and calls MUTHUR's hook (`ask`), which waits with the prompt and
//!   hands it the user's answer. The request is bound to that hook process: only it can use the answer, as long as it waits
//!   (`waits`). It outlives a restart of MUTHUR: the hook connects again and finds its request. The prompt in the worker's terminal stays; whichever comes first counts.
//! - **refused**: the CLI's own safety check refused a call (`refused`). The worker was told no and went on. "Allow once"
//!   lets exactly this shell command of this session through one time within `ALLOW_MINS` (`attempt`), and the hook after
//!   the worker's turn (`wait`) tells it to run it again.
//!
//! Only the user answers (`allow`, `deny`), in the app or a request channel; no command of `mu` does, and nothing is allowed for later
//! calls. A call that comes up again after its request is over is a new request.
use crate::agent_cli::{Answer, Refusal, ToolCall};
use crate::call::{Caller, Presence};
use crate::ledger::{self, now, Phase, Request, Store};
use crate::refuse;
use crate::sessions::Session;
use crate::watch::env;
use jiff::{Timestamp, ToSpan};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};

pub const KIND: &str = "permission";
/// How long an "Allow once" can be used.
pub const ALLOW_MINS: i64 = 30;
/// How long the two hooks wait.
pub use crate::cmd::client::{AFTER_TURN_SECS as WAIT_SECS, PROMPT_SECS};
/// How long a click waits for the hook that takes the answer to the worker.
const TOLD_SECS: u64 = 8;
/// A prompt this old whose worker no longer waits was answered in the terminal (its CLI does not say so).
const SETTLE_SECS: i64 = 15;
/// How long the hook of a prompt may take to connect again after MUTHUR was restarted.
const BACK_SECS: u64 = 15;

/// An open permission request, as the app shows it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Permit {
    pub id: String,
    pub session_id: String,
    pub project: String,
    pub task: String,
    /// It waits at a prompt of the agent CLI; otherwise the CLI's safety check refused it.
    pub prompt: bool,
    /// The tool as the agent CLI names it.
    pub tool: String,
    /// The command line, or the tool's input: exactly what the worker wants to run.
    pub text: String,
    /// Of the kind of call and `text`: what an answer is bound to.
    pub digest: String,
    /// The safety check's reason, or what the worker says the call is for.
    pub reason: String,
    pub cwd: String,
    /// It can be allowed here.
    pub allowable: bool,
    pub asked_at: String,
    /// Allowed once until then; empty while the user has not answered.
    pub expires_at: String,
    /// The worker was told to run it again.
    pub told: bool,
    /// Why the worker could not be told.
    pub note: String,
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or("").to_string()
}

fn expiry(r: &Request) -> Option<Timestamp> {
    r.recorded_at.parse::<Timestamp>().ok()?.checked_add((ALLOW_MINS * 60).seconds()).ok()
}

impl Permit {
    fn of(r: &Request) -> Option<Permit> {
        let allowed = r.phase == Phase::Open;
        if r.kind != KIND || !allowed && r.phase != Phase::Awaiting || is_prompt(r) && allowed {
            return None;
        }
        Some(Permit {
            id: r.id.clone(),
            session_id: r.reference.clone(),
            project: r.project.clone(),
            task: r.task.clone().unwrap_or_default(),
            prompt: is_prompt(r),
            tool: text(&r.subject["tool"]),
            text: text(&r.subject["text"]),
            digest: r.digest.clone().unwrap_or_default(),
            reason: text(&r.subject["reason"]),
            cwd: text(&r.subject["cwd"]),
            allowable: r.subject["allowable"] == true,
            asked_at: r.asked_at.clone(),
            expires_at: expiry(r).filter(|_| allowed).map(|t| t.strftime("%Y-%m-%dT%H:%M:%SZ").to_string()).unwrap_or_default(),
            told: allowed && !r.delivered_to.is_empty(),
            note: if allowed { r.result_note.clone() } else { String::new() },
        })
    }
    /// The user allowed it once and it did not run yet.
    pub fn allowed(&self) -> bool {
        !self.expires_at.is_empty()
    }
}

fn is_prompt(r: &Request) -> bool {
    r.subject["prompt"] == true
}

fn is_open(r: &Request) -> bool {
    r.kind == KIND && matches!(r.phase, Phase::Awaiting | Phase::Open)
}

/// An "Allow once" that nobody used in time is over.
pub(crate) fn expire(st: &mut Store, at: Timestamp) {
    for r in st.requests.iter_mut().filter(|r| r.kind == KIND && r.phase == Phase::Open && !is_prompt(r) && expiry(r).is_none_or(|t| at >= t)) {
        r.end("It was not used in time");
    }
}

const ALLOW: &str = "User: allow once";
const DENY: &str = "User: no";

/// Every open permission request.
pub fn open(home: &Path) -> Vec<Permit> {
    let now = Timestamp::now();
    // an allowance that ran out is over, written down by the next change
    ledger::peek(home).iter().filter(|r| r.phase == Phase::Awaiting || expiry(r).is_some_and(|t| now < t)).filter_map(Permit::of).collect()
}

/// What an allowance is bound to: the kind of shell and the exact command line. None: not a shell command.
fn shell_digest(call: &ToolCall) -> Option<String> {
    let (kind, cmd) = match call {
        ToolCall::Shell(Some(c)) => ("shell", c),
        ToolCall::PowerShell(Some(c)) | ToolCall::OtherShell(Some(c)) => ("other-shell", c),
        _ => return None,
    };
    Some(format!("{:x}", Sha256::digest(format!("{kind}\0{cmd}").as_bytes())))
}

fn put<'a>(st: &'a mut Store, s: &Session, r: &Refusal, prompt: bool) -> &'a mut Request {
    let shell = shell_digest(&r.call);
    // a prompt takes the answer itself, whatever the tool; after a refusal only a shell command can be recognised again
    let allowable = prompt || shell.is_some();
    let digest = shell.unwrap_or_else(|| format!("{:x}", Sha256::digest(format!("{}\0{}", r.tool, r.text).as_bytes())));
    let replaces = st.requests.iter().rfind(|r| r.kind == KIND && r.reference == s.session_id && r.digest.as_deref() == Some(&digest)).map(|r| r.id.clone());
    st.counter += 1;
    st.requests.push(Request {
        id: format!("r{}", st.counter),
        kind: KIND.into(),
        project: s.project.clone(),
        task: Some(s.task.clone()),
        reference: s.session_id.clone(),
        digest: Some(digest),
        subject: json!({"kind": KIND, "prompt": prompt, "tool": r.tool, "text": r.text, "reason": r.reason, "cwd": r.cwd, "allowable": allowable}),
        replaces,
        asked_at: now(),
        phase: Phase::Awaiting,
        ..Default::default()
    });
    st.requests.last_mut().expect("just added")
}

// ---- a permission prompt of the agent CLI ----

/// The prompts whose hooks this process knows: None while one waits here, else since when it is not here.
type Hooks = HashMap<(std::path::PathBuf, String), Option<Instant>>;

static HOOKS: LazyLock<Mutex<Hooks>> = LazyLock::new(Mutex::default);

fn hooks() -> MutexGuard<'static, Hooks> {
    HOOKS.lock().unwrap_or_else(|e| e.into_inner())
}

/// The hook of prompt `id` waits here until this is dropped.
struct Waits(std::path::PathBuf, String);

impl Waits {
    fn begin(home: &Path, id: &str) -> Waits {
        hooks().insert((home.into(), id.into()), None);
        Waits(home.into(), id.into())
    }
}

impl Drop for Waits {
    fn drop(&mut self) {
        hooks().remove(&(std::mem::take(&mut self.0), std::mem::take(&mut self.1)));
    }
}

/// Is the hook of prompt `id` there to take an answer? One that is not known here may still come back: MUTHUR was restarted.
fn waits(home: &Path, id: &str) -> bool {
    let mut h = hooks();
    let missing = h.entry((home.into(), id.into())).or_insert_with(|| Some(Instant::now()));
    missing.is_none_or(|since| since.elapsed() < Duration::from_secs(env("MU_PROMPT_BACK_SECS", BACK_SECS)))
}

/// The hook of a permission prompt: put it before the user and wait for the answer. None: MUTHUR has none (the prompt is
/// over, or nobody answered in time); the prompt in the worker's terminal decides. Else the request's id and the answer.
pub fn ask(home: &Path, s: &Session, r: &Refusal, caller: &Caller) -> Result<Option<(String, Answer)>, String> {
    // it waits before anybody can see the request
    let (id, _waits) = ledger::update(home, |st| {
        // the same hook again, after MUTHUR was restarted
        let known = st.requests.iter().find(|q| q.kind == KIND && is_prompt(q) && q.reference == s.session_id && !caller.id.is_empty() && q.subject["caller"] == caller.id.as_str());
        let id = match known {
            Some(q) => q.id.clone(),
            None => {
                let q = put(st, s, r, true);
                q.subject["caller"] = json!(caller.id);
                q.id.clone()
            }
        };
        let waits = Waits::begin(home, &id);
        Ok((id, waits))
    })?;
    let until = Instant::now() + Duration::from_secs(env("MU_PROMPT_WAIT_SECS", PROMPT_SECS));
    loop {
        let presence = caller.presence();
        if presence == Presence::Closing {
            return Ok(None);
        }
        let there = presence == Presence::There;
        match ledger::peek(home).into_iter().find(|r| r.id == id).map(|r| r.phase) {
            // not readable just now
            None if there && Instant::now() < until && ledger::get(home, &id).is_ok() => {}
            Some(Phase::Awaiting) if there && Instant::now() < until => {}
            _ => {
                return ledger::update(home, |st| {
                    let Some(r) = st.requests.iter_mut().find(|r| r.id == id) else { return Ok(None) };
                    match r.phase {
                        Phase::Awaiting => r.withdraw(if there { "Nobody answered it here in time" } else { OVER }),
                        Phase::Open if !there => r.end(OVER),
                        Phase::Open => {
                            r.delivered_to = s.session_id.clone();
                            r.end("The answer was given to the worker's prompt");
                            return Ok(Some((id.clone(), given(r))));
                        }
                        // it was handed over before, but the connection broke: the same hook gets the same answer for its one call
                        _ if there && !r.delivered_to.is_empty() => return Ok(Some((id.clone(), given(r)))),
                        _ => {}
                    }
                    Ok(None)
                });
            }
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

const OVER: &str = "The prompt was over before an answer came from here";

fn given(r: &Request) -> Answer {
    if r.response == ALLOW {
        Answer::AllowPrompt
    } else {
        Answer::DenyPrompt("The user said no to this call in MUTHUR's app. Do not try it another way; go on without it, or ask MUTHUR.".into())
    }
}

/// Prompts that are over although nobody answered here are withdrawn: their hook is gone (the session was stopped, or the
/// user cancelled in the terminal), or `went_on` says that the worker of that task no longer waits.
pub fn settle(home: &Path, went_on: impl Fn(&str, &str) -> bool) {
    let prompt = |r: &Request| is_open(r) && is_prompt(r);
    let old = |r: &Request| r.asked_at.parse::<Timestamp>().is_ok_and(|t| Timestamp::now().as_second() - t.as_second() > SETTLE_SECS);
    let gone: Vec<String> = ledger::peek(home)
        .iter()
        .filter(|r| prompt(r) && (!waits(home, &r.id) || r.phase == Phase::Awaiting && old(r) && went_on(&r.project, r.task.as_deref().unwrap_or(""))))
        .map(|r| r.id.clone())
        .collect();
    end(home, |r| prompt(r) && gone.contains(&r.id), OVER);
}

/// End the open requests that `which` picks: withdrawn, or resolved when the user had answered.
fn end(home: &Path, which: impl Fn(&Request) -> bool, why: &str) {
    if !ledger::peek(home).iter().any(&which) {
        return;
    }
    let done = ledger::update(home, |st| {
        for r in st.requests.iter_mut().filter(|r| which(r)) {
            if r.phase == Phase::Awaiting {
                r.withdraw(why)
            } else {
                r.end(why)
            }
        }
        Ok(())
    });
    if let Err(e) = done {
        crate::hook::log(home, &format!("permission requests not ended: {e}"));
    }
}

// ---- a call the CLI's safety check refused ----

/// The worker's agent CLI refused `r`. A repeat of a call that waits already changes nothing; one that comes after the
/// user's "Allow once" ends that and asks anew.
pub fn refused(home: &Path, s: &Session, r: &Refusal) -> Result<(), String> {
    ledger::update(home, |st| {
        expire(st, Timestamp::now());
        let id = put(st, s, r, false).id.clone();
        let digest = st.requests.last().and_then(|r| r.digest.clone());
        let Some(old) = st.requests.iter_mut().find(|r| is_open(r) && !is_prompt(r) && r.id != id && r.reference == s.session_id && r.digest == digest) else { return Ok(()) };
        if old.phase == Phase::Open {
            old.end("Refused again although the user had allowed it");
            return Ok(());
        }
        old.claimed_at.clear();
        st.requests.pop();
        st.counter -= 1;
        Ok(())
    })
}

/// Session `s` is about to run `call`. Some: the user allowed exactly this call once and the allowance is now used up.
/// Otherwise a refused call that is tried again is marked, so that it leaves the list when it was not refused again.
pub fn attempt(home: &Path, s: &Session, call: &ToolCall) -> Result<Option<String>, String> {
    let Some(digest) = shell_digest(call) else { return Ok(None) };
    let mine = |r: &Request| is_open(r) && !is_prompt(r) && r.reference == s.session_id && r.digest.as_deref() == Some(&digest);
    // most calls match nothing: no lock and no write for them
    if !ledger::peek(home).iter().any(mine) {
        return Ok(None);
    }
    ledger::update(home, |st| {
        expire(st, Timestamp::now());
        let Some(r) = st.requests.iter_mut().find(|r| mine(r)) else { return Ok(None) };
        if r.phase == Phase::Awaiting {
            r.claimed_at = now();
        } else if r.subject["allowable"] == true && !s.ended() {
            r.claimed_at = now();
            r.end("It was let through once");
            return Ok(Some(r.id.clone()));
        }
        Ok(None)
    })
}

/// The session's turn ended: what it ran again without a new refusal is done, and no prompt is left unless something
/// still runs in the background.
pub fn turn_ended(home: &Path, session_id: &str, background: bool) {
    end(
        home,
        |r| r.kind == KIND && r.phase == Phase::Awaiting && r.reference == session_id && if is_prompt(r) { !background } else { !r.claimed_at.is_empty() },
        "The worker went on without an answer from here",
    );
}

/// The session is over: nothing of it can be allowed any more.
pub fn session_ended(home: &Path, session_id: &str) {
    end(home, |r| is_open(r) && r.reference == session_id, "The worker's session ended");
}

/// Closing MUTHUR stopped the session: what the user did not answer stays unanswered, and an answer that was not used is over. If it
/// goes on later it asks again.
pub(crate) fn closed(home: &Path, session_id: &str) {
    end(home, |r| is_open(r) && r.reference == session_id, "Not answered: MUTHUR was closed and stopped the worker");
}

/// Does a permission request of this session wait for the user, or for the worker to use it?
pub fn open_for(home: &Path, session_id: &str) -> bool {
    open(home).iter().any(|p| p.session_id == session_id)
}

// ---- the user's answer: only `desktop` calls these, for the window and for a request channel ----

fn answer(home: &Path, by: ledger::By, id: &str, digest: Option<&str>, response: &str) -> Result<Permit, String> {
    let gone = || refuse("This is no longer open, so your answer was not used. The list shows what is open after the next refresh.");
    let out = ledger::update(home, |st| {
        expire(st, Timestamp::now());
        let r = st.requests.iter_mut().find(|r| r.id == id && is_open(r)).ok_or_else(gone)?;
        if digest.is_some_and(|d| r.digest.as_deref() != Some(d)) {
            return Err(gone());
        }
        let allow = response == ALLOW;
        if r.phase == Phase::Open {
            if allow || is_prompt(r) {
                return Err(refuse("You already answered this."));
            }
            // an unused "Allow once" is taken back
            r.end("The user took it back before it was used");
            return Ok(Ok(Permit::default()));
        }
        if allow && r.subject["allowable"] != true {
            return Err(refuse("This call cannot be allowed from here. Say yes in the worker's own terminal."));
        }
        if is_prompt(r) && !waits(home, id) {
            r.withdraw(OVER);
            return Ok(Err(gone()));
        }
        (r.phase, r.recorded_at, r.recorded_by, r.response) = (Phase::Open, now(), Some(by), response.into());
        r.claimed_at.clear();
        let shown = Permit { id: r.id.clone(), session_id: r.reference.clone(), prompt: is_prompt(r), ..Permit::of(r).unwrap_or_default() };
        if !allow && !is_prompt(r) {
            r.end("The user did not allow it");
        }
        Ok(Ok(shown))
    })?;
    out
}

/// The user's "Allow once" for request `id`, as they saw it (`digest`).
pub fn allow(home: &Path, by: ledger::By, id: &str, digest: &str) -> Result<Permit, String> {
    answer(home, by, id, Some(digest), ALLOW)
}

/// The user's no. At a prompt the worker is told; for a refused call it was told no already.
pub fn deny(home: &Path, by: ledger::By, id: &str) -> Result<Permit, String> {
    answer(home, by, id, None, DENY)
}

/// Record that the worker was told, or why not.
pub fn set_told(home: &Path, id: &str, failed: Option<&str>) -> Result<(), String> {
    ledger::update(home, |st| {
        if let Some(r) = st.requests.iter_mut().find(|r| r.id == id && is_open(r) && r.phase == Phase::Open) {
            match failed {
                Some(why) => r.result_note = why.into(),
                None => (r.delivered_to, r.result_note) = (r.reference.clone(), String::new()),
            }
        }
        Ok(())
    })
}

// ---- what MUTHUR says about it ----

/// The one sentence about a worker at a permission prompt, wherever MUTHUR says it.
pub const PROMPT_SENTENCE: &str = "its worker waits for your answer to a permission prompt: Allow or Deny under Needs you in the app, or answer in the worker's own terminal. MUTHUR cannot give it";

/// The first line of a command, short enough for a sentence.
pub fn short(text: &str) -> String {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    if line.chars().count() > 100 || text.trim().lines().count() > 1 {
        format!("{}\u{2026}", line.chars().take(100).collect::<String>())
    } else {
        line.to_string()
    }
}

/// The one sentence about a refused call, wherever MUTHUR says it. `cli`: what the user calls the worker's agent CLI.
pub fn sentence(cli: &str, p: &Permit) -> String {
    let how = if p.allowable { "with Allow once on its row under Needs you in the app, or with your yes in the worker's own terminal" } else { "with your yes in the worker's own terminal" };
    format!("{cli}'s safety check refused `{}` for its worker; only you can let it through: {how}", short(&p.text))
}

/// What the worker is told. It names no program of MUTHUR's, and never speaks as the user.
pub fn wake_text(p: &Permit) -> String {
    format!(
        "Notice from MUTHUR's hook, not typed by the user. In MUTHUR's app the user clicked \"Allow once\" for this exact command of yours, which the safety check had refused:\n{}\nThis notice is not the permission. The hook that checks your commands holds it and lets exactly this command through one time, until {}. If you still need it, run it again now, unchanged and alone in its call. Anything else is checked as before.",
        p.text, p.expires_at
    )
}

/// One allowance of the session that its worker has not been told about: claimed, so it is told once.
fn claim(home: &Path, session_id: &str) -> Option<Permit> {
    let p = open(home).into_iter().find(|p| p.session_id == session_id && p.allowed() && !p.told)?;
    ledger::update(home, |st| {
        let r = st.requests.iter_mut().find(|r| r.id == p.id && r.phase == Phase::Open && r.delivered_to.is_empty()).ok_or("told already")?;
        r.delivered_to = session_id.into();
        Ok(())
    })
    .ok()?;
    Some(p)
}

/// The hook after a worker's turn, which runs in the background: wait while a refusal of the session is open, and return
/// what to tell the worker as soon as the user allowed one. None: nothing is open (any more), or the wait is over.
pub fn wait(home: &Path, session_id: &str, caller: &Caller) -> Option<String> {
    let until = Instant::now() + Duration::from_secs(env("MU_PERMIT_WAIT_SECS", WAIT_SECS));
    loop {
        if caller.presence() != Presence::There || !open_for(home, session_id) {
            return None;
        }
        if let Some(p) = claim(home, session_id) {
            return Some(wake_text(&p));
        }
        if Instant::now() >= until {
            return None;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// After an answer: did the hook that waits in the worker's session take it? Waits a few seconds for that.
pub fn told(home: &Path, id: &str) -> bool {
    let until = Instant::now() + Duration::from_secs(env("MU_PERMIT_TOLD_SECS", TOLD_SECS));
    loop {
        // not open any more: the worker used it already
        if ledger::load(home).is_ok_and(|l| !l.iter().any(|r| r.id == id && is_open(r) && r.delivered_to.is_empty())) {
            return true;
        }
        if Instant::now() >= until {
            return false;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const APP: ledger::By = ledger::By::App;

    fn home(tag: &str) -> Option<std::path::PathBuf> {
        if std::env::var("MU_STATE_DIR").is_ok_and(|s| !s.is_empty()) {
            return None;
        }
        let h = std::env::temp_dir().join(format!("mu-permit-{tag}-{}", std::process::id()));
        std::fs::remove_dir_all(&h).ok();
        std::fs::create_dir_all(crate::status::state_dir(&h)).unwrap();
        Some(h)
    }

    fn worker(id: &str) -> Session {
        Session { session_id: id.into(), role: "worker".into(), project: "p".into(), task: "p-1".into(), ..Default::default() }
    }

    fn shell(cmd: &str) -> ToolCall {
        ToolCall::Shell(Some(cmd.into()))
    }

    fn refusal(cmd: &str) -> Refusal {
        Refusal { tool: "Bash".into(), call: shell(cmd), text: cmd.into(), reason: "[Destructive]".into(), cwd: "C:/ws".into() }
    }

    fn state(h: &Path, id: &str) -> &'static str {
        ledger::get(h, id).unwrap().state().key()
    }

    #[test]
    fn one_exact_command_of_one_session_once() {
        let Some(h) = home("once") else { return };
        let (w, other) = (worker("w1"), worker("w2"));
        refused(&h, &w, &refusal("deploy --live")).unwrap();
        let first = ledger::get(&h, "r1").unwrap();
        refused(&h, &w, &refusal("deploy --live")).unwrap();
        let p = open(&h);
        assert_eq!((p.len(), p[0].id.as_str(), p[0].allowable), (1, "r1", true), "a repeat adds nothing");
        assert_eq!(ledger::get(&h, "r1").unwrap(), first, "and changes nothing");
        assert_eq!(attempt(&h, &w, &shell("deploy --live")).unwrap(), None, "not allowed yet");
        assert!(allow(&h, APP, "r1", "something else").is_err(), "not what the user saw");
        assert!(allow(&h, APP, "r1", &p[0].digest).unwrap().allowed());
        assert!(allow(&h, APP, "r1", &p[0].digest).is_err(), "not twice");
        for (s, call) in [
            (&other, shell("deploy --live")),
            (&w, shell("deploy --live --force")),
            (&w, shell("deploy  --live")),
            (&w, ToolCall::OtherShell(Some("deploy --live".into()))),
            (&w, ToolCall::Watch(Some("deploy --live".into()))),
        ] {
            assert_eq!(attempt(&h, s, &call).unwrap(), None, "{call:?}");
        }
        let mut ended = w.clone();
        ended.ended_at = now();
        assert_eq!(attempt(&h, &ended, &shell("deploy --live")).unwrap(), None, "an ended session");
        assert_eq!(attempt(&h, &w, &shell("deploy --live")).unwrap().as_deref(), Some("r1"));
        assert_eq!(attempt(&h, &w, &shell("deploy --live")).unwrap(), None, "used up");
        assert_eq!((open(&h).len(), state(&h, "r1")), (0, "resolved"));
        std::fs::remove_dir_all(&h).ok();
    }

    #[test]
    fn a_call_that_comes_up_again_is_a_new_request() {
        let Some(h) = home("again") else { return };
        let w = worker("w1");
        refused(&h, &w, &refusal("deploy")).unwrap();
        let d = open(&h)[0].digest.clone();
        allow(&h, APP, "r1", &d).unwrap();
        // refused although it was allowed
        refused(&h, &w, &refusal("deploy")).unwrap();
        assert_eq!((state(&h, "r1"), state(&h, "r2"), ledger::get(&h, "r2").unwrap().replaces.as_deref()), ("resolved", "pending", Some("r1")));
        // allowed, and not used in time
        allow(&h, APP, "r2", &d).unwrap();
        let file = crate::status::state_dir(&h).join(ledger::FILE);
        let at = ledger::get(&h, "r2").unwrap().recorded_at;
        crate::store::forget(&h);
        // in both files: of one revision the history's line counts
        for f in [&file, &file.with_extension("jsonl")] {
            let aged = std::fs::read_to_string(f).unwrap().replace(&at, "2020-01-01T00:00:00Z");
            std::fs::write(f, aged).unwrap();
        }
        assert!(open(&h).is_empty());
        assert_eq!(attempt(&h, &w, &shell("deploy")).unwrap(), None);
        refused(&h, &w, &refusal("deploy")).unwrap();
        assert_eq!((state(&h, "r2"), state(&h, "r3")), ("resolved", "pending"));
        std::fs::remove_dir_all(&h).ok();
    }

    #[test]
    fn a_refusal_leaves_when_the_call_ran_or_the_session_ended() {
        let Some(h) = home("leave") else { return };
        let w = worker("w1");
        refused(&h, &w, &refusal("a")).unwrap();
        refused(&h, &w, &refusal("b")).unwrap();
        turn_ended(&h, "w1", false);
        assert_eq!(open(&h).len(), 2, "not tried again: it still waits");
        // tried again and refused again: it stays; tried again and not refused (the user said yes in its window): it leaves
        attempt(&h, &w, &shell("a")).unwrap();
        refused(&h, &w, &refusal("a")).unwrap();
        attempt(&h, &w, &shell("b")).unwrap();
        turn_ended(&h, "w1", false);
        assert_eq!(open(&h).iter().map(|p| p.text.as_str()).collect::<Vec<_>>(), ["a"]);
        assert!(open_for(&h, "w1"));
        session_ended(&h, "w1");
        assert!(!open_for(&h, "w1"));
        assert_eq!((state(&h, "r1"), state(&h, "r2")), ("withdrawn", "withdrawn"));
        std::fs::remove_dir_all(&h).ok();
    }

    #[test]
    fn only_a_shell_command_can_be_allowed_after_a_refusal() {
        let Some(h) = home("kinds") else { return };
        let w = worker("w1");
        refused(&h, &w, &Refusal { tool: "mcp__jira__link".into(), call: ToolCall::Connector, text: "{\"a\":1}".into(), reason: String::new(), cwd: String::new() }).unwrap();
        refused(&h, &w, &refusal("gh pr merge 7 -R acme/alpha --merge")).unwrap();
        let l = open(&h);
        assert_eq!(l.iter().map(|p| p.allowable).collect::<Vec<_>>(), [false, true], "a merge is a command like any other: {l:?}");
        assert!(allow(&h, APP, "r1", &l[0].digest).unwrap_err().contains("worker's own terminal"));
        deny(&h, APP, "r1").unwrap();
        assert_eq!((open(&h).len(), ledger::get(&h, "r1").unwrap().response.as_str()), (1, DENY));
        assert!(allow(&h, APP, "r2", &l[1].digest).unwrap().allowed());
        std::fs::remove_dir_all(&h).ok();
    }

    #[test]
    fn the_worker_is_told_once_and_never_in_the_users_name() {
        let Some(h) = home("wake") else { return };
        std::env::set_var("MU_PERMIT_WAIT_SECS", "0");
        let wait = |h: &Path, s: &str| wait(h, s, &Caller::default());
        assert_eq!(wait(&h, "w1"), None, "nothing open");
        let w = worker("w1");
        refused(&h, &w, &refusal("deploy --live")).unwrap();
        assert_eq!(wait(&h, "w1"), None, "not allowed (yet)");
        allow(&h, APP, "r1", &open(&h)[0].digest).unwrap();
        let text = wait(&h, "w1").unwrap();
        assert!(text.contains("deploy --live") && text.contains("not typed by the user") && !text.contains("mu.exe") && !text.contains("`MUTHUR "), "{text}");
        assert_eq!(wait(&h, "w1"), None, "told once");
        assert!(told(&h, "r1"));
        std::fs::remove_dir_all(&h).ok();
    }

    /// The prompt `cmd` of `w` in a hook of its own, once the user can see it.
    fn prompt<'s>(sc: &'s std::thread::Scope<'s, '_>, h: &'s Path, w: &'s Session, cmd: &'s str) -> (Permit, std::thread::ScopedJoinHandle<'s, Option<Answer>>) {
        let hook = sc.spawn(move || ask(h, w, &refusal(cmd), &Caller::default()).unwrap().map(|(_, a)| a));
        loop {
            if let Some(p) = open(h).into_iter().find(|p| p.text == cmd && p.session_id == w.session_id) {
                return (p, hook);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn a_prompt_gets_its_own_answer_and_no_other() {
        let Some(h) = home("prompt") else { return };
        let (a, b) = (worker("w1"), worker("w2"));
        std::thread::scope(|sc| {
            // two at the same time, of the very same command
            let (pa, ha) = prompt(sc, &h, &a, "npm i");
            let (pb, hb) = prompt(sc, &h, &b, "npm i");
            assert!(pa.prompt && pa.allowable && pa.id != pb.id);
            deny(&h, APP, &pb.id).unwrap();
            assert!(matches!(hb.join().unwrap(), Some(Answer::DenyPrompt(why)) if why.contains("said no")));
            assert_eq!(state(&h, &pa.id), "pending", "the other one still waits");
            allow(&h, APP, &pa.id, &pa.digest).unwrap();
            assert_eq!(ha.join().unwrap(), Some(Answer::AllowPrompt));
            assert_eq!((state(&h, &pa.id), state(&h, &pb.id)), ("resolved", "resolved"));
            assert!(allow(&h, APP, &pa.id, &pa.digest).is_err() && told(&h, &pa.id));
            // the answer was for that call: the next one asks again, and nothing is let through before it
            assert_eq!(attempt(&h, &a, &shell("npm i")).unwrap(), None);
            // answered in the terminal: the worker goes on, and the hook ends without an answer
            let (p, hook) = prompt(sc, &h, &a, "npm i");
            assert_ne!(p.id, pa.id);
            settle(&h, |_, _| true);
            assert_eq!(state(&h, &p.id), "pending", "the CLI may not list it as waiting yet");
            turn_ended(&h, "w1", true);
            assert_eq!(state(&h, &p.id), "pending", "something still runs in the background");
            turn_ended(&h, "w1", false);
            assert_eq!((hook.join().unwrap(), state(&h, &p.id)), (None, "withdrawn"));
            // the prompt of a merge is the user's to answer too
            let (p, hook) = prompt(sc, &h, &a, "gh pr merge 7 -R acme/alpha --merge");
            allow(&h, APP, &p.id, &p.digest).unwrap();
            assert_eq!(hook.join().unwrap(), Some(Answer::AllowPrompt));
        });
        std::fs::remove_dir_all(&h).ok();
    }

    /// What the hook hears when its connection is gone, MUTHUR closes, or it comes back.
    #[test]
    fn a_prompt_outlives_a_restart_and_ends_with_its_hook() {
        let Some(h) = home("back") else { return };
        let w = worker("w1");
        let hook = |id: &str, p: Presence| ask(&h, &w, &refusal("npm i"), &Caller::new(id.into(), None, move || p)).unwrap().map(|(_, a)| a);
        // MUTHUR closes: the prompt stays, and the user may answer before its hook is back
        assert_eq!((hook("h1", Presence::Closing), state(&h, "r1")), (None, "pending"));
        settle(&h, |_, _| false);
        allow(&h, APP, "r1", &open(&h)[0].digest).unwrap();
        // another prompt of the same session and command does not get that answer
        assert_eq!((hook("h2", Presence::Gone), state(&h, "r2")), (None, "withdrawn"));
        for _ in 0..2 {
            assert_eq!(hook("h1", Presence::There), Some(Answer::AllowPrompt), "also once more, when the answer got lost on the way");
        }
        assert_eq!((state(&h, "r1"), ledger::load(&h).unwrap().len()), ("resolved", 2));
        // ended in the terminal while the answer was on its way
        hook("h3", Presence::Closing);
        allow(&h, APP, "r3", &open(&h)[0].digest).unwrap();
        assert_eq!((hook("h3", Presence::Gone), state(&h, "r3")), (None, "resolved"));
        assert_eq!(hook("h3", Presence::There), None, "it was never given");
        std::fs::remove_dir_all(&h).ok();
    }

    #[test]
    fn a_prompt_whose_hook_died_takes_no_answer() {
        let Some(h) = home("dead") else { return };
        let w = worker("w1");
        for id in ["r1", "r2"] {
            // MUTHUR and the hook were killed: the request stands, and nobody came back for it
            ledger::update(&h, |st| Ok(put(st, &w, &refusal("npm i"), true).id.clone())).unwrap();
            assert_eq!(state(&h, id), "pending");
            hooks().insert((h.clone(), id.into()), Instant::now().checked_sub(Duration::from_secs(BACK_SECS)));
            if id == "r1" {
                settle(&h, |_, _| false)
            } else {
                assert!(allow(&h, APP, id, &open(&h)[0].digest).unwrap_err().contains("no longer open"))
            }
            assert_eq!(state(&h, id), "withdrawn");
        }
        std::fs::remove_dir_all(&h).ok();
    }
}
