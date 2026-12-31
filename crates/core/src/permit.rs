//! Native permissions a worker needs from the user, as requests of the ledger (kind `permission`).
//! Only the user can answer a live provider prompt. The answer belongs to its waiting hook.
use crate::agent_cli::{Answer, Refusal};
use crate::call::{Caller, Presence};
use crate::ledger::{self, now, Phase, Request, Store};
use crate::refuse;
use crate::sessions::Session;
use crate::watch::env;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};

pub const KIND: &str = "permission";
pub use crate::cmd::client::PROMPT_SECS;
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
    /// The tool as the agent CLI names it.
    pub tool: String,
    /// The command line, or the tool's input: exactly what the worker wants to run.
    pub text: String,
    /// Of the kind of call and `text`: what an answer is bound to.
    pub digest: String,
    /// The safety check's reason, or what the worker says the call is for.
    pub reason: String,
    pub cwd: String,
    pub asked_at: String,
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or("").to_string()
}

impl Permit {
    fn of(r: &Request) -> Option<Permit> {
        if !is_prompt(r) || r.phase != Phase::Awaiting {
            return None;
        }
        Some(Permit {
            id: r.id.clone(),
            session_id: r.reference.clone(),
            project: r.project.clone(),
            task: r.task.clone().unwrap_or_default(),
            tool: text(&r.subject["tool"]),
            text: text(&r.subject["text"]),
            digest: r.digest.clone().unwrap_or_default(),
            reason: text(&r.subject["reason"]),
            cwd: text(&r.subject["cwd"]),
            asked_at: r.asked_at.clone(),
        })
    }
}

pub(crate) fn is_prompt(r: &Request) -> bool {
    r.kind == KIND && r.subject["prompt"] == true
}

fn is_open(r: &Request) -> bool {
    r.kind == KIND && matches!(r.phase, Phase::Awaiting | Phase::Open)
}

const ALLOW: &str = "User: allow once";
const DENY: &str = "User: no";

/// Every open permission request.
pub fn open(home: &Path) -> Vec<Permit> {
    ledger::peek(home).iter().filter_map(Permit::of).collect()
}

