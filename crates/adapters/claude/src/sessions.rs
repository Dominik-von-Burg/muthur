//! Claude Code's background sessions: `claude --bg`, `claude agents`, `claude stop`, `claude --bg --resume`.
use super::trust;
use mu_core::agent_cli::{AgentError, Live, ResumeSpec, StartSpec, Started};
use mu_core::{run_json, run_raw, run_worker};
use serde_json::{json, Value};
use std::path::Path;

/// The `claude` program (a fake in the tests).
pub trait Cli: Sync {
    fn agents(&self) -> Result<Vec<Value>, String>;
    fn models(&self) -> Result<Option<Vec<mu_core::agent_cli::ModelChoice>>, String> { Ok(None) }
    fn launch(&self, cwd: &Path, args: &[String]) -> Result<String, String>;
    fn stop(&self, short_id: &str) -> Result<(), String>;
}

pub struct Process;

/// `claude agents` can keep listing a session whose process is gone (chief#57): such an entry would hold a
/// max_parallel slot forever. An entry with a pid that no longer runs is turned into a stopped one.
pub fn mark_dead_pids(agents: Vec<Value>, running: impl Fn(u64) -> bool) -> Vec<Value> {
    agents
        .into_iter()
        .map(|mut a| {
            if a["pid"].as_u64().is_some_and(|p| p > 0 && !running(p)) {
                a["state"] = json!("stopped");
                a["status"] = json!("stopped");
                a["pid"] = json!(0);
            }
            a
        })
        .collect()
}

impl Cli for Process {
    fn models(&self) -> Result<Option<Vec<mu_core::agent_cli::ModelChoice>>, String> {
        super::models::discover(&super::program()).map(Some)
    }
    fn agents(&self) -> Result<Vec<Value>, String> {
        match run_json(&super::program(), &["agents", "--json", "--all"])? {
            Value::Array(a) => Ok(mark_dead_pids(a, mu_core::process::runs)),
            _ => Err("claude agents returned something that is not a list".into()),
        }
    }
    fn launch(&self, cwd: &Path, args: &[String]) -> Result<String, String> {
        let a: Vec<&str> = args.iter().map(String::as_str).collect();
        run_worker(&super::program(), &a, cwd)
    }
    fn stop(&self, short_id: &str) -> Result<(), String> {
        run_raw(&super::program(), &["stop", short_id]).map(|_| ())
    }
}

/// Liveness comes from the pid alone. Claude Code's `state` (working, blocked, done) is what the conversation last
/// reported, and it stays after the process is gone: Claude Code retires a background session that sat idle for about an
/// hour (chief#96) and keeps its last state. Such a session is `parked`: no process, its conversation can be resumed
/// (`claude --bg --resume <session-id>`, `mu agent start` of a parked worker).
pub fn classify(a: &Value) -> Live {
    let s = |k: &str| a[k].as_str().unwrap_or("").to_string();
    let (st, status) = (s("state"), s("status"));
    let pid = a["pid"].as_u64().unwrap_or(0);
    let alive = pid > 0;
    let state = if alive {
        match (status.as_str(), st.as_str()) {
            ("waiting", _) | (_, "blocked") => "waiting",
            ("busy", _) | (_, "working") => "busy",
            _ => "idle",
        }
    } else {
        match st.as_str() {
            "failed" => "failed",
            "working" | "blocked" | "done" if s("kind") != "interactive" => "parked",
            _ => "stopped",
        }
    };
    let started_at = a["startedAt"].as_i64().and_then(|m| jiff::Timestamp::from_millisecond(m).ok()).map(|t| t.to_string()).unwrap_or_default();
    Live { agent: super::ID, started_at, session_id: s("sessionId"), short_id: s("id"), kind: s("kind"), name: s("name"), state: state.into(), alive, waiting_for: s("waitingFor"), cwd: s("cwd"), pid }
}

