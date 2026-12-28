//! Claude Code's hooks and settings: the settings files that wire `mu hook` in, the payloads they send, and the
//! answers Claude Code understands.
use mu_core::agent_cli::{Answer, Event, HookInput, HookSpec, Refusal, Reply, Settings, StatusLine, ToolCall};
use mu_core::status::write_atomic;
use serde_json::{json, Value};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// How much of the transcript tail is read to find the last assistant usage.
const TAIL_BYTES: u64 = 256 * 1024;

/// Context tokens of the last assistant message in a Claude transcript (jsonl): input + cache read + cache creation.
/// Reads only the file tail; None when no assistant usage is found there.
pub fn transcript_context(path: &Path) -> Option<u64> {
    let mut f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let start = len.saturating_sub(TAIL_BYTES);
    f.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = vec![];
    f.read_to_end(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf);
    let mut lines = text.lines();
    if start > 0 {
        lines.next(); // first line is probably cut in the middle
    }
    let lines: Vec<&str> = lines.collect();
    lines.iter().rev().find_map(|l| {
        let v: Value = serde_json::from_str(l).ok()?;
        if v["type"] != "assistant" || v["isSidechain"].as_bool().unwrap_or(false) {
            return None;
        }
        let u = &v["message"]["usage"];
        let n: u64 = ["input_tokens", "cache_read_input_tokens", "cache_creation_input_tokens"].iter().map(|k| u[*k].as_u64().unwrap_or(0)).sum();
        (n > 0).then_some(n)
    })
}

pub fn answer(a: &Answer) -> String {
    let decide = |decision: &str, reason: &str| json!({"hookSpecificOutput": {"hookEventName": "PreToolUse", "permissionDecision": decision, "permissionDecisionReason": reason}}).to_string();
    // never `updatedPermissions`: the user's answer is for this one call
    let prompt = |decision: Value| json!({"hookSpecificOutput": {"hookEventName": "PermissionRequest", "decision": decision}}).to_string();
    match a {
        Answer::AllowPrompt => prompt(json!({"behavior": "allow"})),
        Answer::DenyPrompt(reason) => prompt(json!({"behavior": "deny", "message": reason})),
        Answer::Deny(reason) => decide("deny", reason),
        Answer::Allow(reason) => decide("allow", reason),
        Answer::KeepWorking(reason) => json!({"decision": "block", "reason": reason}).to_string(),
        // not on stdout: `reply`
        Answer::Wake(_) => String::new(),
    }
}

/// A hook that runs with `asyncRewake` wakes the session by exit code 2; Claude Code shows the model its stderr as a system
/// reminder (stored as a notification, not as a prompt of the user).
pub fn reply(a: &Answer) -> Reply {
    match a {
        Answer::Wake(text) => Reply { stdout: String::new(), stderr: text.clone(), code: 2 },
        a => Reply { stdout: answer(a), stderr: String::new(), code: 0 },
    }
}

/// How long the hook after a turn may wait (`asyncRewake` hooks keep their timeout).
const AFTER_TURN_SECS: u64 = mu_core::permit::WAIT_SECS + 60;
/// The same for MUTHUR's own session, whose hook waits for the user's answers.
const WATCH_SECS: u64 = mu_core::watch::WATCH_SECS + 3600;
/// How long the hook of a permission prompt may run: longer than it waits by itself.
const PROMPT_SECS: u64 = mu_core::permit::PROMPT_SECS + 3600;
/// How long the guard may take: longer than `mu` itself waits before it denies.
const GUARD_SECS: u64 = mu_core::cmd::client::HOOK_SECS + 10;
/// Prompts that are more than a yes or no: the worker's terminal shows what there is to choose.
const OWN_PROMPTS: [&str; 2] = ["AskUserQuestion", "ExitPlanMode"];
/// The reason of a call auto mode only held back to look something up: not a refusal (it decides afterwards).
const PAUSED: [&str; 2] = ["Auto mode paused", "Auto mode did not run this call because it comes after"];

fn call_of(input: &Value, reason: &str) -> Refusal {
    let (tool, ti) = (input["tool_name"].as_str().unwrap_or(""), &input["tool_input"]);
    let text = ti["command"].as_str().map(String::from).unwrap_or_else(|| serde_json::to_string_pretty(ti).unwrap_or_default());
    Refusal { tool: tool.into(), call: tool_call(tool, ti), text, reason: reason.into(), cwd: input["cwd"].as_str().unwrap_or("").into() }
}

