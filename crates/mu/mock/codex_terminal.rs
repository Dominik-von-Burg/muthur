//! MUTHUR's own session on Codex: `codex <flags> app-server`, which says what the flags come to and opens the conversation, then
//! `codex <flags> --no-daemon resume <id> <prompt>` in a terminal, until its stdin ends. A server puts messages into its queue.
//! `codex <flags> --no-daemon` without more is where the user trusts the hooks; it only waits.
//!
//! State in `$MU_MOCK_DIR/codex-terminal.json`: {sessions: [{id, name, args, pid, heard, ran, wrote, asked, refused, said}]}, `said` is what
//! `mu` printed, which it really runs. `codex-inbox-<id>`: what arrives, one JSON text or {id, text} in a line. Files of the test there:
//! `codex-trusted`: the commands of the hooks the user trusts, a JSON list; without it none is trusted.
//! `codex-switches.json`: {unknown: [features it does not know], stuck: [features that stay on], no_hooks: true, config: {what a setting really is}}.
//! `codex-hooks-off`: the terminal runs no hook, whatever was said before. `codex-tokens`: the size of the context.
//! `codex-queue-lost`: the server takes the next message and ends without an answer.
//!
//! The model: as for a worker, with `RUN<command>`, `WRITE<file>` and `SLEEP` in a message. Each call first goes to the hook before a tool, then
//! to that at the permission prompt; the user, who is asked where that one says nothing, says nothing here.
use super::codex::home;
use super::{now_iso, R};
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

/// What stands before the command.
#[derive(Clone, Default)]
pub struct Flags {
    off: Vec<String>,
    /// `-c <key>=<value>`, the value as TOML.
    set: Vec<(String, String)>,
    no_daemon: bool,
}