pub fn start(cli: &dyn Cli, spec: &StartSpec) -> Result<Started, AgentError> {
    let mut args: Vec<String> =
        ["--bg", "-n", spec.name, "--model", spec.model, "--permission-mode", spec.values.text(super::PERMISSION_MODE).unwrap_or("auto"), "--settings", &spec.settings.to_string_lossy()]
            .iter()
            .map(|x| x.to_string())
            .collect();
    // claude --bg refuses an --add-dir folder it does not trust: share the folder only when it is trusted
    let shared = spec.shared.to_string_lossy().into_owned();
    if trust::claude_json().is_some_and(|j| trust::trusted_by(&j, &shared).is_some()) {
        // `--add-dir <directories...>` takes every following argument as a folder: in the `=` form it cannot swallow
        // the prompt (chief#32: workers started with an empty prompt and sat idle)
        args.push(format!("--add-dir={shared}"));
    }
    if let Some(effort) = spec.effort {
        args.extend(["--effort".into(), effort.into()]);
    }
    args.push(spec.prompt.into());
    let out = match cli.launch(spec.cwd, &args) {
        Ok(o) | Err(o) if o.to_lowercase().contains("added folder not trusted") => return Err(AgentError::Refused(format!("Claude Code refused a folder MUTHUR adds: {}", o.trim()))),
        Ok(o) | Err(o) if is_trust_error(&o) => return Err(AgentError::NothingChanged(trust_message(spec.workspace))),
        Ok(o) => o,
        Err(e) => return Err(AgentError::Failed(format!("claude --bg failed: {e}"))),
    };
    let (short, full) = resolve_session(cli, &out, spec.name, &spec.cwd.to_string_lossy());
    let Some(short) = short else {
        return Err(AgentError::Failed(format!(
            "claude --bg started a session but MUTHUR could not read its id from: {} - check mu agent list and `claude agents`",
            out.trim().chars().take(200).collect::<String>()
        )));
    };
    // when the full id is not listed yet the 8-hex short id stands in (matched by prefix everywhere)
    Ok(Started { session_id: full.unwrap_or_else(|| short.clone()), short_id: short })
}

/// `claude --bg --resume <session-id>` wakes a session whose process ended under the same id with its saved options; on a
/// session whose process still runs it starts a copy under a new id instead.
pub fn resume(cli: &dyn Cli, spec: &ResumeSpec) -> Result<(), AgentError> {
    let args = vec!["--bg".to_string(), "--resume".into(), spec.session.session_id.into(), spec.prompt.into()];
    let out = cli.launch(spec.cwd, &args).map_err(|e| {
        if is_trust_error(&e) {
            AgentError::NothingChanged(trust_message(&spec.cwd.to_string_lossy()))
        } else {
            AgentError::Failed(format!("claude --bg --resume failed: {}", e.trim()))
        }
    })?;
    // never keep a second worker
    let short = spec.session.short_id;
    if let Some(copy) = parse_short_id(&out).filter(|c| !short.is_empty() && *c != short) {
        cli.stop(&copy).ok();
        return Err(AgentError::Failed(format!("claude --bg --resume started a copy ({copy}) instead of waking {short}; the copy was stopped. Check mu agent list")));
    }
    Ok(())
}

/// (short id, full session id) of the session `claude --bg` just started: the short id from its output (else the newest
/// background session named like the task in `cwd`), the full id from `claude agents` (retried for about 5 s).
fn resolve_session(cli: &dyn Cli, out: &str, name: &str, cwd: &str) -> (Option<String>, Option<String>) {
    let mut short = parse_short_id(out);
    for n in 0..10 {
        let list = cli.agents().unwrap_or_default();
        if short.is_none() {
            let mine = list.iter().filter(|a| a["kind"] == "background" && a["name"] == name && mu_core::agents::norm_path(a["cwd"].as_str().unwrap_or("")) == mu_core::agents::norm_path(cwd));
            short = mine.max_by_key(|a| a["startedAt"].as_i64().unwrap_or(0)).and_then(|a| a["id"].as_str()).map(String::from);
        }
        if let Some(sh) = &short {
            let full = list.iter().map(classify).find(|l| l.short_id == *sh || l.session_id.starts_with(sh.as_str()));
            if let Some(l) = full.filter(|l| l.session_id.len() > sh.len()) {
                return (short, Some(l.session_id));
            }
        }
        if n < 9 {
            std::thread::sleep(std::time::Duration::from_millis(if cfg!(test) { 1 } else { 500 }));
        }
    }
    (short, None)
}

/// The 8-hex short id in `backgrounded · <id> · <name>`.
fn parse_short_id(out: &str) -> Option<String> {
    let after = &out[out.find("backgrounded")? + "backgrounded".len()..];
    after.split(|c: char| !c.is_ascii_alphanumeric()).find(|t| t.len() == 8 && t.chars().all(|c| c.is_ascii_hexdigit())).map(str::to_lowercase)
}

fn is_trust_error(text: &str) -> bool {
    let l = text.to_lowercase();
    l.contains("not trusted") || l.contains("requires accepting") || l.contains("trust prompt")
}