/// PermissionRequest: a permission prompt opens in the session.
fn prompt(input: &Value) -> Event {
    let tool = input["tool_name"].as_str().unwrap_or("");
    if tool.is_empty() || OWN_PROMPTS.contains(&tool) {
        return Event::Other;
    }
    Event::Asks(call_of(input, input["tool_input"]["description"].as_str().unwrap_or("").trim()))
}

/// PermissionDenied: auto mode's classifier refused a tool call.
fn refusal(input: &Value) -> Event {
    let reason = input["reason"].as_str().unwrap_or("").trim();
    let tool = input["tool_name"].as_str().unwrap_or("");
    if tool.is_empty() || PAUSED.iter().any(|p| reason.starts_with(p)) {
        return Event::Other;
    }
    Event::Refused(call_of(input, reason))
}

pub fn read_event(name: &str, input: &Value) -> HookInput {
    let s = |k: &str| input[k].as_str().unwrap_or("").to_string();
    let event = match name {
        "session-start" => Event::SessionStarted,
        "prompt" => Event::TurnStarted,
        "pretool" => Event::Tool(tool_call(input["tool_name"].as_str().unwrap_or(""), &input["tool_input"])),
        "ran" => Event::Ran(tool_call(input["tool_name"].as_str().unwrap_or(""), &input["tool_input"])),
        "stop" => Event::TurnEnded { background: input["background_tasks"].as_array().is_some_and(|a| !a.is_empty()) },
        "notification" => match input["notification_type"].as_str().unwrap_or("") {
            "permission_prompt" => Event::NeedsPermission(input["message"].as_str().filter(|m| !m.is_empty()).unwrap_or("permission prompt").into()),
            "idle_prompt" => Event::Idle,
            _ => Event::Other,
        },
        "session-end" => Event::SessionEnded,
        "denied" => refusal(input),
        "permission" => prompt(input),
        "after-turn" => Event::AfterTurn,
        _ => Event::Other,
    };
    HookInput { session_id: s("session_id"), log: s("transcript_path"), event }
}

pub fn tool_call(tool: &str, input: &Value) -> ToolCall {
    let command = || input["command"].as_str().map(String::from);
    match tool {
        "Edit" | "Write" | "MultiEdit" | "NotebookEdit" => ToolCall::Write(input["file_path"].as_str().or(input["notebook_path"].as_str()).unwrap_or("").into()),
        t if t.starts_with("mcp__") => ToolCall::Connector,
        "Agent" | "Task" => ToolCall::Subagent { small: input["model"].as_str().is_some_and(|m| m.to_ascii_lowercase().contains("haiku")) },
        "Bash" => ToolCall::Shell(command()),
        // Monitor runs a shell command too
        "Monitor" => ToolCall::Watch(command()),
        "PowerShell" => ToolCall::PowerShell(command()),
        "Read" => ToolCall::ReadFile(input["file_path"].as_str().unwrap_or("").into()),
        // Grep prints lines only in its `content` mode; its default names the files
        "Grep" => ToolCall::Search { path: input["path"].as_str().unwrap_or("").into(), content: input["output_mode"] == "content" },
        "Glob" => ToolCall::ListFiles,
        _ if !input["command"].is_null() => ToolCall::OtherShell(command()),
        _ => ToolCall::Other(input_paths(input)),
    }
}

/// The output of a command that runs in the background: `<temp>/claude/.../tasks/<id>.output`.
pub fn is_task_output(p: &Path, temp: &Path) -> bool {
    let s = p.to_string_lossy().replace('\\', "/").to_ascii_lowercase();
    mu_core::paths::is_within(p, temp) && s.contains("/claude/") && s.contains("/tasks/") && s.ends_with(".output")
}

