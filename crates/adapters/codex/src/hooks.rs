//! What a Codex session tells MUTHUR and what MUTHUR answers.
//!
//! A worker has none of Codex's own hooks. The server says over the connection when a turn begins and ends and when a call needs the
//! user (`connection`), and MUTHUR's hooks are called from there with what it said.
//!
//! MUTHUR's session runs in a terminal, so it gets hooks of Codex: in the flags of its command line only (`flags`), so no other session
//! has them. Codex skips a hook that the user has not trusted (`standing`), and one that ran must not say yes before the prompt: it says
//! no there, or nothing, and yes at the prompt (`Event::MayRun`).
use mu_core::agent_cli::{Answer, Event, HookInput, HookSpec, Refusal, Settings, ToolCall};
use mu_core::status::write_atomic;
use serde_json::{json, Value};
use std::path::Path;

/// MUTHUR's own settings of a session: Codex never sees them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Own {
    /// The program of `mu hook`, and what it is called with when a turn begins, when one ends and when a call needs the user.
    pub exe: String,
    pub prompt: Vec<String>,
    pub stop: Vec<String>,
    pub permission: Vec<String>,
    /// Command prefixes that need no permission.
    pub allow: Vec<String>,
}

pub fn own(file: &Path) -> Result<Own, String> {
    let bad = |e: String| format!("cannot read {}: {e}", file.display());
    let v: Value = std::fs::read_to_string(file).map_err(|e| bad(e.to_string())).and_then(|t| serde_json::from_str(&t).map_err(|e| bad(e.to_string())))?;
    let list = |k: &str| v[k].as_array().into_iter().flatten().filter_map(Value::as_str).map(String::from).collect::<Vec<_>>();
    let exe = v["mu"].as_str().ok_or_else(|| bad("it names no program".into()))?;
    let hook = |k: &str| v[k].as_str().unwrap_or("").split_whitespace().map(String::from).collect::<Vec<_>>();
    Ok(Own { exe: exe.into(), prompt: hook("prompt"), stop: hook("stop"), permission: hook("permission"), allow: list("allow") })
}

pub fn write_settings(spec: &HookSpec) -> Result<Settings, String> {
    let file = spec.dir.join("session.json");
    let hook = |event: &str| format!("hook {event}{}", spec.hook_args);
    write_atomic(&file, json!({"mu": spec.exe, "prompt": hook("prompt"), "stop": hook("stop"), "permission": hook("permission"), "allow": spec.agent_commands}).to_string().as_bytes())?;
    // Codex gives the command to the shell of the system
    let own = |event: &str, extra: &str| format!("{}\"{}\" hook {event}{extra}{}", mu_core::platform::CALL, spec.exe, spec.hook_args);
    let all: serde_json::Map<String, Value> = TERMINAL.iter().map(|(theirs, ours, guards)| (theirs.to_string(), json!(own(ours, if *guards { " --mu" } else { "" })))).collect();
    let coordinator = spec.dir.join("coordinator.json");
    write_atomic(&coordinator, Value::Object(all).to_string().as_bytes())?;
    Ok(Settings { worker: file, coordinator })
}

/// The packaged client, using the same spelling as the coordinator's guard.
pub fn packaged_client(workspace: &Path) -> String {
    mu_core::paths::slashes(&workspace.join("bin").join(mu_core::cmd::platform::MU).to_string_lossy())
}

// Start with inspection commands only. Prefix rules accept extra arguments, so
// do not include prefixes shared with commands that launch work or record decisions.
const INSPECTION_COMMANDS: &[&[&str]] = &[&["status"], &["inbox"], &["agent", "list"], &["task", "list"]];

fn inspection_rules(exe: &str) -> String {
    let mut rules = "# MUTHUR: local Codex coordinator inspection commands.\n# Keep the existing guard hooks; other commands retain native permissions.\n".to_string();
    for words in INSPECTION_COMMANDS {
        let pattern: Vec<&str> = std::iter::once(exe).chain(words.iter().copied()).collect();
        rules.push_str(&format!("prefix_rule(pattern = {}, decision = \"allow\")\n", json!(pattern)));
    }
    rules
}