fn read(p: &Path) -> Value {
    std::fs::read_to_string(p).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

fn has(list: &Value, what: &str) -> bool {
    list.as_array().into_iter().flatten().any(|x| x == what)
}

impl Flags {
    /// The flags and what follows them.
    pub fn read(d: &Path, args: &[String]) -> R<(Flags, Vec<String>)> {
        let (mut f, mut i) = (Flags::default(), 0);
        let unknown = &read(&d.join("codex-switches.json"))["unknown"];
        while let Some(a) = args.get(i) {
            let value = || args.get(i + 1).cloned().ok_or(format!("mock: {a} needs a value"));
            match a.as_str() {
                "--disable" if has(unknown, &value()?) => return Err(format!("Error: Unknown feature flag: {}", value()?)),
                "--disable" => f.off.push(value()?),
                "-c" => f.set.push(value()?.split_once('=').map(|(k, v)| (k.into(), v.into())).ok_or("mock: -c is <key>=<value>")?),
                "--no-daemon" => {
                    f.no_daemon = true;
                    i += 1;
                    continue;
                }
                a if a.starts_with('-') => return Err(format!("mock: no such flag: {a}")),
                _ => break,
            }
            i += 2;
        }
        Ok((f, args[i..].to_vec()))
    }

    pub fn any(&self) -> bool {
        !self.set.is_empty() || !self.off.is_empty()
    }

    fn get(&self, key: &str) -> Value {
        self.set.iter().rev().find(|(k, _)| k == key).map_or(Value::Null, |(_, v)| serde_json::from_str(v).unwrap_or(json!(v)))
    }

    /// The command of the hook for `event`, and whether a call waits for a sound answer of it.
    fn hook(&self, event: &str) -> Option<(String, bool)> {
        let v = self.get(&format!("hooks.{event}"));
        let v = v.as_str()?;
        let command = serde_json::Deserializer::from_str(v.split_once("command\",command=")?.1).into_iter::<String>().next()?.ok()?;
        Some((command, v.contains("onFailure=\"block\"")))
    }

    pub fn config(&self, d: &Path) -> Value {
        let mut v = json!({"agents": {"enabled": self.get("agents.enabled")}});
        for k in ["sandbox_mode", "approval_policy", "approvals_reviewer", "web_search", "developer_instructions", "model"] {
            v[k] = self.get(k);
        }
        read(&d.join("codex-switches.json"))["config"].as_object().into_iter().flatten().for_each(|(k, x)| v[k] = x.clone());
        v
    }

    /// `more`: the features that the settings of one session set.
    pub fn features(&self, d: &Path, more: &Value) -> Vec<Value> {
        let s = read(&d.join("codex-switches.json"));
        let on = |f: &str| has(&s["stuck"], f) || !(self.off.iter().any(|o| o == f) || more[f] == false);
        ["hooks", "unified_exec", "unified_exec_tty", "multi_agent", "goals"].into_iter().filter(|f| !has(&s["unknown"], f)).map(|f| json!({"name": f, "enabled": on(f)})).collect()
    }

    pub fn hooks(&self, d: &Path) -> Value {
        let (trusted, off) = (read(&d.join("codex-trusted")), read(&d.join("codex-switches.json"))["no_hooks"] == true);
        let all: Vec<Value> = self
            .set
            .iter()
            .filter_map(|(k, _)| k.strip_prefix("hooks."))
            .filter_map(|e| self.hook(e))
            .map(|(c, _)| json!({"command": c, "source": "sessionFlags", "enabled": !off, "trustStatus": if has(&trusted, &c) { "trusted" } else { "untrusted" }}))
            .collect();
        json!({"data": [{"cwd": ".", "hooks": all}]})
    }

    /// What `event` of the session prints. Err: a call that waits for it does not run.
    fn fire(&self, d: &Path, id: &str, event: &str, more: Value) -> R<Value> {
        let Some((line, block)) = self.hook(event).filter(|(c, _)| has(&read(&d.join("codex-trusted")), c) && !d.join("codex-hooks-off").exists()) else { return Ok(Value::Null) };
        let cwd = std::env::current_dir().unwrap();
        let mut payload = json!({"session_id": id, "transcript_path": log_file(id), "cwd": cwd, "hook_event_name": event});
        more.as_object().unwrap().iter().for_each(|(k, v)| payload[k] = v.clone());
        let line = line.trim_start_matches("& ");
        let (exe, rest) = line.strip_prefix('"').and_then(|l| l.split_once('"')).unwrap();
        // `codex-hook-gone`: the program of the hooks cannot be started
        let mut c = Command::new(if d.join("codex-hook-gone").exists() { "gone" } else { exe });
        c.args(rest.split_whitespace()).stdin(Stdio::piped()).stdout(Stdio::piped());
        mu_core::platform::no_window(&mut c);
        let ran = c.spawn().and_then(|mut c| {
            c.stdin.take().unwrap().write_all(payload.to_string().as_bytes()).ok();
            c.wait_with_output()
        });
        let text =
            ran.map_err(|e| e.to_string()).and_then(|o| if o.status.success() { Ok(String::from_utf8_lossy(&o.stdout).trim().to_string()) } else { Err(format!("hook exited with {}", o.status)) });
        // Codex takes no yes from the hook before a tool: it counts as one that failed
        let said = text.and_then(|t| if t.is_empty() { Ok(Value::Null) } else { serde_json::from_str::<Value>(&t).map_err(|e| e.to_string()) });
        let said = said.and_then(|v| if event == "PreToolUse" && v["hookSpecificOutput"]["permissionDecision"] == "allow" { Err("unsupported permissionDecision:allow".into()) } else { Ok(v) });
        match said {
            Err(e) if block => Err(format!("{event} hook failed: {e}. This hook is configured to block continuation on failure.")),
            said => Ok(said.unwrap_or_default()),
        }
    }
}

fn log_file(id: &str) -> PathBuf {
    home().join("sessions/2026/12/27").join(format!("rollout-x-{id}.jsonl"))
}

fn state(d: &Path) -> Value {
    let v = read(&d.join("codex-terminal.json"));
    if v.is_null() {
        json!({"sessions": []})
    } else {
        v
    }
}

/// Another process may read it at any time.
fn save(d: &Path, v: &Value) {
    let new = d.join("codex-terminal.new");
    std::fs::write(&new, v.to_string()).unwrap();
    while std::fs::rename(&new, d.join("codex-terminal.json")).is_err() {
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn change(d: &Path, id: &str, f: impl FnOnce(&mut Value)) {
    let mut v = state(d);
    if let Some(s) = v["sessions"].as_array_mut().unwrap().iter_mut().find(|s| s["id"] == id) {
        f(s);
    }
    save(d, &v);
}

fn add(d: &Path, id: &str, list: &str, what: &str) {
    change(d, id, |s| s[list].as_array_mut().unwrap().push(json!(what)));
}

/// The server with the flags of the terminal opens its conversation. Its id.
pub fn open(d: &Path) -> String {
    let mut v = state(d);
    let all = v["sessions"].as_array_mut().unwrap();
    let id = format!("01a2b7f5-0000-7000-9000-{:012}", all.len() + 1);
    all.push(json!({"id": id, "name": null, "heard": [], "ran": [], "wrote": [], "asked": [], "refused": [], "said": []}));
    save(d, &v);
    id
}

pub fn name(d: &Path, id: &str, name: &Value) {
    change(d, id, |s| s["name"] = name.clone());
}

/// `thread/queue/add`: what a server gives the session in the terminal.
pub fn queue(d: &Path, id: &str, p: &Value) -> R<Value> {
    if !state(d)["sessions"].as_array().unwrap().iter().any(|s| s["id"] == id) {
        return Err(format!("failed to read thread: no rollout found for thread id {id}"));
    }
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(d.join(format!("codex-inbox-{id}"))).unwrap();
    writeln!(f, "{}", json!({"id": p["clientUserMessageId"], "text": p["input"][0]["text"]})).unwrap();
    if std::fs::remove_file(d.join("codex-queue-lost")).is_ok() {
        std::process::exit(1);
    }
    Ok(json!({"queuedSubmission": {"clientUserMessageId": p["clientUserMessageId"]}}))
}

/// `thread/queue/list`: what it has not had yet.
pub fn queued(d: &Path, id: &str) -> Vec<Value> {
    let had = std::fs::read_to_string(log_file(id)).unwrap_or_default();
    let all = std::fs::read_to_string(d.join(format!("codex-inbox-{id}"))).unwrap_or_default();
    let ids = all.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()?["id"].as_str().map(String::from));
    ids.filter(|m| !had.contains(m.as_str())).map(|m| json!({"clientUserMessageId": m})).collect()
}

pub fn run(d: &Path, flags: &Flags, rest: &[String], args: &[String]) -> R<String> {
    let words: Vec<&str> = rest.iter().map(String::as_str).collect();
    match words[..] {
        [] if flags.no_daemon && flags.get("model_provider") == "mu_none" => {
            std::io::stdin().read_to_end(&mut vec![]).ok();
            Ok(String::new())
        }
        ["resume", id, prompt] if flags.no_daemon && flags.get("model_provider").is_null() => terminal(d, flags, id, prompt, args),
        _ => Err(format!("mock: not how MUTHUR runs codex: {args:?}")),
    }
}

fn terminal(d: &Path, flags: &Flags, id: &str, prompt: &str, args: &[String]) -> R<String> {
    if !state(d)["sessions"].as_array().unwrap().iter().any(|s| s["id"] == id && !s["name"].is_null()) {
        return Err(format!("no saved session {id}"));
    }
    std::thread::spawn(|| {
        std::io::stdin().read_to_end(&mut vec![]).ok();
        std::process::exit(0);
    });
    change(d, id, |s| (s["args"], s["pid"]) = (json!(args), json!(std::process::id())));
    flags.fire(d, id, "SessionStart", json!({"source": "resume"})).ok();
    turn(d, flags, id, prompt);
    let mut read_to = 0;
    loop {
        let text = std::fs::read_to_string(d.join(format!("codex-inbox-{id}"))).unwrap_or_default();
        // only whole lines; what arrives during a turn waits for its end
        let whole = text.rfind('\n').map_or(0, |i| i + 1);
        for line in text[read_to..whole].lines() {
            let m: Value = serde_json::from_str(line).map_err(|e| e.to_string())?;
            if m["id"].is_string() {
                log(id, "event_msg", json!({"type": "item_completed", "item": {"type": "UserMessage", "client_id": m["id"]}}));
            }
            turn(d, flags, id, m["text"].as_str().or(m.as_str()).unwrap());
        }
        read_to = whole;
        std::thread::sleep(Duration::from_millis(30));
    }
}

fn log(id: &str, kind: &str, payload: Value) {
    let file = log_file(id);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(file).unwrap();
    writeln!(f, "{}", json!({"timestamp": now_iso(), "type": kind, "payload": payload})).unwrap();
}

fn turn(d: &Path, flags: &Flags, id: &str, text: &str) {
    log(id, "event_msg", json!({"type": "task_started"}));
    flags.fire(d, id, "UserPromptSubmit", json!({"prompt": text})).ok();
    add(d, id, "heard", text);
    if text.contains("SLEEP") {
        std::thread::sleep(Duration::from_secs(1));
    }
    let part = |what: &str| text.split_once(&format!("{what}<")).and_then(|(_, r)| r.split_once('>')).map(|(l, _)| l.to_string());
    if let Some(line) = part("RUN") {
        call(d, flags, id, "Bash", json!({"command": line}), &line, "ran");
    }
    if let Some(file) = part("WRITE") {
        call(d, flags, id, "apply_patch", json!({"command": format!("*** Begin Patch\n*** Add File: {file}\n+x\n*** End Patch")}), &file, "wrote");
    }
    let tokens = std::fs::read_to_string(d.join("codex-tokens")).ok().and_then(|t| t.trim().parse().ok()).unwrap_or(100u64);
    let usage = json!({"input_tokens": tokens, "cached_input_tokens": 40, "cache_write_input_tokens": 0, "output_tokens": 7});
    log(id, "token_usage_record", json!({"response_id": format!("r-{}", now_iso()), "model": "gpt-6-luna", "usage": usage}));
    let rate_limits = std::fs::read_to_string(d.join("codex-rate-limits")).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok());
    log(id, "event_msg", json!({"type": "token_count", "info": {"last_token_usage": {"total_tokens": tokens + 7}, "model_context_window": 200000}, "rate_limits": rate_limits}));
    // a hook that keeps it working is heard, and the turn ends again
    for _ in 0..5 {
        let said = flags.fire(d, id, "Stop", json!({"stop_hook_active": false})).unwrap_or_default();
        if said["decision"] != "block" {
            break;
        }
        add(d, id, "heard", said["reason"].as_str().unwrap_or(""));
    }
}

/// `what` of it goes into the list `done` when it needed nobody's yes.
fn call(d: &Path, flags: &Flags, id: &str, tool: &str, input: Value, what: &str, done: &str) {
    let ask = |event: &str| flags.fire(d, id, event, json!({"tool_name": tool, "tool_input": input}));
    let guard = match ask("PreToolUse") {
        Ok(v) => v["hookSpecificOutput"].clone(),
        Err(e) => return add(d, id, "refused", &e),
    };
    if guard["permissionDecision"] == "deny" {
        return add(d, id, "refused", guard["permissionDecisionReason"].as_str().unwrap_or(""));
    }
    let prompt = match ask("PermissionRequest") {
        Ok(v) => v["hookSpecificOutput"]["decision"].clone(),
        Err(e) => return add(d, id, "refused", &e),
    };
    match prompt["behavior"].as_str() {
        Some("deny") => return add(d, id, "refused", prompt["message"].as_str().unwrap_or("")),
        Some("allow") => {}
        _ => return add(d, id, "asked", what),
    }
    let words = mu_core::shell::calls(what);
    if let Some(call) = words.first().filter(|c| tool == "Bash" && c.program == mu_core::cmd::platform::MU_TYPED) {
        let exe = flags.hook("Stop").unwrap().0.split('"').nth(1).unwrap().to_string();
        let o = Command::new(exe).args(call.args.iter().map(|a| &a.text)).env("CODEX_THREAD_ID", id).stdin(Stdio::null()).output().unwrap();
        add(d, id, "said", &format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)));
    }
    add(d, id, done, what);
    ask("PostToolUse").ok();
}