/// The JSON of the status line (https://code.claude.com/docs/en/statusline): the context of the last answer (input, cache creation
/// and cache read), the window, and the limits of the plan. A user without a plan has none; none is per model.
pub fn read_status(v: &Value) -> StatusLine {
    use mu_core::limits::{Plan, Used};
    let c = &v["context_window"];
    let u = &c["current_usage"];
    let tokens = u.is_object().then(|| ["input_tokens", "cache_creation_input_tokens", "cache_read_input_tokens"].iter().map(|k| u[*k].as_u64().unwrap_or(0)).sum());
    let limits = &v["rate_limits"];
    let used = |k: &str| Some(Used { percent: limits[k]["used_percentage"].as_f64()?, resets_at: limits[k]["resets_at"].as_i64()? });
    let plan = limits.is_object().then(|| Plan { session: used("five_hour"), week: used("seven_day") });
    StatusLine { tokens, window: c["context_window_size"].as_u64().filter(|w| *w > 0), plan }
}

/// Path-like inputs of a tool call.
fn input_paths(input: &Value) -> Vec<String> {
    ["file_path", "path", "notebook_path", "cwd"].iter().filter_map(|k| input[*k].as_str()).filter(|s| !s.is_empty()).map(String::from).collect()
}

/// Claude settings for a session: state hooks and the PreToolUse hook (the guard of MUTHUR; for a worker it only passes on what the user allowed), no worktree isolation, cross-session messages accepted, no auto memory; MUTHUR also gets the statusline.
fn settings_json(spec: &HookSpec, mu: bool) -> Value {
    let (exe, args) = (spec.exe, spec.hook_args);
    let cmd = |ev: &str| json!([{"hooks": [{"type": "command", "command": format!("\"{exe}\" hook {ev}{args}")}]}]);
    let mut v = json!({"hooks": {"SessionStart": cmd("session-start"), "UserPromptSubmit": cmd("prompt"), "Stop": cmd("stop"),
        "Notification": cmd("notification"), "SessionEnd": cmd("session-end")},
        "worktree": {"bgIsolation": "none"}, "crossSessionInbound": "accept",
        // what MUTHUR learns lives in Beads and the learnings log, never in per-folder session memory
        "autoMemoryEnabled": false});
    // after each turn a background hook waits for what the session has to hear and then wakes it (asyncRewake: exit 2, see
    // `reply`). MUTHUR: the user's answers and work that stands still, from the start of the session. A worker: their
    // "Allow once" for a call that auto mode refused
    let wait = json!({"hooks": [{"type": "command", "command": format!("\"{exe}\" hook after-turn{}{args}", if mu { " --mu" } else { "" }), "asyncRewake": true, "timeout": if mu { WATCH_SECS } else { AFTER_TURN_SECS }}]});
    for ev in if mu { &["SessionStart", "Stop"][..] } else { &["Stop"] } {
        v["hooks"][*ev].as_array_mut().expect("set above").push(wait.clone());
    }
    // MUTHUR's own deterministic commands never need a permission prompt (they are the coordination path);
    // everything else keeps Claude Code's normal permission rules
    // workers get the task system and the few commands of mu.exe that are theirs
    let mut allow: Vec<String> = spec.agent_commands.iter().map(|c| format!("Bash({c}:*)")).collect();
    // MUTHUR's guard knows it guards a MUTHUR (--mu): a session with MUTHUR's settings that is not the registered MUTHUR is denied (chief#66)
    let pretool = if mu { format!("\"{exe}\" hook pretool --mu{args}") } else { format!("\"{exe}\" hook pretool{args}") };
    let mut pretool = json!({"type": "command", "command": pretool});
    if mu {
        // a guard that is missing, crashes or runs out of time denies too (Claude Code 2.1.295 and later; before, such a call went through)
        pretool["onFailure"] = json!("block");
        pretool["timeout"] = json!(GUARD_SECS);
    }
    v["hooks"]["PreToolUse"] = json!([{"matcher": if mu { "*" } else { "Bash|PowerShell" }, "hooks": [pretool]}]);
    if !mu {
        // a permission prompt goes to the user's list too: the hook waits for their answer, the terminal shows it as ever
        v["hooks"]["PermissionRequest"] = json!([{"hooks": [{"type": "command", "command": format!("\"{exe}\" hook permission{args}"), "timeout": PROMPT_SECS}]}]);
        // a call auto mode refused goes to the user's list
        v["hooks"]["PermissionDenied"] = cmd("denied");
    }
    if mu {
        // what a command may have changed is read once it is over; the session does not wait for this hook
        for ev in ["PostToolUse", "PostToolUseFailure"] {
            v["hooks"][ev] = json!([{"matcher": "Bash|PowerShell", "hooks": [{"type": "command", "command": format!("\"{exe}\" hook ran{args}"), "async": true}]}]);
        }
        allow.extend([format!("Bash({exe}:*)"), format!("Bash(\"{exe}\":*)")]);
        v["statusLine"] = json!({"type": "command", "command": format!("\"{exe}\" statusline")});
        // MUTHUR reads the code hosts and may merge unassigned approvals; assigned merges are reserved for the worker.
        allow.extend(["", "./"].map(|here| format!("Bash({here}skills/mu/{}:*)", mu_core::cmd::platform::MU)));
        allow.extend(spec.coordinator_commands.iter().map(|c| format!("Bash({c}:*)")));
    }
    v["permissions"] = json!({"allow": allow});
    v
}