/// Install the coordinator's initial rules in its trusted workspace, not in the
/// user's global configuration or a worker project. Preserve any existing file
/// so the user can narrow the permissions (or empty it to opt out).
pub fn write_coordinator_rules(workspace: &Path) -> Result<(), String> {
    use std::io::Write;
    if !workspace.is_absolute() {
        return Err("MUTHUR's workspace must be absolute to install Codex rules".into());
    }
    let mut dir = workspace.to_path_buf();
    for part in [".codex", "rules"] {
        dir.push(part);
        match std::fs::create_dir(&dir) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(format!("{}: {e}", dir.display())),
        }
        // Never put these permissions into a linked configuration directory.
        if !std::fs::symlink_metadata(&dir).is_ok_and(|m| m.file_type().is_dir() && !m.file_type().is_symlink()) {
            return Err(format!("{} is not an ordinary directory", dir.display()));
        }
    }
    let file = dir.join("muthur.rules");
    let result = std::fs::OpenOptions::new().write(true).create_new(true).open(&file);
    match result {
        Ok(mut output) => {
            if let Err(e) = output.write_all(inspection_rules(&packaged_client(workspace)).as_bytes()) {
                drop(output);
                std::fs::remove_file(&file).ok();
                return Err(format!("{}: {e}", file.display()));
            }
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(format!("{}: {e}", file.display())),
    }
}

/// The hooks of MUTHUR's session: Codex's name, ours, and whether a call may not run without its answer.
const TERMINAL: [(&str, &str, bool); 6] = [
    ("PreToolUse", "pretool", true),
    ("PermissionRequest", "permission", true),
    ("PostToolUse", "ran", false),
    ("SessionStart", "session-start", false),
    ("UserPromptSubmit", "prompt", false),
    ("Stop", "stop", false),
];

/// How long a hook may take: longer than `mu` itself waits for an answer.
const HOOK_SECS: u64 = mu_core::cmd::client::HOOK_SECS + 10;
const GUARD_SECS: u64 = 24 * 3600;

/// The hooks in `file` as what Codex's `-c` takes, and their commands.
pub fn flags(file: &Path) -> Result<(Vec<String>, Vec<String>), String> {
    let bad = |e: String| format!("cannot read {}: {e}", file.display());
    let v: Value = std::fs::read_to_string(file).map_err(|e| bad(e.to_string())).and_then(|t| serde_json::from_str(&t).map_err(|e| bad(e.to_string())))?;
    let (mut set, mut commands) = (vec![], vec![]);
    for (theirs, _, guards) in TERMINAL {
        let command = v[theirs].as_str().ok_or_else(|| bad(format!("it has no {theirs}")))?;
        // `block`: a guard that fails, is late or is gone stops the call. Trouble of MUTHUR's other hooks stops nothing.
        let (secs, block) = if guards { (GUARD_SECS, ",onFailure=\"block\"") } else { (HOOK_SECS, "") };
        set.push(format!("hooks.{theirs}=[{{hooks=[{{type=\"command\",command={},timeout={secs}{block}}}]}}]", text(command)));
        commands.push(command.to_string());
    }
    Ok((set, commands))
}

/// A text in TOML, which Codex reads after `-c`.
pub fn text(s: &str) -> String {
    json!(s).to_string()
}

#[derive(Debug, PartialEq)]
pub enum Standing {
    Trusted,
    /// The user has not trusted them yet, or trusted others in their place (after an update of MUTHUR).
    Untrusted,
}

/// What Codex says about MUTHUR's hooks (`hooks/list`). Err: it will not run them, and why.
pub fn standing(listed: &Value, commands: &[String]) -> Result<Standing, String> {
    let all: Vec<&Value> = listed["data"].as_array().into_iter().flatten().flat_map(|d| d["hooks"].as_array().into_iter().flatten()).collect();
    let mut standing = Standing::Trusted;
    for c in commands {
        let h = all.iter().find(|h| h["command"] == c.as_str() && h["source"] == "sessionFlags").ok_or("it does not list MUTHUR's hooks; a setting may turn hooks off")?;
        if h["enabled"] != true {
            return Err("MUTHUR's hooks are turned off in its settings".into());
        }
        if h["trustStatus"] != "trusted" {
            standing = Standing::Untrusted;
        }
    }
    Ok(standing)
}

