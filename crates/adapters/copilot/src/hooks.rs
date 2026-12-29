//! What a Copilot session tells MUTHUR and what MUTHUR answers. Copilot runs the hooks of its folder (`mu.json`) when a session starts,
//! a prompt arrives, a shell command is about to run and a turn ends. A permission request comes over the connection instead
//! (`connection`): Copilot's own hook for it also runs for calls that a rule already allows.
use mu_core::agent_cli::{Answer, Event, HookInput, HookSpec, Refusal, Settings, ToolCall};
use mu_core::status::write_atomic;
use serde_json::{json, Value};
use std::path::Path;

/// How long a hook may take: longer than `mu` itself waits for an answer.
const HOOK_SECS: u64 = mu_core::cmd::client::HOOK_SECS + 10;

/// What MUTHUR keeps for itself beside the hooks. Not `.json`: Copilot reads every such file in the folder as hooks.
const OWN: &str = "own.txt";

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Own {
    /// The program and arguments that put a permission request before the user.
    pub permission: Vec<String>,
    /// Command prefixes that need no permission.
    pub allow: Vec<String>,
}

pub fn own(settings: &Path) -> Result<Own, String> {
    let file = settings.with_file_name(OWN);
    let v: Value =
        std::fs::read_to_string(&file).map_err(|e| e.to_string()).and_then(|t| serde_json::from_str(&t).map_err(|e| e.to_string())).map_err(|e| format!("cannot read {}: {e}", file.display()))?;
    let list = |k: &str| v[k].as_array().into_iter().flatten().filter_map(Value::as_str).map(String::from).collect::<Vec<_>>();
    Ok(Own { permission: list("permission"), allow: list("allow") })
}

/// The guard of MUTHUR's session: a hook that runs out of time lets a call through that needs no permission. `mu` itself says no
/// after `client::HOOK_SECS`, so only one that hangs could take longer than this.
const GUARD_SECS: u64 = 24 * 3600;

fn hooks(spec: &HookSpec, coordinator: bool) -> Value {
    // Copilot gives the command to the shell of the system
    let call = mu_core::platform::CALL;
    let run = |event: &str| json!({"type": "command", "command": format!("{call}\"{}\" hook {event}{}", spec.exe, spec.hook_args), "timeoutSec": HOOK_SECS});
    let mut guard = run(if coordinator { "pretool --mu" } else { "pretool" });
    if coordinator {
        guard["timeoutSec"] = json!(GUARD_SECS);
    } else {
        guard["matcher"] = json!("bash|powershell");
    }
    let mut v = json!({"version": 1, "hooks": {"sessionStart": [run("session-start")], "userPromptSubmitted": [run("prompt")], "preToolUse": [guard], "agentStop": [run("stop")]}});
    if coordinator {
        // what a command may have changed is read once it is over
        for ended in ["postToolUse", "postToolUseFailure"] {
            let mut ran = run("ran");
            ran["matcher"] = json!("bash|powershell");
            v["hooks"][ended] = json!([ran]);
        }
    }
    v
}

pub fn write_settings(spec: &HookSpec) -> Result<Settings, String> {
    let write = |name: &str, coordinator: bool| {
        let dir = spec.dir.join(name);
        std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        let permission: Vec<&str> = [spec.exe, "hook", "permission"].into_iter().chain(spec.hook_args.split_whitespace()).collect();
        write_atomic(&dir.join(OWN), json!({"permission": permission, "allow": spec.agent_commands}).to_string().as_bytes())?;
        // the terminal session takes hooks only from a plugin
        if coordinator {
            let plugin = json!({"name": "muthur", "version": "1.0.0", "description": "MUTHUR's hooks and guard", "hooks": "mu.json"});
            write_atomic(&dir.join("plugin.json"), plugin.to_string().as_bytes())?;
        }
        let file = dir.join("mu.json");
        write_atomic(&file, serde_json::to_string_pretty(&hooks(spec, coordinator)).unwrap_or_default().as_bytes()).map(|()| file)
    };
    Ok(Settings { worker: write("worker", false)?, coordinator: write("coordinator", true)? })
}

