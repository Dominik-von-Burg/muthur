//! mu-mock: a test-only stand-in for the `claude`, `copilot` (`copilot.rs`), `codex` (`codex.rs`), `gh` and `bd` CLIs, so mu.exe can be run end to end without
//! Claude Code, GitHub or Beads (no tokens, no network). Never packaged: `scripts/package.ps1` packages only mu.exe and
//! mu-app.exe.
//!
//! One exe, five tools: it acts as the tool its file is named after (copy it to `claude.exe`, `copilot.exe`, `codex.exe`, `gh.exe`, `bd.exe` and
//! point MUTHUR at the copies with MU_CLAUDE / MU_COPILOT / MU_CODEX / MU_GH / MU_BD), or as the tool named by its first argument
//! (`mu-mock claude agents --json`). Every call is appended to `$MU_MOCK_DIR/calls.jsonl`.
//!
//! State (all JSON, in `$MU_MOCK_DIR`, which must be set):
//!   claude.json  the sessions `claude agents --json` lists (as Claude Code prints them) plus what the mock needs
//!                to fire hooks (settings path, transcript)
//!   gh.json      {user, repos: {"<owner/repo>": {merge_methods: [..], prs: [..], issues: [..]}}}
//!   hooks.jsonl  every hook the mock fired: {session, event, payload, stdout, code}
//! A fake Beads DB lives in `<workspace>/.beads-mock.json` ({prefix, next, issues}); `bd -C <workspace>` finds it.
//!
//! The contract MUTHUR relies on (see `crates/mu/tests/e2e.rs` and `crates/mu/tests/README.md`):
//!   claude --version | agents --json --all | --bg -n <name> ... <prompt> | --bg --resume <session-id> [prompt] | stop <short-id> | attach <id> |
//!          --session-id <uuid> -n muthur --settings <file> [prompt]  (the app's interactive MUTHUR session)
//!   gh api user | pr view|list|comment|merge|diff | repo view | issue list|view|create|comment|close|reopen
//!   bd [-C ws] list|show|update|create|close|reopen|comments add|config get|init
//! Test driver (mock only): `claude mock <short-id|session-id|name> <step>...` makes a session act like a worker:
//!   start (SessionStart hook) | prompt (UserPromptSubmit: working) | permission[:<text>] (Notification permission_prompt:
//!   waiting) | idle[:<last message>] (Stop hook: idle, alive) | continued[:<text>] (the same with stop_hook_active) | background (the
//!   same with a shell still running) | finish (Stop hook, then done and its process gone: parked) | end (SessionEnd:
//!   stopped) | crash (stopped, no hook: a dead session) | retire (process gone, no hook, last state kept: parked, as Claude
//!   Code's idle retirement) | usage[:<n>] (one more assistant turn, n output tokens)
//!   | denied:<command> (PermissionDenied: auto mode refused a Bash command) | paused:<command> (the same hook for a call it only held back)
//!   | asks:<command> (PermissionRequest: a permission prompt for a Bash command; prints the hook's answer once it comes)
//!   | bash:<command> (PreToolUse of a Bash command; prints the hook's answer) | rewake (waits for the Stop hooks marked asyncRewake, which
//!   the other steps skip as Claude Code leaves them running; prints `<exit code>:<stderr>`, and 2 makes the session busy)
//!   and `claude mock add <json>` puts a raw entry into the session list (e.g. a session MUTHUR never launched).
//! Env MU_MOCK_LAUNCH changes what `claude --bg` does: untrusted (fails with Claude Code's trust error), noid (prints
//!   no session id), dies (the session stops at once), quiet (no hooks fired; by default SessionStart + UserPromptSubmit).
//! While a file `launch-hold` is in $MU_MOCK_DIR, `claude --bg` does not get on (at most 60 s); it says so with a file `launch-held`.
//! While a file `stop-fails` is in $MU_MOCK_DIR, no session of any agent CLI ends when it is told to.
//! A file `claude-version` in $MU_MOCK_DIR is the version `claude --version` says.
//! Env MU_MOCK_AGENTS=fail makes `claude agents` fail, =empty makes it print nothing; a file `issues-fail` in $MU_MOCK_DIR makes every `gh issue` fail as over the rate limit, a file `check-fail` the question whether a repository has issues. While a file `gh-hang` is there, no `gh` call ends (at most 60 s).
//! A file `bd-fail` in $MU_MOCK_DIR makes `bd` misbehave. Its first word says how: `fail` (exit 1, "database is locked"), `empty` (exit 0,
//!   prints nothing) or `hang` (no answer for 120 s: set MU_TIMEOUT_SECS low). A second word limits it to one subcommand (`fail list`,
//!   `fail update`), one that begins with @ to the workspace folder of that name (`hang @beta`); without one every `bd` call is hit, the test's own too.
//! A file `bd-slow` in $MU_MOCK_DIR: how many milliseconds every `bd` call takes at least, like a real one on a large workspace.
mod codex;
mod codex_terminal;
mod copilot;

use serde_json::{json, Map, Value};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

type R<T> = Result<T, String>;

const TOOLS: [&str; 5] = ["claude", "copilot", "codex", "gh", "bd"];

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let stem = own_name();
    let tool = if TOOLS.contains(&stem.as_str()) {
        stem
    } else if !args.is_empty() && TOOLS.contains(&args[0].as_str()) {
        args.remove(0)
    } else {
        eprintln!("mu-mock: name the exe claude/copilot/codex/gh/bd or pass the tool as the first argument");
        std::process::exit(2);
    };
    let res = dir().and_then(|d| {
        log_call(&d, &tool, &args);
        match tool.as_str() {
            "claude" => claude(&d, &args),
            "copilot" => copilot::serve(&d, &args),
            "codex" => codex::run(&d, &args),
            "gh" => gh(&d, &args),
            _ => bd(&d, &args),
        }
    });
    match res {
        Ok(out) => print!("{out}"),
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    }
}

/// The name this exe was copied to (`claude`, `gh`, `bd`), lower case.
fn own_name() -> String {
    std::env::current_exe().ok().and_then(|p| p.file_stem().map(|s| s.to_string_lossy().to_lowercase())).unwrap_or_default()
}

fn dir() -> R<PathBuf> {
    let d = std::env::var_os("MU_MOCK_DIR").filter(|d| !d.is_empty()).map(PathBuf::from).ok_or("MU_MOCK_DIR is not set")?;
    std::fs::create_dir_all(&d).map_err(|e| format!("{}: {e}", d.display()))?;
    Ok(d)
}

fn now_iso() -> String {
    let ms = now_ms();
    let (s, ms) = (ms / 1000, ms % 1000);
    let (days, rem) = (s / 86400, s % 86400);
    let (y, m, d) = civil(days);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{ms:03}Z", rem / 3600, rem % 3600 / 60, rem % 60)
}

/// Days since 1970-01-01 to (year, month, day) (Howard Hinnant's algorithm).
fn civil(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

fn read_json(p: &Path, default: Value) -> R<Value> {
    match std::fs::read_to_string(p) {
        Ok(t) if !t.trim().is_empty() => serde_json::from_str(&t).map_err(|e| format!("{}: {e}", p.display())),
        _ => Ok(default),
    }
}

fn write_json(p: &Path, v: &Value) -> R<()> {
    let tmp = p.with_extension(format!("tmp{}", std::process::id()));
    std::fs::write(&tmp, serde_json::to_string_pretty(v).unwrap_or_default()).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, p).map_err(|e| format!("{}: {e}", p.display()))
}