/// `{session_id, transcript_path, cwd}`. From Codex's own hooks (`hook_event_name`) with `tool_name` and `tool_input`; from the connection
/// a call is an `item`.
pub fn read_event(name: &str, input: &Value) -> HookInput {
    let s = |k: &str| input[k].as_str().unwrap_or("").to_string();
    let event = match name {
        "session-start" => Event::SessionStarted,
        "prompt" => Event::TurnStarted,
        "stop" => Event::TurnEnded { background: None },
        "pretool" => Event::Tool(tool_call(input)),
        "ran" => Event::Ran(tool_call(input)),
        "permission" if input["item"].is_null() => Event::MayRun(tool_call(input)),
        "permission" => {
            let item = &input["item"];
            let text = |k: &str| item[k].as_str().unwrap_or("").to_string();
            let tool = if item["type"] == "fileChange" { "file change" } else { "shell" };
            Event::Asks(Refusal { tool: tool.into(), call: call(item), text: text("text"), reason: text("reason"), cwd: s("cwd") })
        }
        _ => Event::Other,
    };
    HookInput { session_id: s("session_id"), log: s("transcript_path"), event }
}

/// A call as a hook of Codex gets it. It calls every shell `Bash`, and does not say which one it takes.
fn tool_call(input: &Value) -> ToolCall {
    let (args, cwd) = (&input["tool_input"], input["cwd"].as_str().unwrap_or(""));
    let command = || args["command"].as_str().map(String::from);
    match input["tool_name"].as_str().unwrap_or("") {
        "Bash" => ToolCall::AnyShell { command: command(), cwd: cwd.into() },
        "apply_patch" => ToolCall::Write(one_file(args["command"].as_str().unwrap_or("")).map(|f| Path::new(cwd).join(f).to_string_lossy().into_owned()).unwrap_or_default()),
        t if t.starts_with("mcp__") => ToolCall::Connector,
        _ if !args["command"].is_null() => ToolCall::OtherShell(command()),
        _ => ToolCall::Other,
    }
}

/// The file a patch writes. None: it is not exactly one, or it deletes or moves one.
fn one_file(patch: &str) -> Option<&str> {
    let mut files = patch.lines().filter_map(|l| l.trim().strip_prefix("*** ")).filter(|l| !matches!(l.trim_end(), "Begin Patch" | "End Patch" | "End of File"));
    let first = files.next()?;
    let file = first.strip_prefix("Add File: ").or_else(|| first.strip_prefix("Update File: "))?.trim();
    (files.next().is_none() && !file.is_empty()).then_some(file)
}

/// A call as the server describes it.
fn call(item: &Value) -> ToolCall {
    let line = item["command"].as_str().map(|c| {
        let (shell, inner) = in_shell(c);
        (shell, inner.to_string())
    });
    match (item["type"].as_str(), line) {
        (Some("commandExecution"), Some((Shell::Posix, l))) => ToolCall::Shell(Some(l)),
        (Some("fileChange"), None) => ToolCall::Write(item["changes"][0]["path"].as_str().unwrap_or("").into()),
        (Some("commandExecution"), Some((Shell::Power, l))) => ToolCall::PowerShell(Some(l)),
        (_, l) => ToolCall::OtherShell(l.map(|(_, l)| l)),
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Shell {
    Posix,
    Power,
    /// The line is no `<shell> <flag> <script>` that is certain to be one.
    Unknown,
}

/// Codex shows a command as it starts it: `"C:\..\powershell.exe" -Command 'git status'`. The shell and the script in it, else the
/// whole line. Nothing is left out: a script in quotes is only taken out when it holds no such quote and nothing that escapes one.
pub fn in_shell(line: &str) -> (Shell, &str) {
    let whole = (Shell::Unknown, line);
    let (program, rest) = match line.strip_prefix('"').and_then(|l| l.split_once('"')).or_else(|| line.split_once(' ')) {
        Some((p, r)) => (p, r.trim_start()),
        None => return if line.is_empty() { whole } else { (Shell::Posix, line) },
    };
    let name = program.rsplit(['/', '\\']).next().unwrap_or("").to_lowercase();
    let (shell, flags): (Shell, &[&str]) = match name.strip_suffix(".exe").unwrap_or(&name) {
        "powershell" | "pwsh" => (Shell::Power, &["-NoProfile -Command ", "-Command "]),
        "bash" | "zsh" | "sh" => (Shell::Posix, &["-lc ", "-c "]),
        "cmd" => return whole,
        // no shell around it
        _ => return (Shell::Posix, line),
    };
    let Some(script) = flags.iter().find_map(|f| rest.strip_prefix(f)) else { return whole };
    let quote = script.chars().next().filter(|c| "'\"".contains(*c));
    match quote {
        Some(q) => match script[1..].strip_suffix(q) {
            Some(s) if !s.contains(q) && !(q == '"' && s.contains(['\\', '`', '$'])) => (shell, s),
            _ => whole,
        },
        // one word
        None if !script.is_empty() && !script.contains(char::is_whitespace) => (shell, script),
        None => whole,
    }
}

/// Does `command` do nothing but run one of the programs in `allow`? Read strictly, and the same in PowerShell and in a POSIX shell:
/// whatever could be a second command, a redirection or a value the shell fills in goes to the user. The rule that Codex
/// proposes with a request is no help: for `bd list; git push` it names `bd list`.
pub fn needs_nobody(command: &str, allow: &[String]) -> bool {
    let (shell, line) = in_shell(command);
    if shell == Shell::Unknown || !allow.iter().any(|a| line.strip_prefix(a.as_str()).is_some_and(|r| r.is_empty() || r.starts_with(' '))) {
        return false;
    }
    let mut quote = None;
    for c in line.chars() {
        // also in quotes: `bd` may be a .cmd file, and cmd.exe reads its arguments once more. PowerShell takes typographic quotes for quotes.
        if c.is_control() || "&|<>^%`$\u{2018}\u{2019}\u{201a}\u{201b}\u{201c}\u{201d}\u{201e}".contains(c) {
            return false;
        }
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) if "'\"\\".contains(c) => return false,
            Some(_) => {}
            None if "'\"".contains(c) => quote = Some(c),
            None if c.is_alphanumeric() || " -_./:=,+".contains(c) => {}
            None => return false,
        }
    }
    quote.is_none()
}