pub fn read_event(name: &str, input: &Value) -> HookInput {
    let s = |k: &str| input[k].as_str().unwrap_or("").to_string();
    let call = || tool_call(input["toolName"].as_str().unwrap_or(""), &input["toolArgs"]);
    let event = match name {
        "session-start" => Event::SessionStarted,
        "prompt" => Event::TurnStarted,
        "pretool" => Event::Tool(call()),
        "ran" => Event::Ran(call()),
        "stop" => Event::TurnEnded { background: false },
        "permission" => Event::Asks(asked(&input["permissionRequest"], s("cwd"))),
        _ => Event::Other,
    };
    HookInput { session_id: s("sessionId"), log: s("transcriptPath"), event }
}

fn tool_call(tool: &str, args: &Value) -> ToolCall {
    let text = |k: &str| args[k].as_str().unwrap_or("").to_string();
    let command = || args["command"].as_str().map(String::from);
    match tool {
        "bash" => ToolCall::Shell(command()),
        "powershell" => ToolCall::PowerShell(command()),
        "create" | "edit" => ToolCall::Write(text("path")),
        "view" => ToolCall::ReadFile(text("path")),
        "grep" => ToolCall::Search { path: text("path"), content: args["output_mode"] == "content" },
        "glob" => ToolCall::ListFiles,
        "task" => ToolCall::Subagent { available: false },
        _ if !args["command"].is_null() => ToolCall::OtherShell(command()),
        _ => ToolCall::Other(["path", "cwd"].iter().filter_map(|k| args[*k].as_str()).filter(|s| !s.is_empty()).map(String::from).collect()),
    }
}

/// A permission request, with everything the user has to know for a yes.
fn asked(r: &Value, cwd: String) -> Refusal {
    let s = |k: &str| r[k].as_str().unwrap_or("").to_string();
    let kind = s("kind");
    let (call, text) = match kind.as_str() {
        "shell" => {
            let line = s("fullCommandText");
            let run = Some(line.clone());
            let call = match r["shellType"].as_str() {
                Some("bash") => ToolCall::Shell(run),
                Some("powershell") => ToolCall::PowerShell(run),
                _ => ToolCall::OtherShell(run),
            };
            (call, line)
        }
        "write" => (ToolCall::Write(s("fileName")), format!("{}\n\n{}", s("fileName"), s("diff")).trim_end().to_string()),
        "read" => (ToolCall::ReadFile(s("path")), s("path")),
        "url" => (ToolCall::Connector, s("url")),
        "mcp" => (ToolCall::Connector, String::new()),
        _ => (ToolCall::Other(vec![]), String::new()),
    };
    // a kind MUTHUR does not know, or one without its text: all there is
    let text = if text.is_empty() { serde_json::to_string_pretty(r).unwrap_or_default() } else { text };
    // such a call would leave the sandbox: the user has to see that
    let beyond = if r["requestSandboxBypass"] == true { format!("Outside the sandbox. {}", s("requestSandboxBypassReason")) } else { String::new() };
    let tool = if kind.is_empty() { "unknown".to_string() } else { kind };
    Refusal { tool, call, text, reason: format!("{} {beyond}", s("intention")).trim().into(), cwd }
}

pub fn answer(a: &Answer) -> String {
    match a {
        Answer::Deny(why) => json!({"permissionDecision": "deny", "permissionDecisionReason": why}),
        Answer::Allow(why) => json!({"permissionDecision": "allow", "permissionDecisionReason": why}),
        Answer::AllowPrompt => json!({"behavior": "allow"}),
        Answer::DenyPrompt(why) => json!({"behavior": "deny", "message": why}),
        Answer::KeepWorking(what) => json!({"decision": "block", "reason": what}),
        // no hook of Copilot can wake a session
        Answer::Wake(_) => return String::new(),
    }
    .to_string()
}

const NOBODY: &str = "Nobody answered this permission request, so the call was not run. That is no approval: do not look for a way around it. Ask again if you still need it.";