fn put<'a>(st: &'a mut Store, s: &Session, r: &Refusal) -> &'a mut Request {
    let digest = format!("{:x}", Sha256::digest(format!("{}\0{}", r.tool, r.text).as_bytes()));
    let replaces = st.requests.iter().rfind(|r| is_prompt(r) && r.reference == s.session_id && r.digest.as_deref() == Some(&digest)).map(|r| r.id.clone());
    st.counter += 1;
    st.requests.push(Request {
        id: format!("r{}", st.counter),
        kind: KIND.into(),
        project: s.project.clone(),
        task: Some(s.task.clone()),
        reference: s.session_id.clone(),
        digest: Some(digest),
        subject: json!({"kind": KIND, "prompt": true, "tool": r.tool, "text": r.text, "reason": r.reason, "cwd": r.cwd}),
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
                let q = put(st, s, r);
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
    end(home, |r| is_open(r) && !is_prompt(r), "Retry permissions have been retired");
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

/// End pending prompts after a turn, unless background work may still hold them.
pub fn turn_ended(home: &Path, session_id: &str, background: bool) {
    if !background {
        end(home, |r| is_prompt(r) && r.phase == Phase::Awaiting && r.reference == session_id, "The worker went on without an answer from here");
    }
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

// ---- the user's answer: only `desktop` calls these, for the window and for a request channel ----

fn answer(home: &Path, by: ledger::By, id: &str, digest: Option<&str>, response: &str) -> Result<Permit, String> {
    let gone = || refuse("This is no longer open, so your answer was not used. The list shows what is open after the next refresh.");
    let out = ledger::update(home, |st| {
        let r = st.requests.iter_mut().find(|r| r.id == id && is_prompt(r) && is_open(r)).ok_or_else(gone)?;
        if digest.is_some_and(|d| r.digest.as_deref() != Some(d)) {
            return Err(gone());
        }
        if r.phase == Phase::Open {
            return Err(refuse("You already answered this."));
        }
        if !waits(home, id) {
            r.withdraw(OVER);
            return Ok(Err(gone()));
        }
        let shown = Permit::of(r).expect("pending prompt");
        (r.phase, r.recorded_at, r.recorded_by, r.response) = (Phase::Open, now(), Some(by), response.into());
        Ok(Ok(shown))
    })?;
    out
}

/// The user's "Allow once" for request `id`, as they saw it (`digest`).
pub fn allow(home: &Path, by: ledger::By, id: &str, digest: &str) -> Result<Permit, String> {
    answer(home, by, id, Some(digest), ALLOW)
}

/// The user's no for the waiting prompt.
pub fn deny(home: &Path, by: ledger::By, id: &str) -> Result<Permit, String> {
    answer(home, by, id, None, DENY)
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

/// After an answer: did the hook that waits in the worker's session take it? Waits a few seconds for that.
pub fn told(home: &Path, id: &str) -> bool {
    let until = Instant::now() + Duration::from_secs(env("MU_PERMIT_TOLD_SECS", TOLD_SECS));
    loop {
        if let Ok(requests) = ledger::load(home) {
            match requests.into_iter().find(|r| r.id == id) {
                Some(r) if !is_open(&r) => return !r.delivered_to.is_empty(),
                // Refresh can archive the request immediately after the hook records delivery.
                None => return ledger::departed(home, id).is_some_and(|r| !r.delivered_to.is_empty()),
                Some(_) => {}
            }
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
    use crate::agent_cli::ToolCall;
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
            assert!(pa.id != pb.id);
            deny(&h, APP, &pb.id).unwrap();
            assert!(matches!(hb.join().unwrap(), Some(Answer::DenyPrompt(why)) if why.contains("said no")));
            assert_eq!(state(&h, &pa.id), "pending", "the other one still waits");
            allow(&h, APP, &pa.id, &pa.digest).unwrap();
            assert_eq!(ha.join().unwrap(), Some(Answer::AllowPrompt));
            assert_eq!((state(&h, &pa.id), state(&h, &pb.id)), ("resolved", "resolved"));
            assert!(allow(&h, APP, &pa.id, &pa.digest).is_err() && told(&h, &pa.id));
            // the answer was for that call: the next one asks again, and nothing is let through before it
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
    fn archived_prompts_report_only_confirmed_delivery() {
        let Some(h) = home("archived-delivery") else { return };
        let w = worker("w1");
        ledger::update(&h, |st| {
            let delivered = put(st, &w, &refusal("npm i"));
            delivered.delivered_to = w.session_id.clone();
            delivered.end("The answer was given to the worker's prompt");
            let gone = put(st, &w, &refusal("npm t"));
            gone.end(OVER);
            Ok(())
        }).unwrap();
        ledger::update(&h, |st| {
            let seen = ledger::Observed { closed_tasks: vec![(w.project.clone(), w.task.clone(), "2099-01-01T00:00:00Z".into())], ..Default::default() };
            ledger::prune(st, &seen, &Default::default(), &[], &[], Timestamp::now(), &jiff::tz::TimeZone::UTC);
            Ok(())
        }).unwrap();
        assert!(ledger::load(&h).unwrap().is_empty());
        assert!(told(&h, "r1"));
        assert!(!told(&h, "r2"));
        std::fs::remove_dir_all(&h).ok();
    }

    #[test]
    fn legacy_retry_requests_cannot_be_answered_and_are_retired() {
        let Some(h) = home("legacy-retry") else { return };
        let w = worker("w1");
        ledger::update(&h, |st| {
            let pending = put(st, &w, &refusal("npm i"));
            pending.subject["prompt"] = json!(false);
            let answered = put(st, &w, &refusal("npm t"));
            answered.subject["prompt"] = json!(false);
            answered.phase = Phase::Open;
            answered.response = ALLOW.into();
            Ok(())
        }).unwrap();
        let digest = ledger::get(&h, "r1").unwrap().digest.unwrap();
        assert!(open(&h).is_empty());
        assert!(allow(&h, APP, "r1", &digest).is_err());
        assert!(deny(&h, APP, "r1").is_err());
        settle(&h, |_, _| false);
        assert_eq!((state(&h, "r1"), state(&h, "r2")), ("withdrawn", "resolved"));
        std::fs::remove_dir_all(&h).ok();
    }

    #[test]
    fn a_prompt_whose_hook_died_takes_no_answer() {
        let Some(h) = home("dead") else { return };
        let w = worker("w1");
        for id in ["r1", "r2"] {
            // MUTHUR and the hook were killed: the request stands, and nobody came back for it
            ledger::update(&h, |st| Ok(put(st, &w, &refusal("npm i")).id.clone())).unwrap();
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