fn trust_message(ws: &str) -> String {
    format!("Claude Code does not trust the folder {ws} yet. Open a terminal, `cd {ws}` with exactly this capitalisation (Claude Code compares it), run `claude`, accept the trust prompt, then try again (mu doctor checks every project).")
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake(Vec<Value>);
    impl Cli for Fake {
        fn agents(&self) -> Result<Vec<Value>, String> {
            Ok(self.0.clone())
        }
        fn launch(&self, _: &Path, _: &[String]) -> Result<String, String> {
            Err("no".into())
        }
        fn stop(&self, _: &str) -> Result<(), String> {
            Ok(())
        }
    }

    #[test]
    fn dead_pid_entries_do_not_count_as_live() {
        let a = vec![json!({"sessionId": "u1", "pid": 11, "status": "idle"}), json!({"sessionId": "u2", "pid": 22, "status": "waiting"}), json!({"sessionId": "u3", "state": "done"})];
        let m: Vec<Live> = mark_dead_pids(a, |p| p == 11).iter().map(classify).collect();
        assert!(m[0].alive);
        assert_eq!((m[1].state.as_str(), m[1].alive), ("stopped", false));
        assert_eq!((m[2].state.as_str(), m[2].alive), ("parked", false));
    }

    #[test]
    fn classify_states() {
        let l = classify(&json!({"id": "abcd1234", "sessionId": "u1", "kind": "background", "state": "working", "pid": 5, "status": "busy"}));
        assert_eq!((l.state.as_str(), l.alive, l.short_id.as_str()), ("busy", true, "abcd1234"));
        let l = classify(&json!({"sessionId": "u2", "kind": "background", "state": "blocked", "pid": 6, "status": "idle", "waitingFor": "permission prompt"}));
        assert_eq!((l.state.as_str(), l.alive, l.waiting_for.as_str()), ("waiting", true, "permission prompt"));
        let l = classify(&json!({"sessionId": "u2b", "kind": "background", "state": "done", "pid": 6, "status": "idle"}));
        assert_eq!((l.state.as_str(), l.alive), ("idle", true), "a finished turn in a running process");
        // chief#96: Claude Code retired the session while it waited; its last state stays, the pid is gone
        for st in ["blocked", "working", "done"] {
            let l = classify(&json!({"sessionId": "u3", "kind": "background", "state": st}));
            assert_eq!((l.state.as_str(), l.alive), ("parked", false), "{st}");
        }
        let l = classify(&json!({"sessionId": "u3b", "kind": "background", "state": "blocked", "status": "waiting"}));
        assert!(!l.alive, "a status without a pid is not a running process");
        let l = classify(&json!({"sessionId": "u4", "state": "stopped"}));
        assert_eq!((l.state.as_str(), l.alive), ("stopped", false));
        let l = classify(&json!({"sessionId": "u4b", "state": "failed"}));
        assert_eq!((l.state.as_str(), l.alive), ("failed", false));
        let l = classify(&json!({"sessionId": "u5", "kind": "interactive", "name": "muthur", "pid": 9, "status": "idle"}));
        assert_eq!((l.state.as_str(), l.alive, l.name.as_str()), ("idle", true, "muthur"));
    }

    #[test]
    fn short_id_and_trust_errors() {
        assert_eq!(parse_short_id("backgrounded \u{b7} 1A2b3c4d \u{b7} web-12\n").as_deref(), Some("1a2b3c4d"));
        assert_eq!(parse_short_id("backgrounded ? 1a2b3c4d ? web-12").as_deref(), Some("1a2b3c4d"));
        assert_eq!(parse_short_id("nothing here 1a2b3c4d"), None);
        assert!(is_trust_error("Workspace not trusted. Run `claude` in C:\\x once"));
        assert!(is_trust_error("this requires accepting the trust dialog"));
        assert!(!is_trust_error("some other failure"));
    }

    #[test]
    fn resolves_full_session_id() {
        let fake = Fake(vec![
            json!({"id": "1a2b3c4d", "sessionId": "1a2b3c4d-0000-4000-8000-000000000000", "kind": "background", "name": "x", "cwd": if cfg!(windows) { "C:\\w" } else { "/w" }, "startedAt": 5, "status": "idle", "state": "done", "pid": 3}),
        ]);
        let (s, f) = resolve_session(&fake, "backgrounded \u{b7} 1a2b3c4d \u{b7} x", "x", if cfg!(windows) { "C:/w" } else { "/w" });
        assert_eq!((s.as_deref(), f.as_deref()), (Some("1a2b3c4d"), Some("1a2b3c4d-0000-4000-8000-000000000000")));
        let (s, _) = resolve_session(&fake, "Starting background service", "x", if cfg!(windows) { "c:/W" } else { "/w/" });
        assert_eq!(s.as_deref(), Some("1a2b3c4d"), "falls back to the newest background session with that name and folder");
    }
}