/// What the server is told about a permission request, from what the hook printed. Everything but a clear yes is a no.
pub fn decision(printed: &str) -> Value {
    let v: Value = serde_json::from_str(printed).unwrap_or_default();
    match v["behavior"].as_str() {
        // this request only: never a rule
        Some("allow") => json!({"kind": "approve-once"}),
        Some("deny") => json!({"kind": "reject", "feedback": v["message"].as_str().unwrap_or("The user said no.")}),
        _ => json!({"kind": "reject", "feedback": NOBODY}),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_clear_yes_approves_and_only_once() {
        assert_eq!(decision(&answer(&Answer::AllowPrompt)), json!({"kind": "approve-once"}));
        assert_eq!(decision(&answer(&Answer::DenyPrompt("Use the staging one".into()))), json!({"kind": "reject", "feedback": "Use the staging one"}));
        // no answer, half of one, and the guard's yes, which is not the user's
        for printed in ["", "{\"behavior\":\"al", "allow", &answer(&Answer::Allow("a rule".into()))] {
            assert_eq!(decision(printed), json!({"kind": "reject", "feedback": NOBODY}), "{printed}");
        }
    }

    #[test]
    fn the_user_reads_what_is_asked() {
        let ask = |r: Value| match read_event("permission", &json!({"sessionId": "s", "cwd": "C:/ws", "permissionRequest": r})).event {
            Event::Asks(r) => r,
            e => panic!("{e:?}"),
        };
        let r = ask(json!({"kind": "shell", "shellType": "powershell", "fullCommandText": "npm i", "intention": "Install"}));
        assert_eq!((r.tool.as_str(), r.text.as_str(), r.reason.as_str(), r.cwd.as_str(), &r.call), ("shell", "npm i", "Install", "C:/ws", &ToolCall::PowerShell(Some("npm i".into()))));
        let r = ask(json!({"kind": "write", "fileName": "a.txt", "diff": "+hi", "intention": "Note", "requestSandboxBypass": true, "requestSandboxBypassReason": "no access"}));
        assert_eq!((r.text.as_str(), r.reason.as_str()), ("a.txt\n\n+hi", "Note Outside the sandbox. no access"));
        assert!(ask(json!({"kind": "mcp", "serverName": "jira", "toolName": "link", "args": {"issue": "A-1"}})).text.contains("\"issue\": \"A-1\""));
        assert!(ask(json!({"kind": "teleport", "to": "x"})).text.contains("\"to\": \"x\""), "one it does not know is shown whole");
    }

    #[test]
    fn settings_shape() {
        let d = std::env::temp_dir().join(format!("mu-copilot-settings-{}", std::process::id()));
        let spec = HookSpec { dir: &d, exe: "C:/x/mu.exe", hook_args: " --agent copilot", agent_commands: vec!["bd".into()], coordinator_commands: vec![] };
        let s = write_settings(&spec).unwrap();
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&s.worker).unwrap()).unwrap();
        let command = v["hooks"]["agentStop"][0]["command"].as_str().unwrap();
        assert_eq!(command.trim_start_matches("& "), "\"C:/x/mu.exe\" hook stop --agent copilot");
        assert_eq!(command.starts_with("& "), cfg!(windows));
        assert!(v["hooks"].get("permissionRequest").is_none() && v["hooks"].get("sessionEnd").is_none(), "a session whose server ended is parked, not ended");
        assert_eq!(own(&s.worker).unwrap(), Own { permission: ["C:/x/mu.exe", "hook", "permission", "--agent", "copilot"].map(String::from).to_vec(), allow: vec!["bd".into()] });
        let json: Vec<_> = std::fs::read_dir(s.worker.parent().unwrap()).unwrap().flatten().filter(|e| e.path().extension().is_some_and(|x| x == "json")).collect();
        assert_eq!(json.len(), 1, "Copilot reads every .json there as hooks");
        std::fs::remove_dir_all(&d).ok();
    }
}