/// What the user is asked about: a call as `read_event` takes it, from the request of the server and the call it belongs to.
/// None: the server does not say enough for a yes, or asks for more than this one call.
pub fn asked(method: &str, p: &Value, changes: Option<&Value>) -> Option<Value> {
    let reason = p["reason"].as_str().unwrap_or("");
    match method {
        "item/commandExecution/requestApproval" => {
            let command = p["command"].as_str().filter(|c| !c.trim().is_empty())?;
            if !p["additionalPermissions"].is_null() || !matches!(p["kind"].as_str(), None | Some("command")) {
                return None;
            }
            let host = p["networkApprovalContext"]["host"].as_str().map(|h| format!("It wants to reach {h}. "));
            if !p["networkApprovalContext"].is_null() && host.is_none() {
                return None;
            }
            let network = host.is_some();
            Some(json!({"type": "commandExecution", "command": command, "text": in_shell(command).1, "reason": format!("{}{reason}", host.unwrap_or_default()).trim(), "network": network}))
        }
        "item/fileChange/requestApproval" => {
            // a yes would open that folder for the rest of the session
            if !p["grantRoot"].is_null() {
                return None;
            }
            let changes = changes.filter(|c| c.as_array().is_some_and(|c| !c.is_empty()))?;
            let one = |c: &Value| {
                let moved = c["kind"]["move_path"].as_str().map_or_else(String::new, |to| format!(" -> {to}"));
                Some(format!("{} {}{moved}\n\n{}", c["kind"]["type"].as_str()?, c["path"].as_str()?, c["diff"].as_str()?).trim_end().to_string())
            };
            let text: Option<Vec<String>> = changes.as_array()?.iter().map(one).collect();
            Some(json!({"type": "fileChange", "changes": changes, "text": text?.join("\n\n"), "reason": reason}))
        }
        _ => None,
    }
}

pub fn answer(a: &Answer) -> String {
    let prompt = |decision: Value| json!({"hookSpecificOutput": {"hookEventName": "PermissionRequest", "decision": decision}});
    match a {
        Answer::Deny(why) => json!({"hookSpecificOutput": {"hookEventName": "PreToolUse", "permissionDecision": "deny", "permissionDecisionReason": why}}),
        // Codex takes a yes only at the prompt; here it would count as a hook that failed
        Answer::Allow(_) => return String::new(),
        Answer::AllowPrompt => prompt(json!({"behavior": "allow"})),
        Answer::DenyPrompt(why) => prompt(json!({"behavior": "deny", "message": why})),
        Answer::KeepWorking(what) => json!({"decision": "block", "reason": what}),
        // nobody listens at the end of a turn
        Answer::Wake(_) => return String::new(),
    }
    .to_string()
}

