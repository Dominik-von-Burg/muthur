//! `mu.exe`: read the command line, send the request to the MUTHUR of this workspace, print the answer. It decides nothing
//! and changes nothing itself. Help and typing mistakes are answered here, also while MUTHUR is not running.
//!
//! No request is sent twice, with one exception: a hook that waits for the user's answer connects again, and says that it
//! is the same one (`Message::caller`), so that it finds its own question.
use crate::ipc::{self, Answer, CallError, Message};
use crate::{help, home, parse, Hook, Request};
use std::io::Read;
use std::time::{Duration, Instant};

/// How long the hook of a permission prompt waits for the user. After that only the worker's terminal can answer.
pub const PROMPT_SECS: u64 = 23 * 3600;
/// How long any other hook waits for MUTHUR. The agent CLI's own limit for the guard is longer (`agent_cli::HookSpec`).
pub const HOOK_SECS: u64 = 20;
/// How soon a waiting hook looks again whether MUTHUR is back.
const AGAIN: Duration = Duration::from_secs(1);

pub fn main() {
    let args: Result<Vec<String>, _> = std::env::args_os().skip(1).map(|a| a.into_string()).collect();
    let answer = match args {
        Ok(a) => run(&a.iter().map(String::as_str).collect::<Vec<_>>()),
        Err(_) => failed("arguments must be valid Unicode", 2),
    };
    print!("{}", answer.out);
    eprint!("{}", answer.err);
    if answer.code != 0 {
        std::process::exit(answer.code);
    }
}

fn failed(why: impl std::fmt::Display, code: i32) -> Answer {
    Answer { err: format!("mu: {why}\n"), code, ..Default::default() }
}

/// Carry out one command line.
pub fn run(args: &[&str]) -> Answer {
    if std::env::var_os(crate::ipc::WORKER_MARKER).is_some() && args.first() != Some(&"hook") {
        return failed("Only the MUTHUR session can run coordination commands.", 2);
    }
    let words: Vec<&str> = args.iter().copied().filter(|w| !w.starts_with('-')).collect();
    let words = if words.first() == Some(&"help") { &words[1..] } else { &words[..] };
    let topic = help::asked_topic(words);
    let request = match topic {
        Some(t) => Request::Help(t),
        None if args.is_empty() || args[0] == "help" || args.iter().any(|w| ["--help", "-h"].contains(w)) => {
            return match help::help(words) {
                Ok(t) => Answer { out: t + "\n", ..Default::default() },
                Err(e) => help::refusal(&e, words),
            }
        }
        None => match parse(args) {
            Ok(r) => r,
            Err(e) => return help::refusal(&e, words),
        },
    };
    let mut input = String::new();
    if matches!(request, Request::Hook(_) | Request::StatusLine(_)) {
        std::io::stdin().read_to_string(&mut input).ok();
    }
    let home = home::find_home();
    let message = Message::new(request, std::env::current_dir().unwrap_or_default(), input);
    let send = |patience| ipc::call(&home, &message, patience);
    match &message.request {
        Request::Hook(h) => hook(h, send),
        Request::StatusLine(_) => send(Some(Duration::from_secs(HOOK_SECS))).unwrap_or_else(|_| Answer { out: "MUTHUR\n".into(), ..Default::default() }),
        Request::Help(h) => match send(None) {
            Err(CallError::NotRunning) => Answer { out: help::neutral(h.topic.as_deref().unwrap_or("")).unwrap_or_default() + "\n", ..Default::default() },
            a => a.unwrap_or_else(|e| failed(e, 1)),
        },
        _ => send(None).unwrap_or_else(|e| failed(e, 1)),
    }
}

/// A hook that MUTHUR does not answer never allows anything. The guard of the MUTHUR session then denies the call; every other hook
/// says nothing and ends well, so that the agent CLI goes on with its own rules: exit 2 of a hook would hold up a session.
fn hook(h: &Hook, send: impl Fn(Option<Duration>) -> Result<Answer, CallError>) -> Answer {
    let event = h.event.as_deref().unwrap_or("");
    let guard = event == "pretool" && h.mu;
    let denied = |why: String| failed(format!("MUTHUR's guard could not check this call, so it is denied: {why} Tell the user; you cannot fix this yourself."), 2);
    let secs = |var: &str, default| Duration::from_secs(std::env::var(var).ok().and_then(|s| s.parse().ok()).unwrap_or(default));
    let waits = match event {
        "permission" => Some(secs("MU_PROMPT_WAIT_SECS", PROMPT_SECS)),
        // MUTHUR's own session ends with the app: nothing to wait for then
        "after-turn" => Some(Duration::ZERO),
        _ => None,
    };
    let start = Instant::now();
    loop {
        match send(waits.is_none().then_some(Duration::from_secs(HOOK_SECS))) {
            // with another exit code the agent CLI would let the call through
            Ok(a) if guard && ![0, 2].contains(&a.code) => return denied(format!("MUTHUR answered with exit code {} ({}).", a.code, a.err.trim())),
            Ok(a) => return a,
            Err(e) if guard => return denied(e.to_string()),
            Err(_) if waits.is_some_and(|w| start.elapsed() < w) => std::thread::sleep(AGAIN),
            Err(_) => return Answer::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn asked(event: &str, mu: bool, errors: &[CallError]) -> (Answer, usize) {
        let n = Cell::new(0);
        let h = Hook { agent: None, mu, event: Some(event.into()) };
        let a = hook(&h, |_| {
            n.set(n.get() + 1);
            errors.get(n.get() - 1).map_or_else(|| Ok(Answer { out: "answer".into(), ..Default::default() }), |e| Err(e.clone()))
        });
        (a, n.get())
    }

    #[test]
    fn without_an_answer_the_guard_denies_and_no_hook_allows_or_blocks() {
        for e in [CallError::NotRunning, CallError::Refused("closing".into()), CallError::NoAnswer("late".into())] {
            let (a, n) = asked("pretool", true, std::slice::from_ref(&e));
            assert!(a.code == 2 && a.out.is_empty() && a.err.contains("denied") && n == 1, "{a:?}");
            for event in ["pretool", "session-start", "prompt", "stop", "notification", "session-end", "denied"] {
                assert_eq!(asked(event, false, std::slice::from_ref(&e)), (Answer::default(), 1), "{event}");
            }
            assert_eq!(asked("after-turn", true, std::slice::from_ref(&e)), (Answer::default(), 1), "MUTHUR's own session ends with the app");
        }
    }

    #[test]
    fn only_a_clear_answer_of_the_guard_lets_a_call_through() {
        for code in [-1, 0, 1, 2, 3] {
            let given = Answer { out: "answer".into(), err: "mu: broken\n".into(), code };
            let ask = |mu| hook(&Hook { agent: None, mu, event: Some("pretool".into()) }, |_| Ok(given.clone()));
            assert_eq!(ask(false), given, "a worker's hook passes on what it got");
            let a = ask(true);
            if [0, 2].contains(&code) {
                assert_eq!(a, given);
            } else {
                assert!(a.code == 2 && a.out.is_empty() && a.err.contains("denied") && a.err.contains("broken"), "{a:?}");
            }
        }
    }

    #[test]
    fn only_a_permission_prompt_reconnects_after_shutdown() {
        let closed = || [CallError::NoAnswer("the app was closed".into()), CallError::NotRunning];
        let (a, n) = asked("permission", false, &closed());
        assert_eq!((a.out.as_str(), n), ("answer", 3));
        for mu in [false, true] {
            let (a, n) = asked("after-turn", mu, &closed());
            assert_eq!((a.out.as_str(), n), ("", 1));
        }
    }
}