fn append_line(p: &Path, v: &Value) {
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
        // one write: mu.exe runs gh, bd and claude at once, and `writeln!` of a value writes it in pieces that mix
        f.write_all(format!("{v}\n").as_bytes()).ok();
    }
}

fn log_call(d: &Path, tool: &str, args: &[String]) {
    let cwd = std::env::current_dir().map(|c| c.display().to_string()).unwrap_or_default();
    // MU_MOCK_CALLER marks calls the test itself makes as the MUTHUR session (gh), so a test can tell mu.exe's own apart
    let caller = std::env::var("MU_MOCK_CALLER").unwrap_or_default();
    append_line(&d.join("calls.jsonl"), &json!({"tool": tool, "args": args, "cwd": cwd, "at": now_iso(), "caller": caller}));
}

/// The value after `flag` (`--flag v` or `--flag=v`).
fn val<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    args.iter().enumerate().find_map(|(i, a)| if a == flag { args.get(i + 1).map(String::as_str) } else { a.strip_prefix(flag).and_then(|r| r.strip_prefix('=')) })
}

fn vals<'a>(args: &'a [String], flag: &str) -> Vec<&'a str> {
    args.iter().enumerate().filter(|(_, a)| *a == flag).filter_map(|(i, _)| args.get(i + 1).map(String::as_str)).collect()
}

fn has(args: &[String], flag: &str) -> bool {
    args.iter().any(|a| a == flag)
}

/// Positional arguments: everything that is not a flag or a flag's value. `valued` lists the flags that take a value.
fn positionals<'a>(args: &'a [String], valued: &[&str]) -> Vec<&'a str> {
    let mut out = vec![];
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if valued.contains(&a.as_str()) {
            i += 2;
            continue;
        }
        if !a.starts_with('-') || a == "-" {
            out.push(a.as_str());
        }
        i += 1;
    }
    out
}

fn new_uuid(salt: usize) -> String {
    let mut x = (now_ms() as u64) ^ ((std::process::id() as u64) << 32) ^ (salt as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    let mut next = || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    let (a, b) = (next(), next());
    let h = format!("{a:016x}{b:016x}");
    format!("{}-{}-4{}-8{}-{}", &h[0..8], &h[8..12], &h[13..16], &h[17..20], &h[20..32])
}

// ---------------------------------------------------------------- claude

fn model_id(m: &str) -> String {
    match m {
        "haiku" => "claude-haiku-5-5".into(),
        "sonnet" => "claude-sonnet-5-5".into(),
        "opus" => "claude-opus-5-5".into(),
        "fable" => "claude-fable-5-2".into(),
        "" => "claude-sonnet-5-5".into(),
        m => m.into(),
    }
}

/// Claude Code's transcript: `~/.claude/projects/<cwd with every non-alphanumeric char as '-'>/<session>.jsonl`.
fn transcript_path(cwd: &str, sid: &str) -> PathBuf {
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(PathBuf::from).unwrap_or_default();
    let slug: String = cwd.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    home.join(".claude").join("projects").join(slug).join(format!("{sid}.jsonl"))
}

fn transcript_add(s: &Value, line: Value) {
    let p = PathBuf::from(s["transcript"].as_str().unwrap_or(""));
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d).ok();
    }
    append_line(&p, &line);
}

fn assistant_turn(s: &Value, n: usize) -> Value {
    assistant_turn_out(s, n, 300)
}

fn assistant_turn_out(s: &Value, n: usize, out: u64) -> Value {
    json!({"type": "assistant", "timestamp": now_iso(), "sessionId": s["sessionId"], "message": {"id": format!("msg_{}_{n}", &s["id"].as_str().unwrap_or("")),
        "model": s["model"], "role": "assistant", "usage": {"input_tokens": 1200, "output_tokens": out, "cache_read_input_tokens": 5000,
        "cache_creation_input_tokens": 800, "cache_creation": {"ephemeral_5m_input_tokens": 800, "ephemeral_1h_input_tokens": 0}}}})
}

fn load_sessions(d: &Path) -> R<Vec<Value>> {
    Ok(read_json(&d.join("claude.json"), json!({"sessions": []}))?["sessions"].as_array().cloned().unwrap_or_default())
}

fn save_sessions(d: &Path, list: &[Value]) -> R<()> {
    write_json(&d.join("claude.json"), &json!({"sessions": list}))
}

/// The entry as `claude agents --json` prints it. A session whose process runs (it has a `status`) gets a pid, as in
/// Claude Code: MUTHUR checks that it runs, so it is MU_MOCK_PID (a process that runs, e.g. the test's), else the system's
/// own process, always running (4 on Windows, 1 on Linux), unless the entry names its own (`pid`; an interactive session that
/// stays, MU_MOCK_HOLD, does). A stopped or retired session has no pid.
fn public(s: &Value) -> Value {
    let mut m = Map::new();
    for k in ["id", "sessionId", "kind", "name", "cwd", "startedAt", "state", "status", "waitingFor"] {
        if !s[k].is_null() {
            m.insert(k.into(), s[k].clone());
        }
    }
    if s["status"].as_str().is_some_and(|x| !x.is_empty()) {
        let pid = s["pid"].as_u64().or_else(|| std::env::var("MU_MOCK_PID").ok()?.parse().ok()).unwrap_or(if cfg!(windows) { 4 } else { 1 });
        m.insert("pid".into(), json!(pid));
    }
    Value::Object(m)
}

/// The session `who` names: its short id, its full id, or the newest one with that name.
fn find(list: &[Value], who: &str) -> Option<usize> {
    let w = who.to_lowercase();
    list.iter()
        .position(|s| s["id"] == w.as_str() || s["sessionId"] == w.as_str())
        .or_else(|| list.iter().enumerate().filter(|(_, s)| s["name"] == who).max_by_key(|(_, s)| s["startedAt"].as_i64().unwrap_or(0)).map(|(i, _)| i))
}

fn set_live(s: &mut Value, state: &str, status: &str, waiting: &str) {
    s["state"] = json!(state);
    s["status"] = json!(status);
    s["waitingFor"] = if waiting.is_empty() { Value::Null } else { json!(waiting) };
}