/// The user's decision for the server, from what the hook printed. `accept` counts for this one call; there is no other yes.
/// None: nobody answered, and then the call does not run either.
pub fn decision(printed: &str) -> Option<&'static str> {
    let v: Value = serde_json::from_str(printed).unwrap_or_default();
    match v["hookSpecificOutput"]["decision"]["behavior"].as_str() {
        Some("allow") => Some("accept"),
        Some("deny") => Some("decline"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PS: &str = r#""C:\WINDOWS\System32\WindowsPowerShell\v1.0\powershell.exe" -Command "#;

    #[test]
    fn only_a_clear_yes_of_the_user_approves() {
        assert_eq!(decision(&answer(&Answer::AllowPrompt)), Some("accept"));
        assert_eq!(decision(&answer(&Answer::DenyPrompt("Use the staging one".into()))), Some("decline"));
        // no answer, half of one, and the guard's yes, which is not the user's
        for printed in ["", "{\"hookSpecificOutput\":{\"decision\":{\"behavior\":\"allow\"}}", "yes", &answer(&Answer::Allow("a rule".into())), &answer(&Answer::KeepWorking("x".into()))] {
            assert_eq!(decision(printed), None, "{printed}");
        }
    }

    #[test]
    fn the_script_is_taken_out_of_its_shell_only_when_that_is_certain() {
        for (line, is) in [
            (format!("{PS}'bd list --json; git push'"), (Shell::Power, "bd list --json; git push")),
            (format!("{PS}\"bd show 'a b' | Out-Null\""), (Shell::Power, "bd show 'a b' | Out-Null")),
            (format!("{PS}whoami"), (Shell::Power, "whoami")),
            ("/bin/bash -lc 'npm test'".into(), (Shell::Posix, "npm test")),
            ("git status".into(), (Shell::Posix, "git status")),
        ] {
            assert_eq!(in_shell(&line), is);
        }
        for line in [
            format!("{PS}'a' ; 'b'"),
            format!("{PS}\"a \\\" b\""),
            format!("{PS}git push"),
            "/bin/bash --rcfile x -lc 'bd list'".into(),
            "cmd.exe /c bd list".into(),
            "/bin/bash -lc 'echo '\"'\"'x'".into(),
            String::new(),
        ] {
            assert_eq!(in_shell(&line), (Shell::Unknown, line.as_str()), "shown whole");
        }
    }

    #[test]
    fn only_a_plain_call_of_the_task_system_needs_nobody() {
        let allow = ["bd".to_string(), "C:/mu/mu.exe issue".into()];
        let free = |l: &str| needs_nobody(l, &allow);
        for l in ["bd", "bd list --json", "bd update x-1 --append-notes 'Done (a; b), #3: ok!'", "C:/mu/mu.exe issue show x-1", "bd note x \"it works\""] {
            assert!(free(l) && free(&format!("/bin/bash -lc {l}")) == !l.contains(' '), "{l}");
        }
        assert!(free(&format!("{PS}'bd list --json'")) && free("/bin/bash -lc \"bd show 'a b'\""));
        for l in [
            "bdx list",
            "git push",
            "bd list; git push",
            "bd list && x",
            "bd list | x",
            "bd list > x",
            "bd $(x)",
            "bd `x`",
            "bd \"$x\"",
            "bd list\ngit push",
            "bd 'a",
            "bd 'a\\'; x",
            "bd @x",
            "bd (x)",
            "bd {x}",
            "bd \u{2018}a\u{2019}; x",
            "bd 'a & calc'",
            "bd '%PATH%'",
            "bd 'say \"x\"'",
            "bd # x",
            "C:/mu/mu.exe status",
            "",
            "cmd /c bd list",
        ] {
            assert!(!free(l), "{l}");
        }
        assert!(!free(&format!("{PS}'bd list --json; git push'")));
        assert!(!needs_nobody("bd list", &[]));
    }

    #[test]
    fn the_user_reads_all_of_what_is_asked() {
        const RUN: &str = "item/commandExecution/requestApproval";
        const CHANGE: &str = "item/fileChange/requestApproval";
        let ask = |m: &str, p: Value, c: Option<Value>| match read_event("permission", &json!({"session_id": "s", "cwd": "C:/ws", "item": asked(m, &p, c.as_ref())?})).event {
            Event::Asks(r) => Some(r),
            e => panic!("{e:?}"),
        };
        let r = ask(RUN, json!({"kind": "command", "command": format!("{PS}'npm i; npm test'"), "reason": "Install", "proposedExecpolicyAmendment": ["npm", "i"]}), None).unwrap();
        assert_eq!(
            (r.tool.as_str(), r.text.as_str(), r.reason.as_str(), r.cwd.as_str(), &r.call),
            ("shell", "npm i; npm test", "Install", "C:/ws", &ToolCall::PowerShell(Some("npm i; npm test".into())))
        );
        let r = ask(RUN, json!({"command": "curl x.invalid", "networkApprovalContext": {"host": "x.invalid", "protocol": "https"}}), None).unwrap();
        assert_eq!((r.reason.as_str(), r.call), ("It wants to reach x.invalid.", ToolCall::Shell(Some("curl x.invalid".into()))));
        let changes = json!([{"path": "C:/ws/a.txt", "kind": {"type": "add"}, "diff": "hi\n"}, {"path": "C:/ws/b.txt", "kind": {"type": "update", "move_path": "C:/x/c.txt"}, "diff": "@@"}]);
        let r = ask(CHANGE, json!({"reason": null, "grantRoot": null}), Some(changes.clone())).unwrap();
        assert_eq!((r.text.as_str(), r.call), ("add C:/ws/a.txt\n\nhi\n\nupdate C:/ws/b.txt -> C:/x/c.txt\n\n@@", ToolCall::Write("C:/ws/a.txt".into())));
        // too little to say yes to, or more than one call
        for (m, p, c) in [
            (RUN, json!({"command": null}), None),
            (RUN, json!({"command": "x", "kind": "future"}), None),
            (RUN, json!({"command": "x", "additionalPermissions": {"network": true}}), None),
            (RUN, json!({"command": "x", "networkApprovalContext": {"to": "y"}}), None),
            (CHANGE, json!({}), None),
            (CHANGE, json!({}), Some(json!([]))),
            (CHANGE, json!({}), Some(json!([{"path": "a"}]))),
            (CHANGE, json!({"grantRoot": "C:/"}), Some(changes)),
            ("item/permissions/requestApproval", json!({"permissions": {}}), None),
            ("item/tool/requestUserInput", json!({}), None),
        ] {
            assert!(asked(m, &p, c.as_ref()).is_none(), "{m} {p}");
        }
    }

    /// The payloads as Codex 0.175.0 sends them.
    #[test]
    fn a_hook_of_codex_names_no_shell_and_a_patch_is_one_file_or_none() {
        let of = |tool: &str, input: Value| match read_event("pretool", &json!({"session_id": "s", "cwd": "C:/ws", "hook_event_name": "PreToolUse", "tool_name": tool, "tool_input": input})).event {
            Event::Tool(c) => c,
            e => panic!("{e:?}"),
        };
        let patch = |body: &str| of("apply_patch", json!({"command": format!("*** Begin Patch\n{body}\n*** End Patch")}));
        assert_eq!(of("Bash", json!({"command": "whoami"})), ToolCall::AnyShell { command: Some("whoami".into()), cwd: "C:/ws".into() });
        for body in ["*** Add File: state/handoff.md\n+hi", "*** Update File: state/handoff.md\n@@\n-a\n+b\n*** End of File"] {
            let ToolCall::Write(p) = patch(body) else { panic!() };
            assert_eq!(p.replace('\\', "/"), "C:/ws/state/handoff.md");
        }
        for body in [
            "",
            "*** Delete File: a",
            "*** Add File: a\n+x\n*** Add File: b\n+y",
            "*** Add File: a\n+x\n  *** Delete File: b",
            "*** Update File: a\n*** Move to: b\n@@",
            "*** Add File: ",
            "*** New Thing: a",
        ] {
            assert_eq!(patch(body), ToolCall::Write(String::new()), "{body}");
        }
        assert_eq!(of("view_image", json!({"path": "C:/x.png"})), ToolCall::Other);
        assert_eq!(of("mcp__x__y", json!({})), ToolCall::Connector);
        assert_eq!(of("new_shell", json!({"command": "x"})), ToolCall::OtherShell(Some("x".into())));
        assert_eq!(of("new_tool", json!({"path": "C:/x"})), ToolCall::Other);
        let e = read_event("permission", &json!({"cwd": "C:/ws", "hook_event_name": "PermissionRequest", "tool_name": "Bash", "tool_input": {"command": "whoami"}})).event;
        assert_eq!(e, Event::MayRun(ToolCall::AnyShell { command: Some("whoami".into()), cwd: "C:/ws".into() }));
        // a yes before the prompt would count as a hook that failed
        assert_eq!(answer(&Answer::Allow("a rule".into())), "");
    }

    #[test]
    fn hooks_count_only_when_all_of_them_are_trusted_and_on() {
        let ours = ["a".to_string(), "b".into()];
        let hook = |c: &str, trust: &str, on: bool| json!({"command": c, "source": "sessionFlags", "enabled": on, "trustStatus": trust});
        let say = |all: Vec<Value>| standing(&json!({"data": [{"hooks": all}]}), &ours);
        assert_eq!(say(vec![hook("a", "trusted", true), hook("b", "trusted", true), hook("theirs", "untrusted", true)]), Ok(Standing::Trusted));
        for trust in ["untrusted", "modified", "new"] {
            assert_eq!(say(vec![hook("a", "trusted", true), hook("b", trust, true)]), Ok(Standing::Untrusted));
        }
        assert!(say(vec![hook("a", "trusted", true), hook("b", "trusted", false)]).is_err());
        assert!(say(vec![hook("a", "trusted", true)]).is_err() && standing(&Value::Null, &ours).is_err());
        assert!(say(vec![hook("a", "trusted", true), json!({"command": "b", "source": "user", "enabled": true, "trustStatus": "trusted"})]).is_err());
    }

    #[test]
    fn coordinator_rules_only_name_the_packaged_inspection_commands() {
        let exe = "C:/my x/workspace/bin/mu.exe";
        let rules = inspection_rules(exe);
        let patterns: Vec<_> = rules.lines().filter_map(|line| {
            let (pattern, _) = line.strip_prefix("prefix_rule(pattern = ")?.split_once(", decision = ")?;
            Some(serde_json::from_str::<Vec<String>>(pattern).unwrap())
        }).collect();
        assert_eq!(patterns, vec![
            vec![exe.to_string(), "status".into()],
            vec![exe.to_string(), "inbox".into()],
            vec![exe.to_string(), "agent".into(), "list".into()],
            vec![exe.to_string(), "task".into(), "list".into()],
        ]);
        assert!(!rules.contains("respond") && !rules.contains("start"));
    }

    #[test]
    fn coordinator_rules_are_local_and_preserve_user_changes() {
        let d = std::env::temp_dir().join(format!("mu-codex-rules-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let file = d.join(".codex").join("rules").join("muthur.rules");
        write_coordinator_rules(&d).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), inspection_rules(&packaged_client(&d)));
        std::fs::write(&file, "# user opted out\n").unwrap();
        write_coordinator_rules(&d).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "# user opted out\n");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn settings_round_trip() {
        let d = std::env::temp_dir().join(format!("mu-codex-settings-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let spec = HookSpec { dir: &d, exe: "C:/my x/mu.exe", hook_args: " --agent codex", agent_commands: vec!["bd".into()], coordinator_commands: vec!["gh pr view"] };
        let s = write_settings(&spec).unwrap();
        let hook = |event: &str| ["hook", event, "--agent", "codex"].map(String::from).to_vec();
        assert_eq!(own(&s.worker).unwrap(), Own { exe: "C:/my x/mu.exe".into(), prompt: hook("prompt"), stop: hook("stop"), permission: hook("permission"), allow: vec!["bd".into()] });
        let (set, commands) = flags(&s.coordinator).unwrap();
        let guard = format!("{}\"C:/my x/mu.exe\" hook pretool --mu --agent codex", mu_core::platform::CALL);
        assert_eq!((set.len(), commands[0].as_str()), (6, guard.as_str()));
        assert_eq!(set[0], format!("hooks.PreToolUse=[{{hooks=[{{type=\"command\",command={},timeout=86400,onFailure=\"block\"}}]}}]", text(&guard)));
        assert!(set[1].contains("hook permission --mu") && set[1].contains("onFailure") && set[2..].iter().all(|s| !s.contains("onFailure") && !s.contains("--mu")));
        std::fs::write(&s.worker, "{}").unwrap();
        assert!(own(&s.worker).is_err() && own(&d.join("none")).is_err());
        std::fs::remove_dir_all(&d).ok();
    }
}