/// Prefix Claude Code shows for skills synced from claude.ai (`~/.claude/skills/synced/<id>/manifest.json`).
const SYNCED_PREFIX: &str = "anthropic-skills:";
/// A built-in skill that `disableBundledSkills` leaves in the listing (Claude Code 2.1.351).
const BUILTIN_LEFTOVERS: [&str; 1] = ["plugin-authoring"];

/// Claude Code's user folder: env CLAUDE_CONFIG_DIR, else `~/.claude`.
fn claude_config_dir() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|d| !d.is_empty()) {
        return Some(d.into());
    }
    std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).filter(|h| !h.is_empty()).map(|h| PathBuf::from(h).join(".claude"))
}

/// `name:` from a SKILL.md front matter.
fn front_matter_name(text: &str) -> Option<String> {
    let body = text.trim_start_matches('\u{feff}').strip_prefix("---")?;
    let fm = &body[..body.find("\n---")?];
    fm.lines().find_map(|l| l.strip_prefix("name:")).map(|n| n.trim().trim_matches(['"', '\'']).to_string()).filter(|n| !n.is_empty())
}

/// Names of the user-level skills in `<claude dir>/skills`: each `<name>/SKILL.md` (folder name and front-matter name),
/// and the skills synced from claude.ai (`synced/*/manifest.json`), listed as `anthropic-skills:<name>`.
fn user_skills(claude_dir: &Path) -> Vec<String> {
    let mut out = vec![];
    let dir = claude_dir.join("skills");
    for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
        let p = e.path();
        let name = e.file_name().to_string_lossy().into_owned();
        if name == "synced" {
            for s in std::fs::read_dir(&p).into_iter().flatten().flatten() {
                let m: Value = std::fs::read_to_string(s.path().join("manifest.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
                for sk in m["skills"].as_array().into_iter().flatten() {
                    out.extend(sk["name"].as_str().or(sk["skillId"].as_str()).map(|n| format!("{SYNCED_PREFIX}{n}")));
                }
            }
        } else if let Ok(text) = std::fs::read_to_string(p.join("SKILL.md")) {
            out.extend(front_matter_name(&text).filter(|n| *n != name));
            out.push(name);
        }
    }
    out.sort();
    out.dedup();
    out
}

/// Plugins the user enabled in `<claude dir>/settings.json` (`enabledPlugins` entries set to true).
fn user_plugins(claude_dir: &Path) -> Vec<String> {
    let v: Value = std::fs::read_to_string(claude_dir.join("settings.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
    v["enabledPlugins"].as_object().into_iter().flatten().filter(|(_, on)| on.as_bool() == Some(true)).map(|(k, _)| k.clone()).collect()
}

/// The MUTHUR session cannot use the user's global skills and plugins (they are for project work): hide them from its
/// listing. Claude Code has no wildcard, so each user skill gets `skillOverrides: off`, each user plugin
/// `enabledPlugins: false`, and the built-in skills go with `disableBundledSkills`. MUTHUR's own skills are files it reads
/// by path (skills/<name>/SKILL.md), not Claude Code skills, so they stay. Workers keep everything.
fn hide_global_skills(v: &mut Value, skills: &[String], plugins: &[String]) {
    let mut off = serde_json::Map::new();
    for n in skills.iter().map(String::as_str).chain(BUILTIN_LEFTOVERS) {
        off.insert(n.to_string(), json!("off"));
    }
    v["skillOverrides"] = Value::Object(off);
    v["disableBundledSkills"] = json!(true);
    if !plugins.is_empty() {
        v["enabledPlugins"] = Value::Object(plugins.iter().map(|p| (p.clone(), json!(false))).collect());
    }
}

/// Write worker.json and mu.json.
pub fn write_settings(spec: &HookSpec) -> Result<Settings, String> {
    let claude_dir = claude_config_dir();
    let write = |name: &str, mu: bool| {
        let p = spec.dir.join(name);
        let mut v = settings_json(spec, mu);
        if let Some(d) = claude_dir.as_ref().filter(|_| mu) {
            hide_global_skills(&mut v, &user_skills(d), &user_plugins(d));
        }
        write_atomic(&p, serde_json::to_string_pretty(&v).unwrap_or_default().as_bytes()).map(|()| p)
    };
    Ok(Settings { worker: write("worker.json", false)?, coordinator: write("mu.json", true)? })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> HookSpec<'static> {
        HookSpec {
            dir: Path::new("."),
            exe: "C:/x/mu.exe",
            hook_args: "",
            agent_commands: vec!["bd".into()],
            coordinator_commands: vec!["gh pr merge", "gh pr checks", "gh issue create", "gh issue comment", "gh pr view"],
        }
    }

    #[test]
    fn settings_shape() {
        let w = settings_json(&spec(), false);
        assert_eq!(w["hooks"]["Stop"][0]["hooks"][0]["command"], "\"C:/x/mu.exe\" hook stop");
        assert_eq!(w["worktree"]["bgIsolation"], "none");
        assert_eq!(w["crossSessionInbound"], "accept");
        assert_eq!(w["autoMemoryEnabled"], false);
        assert!(w.get("statusLine").is_none());
        assert_eq!(w["permissions"]["allow"], json!(["Bash(bd:*)"]), "workers never get mu.exe");
        assert_eq!(w["hooks"]["PreToolUse"][0]["matcher"], "Bash|PowerShell");
        assert_eq!(w["hooks"]["PermissionRequest"][0]["hooks"][0], json!({"type": "command", "command": "\"C:/x/mu.exe\" hook permission", "timeout": 86400}));
        assert_eq!(w["hooks"]["PermissionDenied"][0]["hooks"][0]["command"], "\"C:/x/mu.exe\" hook denied");
        assert_eq!(w["hooks"]["Stop"][1]["hooks"][0], json!({"type": "command", "command": "\"C:/x/mu.exe\" hook after-turn", "asyncRewake": true, "timeout": 3360}));
        assert!(w["hooks"].get("PostToolUse").is_none(), "no message is read");
        let c = settings_json(&spec(), true);
        assert!(c["hooks"].get("PermissionRequest").is_none() && c["hooks"].get("PermissionDenied").is_none());
        for ev in ["PostToolUse", "PostToolUseFailure"] {
            assert_eq!(c["hooks"][ev], json!([{"matcher": "Bash|PowerShell", "hooks": [{"type": "command", "command": "\"C:/x/mu.exe\" hook ran", "async": true}]}]));
        }
        for ev in ["SessionStart", "Stop"] {
            assert_eq!(c["hooks"][ev][1]["hooks"][0], json!({"type": "command", "command": "\"C:/x/mu.exe\" hook after-turn --mu", "asyncRewake": true, "timeout": 86400}), "{ev}");
        }
        assert_eq!(w["hooks"]["SessionStart"].as_array().unwrap().len(), 1);
        assert_eq!(c["statusLine"]["command"], "\"C:/x/mu.exe\" statusline");
        assert_eq!(c["hooks"]["PreToolUse"][0]["matcher"], "*");
        // only the guard denies when it fails; a worker's hook must never hold it up
        assert_eq!(c["hooks"]["PreToolUse"][0]["hooks"][0], json!({"type": "command", "command": "\"C:/x/mu.exe\" hook pretool --mu", "onFailure": "block", "timeout": 30}));
        assert_eq!(w["hooks"]["PreToolUse"][0]["hooks"][0], json!({"type": "command", "command": "\"C:/x/mu.exe\" hook pretool"}));
        assert_eq!(c["hooks"]["Stop"][0]["hooks"][0]["command"], "\"C:/x/mu.exe\" hook stop");
        // the MUTHUR session runs gh itself: an approved merge and workflow issues must not stop at a permission prompt or
        // auto mode (the pretool guard narrows them to a recorded approval and MUTHUR's repo)
        let allow: Vec<&str> = c["permissions"]["allow"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
        for rule in ["Bash(gh pr merge:*)", "Bash(gh pr checks:*)", "Bash(gh issue create:*)", "Bash(gh issue comment:*)", "Bash(gh pr view:*)"] {
            assert!(allow.contains(&rule), "{rule}: {allow:?}");
        }
        assert!(!allow.iter().any(|r| r.contains("--admin") || *r == "Bash(gh:*)"), "never a blanket gh rule");
    }

    #[test]
    fn mu_hides_global_skills_and_plugins() {
        let d = std::env::temp_dir().join(format!("mu-claude-dir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        for (sub, text) in [("skills/alpha", "---\nname: alpha\ndescription: x\n---\nbody"), ("skills/short", "---\nname: \"long-name\"\n---\n"), ("skills/no-header", "")] {
            std::fs::create_dir_all(d.join(sub)).unwrap();
            std::fs::write(d.join(sub).join("SKILL.md"), text).unwrap();
        }
        std::fs::create_dir_all(d.join("skills/no-skill-md")).unwrap();
        std::fs::create_dir_all(d.join("skills/synced/org_1")).unwrap();
        std::fs::write(d.join("skills/synced/org_1/manifest.json"), r#"{"skills": [{"skillId": "sheets", "name": "sheets"}, {"skillId": "letters"}]}"#).unwrap();
        std::fs::write(d.join("settings.json"), r#"{"enabledPlugins": {"a@m": true, "b@m": false}}"#).unwrap();
        let skills = user_skills(&d);
        assert_eq!(skills, ["alpha", "anthropic-skills:letters", "anthropic-skills:sheets", "long-name", "no-header", "short"]);
        assert_eq!(user_plugins(&d), ["a@m"]);
        let mut c = settings_json(&spec(), true);
        hide_global_skills(&mut c, &skills, &user_plugins(&d));
        assert_eq!(c["skillOverrides"]["alpha"], "off");
        assert_eq!(c["skillOverrides"]["anthropic-skills:sheets"], "off");
        assert_eq!(c["skillOverrides"]["plugin-authoring"], "off");
        assert_eq!(c["disableBundledSkills"], true);
        assert_eq!(c["enabledPlugins"], json!({"a@m": false}));
        let mut bare = settings_json(&spec(), true);
        hide_global_skills(&mut bare, &[], &[]);
        assert!(bare.get("enabledPlugins").is_none(), "no plugins: the user's enabledPlugins are left alone");
        assert!(user_skills(&d.join("missing")).is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn transcript_tail_reader() {
        let dir = std::env::temp_dir().join(format!("mu-guard-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("t.jsonl");
        let asst = |i: u64, c: u64, r: u64| {
            json!({"type": "assistant", "message": {"usage": {"input_tokens": i, "cache_creation_input_tokens": c, "cache_read_input_tokens": r, "output_tokens": 5}}}).to_string()
        };
        let side = json!({"type": "assistant", "isSidechain": true, "message": {"usage": {"input_tokens": 999999}}}).to_string();
        let user = json!({"type": "user", "message": {"content": "hi"}}).to_string();
        std::fs::write(&p, format!("{}\n{}\n{user}\n{side}\n{{broken\n", asst(1, 1, 1), asst(10, 200, 3000))).unwrap();
        assert_eq!(transcript_context(&p), Some(3210));
        std::fs::write(&p, format!("{user}\n")).unwrap();
        assert_eq!(transcript_context(&p), None);
        assert_eq!(transcript_context(&dir.join("missing.jsonl")), None);
        // only the tail is read: the usage line sits before a big tail of user lines and is not found; a cut first line is skipped
        let big = format!("{}\n{}", asst(5, 5, 5), format!("{user}\n").repeat(10_000));
        std::fs::write(&p, &big).unwrap();
        assert_eq!(transcript_context(&p), None);
        std::fs::write(&p, format!("{big}{}\n", asst(7, 0, 100_000))).unwrap();
        assert_eq!(transcript_context(&p), Some(100_007));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn the_status_line_tells_context_window_and_plan() {
        let v = json!({"context_window": {"context_window_size": 200000, "current_usage": {"input_tokens": 100, "cache_creation_input_tokens": 4000, "cache_read_input_tokens": 41000, "output_tokens": 9}},
            "rate_limits": {"five_hour": {"used_percentage": 21.0, "resets_at": 12}, "seven_day": {"used_percentage": 5}}});
        let s = read_status(&v);
        assert_eq!((s.tokens, s.window), (Some(45100), Some(200_000)));
        let plan = s.plan.unwrap();
        assert_eq!((plan.session.map(|u| (u.percent, u.resets_at)), plan.week), (Some((21.0, 12)), None));
        assert_eq!(read_status(&json!({"context_window": {"current_usage": null, "context_window_size": 0}})), StatusLine::default());
    }

    #[test]
    fn task_output_files() {
        let t = std::env::temp_dir();
        assert!(is_task_output(&t.join("claude/abc/def/tasks/b5e6.output"), &t));
        assert!(!is_task_output(&t.join("claude/abc/def/tasks/b5e6.txt"), &t));
        assert!(!is_task_output(&t.join("other/tasks/b5e6.output"), &t));
        assert!(!is_task_output(Path::new("C:/work/demo_app/claude/tasks/x.output"), &t));
    }

    #[test]
    fn turn_ends() {
        let background = |tasks: Value| matches!(read_event("stop", &json!({"background_tasks": tasks})).event, Event::TurnEnded { background: true });
        assert!(background(json!([{"id": "1", "type": "shell", "status": "running"}])) && !background(json!([])) && !background(Value::Null));
    }

    #[test]
    fn a_refused_call_is_read_and_a_paused_one_is_not() {
        let denied =
            |tool: &str, ti: Value, reason: &str| read_event("denied", &json!({"session_id": "s", "cwd": "C:/ws", "tool_name": tool, "tool_input": ti, "tool_use_id": "t1", "reason": reason})).event;
        let Event::Refused(r) = denied("Bash", json!({"command": "gh workflow run deploy.yml", "description": "Deploy"}), "[Destructive or Unwanted Actions] live run") else { panic!() };
        assert_eq!((r.tool.as_str(), r.text.as_str(), r.cwd.as_str(), &r.call), ("Bash", "gh workflow run deploy.yml", "C:/ws", &ToolCall::Shell(Some("gh workflow run deploy.yml".into()))));
        assert!(r.reason.starts_with("[Destructive"));
        let Event::Refused(r) = denied("mcp__jira__link", json!({"issue": "A-1"}), "no") else { panic!() };
        assert!(r.call == ToolCall::Connector && r.text.contains("\"issue\": \"A-1\""), "{}", r.text);
        assert_eq!(denied("Bash", json!({"command": "ls"}), "Auto mode paused this call to read a file first"), Event::Other);
        assert_eq!(denied("Bash", json!({"command": "ls"}), "Auto mode did not run this call because it comes after a call that is waiting for a lookup."), Event::Other);
        // a permission prompt, except those with more to choose than yes or no
        let asks = |tool: &str| read_event("permission", &json!({"session_id": "s", "cwd": "C:/ws", "tool_name": tool, "tool_input": {"command": "npm i", "description": "Install"}})).event;
        assert!(matches!(asks("Bash"), Event::Asks(r) if (r.text.as_str(), r.reason.as_str(), r.cwd.as_str()) == ("npm i", "Install", "C:/ws")));
        assert_eq!((asks("AskUserQuestion"), asks("ExitPlanMode")), (Event::Other, Event::Other));
        assert_eq!(read_event("after-turn", &json!({"session_id": "s"})).event, Event::AfterTurn);
    }

    #[test]
    fn answers() {
        assert_eq!(reply(&Answer::Wake("run it".into())), Reply { stdout: String::new(), stderr: "run it".into(), code: 2 });
        assert_eq!(reply(&Answer::Deny("no".into())).code, 0);
        let v: Value = serde_json::from_str(&answer(&Answer::Deny("no".into()))).unwrap();
        assert_eq!(v["hookSpecificOutput"], json!({"hookEventName": "PreToolUse", "permissionDecision": "deny", "permissionDecisionReason": "no"}));
        assert_eq!(answer(&Answer::KeepWorking("first".into())), r#"{"decision":"block","reason":"first"}"#);
    }
}