fn claude(d: &Path, args: &[String]) -> R<String> {
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    match a.as_slice() {
        ["-p", "--input-format", "stream-json", "--output-format", "stream-json", ..] => {
            let mut line = String::new();
            std::io::stdin().read_line(&mut line).map_err(|e| e.to_string())?;
            let request: Value = serde_json::from_str(&line).map_err(|e| e.to_string())?;
            if request["type"] != "control_request" || request["request"]["subtype"] != "initialize" {
                return Err("expected the prompt-free discovery handshake".into());
            }
            let models = json!([
                {"value": "default"},
                {"value": "haiku", "displayName": "Haiku", "supportsEffort": false},
                {"value": "sonnet", "displayName": "Sonnet"},
                {"value": "opus", "displayName": "Opus", "supportedEffortLevels": ["low", "high"]},
                {"value": "custom-model", "displayName": "Account model"}
            ]);
            Ok(json!({"type": "control_response", "response": {"request_id": request["request_id"], "subtype": "success", "response": {"models": models}}}).to_string() + "\n")
        }
        ["--version"] => Ok(format!("{} (Claude Code)\n", std::fs::read_to_string(d.join("claude-version")).map_or("2.1.400".into(), |v| v.trim().to_string()))),
        ["agents", ..] if std::env::var("MU_MOCK_AGENTS").is_ok_and(|v| v == "fail") => Err("the background service does not answer".into()),
        ["agents", ..] if std::env::var("MU_MOCK_AGENTS").is_ok_and(|v| v == "empty") => Ok(String::new()),
        ["agents", ..] => {
            let list: Vec<Value> = load_sessions(d)?.iter().filter(|s| has(args, "--all") || s["kind"] != "interactive").map(public).collect();
            Ok(serde_json::to_string_pretty(&list).unwrap_or_default() + "\n")
        }
        ["stop", who] => {
            let mut list = load_sessions(d)?;
            let i = find(&list, who).ok_or_else(|| format!("No background session matching {who}"))?;
            if d.join("stop-fails").exists() {
                return Ok(format!("stopped {}\n", list[i]["id"].as_str().unwrap_or("")));
            }
            if !["stopped", "done"].contains(&list[i]["state"].as_str().unwrap_or("")) {
                fire(d, &list[i], "SessionEnd", json!({"reason": "other"}));
            }
            // MUTHUR stops several at the same time: none may write over the other's end
            let one = std::fs::File::create(d.join("claude.lock")).map_err(|e| e.to_string())?;
            one.lock().map_err(|e| e.to_string())?;
            list = load_sessions(d)?;
            let i = find(&list, who).ok_or_else(|| format!("No background session matching {who}"))?;
            set_live(&mut list[i], "stopped", "", "");
            save_sessions(d, &list)?;
            Ok(format!("stopped {}\n", list[i]["id"].as_str().unwrap_or("")))
        }
        ["attach", who] => {
            let list = load_sessions(d)?;
            let i = find(&list, who).ok_or_else(|| format!("No session matching {who}"))?;
            Ok(format!("attached to {} (mock: no terminal)\n", list[i]["id"].as_str().unwrap_or("")))
        }
        ["logs", who] => {
            let list = load_sessions(d)?;
            let i = find(&list, who).ok_or_else(|| format!("No session matching {who}"))?;
            Ok(std::fs::read_to_string(list[i]["transcript"].as_str().unwrap_or("")).unwrap_or_default())
        }
        ["mock", "add", entry] => {
            let mut list = load_sessions(d)?;
            let mut v: Value = serde_json::from_str(entry).map_err(|e| format!("mock add: {e}"))?;
            if v["sessionId"].is_null() {
                v["sessionId"] = json!(new_uuid(list.len()));
            }
            if v["id"].is_null() {
                v["id"] = json!(v["sessionId"].as_str().unwrap_or("")[..8].to_string());
            }
            if v["startedAt"].is_null() {
                v["startedAt"] = json!(now_ms());
            }
            list.push(v.clone());
            save_sessions(d, &list)?;
            Ok(format!("{}\n", public(&v)))
        }
        ["mock", who, steps @ ..] => drive(d, who, steps),
        _ if has(args, "--bg") && val(args, "--resume").is_some() => resume(d, args),
        _ if has(args, "--bg") => launch(d, args),
        _ if val(args, "--session-id").is_some() => interactive(d, args),
        _ => Err(format!("mu-mock claude: unsupported arguments {a:?}")),
    }
}

fn hook_base(s: &Value, event: &str) -> Value {
    json!({"session_id": s["sessionId"], "transcript_path": s["transcript"], "cwd": s["cwd"], "hook_event_name": event})
}

/// Run every command hook of `event` from the session's --settings file, with Claude Code's payload on stdin.
fn fire(d: &Path, s: &Value, event: &str, extra: Value) -> Vec<String> {
    fire_some(d, s, event, extra, false).into_iter().map(|(out, _, _)| out).collect()
}

/// The hooks of `event` that run in the foreground, or (`background`) those marked `asyncRewake`, which Claude Code leaves
/// running after the turn: (stdout, stderr, exit code) of each. The mock waits for them.
fn fire_some(d: &Path, s: &Value, event: &str, extra: Value, background: bool) -> Vec<(String, String, i32)> {
    let settings = read_json(Path::new(s["settings"].as_str().unwrap_or("")), Value::Null).unwrap_or(Value::Null);
    let mut payload = hook_base(s, event);
    for (k, v) in extra.as_object().into_iter().flatten() {
        payload[k] = v.clone();
    }
    let mut outs = vec![];
    for group in settings["hooks"][event].as_array().into_iter().flatten() {
        for h in group["hooks"].as_array().into_iter().flatten().filter(|h| h["type"] == "command" && (h["asyncRewake"] == true) == background) {
            let cmd = h["command"].as_str().unwrap_or("");
            let (prog, rest) = match cmd.strip_prefix('"').and_then(|r| r.split_once('"')) {
                Some((p, r)) => (p.to_string(), r.to_string()),
                None => cmd.split_once(' ').map(|(p, r)| (p.to_string(), r.to_string())).unwrap_or((cmd.to_string(), String::new())),
            };
            let mut hook = Command::new(&prog);
            hook.args(rest.split_whitespace()).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
            // the tests' claude.exe has no console to share, and the hook must not open a window
            #[cfg(windows)]
            if own_name() == "claude" {
                std::os::windows::process::CommandExt::creation_flags(&mut hook, 0x0800_0000);
                // CREATE_NO_WINDOW
            }
            let child = hook.spawn();
            let (out, err, code) = match child {
                Ok(mut c) => {
                    if let Some(mut i) = c.stdin.take() {
                        i.write_all(payload.to_string().as_bytes()).ok();
                    }
                    match c.wait_with_output() {
                        Ok(o) => (String::from_utf8_lossy(&o.stdout).into_owned(), String::from_utf8_lossy(&o.stderr).into_owned(), o.status.code().unwrap_or(-1)),
                        Err(e) => (format!("wait failed: {e}"), String::new(), -1),
                    }
                }
                Err(e) => (format!("cannot run {prog}: {e}"), String::new(), -1),
            };
            append_line(&d.join("hooks.jsonl"), &json!({"session": s["sessionId"], "event": event, "payload": payload, "stdout": out, "stderr": err, "code": code, "background": background}));
            outs.push((out, err, code));
        }
    }
    outs
}

/// `claude --bg -n <name> [--model M] [--permission-mode P] [--settings F] [--add-dir=D] <prompt>`: a background session.
fn launch(d: &Path, args: &[String]) -> R<String> {
    let mode = std::env::var("MU_MOCK_LAUNCH").unwrap_or_default();
    let modes: Vec<&str> = mode.split(',').map(str::trim).collect();
    if modes.contains(&"untrusted") {
        return Err("Error: Workspace not trusted. Run `claude` in this folder once and accept the trust dialog.".into());
    }
    // stays at this point while the test holds it
    for _ in 0..1200 {
        if !d.join("launch-hold").exists() {
            break;
        }
        std::fs::write(d.join("launch-held"), "").ok();
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let name = val(args, "-n").or(val(args, "--name")).unwrap_or("session").to_string();
    let pos = positionals(args, &["-n", "--name", "--model", "--permission-mode", "--settings", "--add-dir"]);
    let prompt = pos.last().copied().unwrap_or("");
    let cwd = std::env::current_dir().map(|c| c.display().to_string()).unwrap_or_default();
    let mut list = load_sessions(d)?;
    let sid = new_uuid(list.len());
    let short = sid[..8].to_string();
    let mut s = json!({"id": short, "sessionId": sid, "kind": "background", "name": name, "cwd": cwd, "startedAt": now_ms(),
        "model": model_id(val(args, "--model").unwrap_or("")), "permissionMode": val(args, "--permission-mode"),
        "settings": val(args, "--settings"), "addDir": val(args, "--add-dir"), "prompt": prompt,
        "transcript": transcript_path(&cwd, &sid).display().to_string(), "turns": 1});
    set_live(&mut s, "working", "busy", "");
    if modes.contains(&"dies") {
        set_live(&mut s, "stopped", "", "");
    }
    if !modes.contains(&"dies") {
        transcript_add(&s, json!({"type": "user", "timestamp": now_iso(), "sessionId": sid, "message": {"role": "user", "content": prompt}}));
        transcript_add(&s, assistant_turn(&s, 1));
    }
    list.push(s.clone());
    save_sessions(d, &list)?;
    if !modes.contains(&"quiet") && !modes.contains(&"dies") {
        fire(d, &s, "SessionStart", json!({"source": "startup"}));
        fire(d, &s, "UserPromptSubmit", json!({"prompt": prompt}));
    }
    if modes.contains(&"noid") {
        return Ok("Starting background service\n".into());
    }
    Ok(format!("backgrounded \u{b7} {short} \u{b7} {name}\n"))
}

/// `claude --bg --resume <session-id> [prompt]`: wake a session whose process ended (same id, saved options), or start a
/// copy under a new id when it still runs, as Claude Code 2.1.353 does.
fn resume(d: &Path, args: &[String]) -> R<String> {
    let sid = val(args, "--resume").unwrap_or("").to_lowercase();
    let pos = positionals(args, &["--resume", "-n", "--name", "--model", "--permission-mode", "--settings", "--add-dir"]);
    let prompt = pos.last().copied().unwrap_or("continue").to_string();
    let mut list = load_sessions(d)?;
    let i = find(&list, &sid).ok_or_else(|| format!("No conversation found with session ID: {sid}"))?;
    if list[i]["status"].as_str().is_some_and(|x| !x.is_empty()) {
        let mut copy = list[i].clone();
        let new = new_uuid(list.len());
        copy["sessionId"] = json!(new);
        copy["id"] = json!(new[..8].to_string());
        copy["startedAt"] = json!(now_ms());
        set_live(&mut copy, "working", "busy", "");
        list.push(copy);
        save_sessions(d, &list)?;
        let short = list[i]["id"].as_str().unwrap_or("").to_string();
        return Ok(format!("note: session {short} is already running in the background, so this started a copy as {}.\nbackgrounded \u{b7} {}\n", &new[..8], &new[..8]));
    }
    let s = &mut list[i];
    set_live(s, "working", "busy", "");
    transcript_add(s, json!({"type": "user", "timestamp": now_iso(), "sessionId": s["sessionId"], "message": {"role": "user", "content": prompt}}));
    let s = s.clone();
    save_sessions(d, &list)?;
    fire(d, &s, "SessionStart", json!({"source": "resume"}));
    fire(d, &s, "UserPromptSubmit", json!({"prompt": prompt}));
    let short = s["id"].as_str().unwrap_or("");
    Ok(format!("note: woke session {short} with its saved options.\nbackgrounded \u{b7} {short} \u{b7} {}\n", s["name"].as_str().unwrap_or("")))
}

/// The app's MUTHUR session: `claude --session-id <uuid> -n muthur --settings F [prompt]` (interactive; the mock registers it and returns).
fn interactive(d: &Path, args: &[String]) -> R<String> {
    let sid = val(args, "--session-id").unwrap_or("").to_lowercase();
    let cwd = std::env::current_dir().map(|c| c.display().to_string()).unwrap_or_default();
    let mut list = load_sessions(d)?;
    let pos = positionals(args, &["-n", "--name", "--session-id", "--settings", "--model", "--effort", "--permission-mode"]);
    let mut s = json!({"id": sid.get(..8).unwrap_or(&sid), "sessionId": sid, "kind": "interactive", "name": val(args, "-n").unwrap_or(""),
        "cwd": cwd, "startedAt": now_ms(), "model": model_id(val(args, "--model").unwrap_or("")), "settings": val(args, "--settings"),
        "transcript": transcript_path(&cwd, &sid).display().to_string(), "turns": 0});
    set_live(&mut s, "idle", "idle", "");
    let stays = std::env::var_os("MU_MOCK_HOLD").is_some_and(|v| !v.is_empty());
    if stays {
        s["pid"] = json!(std::process::id());
    }
    list.push(s.clone());
    save_sessions(d, &list)?;
    fire(d, &s, "SessionStart", json!({"source": "startup"}));
    if let Some(p) = pos.last() {
        fire(d, &s, "UserPromptSubmit", json!({"prompt": p}));
    }
    if stays {
        hold(d, &sid, pos.last().copied().unwrap_or(""));
    }
    Ok(format!("mock interactive session {sid}\n"))
}

/// MU_MOCK_HOLD: stay alive like an interactive Claude Code session (for trying mu-app without tokens): print a
/// short screen with a prompt line, then echo what is typed until stdin closes.
fn hold(d: &Path, sid: &str, prompt: &str) {
    use std::io::Read;
    let mut out = std::io::stdout();
    let _ = write!(out, "\u{2733} Claude Code (mu-mock)\r\n  session {sid}\r\n\r\n");
    if let Ok(demo) = std::fs::read_to_string(d.join("demo-terminal.txt")) {
        let _ = write!(out, "{}\r\n", demo.trim_end().replace('\n', "\r\n"));
    } else if !prompt.is_empty() {
        let _ = write!(out, "\u{276f} {prompt}\r\n\r\n\u{25cf} Mock session: nothing runs and no tokens are used.\r\n\r\n");
    }
    let _ = write!(out, "\u{276f} ");
    let _ = out.flush();
    let mut buf = [0u8; 256];
    while let Ok(n) = std::io::stdin().read(&mut buf) {
        if n == 0 {
            break;
        }
        let text = String::from_utf8_lossy(&buf[..n]).replace('\r', "\r\n\u{276f} ");
        let _ = write!(out, "{text}");
        let _ = out.flush();
    }
}

/// `claude mock <who> <step>...`: make a session act (see the module doc).
fn drive(d: &Path, who: &str, steps: &[&str]) -> R<String> {
    let mut out = vec![];
    for step in steps {
        let mut list = load_sessions(d)?;
        let i = find(&list, who).ok_or_else(|| format!("mock: no session {who}"))?;
        let (verb, arg) = step.split_once(':').unwrap_or((step, ""));
        let s = &mut list[i];
        let res = match verb {
            "start" => fire(d, s, "SessionStart", json!({"source": "startup"})),
            "prompt" => {
                set_live(s, "working", "busy", "");
                let text = if arg.is_empty() { "continue" } else { arg };
                transcript_add(s, json!({"type": "user", "timestamp": now_iso(), "sessionId": s["sessionId"], "message": {"role": "user", "content": text}}));
                fire(d, s, "UserPromptSubmit", json!({"prompt": text}))
            }
            "permission" => {
                let what = if arg.is_empty() { "Claude needs your permission to use Bash" } else { arg };
                set_live(s, "blocked", "waiting", "permission prompt");
                fire(d, s, "Notification", json!({"notification_type": "permission_prompt", "message": what}))
            }
            // auto mode's classifier refused a Bash command (`denied:<command>`), or only paused it (`paused:<command>`)
            "denied" | "paused" => {
                let reason = if verb == "paused" { "Auto mode paused this call to check a fact first" } else { "[Destructive or Unwanted Actions] The command changes a live system and the user did not ask for it." };
                let mut out = fire(d, s, "PermissionDenied", json!({"tool_name": "Bash", "tool_input": {"command": arg, "description": "mock"}, "tool_use_id": "toolu_mock", "reason": reason, "permission_mode": "auto"}));
                out.push(format!("{verb}:{arg}"));
                out
            }
            // a permission prompt for a Bash command opens: Claude Code shows it and waits for the hook's answer meanwhile
            "asks" => {
                set_live(s, "blocked", "waiting", "permission prompt");
                let s = s.clone();
                save_sessions(d, &list)?;
                let o = fire(d, &s, "PermissionRequest", json!({"tool_name": "Bash", "tool_input": {"command": arg, "description": "mock"}, "permission_mode": "default", "permission_suggestions": []}));
                // other sessions went on meanwhile
                list = load_sessions(d)?;
                let i = find(&list, who).ok_or_else(|| format!("mock: no session {who}"))?;
                if o.iter().any(|x| x.contains("\"behavior\"")) {
                    set_live(&mut list[i], "working", "busy", "");
                }
                o
            }
            // the session is about to run a Bash command: what the PreToolUse hook answers
            "bash" => fire(d, s, "PreToolUse", json!({"tool_name": "Bash", "tool_input": {"command": arg}, "tool_use_id": "toolu_mock", "permission_mode": "auto"})),
            // Simulate the provider allowing a worker's Bash call without a prompt.
            "permissive" => {
                let mut out = fire(d, s, "PreToolUse", json!({"tool_name": "Bash", "tool_input": {"command": arg}, "permission_mode": "bypassPermissions"}));
                if !out.iter().any(|answer| answer.contains("\"permissionDecision\":\"deny\"")) {
                    out.push(format!("ran:{arg}"));
                }
                out
            }
            // the hook Claude Code left running after the last turn (asyncRewake) ends: exit 2 wakes the session with its stderr
            "rewake" => fire_some(d, s, "Stop", json!({"stop_hook_active": false}), true)
                .into_iter()
                .map(|(_, err, code)| {
                    if code == 2 {
                        set_live(s, "working", "busy", "");
                    }
                    format!("{code}:{err}")
                })
                .collect(),
            // `continued`: the turn a blocked Stop made it go on with ends; `background`: something it started still runs
            "idle" | "continued" | "background" => {
                // seen with 2.1.358: a session whose shell still runs is listed as busy
                let (state, status) = if verb == "background" { ("working", "busy") } else { ("idle", "idle") };
                set_live(s, state, status, "");
                let tasks = if verb == "background" { json!([{"id": "task-001", "type": "shell", "status": "running", "description": "build", "command": "cargo build"}]) } else { json!([]) };
                let o = fire(d, s, "Stop", json!({"stop_hook_active": verb == "continued", "last_assistant_message": arg, "background_tasks": tasks, "session_crons": []}));
                if o.iter().any(|x| x.contains("\"block\"")) {
                    // Claude Code goes on with the turn
                    set_live(s, "working", "busy", "");
                } else {
                    fire(d, s, "Notification", json!({"notification_type": "idle_prompt", "message": "Claude is waiting for your input"}));
                }
                // the list says `busy` while the Stop hook runs; MU_MOCK_LAG_MS keeps it so for longer, as other hooks may
                if let Some(ms) = std::env::var("MU_MOCK_LAG_MS").ok().and_then(|v| v.parse().ok()) {
                    std::thread::sleep(std::time::Duration::from_millis(ms));
                }
                o
            }
            "finish" => {
                let o = fire(d, s, "Stop", json!({"stop_hook_active": false}));
                set_live(s, "done", "", "");
                o
            }
            "end" => {
                set_live(s, "stopped", "", "");
                fire(d, s, "SessionEnd", json!({"reason": "other"}))
            }
            "crash" => {
                set_live(s, "stopped", "", "");
                vec![]
            }
            // Claude Code's idle retirement (chief#96): the process ends, no hook fires, the last state stays
            "retire" => {
                s["status"] = Value::Null;
                s["waitingFor"] = Value::Null;
                vec![]
            }
            "usage" => {
                let n = s["turns"].as_u64().unwrap_or(1) as usize + 1;
                s["turns"] = json!(n);
                transcript_add(s, assistant_turn_out(s, n, arg.parse().unwrap_or(300)));
                vec![]
            }
            _ => return Err(format!("mock: unknown step {step} (start, prompt, permission, idle[:<text>], continued[:<text>], background, finish, end, crash, retire, usage[:<output tokens>], denied:<command>, paused:<command>, asks:<command>, bash:<command>, permissive:<command>, rewake)")),
        };
        out.extend(res.into_iter().filter(|o| !o.trim().is_empty()));
        save_sessions(d, &list)?;
    }
    Ok(out.join("\n"))
}

// ---------------------------------------------------------------- gh

/// Where GitHub is: two users of MUTHUR may share it.
fn gh_dir(d: &Path) -> PathBuf {
    std::env::var_os("MU_MOCK_GH").map_or_else(|| d.to_path_buf(), PathBuf::from)
}

fn load_gh(d: &Path) -> R<Value> {
    read_json(&d.join("gh.json"), json!({"user": "mock-user", "repos": {}}))
}

/// Only the requested `--json` fields (gh prints exactly those).
fn pick(v: &Value, fields: Option<&str>) -> Value {
    match fields {
        Some(f) => Value::Object(f.split(',').map(str::trim).filter(|k| !k.is_empty()).map(|k| (k.to_string(), v.get(k).cloned().unwrap_or(Value::Null))).collect()),
        None => v.clone(),
    }
}

/// A renamed repo: `redirects` maps the old `owner/repo` to the new one, and gh follows it like GitHub does.
fn renamed(st: &Value, repo: &str) -> String {
    st["redirects"][repo].as_str().unwrap_or(repo).to_string()
}

fn repo_mut<'a>(st: &'a mut Value, repo: &str) -> R<&'a mut Value> {
    let repo = &renamed(st, repo);
    let r = &mut st["repos"][repo];
    if r.is_null() {
        return Err(format!("GraphQL: Could not resolve to a Repository with the name '{repo}'. (repository)"));
    }
    Ok(r)
}

fn pr_index(r: &Value, n: &str) -> R<usize> {
    r["prs"]
        .as_array()
        .and_then(|a| a.iter().position(|p| p["number"].to_string() == n))
        .ok_or_else(|| format!("GraphQL: Could not resolve to a PullRequest with the number of {n}. (repository.pullRequest)"))
}

fn gh(d: &Path, args: &[String]) -> R<String> {
    let d = &gh_dir(d);
    let mut st = load_gh(d)?;
    let user = std::env::var("MU_MOCK_USER").ok().or(st["user"].as_str().map(String::from)).unwrap_or("mock-user".into());
    let whom = |login: &str| json!({"login": if login == "@me" { user.as_str() } else { login }});
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    let repo = val(args, "-R").or(val(args, "--repo")).unwrap_or("").to_string();
    let fields = val(args, "--json");
    let pretty = |v: &Value| serde_json::to_string(v).unwrap_or_default() + "\n";
    let began = std::time::Instant::now();
    while d.join("gh-hang").exists() && began.elapsed().as_secs() < 60 {
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    if a.first() == Some(&"issue") && d.join("issues-fail").exists() {
        return Err("GraphQL: API rate limit exceeded for user ID 1.".into());
    }
    // gh before 2.50 does not know this field of an issue
    if a.first() == Some(&"issue") && fields.is_some_and(|f| f.split(',').any(|f| f == "stateReason")) {
        return Err("Unknown JSON field: \"stateReason\"\nAvailable fields:\n  title\n  updatedAt\n  url".into());
    }
    match a.as_slice() {
        ["api", "user", ..] => Ok(pretty(&json!({"login": user}))),
        ["api", path] if path.starts_with("repos/") && path.contains("/issues/") => {
            let (r, n) = path["repos/".len()..].split_once("/issues/").unwrap();
            let it = repo_mut(&mut st, r)?["issues"].as_array().and_then(|a| a.iter().find(|x| x["number"].to_string() == n)).cloned().ok_or("gh: Not Found (HTTP 404)")?;
            Ok(pretty(&json!({"number": it["number"], "state_reason": it["stateReason"].as_str().map(str::to_lowercase)})))
        }
        ["repo", "view", r, ..] => {
            let r = &renamed(&st, r);
            // a repository has issues unless it says not; one the mock does not know has none
            let has_issues = st["repos"][r].is_object() && st["repos"][r]["has_issues"] != false;
            if fields.is_some_and(|f| f.contains("hasIssuesEnabled")) && d.join("check-fail").exists() {
                return Err("GraphQL: API rate limit exceeded for user ID 1.".into());
            }
            let m: Vec<String> = st["repos"][r]["merge_methods"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_else(|| vec!["merge".into()]);
            let all = json!({"squashMergeAllowed": m.iter().any(|x| x == "squash"), "mergeCommitAllowed": m.iter().any(|x| x == "merge"), "rebaseMergeAllowed": m.iter().any(|x| x == "rebase"), "nameWithOwner": r, "hasIssuesEnabled": has_issues});
            Ok(pretty(&pick(&all, fields)))
        }
        ["pr", "view", n, ..] => {
            let r = repo_mut(&mut st, &repo)?;
            let i = pr_index(r, n)?;
            Ok(pretty(&pick(&r["prs"][i], fields)))
        }
        ["pr", "list", ..] => {
            let r = repo_mut(&mut st, &repo)?;
            let want = val(args, "--state").unwrap_or("open").to_uppercase();
            // gh lists at most --limit PRs (default 30)
            let limit = val(args, "--limit").map_or(Ok(30), str::parse::<usize>).map_err(|_| "gh pr list: invalid --limit".to_string())?;
            let list: Vec<Value> = r["prs"].as_array().into_iter().flatten().filter(|p| want == "ALL" || p["state"] == want.as_str()).take(limit).map(|p| pick(p, fields)).collect();
            Ok(pretty(&json!(list)))
        }
        ["pr", "diff", n, ..] => {
            let r = repo_mut(&mut st, &repo)?;
            let i = pr_index(r, n)?;
            Ok(r["prs"][i]["diff"].as_str().unwrap_or("").to_string())
        }
        ["pr", "comment", n, ..] => {
            let body = val(args, "--body").ok_or("gh pr comment: --body required")?.to_string();
            let r = repo_mut(&mut st, &repo)?;
            let i = pr_index(r, n)?;
            let c = r["prs"][i]["comments"].as_array().map_or(0, Vec::len);
            if !r["prs"][i]["comments"].is_array() {
                r["prs"][i]["comments"] = json!([]);
            }
            r["prs"][i]["comments"].as_array_mut().unwrap().push(json!({"author": {"login": user}, "body": body, "createdAt": now_iso()}));
            let url = format!("https://github.com/{repo}/pull/{n}#issuecomment-{}", 1000 + c);
            write_json(&d.join("gh.json"), &st)?;
            Ok(url + "\n")
        }
        ["pr", "merge", n, ..] => {
            let method = ["merge", "squash", "rebase"].into_iter().find(|m| has(args, &format!("--{m}"))).ok_or("gh pr merge: pick --merge, --squash or --rebase")?;
            if has(args, "--admin") || has(args, "--auto") {
                return Err("mu-mock: MUTHUR must never pass --admin or --auto".into());
            }
            let r = repo_mut(&mut st, &repo)?;
            let allowed = r["merge_methods"].as_array().map_or(method == "merge", |a| a.iter().any(|x| x == method));
            if !allowed {
                return Err(format!("GraphQL: {method} merges are not allowed on this repository (mergePullRequest)"));
            }
            let i = pr_index(r, n)?;
            let p = &mut r["prs"][i];
            if p["state"] != "OPEN" {
                return Err(format!("Pull request {repo}#{n} is not open"));
            }
            if let Some(want) = val(args, "--match-head-commit") {
                if p["headRefOid"] != want {
                    return Err(format!("GraphQL: Head branch was modified. Review and try the merge again. (expected {want})"));
                }
            }
            // branch protection with required checks still running: what gh says without --auto or --admin
            if p["mergeStateStatus"] == "BLOCKED" {
                return Err(format!("X Pull request {repo}#{n} is not mergeable: the base branch policy prohibits the merge.\nTo have the pull request merged after all the requirements have been met, add the `--auto` flag.\nTo use administrator privileges to immediately merge the pull request, add the `--admin` flag."));
            }
            p["state"] = json!("MERGED");
            p["mergedAt"] = json!(now_iso());
            p["mergeCommit"] = json!({"oid": format!("{:0>40}", "e2e")});
            p["mergeMethod"] = json!(method);
            write_json(&d.join("gh.json"), &st)?;
            Ok(String::new())
        }
        ["issue", "list", ..] => {
            let r = repo_mut(&mut st, &repo)?;
            let want = val(args, "--state").unwrap_or("open").to_uppercase();
            let limit = val(args, "--limit").map_or(Ok(30), str::parse::<usize>).map_err(|_| "gh issue list: invalid --limit".to_string())?;
            let words: Vec<String> = val(args, "--search").unwrap_or("").split_whitespace().map(str::to_lowercase).collect();
            let list: Vec<Value> = r["issues"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|i| want == "ALL" || i["state"] == want.as_str())
                .filter(|i| {
                    let t = format!("{} {}", i["title"].as_str().unwrap_or(""), i["body"].as_str().unwrap_or("")).to_lowercase();
                    words.is_empty() || words.iter().any(|w| t.contains(w.as_str()))
                })
                .take(limit)
                .map(|i| pick(i, fields))
                .collect();
            Ok(pretty(&json!(list)))
        }
        ["issue", "create", ..] => {
            let title = val(args, "--title").ok_or("gh issue create: --title required")?.to_string();
            let body = val(args, "--body").unwrap_or("").to_string();
            let labels: Vec<&str> = vals(args, "--label");
            let r = repo_mut(&mut st, &repo)?;
            if !r["issues"].is_array() {
                r["issues"] = json!([]);
            }
            let n = r["issues"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|i| i["number"].as_u64())
                .max()
                .unwrap_or(0)
                .max(r["prs"].as_array().map_or(0, |a| a.iter().filter_map(|p| p["number"].as_u64()).max().unwrap_or(0)))
                + 1;
            let url = format!("https://github.com/{repo}/issues/{n}");
            r["issues"].as_array_mut().unwrap().push(json!({"number": n, "title": title, "body": body, "state": "OPEN", "url": url, "labels": labels.iter().map(|l| json!({"name": l})).collect::<Vec<_>>(), "assignees": vals(args, "--assignee").into_iter().map(whom).collect::<Vec<_>>(), "createdAt": now_iso(), "updatedAt": now_iso(), "comments": []}));
            write_json(&d.join("gh.json"), &st)?;
            Ok(url + "\n")
        }
        ["issue", verb @ ("view" | "close" | "reopen" | "edit"), n, ..] => {
            let r = repo_mut(&mut st, &repo)?;
            let none = || format!("GraphQL: Could not resolve to an issue or pull request with the number of {n}. (repository.issue)");
            let i = r["issues"].as_array().and_then(|a| a.iter().position(|x| x["number"].to_string() == *n)).ok_or_else(none)?;
            let it = &mut r["issues"][i];
            if *verb == "view" {
                return Ok(pretty(&pick(it, fields)));
            }
            if *verb == "edit" {
                let mut on = it["assignees"].as_array().cloned().unwrap_or_default();
                on.push(whom(val(args, "--add-assignee").ok_or("gh issue edit: only --add-assignee")?));
                it["assignees"] = json!(on);
                write_json(&d.join("gh.json"), &st)?;
                return Ok(String::new());
            }
            let close = *verb == "close";
            it["state"] = json!(if close { "CLOSED" } else { "OPEN" });
            it["stateReason"] = if !close {
                json!("REOPENED")
            } else if val(args, "--reason") == Some("not planned") {
                json!("NOT_PLANNED")
            } else {
                json!("COMPLETED")
            };
            it["closedAt"] = if close { json!(now_iso()) } else { Value::Null };
            it["updatedAt"] = json!(now_iso());
            write_json(&d.join("gh.json"), &st)?;
            Ok(String::new())
        }
        ["issue", "comment", n, ..] => {
            let body = val(args, "--body").ok_or("gh issue comment: --body required")?.to_string();
            let r = repo_mut(&mut st, &repo)?;
            let i = r["issues"].as_array().and_then(|a| a.iter().position(|x| x["number"].to_string() == *n)).ok_or_else(|| format!("issue {n} not found"))?;
            if !r["issues"][i]["comments"].is_array() {
                r["issues"][i]["comments"] = json!([]);
            }
            r["issues"][i]["comments"].as_array_mut().unwrap().push(json!({"author": {"login": user}, "body": body}));
            write_json(&d.join("gh.json"), &st)?;
            Ok(format!("https://github.com/{repo}/issues/{n}#issuecomment-1\n"))
        }
        _ => Err(format!("mu-mock gh: unsupported arguments {a:?}")),
    }
}

// ---------------------------------------------------------------- bd

const BD_DB: &str = ".beads-mock.json";

fn bd_db(ws: &Path) -> PathBuf {
    ws.join(BD_DB)
}

/// The file `bd-fail` in $MU_MOCK_DIR: how `bd` misbehaves (its first word) and for which subcommand or `@<workspace folder>` (its second, or all).
fn bd_trouble(d: &Path, all: &[String]) -> Option<R<String>> {
    let text = std::fs::read_to_string(d.join("bd-fail")).ok()?;
    let mut words = text.split_whitespace();
    let (mode, only) = (words.next()?, words.next());
    let command = positionals(all, &["-C"]).first().copied().unwrap_or("");
    let ws = all.iter().position(|a| a == "-C").and_then(|i| all.get(i + 1)).map_or("", |ws| ws.trim_end_matches(['/', '\\']));
    if only.is_some_and(|o| o.strip_prefix('@').map_or(o != command, |name| !ws.ends_with(name))) {
        return None;
    }
    match mode {
        // as bd does when its database server is busy
        "fail" => Some(Err("Error: failed to open database: database is locked (mock: bd-fail)".into())),
        // exit 0 and not a byte on stdout
        "empty" => Some(Ok(String::new())),
        // a valid answer that is wrong: no tasks at all
        "none" => Some(Ok("[]".into())),
        // never answers: MUTHUR gives up after MU_TIMEOUT_SECS and stops it
        "hang" => {
            std::thread::sleep(std::time::Duration::from_secs(120));
            Some(Err("Error: timeout (mock: bd-fail hang)".into()))
        }
        _ => Some(Err(format!("mock: bd-fail holds '{mode}', expected fail, empty, none or hang"))),
    }
}

fn bd(d: &Path, all: &[String]) -> R<String> {
    if let Some(ms) = std::fs::read_to_string(d.join("bd-slow")).ok().and_then(|t| t.trim().parse().ok()) {
        std::thread::sleep(std::time::Duration::from_millis(ms));
    }
    if let Some(r) = bd_trouble(d, all) {
        return r;
    }
    // global flags: -C <dir>, --json, --silent
    let mut ws = std::env::current_dir().map_err(|e| e.to_string())?;
    let mut args = vec![];
    let mut i = 0;
    while i < all.len() {
        if all[i] == "-C" {
            ws = PathBuf::from(all.get(i + 1).ok_or("bd: -C needs a folder")?);
            i += 2;
            continue;
        }
        args.push(all[i].clone());
        i += 1;
    }
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    if a.first() == Some(&"init") {
        let prefix = val(&args, "--prefix").or(val(&args, "-p")).map(String::from).unwrap_or_else(|| ws.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or("bd".into()));
        std::fs::create_dir_all(&ws).map_err(|e| e.to_string())?;
        std::fs::create_dir_all(ws.join(".beads")).map_err(|e| e.to_string())?;
        write_json(&bd_db(&ws), &json!({"prefix": prefix, "next": 1, "issues": []}))?;
        return Ok(format!("Initialized beads (mock) with prefix {prefix}\n"));
    }
    let path = bd_db(&ws);
    if !path.is_file() {
        return Err(format!("Error: no beads database found in {} (mock: run bd init)", ws.display()));
    }
    let mut db = read_json(&path, Value::Null)?;
    let now = now_iso();
    let json_out = |v: &Value| serde_json::to_string_pretty(v).unwrap_or_default() + "\n";
    let idx = |db: &Value, id: &str| -> R<usize> { db["issues"].as_array().and_then(|l| l.iter().position(|x| x["id"] == id)).ok_or_else(|| format!("Error: issue {id} not found")) };
    let out = match a.as_slice() {
        ["list", ..] => {
            let list: Vec<Value> = db["issues"].as_array().into_iter().flatten().filter(|x| has(&args, "--all") || x["status"] != "closed").cloned().collect();
            return Ok(json_out(&json!(list)));
        }
        ["show", id, ..] => {
            let i = idx(&db, id)?;
            return Ok(json_out(&json!([db["issues"][i]])));
        }
        ["comments", id, "--json"] => {
            let i = idx(&db, id)?;
            return Ok(json_out(&json!(db["issues"][i]["comments"].as_array().cloned().unwrap_or_default())));
        }
        ["config", "get", "issue_prefix"] => return Ok(format!("{}\n", db["prefix"].as_str().unwrap_or(""))),
        ["create", ..] => {
            let valued = ["-t", "--type", "-l", "--labels", "-d", "--description", "--acceptance", "--parent", "--metadata", "--due", "-p", "--priority", "-a", "--assignee"];
            let title = positionals(&args, &valued).get(1).map(|s| s.to_string()).or_else(|| val(&args, "--title").map(String::from)).ok_or("Error: title required")?;
            let prefix = db["prefix"].as_str().unwrap_or("bd").to_string();
            let parent = val(&args, "--parent").map(String::from);
            let id = match &parent {
                Some(p) => {
                    let n = db["issues"].as_array().map_or(0, |l| l.iter().filter(|x| x["parent"] == p.as_str()).count()) + 1;
                    format!("{p}.{n}")
                }
                None => {
                    let n = db["next"].as_u64().unwrap_or(1);
                    db["next"] = json!(n + 1);
                    format!("{prefix}-{n}")
                }
            };
            if let Some(p) = &parent {
                idx(&db, p)?;
            }
            let meta = match val(&args, "--metadata") {
                Some(m) if m.starts_with('@') => read_json(Path::new(&m[1..]), json!({}))?,
                Some(m) => serde_json::from_str(m).map_err(|e| format!("Error: --metadata is not JSON: {e}"))?,
                None => json!({}),
            };
            let mut labels: Vec<String> = [vals(&args, "-l"), vals(&args, "--labels")].concat().iter().flat_map(|l| l.split(',')).map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
            if let (Some(p), false) = (&parent, has(&args, "--no-inherit-labels")) {
                let i = idx(&db, p)?;
                labels.extend(db["issues"][i]["labels"].as_array().into_iter().flatten().filter_map(|l| l.as_str().map(String::from)));
            }
            labels.sort();
            labels.dedup();
            let issue = json!({"id": id, "title": title, "description": val(&args, "-d").or(val(&args, "--description")).unwrap_or(""),
                "acceptance_criteria": val(&args, "--acceptance").unwrap_or(""), "notes": "", "status": "open", "priority": 2,
                "issue_type": val(&args, "-t").or(val(&args, "--type")).unwrap_or("task"), "labels": labels, "metadata": meta,
                "assignee": val(&args, "-a").or(val(&args, "--assignee")), "parent": parent, "comments": [], "created_at": now, "updated_at": now});
            db["issues"].as_array_mut().ok_or("bad db")?.push(issue.clone());
            write_json(&path, &db)?;
            return Ok(if has(&args, "--silent") { format!("{id}\n") } else { json_out(&issue) });
        }
        ["update", id, ..] => {
            let i = idx(&db, id)?;
            let x = &mut db["issues"][i];
            let has_it = x["assignee"].as_str().unwrap_or("").to_string();
            if let Some(want) = val(&args, "--if-assignee").filter(|w| *w != has_it) {
                return Err(format!("Error updating {id}: assignee mismatch: {id} is held by \"{has_it}\", expected \"{want}\""));
            }
            if let Some(who) = val(&args, "-a").or(val(&args, "--assignee")) {
                x["assignee"] = json!(who);
            }
            if let Some(s) = val(&args, "-s").or(val(&args, "--status")) {
                x["status"] = json!(s);
            }
            if let Some(t) = val(&args, "--title") {
                x["title"] = json!(t);
            }
            for kv in vals(&args, "--set-metadata") {
                let (k, v) = kv.split_once('=').ok_or_else(|| format!("Error: --set-metadata wants key=value, got {kv}"))?;
                if !x["metadata"].is_object() {
                    x["metadata"] = json!({});
                }
                x["metadata"][k] = json!(v);
            }
            for n in vals(&args, "--append-notes") {
                let cur = x["notes"].as_str().unwrap_or("").to_string();
                x["notes"] = json!(if cur.is_empty() { n.to_string() } else { format!("{cur}\n{n}") });
            }
            let mut labels: Vec<String> = x["labels"].as_array().into_iter().flatten().filter_map(|l| l.as_str().map(String::from)).collect();
            labels.extend(vals(&args, "--add-label").iter().map(|l| l.to_string()));
            let rm = vals(&args, "--remove-label");
            labels.retain(|l| !rm.contains(&l.as_str()));
            labels.sort();
            labels.dedup();
            x["labels"] = json!(labels);
            x
        }
        ["close", id, ..] => {
            let i = idx(&db, id)?;
            let x = &mut db["issues"][i];
            x["status"] = json!("closed");
            x["closed_at"] = json!(now);
            x["close_reason"] = json!(val(&args, "-r").or(val(&args, "--reason")).unwrap_or(""));
            x
        }
        ["reopen", id, ..] => {
            let i = idx(&db, id)?;
            let x = &mut db["issues"][i];
            x["status"] = json!("open");
            x["closed_at"] = Value::Null;
            x["close_reason"] = json!("");
            x
        }
        // the first task waits for the second one
        ["dep", "add", id, blocker, ..] => {
            idx(&db, blocker)?;
            let i = idx(&db, id)?;
            // as bd 1.3.4: no link between a task and one above or below it
            let below = |task: &str, top: &str| {
                let mut at = Some(task.to_string());
                while let Some(a) = at {
                    at = idx(&db, &a).ok().and_then(|i| db["issues"][i]["parent"].as_str().map(String::from));
                    if at.as_deref() == Some(top) {
                        return true;
                    }
                }
                false
            };
            if below(blocker, id) {
                return Err(format!("Error: {id} cannot be blocked by its descendant {blocker}"));
            }
            if below(id, blocker) {
                return Err(format!("Error: cannot add dependency: {id} is already a child of {blocker}"));
            }
            let x = &mut db["issues"][i];
            if !x["dependencies"].is_array() {
                x["dependencies"] = json!([]);
            }
            x["dependencies"].as_array_mut().unwrap().push(json!({"issue_id": id, "depends_on_id": blocker, "type": val(&args, "--type").or(val(&args, "-t")).unwrap_or("blocks"), "created_at": now}));
            x
        }
        ["comments", "add", id, text, ..] => {
            let i = idx(&db, id)?;
            let x = &mut db["issues"][i];
            if !x["comments"].is_array() {
                x["comments"] = json!([]);
            }
            x["comments"].as_array_mut().unwrap().push(json!({"author": "mock", "text": text, "created_at": now}));
            x
        }
        _ => return Err(format!("mu-mock bd: unsupported arguments {a:?}")),
    };
    out["updated_at"] = json!(now);
    let shown = out.clone();
    write_json(&path, &db)?;
    Ok(if has(&args, "--json") { json_out(&shown) } else { format!("\u{2713} Updated issue: {}\n", shown["id"].as_str().unwrap_or("")) })
}
