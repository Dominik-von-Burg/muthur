//! An agent CLI that keeps its sessions in `$MU_MOCK_DIR/mock-agent.json`: `{lacks: [ability..], runs: [{id, name, cwd,
//! model, prompt, state, heard}]}`. Sessions are called `run-1`, `run-2`.. and have no second id. `lacks` takes abilities away.
//! `coordinates: true` lets it run MUTHUR's session; then `reports_within_ms` and `unfit: <why>` are what they are called.
//! A session's log, `<id>.log`, has one line per answer: `<time> <answer id> <model> <tokens in> <tokens out>`.
use crate::{load, save};
use mu_core::agent_cli::*;
use mu_core::provider::{Field, Icon, Kind, Provider};
use serde_json::{json, Value};

const FILE: &str = "mock-agent.json";

pub struct MockAgent;

fn runs(v: &mut Value) -> &mut Vec<Value> {
    if !v["runs"].is_array() {
        v["runs"] = json!([]);
    }
    v["runs"].as_array_mut().unwrap()
}

/// Several threads of MUTHUR may use it at the same time.
static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn change<T>(f: impl FnOnce(&mut Vec<Value>) -> Result<T, AgentError>) -> Result<T, AgentError> {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let mut v = load(FILE).map_err(AgentError::Failed)?;
    if v.is_null() {
        v = json!({});
    }
    let out = f(runs(&mut v))?;
    save(FILE, &v).map_err(AgentError::Failed)?;
    Ok(out)
}

fn set(id: &str, state: &str) -> Result<(), AgentError> {
    change(|l| {
        let r = l.iter_mut().find(|r| r["id"] == id).ok_or(AgentError::Refused(format!("no run {id}")))?;
        r["state"] = json!(state);
        Ok(())
    })
}

/// Every kind of setting there is.
const SETTINGS: &[Field] = &[
    Field::new(COORDINATOR_MODEL, "MUTHUR's model", "The model of the MUTHUR session.", Kind::Choice { options: &["tiny-1", "tiny-2"], other: true }).check(known_model),
    Field::new(COORDINATOR_EFFORT, "MUTHUR's thinking level", "The thinking level of the MUTHUR session.", Kind::Choice { options: &["low", "high"], other: false }),
    Field::new("greeting", "Greeting", "The first words of a run.", Kind::Text).per_project(),
    Field::new("key", "Key", "Signs in.", Kind::Secret),
    Field::new("verbose", "Verbose", "Write more into the log.", Kind::Bool).default("false").per_project(),
    Field::new("retries", "Retries", "How often a run is tried again.", Kind::Number(0, 5)).default("2").per_project(),
    Field::new("mood", "Mood", "How it answers.", Kind::Choice { options: &["calm", "brisk"], other: false }).default("calm"),
    Field::new("tools", "Tools", "What a run may use.", Kind::Choices { options: &["read", "write", "shell"], other: false }).default("read,write").per_project(),
    Field::new(PATH, "Program", "The full path of its program.", Kind::File),
    Field::new("logs", "Log folder", "Where it writes its logs.", Kind::Folder),
];

fn known_model(m: &str) -> Result<(), String> {
    m.starts_with("tiny-").then_some(()).ok_or(format!("Mock Agent has no model '{m}'"))
}

impl Provider for MockAgent {
    fn id(&self) -> &'static str {
        "mock"
    }
    fn name(&self) -> &'static str {
        "Mock Agent"
    }
    fn icon(&self) -> Icon {
        crate::ICON
    }
    fn settings(&self) -> &'static [Field] {
        SETTINGS
    }
}

impl AgentCli for MockAgent {
    fn program(&self) -> &'static str {
        "mock"
    }
    fn abilities(&self) -> Abilities {
        let v = {
            let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
            load(FILE).unwrap_or_default()
        };
        let has = |what: &str| !v["lacks"].as_array().is_some_and(|l| l.iter().any(|x| x == what));
        Abilities { coordinator: v["coordinates"] == true, resume: has("resume"), messages: has("messages"), usage: has("usage") }
    }
    fn default_worker_model(&self) -> &str {
        "tiny-1"
    }

    fn worker_models(&self) -> Result<Option<Vec<WorkerModel>>, String> {
        Ok(Some(self.wording().models.split('|').map(|model| WorkerModel { model: model.into(), efforts: vec!["low".into(), "high".into()] }).collect()))
    }

    fn wording(&self) -> Wording {
        Wording {
            models: "tiny-1|tiny-2",
            model_help: "Both mock models support low and high.",
            message: "mu agent tell",
            send: "`mu agent tell <project> <task-id> \"<message>\"`",
            idle_notice: "`mu agent list` shows it",
            attach: "`mock open <task-id>`",
        }
    }
    fn list(&self) -> Result<Vec<Live>, String> {
        // a file `list-hangs`: no answer for a minute
        if crate::state_file("list-hangs").is_ok_and(|f| f.exists()) {
            std::thread::sleep(std::time::Duration::from_secs(60));
        }
        let mut v = {
            let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
            load(FILE)?
        };
        let s = |r: &Value, k: &str| r[k].as_str().unwrap_or("").to_string();
        Ok(runs(&mut v)
            .iter()
            .map(|r| Live {
                agent: "mock",
                session_id: s(r, "id"),
                kind: "background".into(),
                name: s(r, "name"),
                cwd: s(r, "cwd"),
                state: s(r, "state"),
                alive: ["busy", "idle", "waiting"].contains(&s(r, "state").as_str()),
                ..Default::default()
            })
            .collect())
    }
    fn start(&self, spec: &StartSpec) -> Result<Started, AgentError> {
        let id = change(|l| {
            let id = format!("run-{}", l.len() + 1);
            l.push(json!({"id": id, "name": spec.name, "cwd": spec.cwd.to_string_lossy(), "model": spec.model, "effort": spec.effort, "prompt": spec.prompt, "retries": spec.values.number("retries"), "tools": spec.values.list("tools"), "state": "busy"}));
            Ok(id)
        })?;
        Ok(Started { session_id: id, short_id: String::new() })
    }
    fn stop(&self, s: &SessionRef) -> Result<(), AgentError> {
        // a file `stop-fails`: it says yes, and the run goes on
        if crate::state_file("stop-fails").is_ok_and(|f| f.exists()) {
            Ok(())
        } else {
            set(s.session_id, "stopped")
        }
    }
    fn resume(&self, spec: &ResumeSpec) -> Result<(), AgentError> {
        if !self.abilities().resume {
            return Err(AgentError::Unsupported("resume a session"));
        }
        // it keeps neither a session's settings nor its hooks
        if !spec.settings.is_file() {
            return Err(AgentError::Refused(format!("no settings at {}", spec.settings.display())));
        }
        change(|l| {
            l.iter_mut().filter(|r| r["id"] == spec.session.session_id).for_each(|r| r["retries"] = json!(spec.values.number("retries")));
            Ok(())
        })?;
        set(spec.session.session_id, "busy")
    }
    fn hook_wakes(&self) -> bool {
        false
    }
    fn reports_within(&self) -> Option<std::time::Duration> {
        load(FILE).unwrap_or_default()["reports_within_ms"].as_u64().map(std::time::Duration::from_millis)
    }
    fn fit_to_coordinate(&self) -> Result<(), String> {
        load(FILE).unwrap_or_default()["unfit"].as_str().map_or(Ok(()), |why| Err(why.into()))
    }
    fn coordinator(&self, spec: &CoordinatorSpec) -> Result<TerminalCommand, AgentError> {
        if !self.abilities().coordinator {
            return Err(AgentError::Unsupported("run the coordinator"));
        }
        // `confirm` in the file: what the user has to confirm first; `picks`: the id it gives its next session
        let file = load(FILE).unwrap_or_default();
        if let Some(what) = file["confirm"].as_str() {
            return Ok(TerminalCommand { program: "mock".into(), args: vec!["confirm".into()], confirm: Some(what.into()), ..Default::default() });
        }
        let id = file["picks"].as_str().unwrap_or(spec.session_id);
        change(|l| {
            l.push(json!({"id": id, "name": spec.name, "state": "busy"}));
            Ok(())
        })?;
        Ok(TerminalCommand { program: "mock".into(), args: vec!["open".into(), id.into()], session_id: file["picks"].as_str().map(String::from), ..Default::default() })
    }
    fn confirmed(&self) -> Result<bool, String> {
        Ok(load(FILE).unwrap_or_default()["confirm"].is_null())
    }
    fn is_command_output(&self, path: &std::path::Path) -> bool {
        path.extension().is_some_and(|x| x == "mock-output")
    }
    /// `answers: "nothing"` in the file: it takes the message and the connection breaks before it says so.
    fn send(&self, s: &SessionRef, text: &str) -> Result<(), AgentError> {
        if !self.abilities().messages {
            return Err(AgentError::Unsupported("take a message"));
        }
        change(|l| {
            let r = l.iter_mut().find(|r| r["id"] == s.session_id).ok_or(AgentError::Refused(format!("no run {}", s.session_id)))?;
            let mut heard = r["heard"].as_array().cloned().unwrap_or_default();
            heard.push(json!(text));
            r["heard"] = json!(heard);
            Ok(())
        })?;
        if load(FILE).unwrap_or_default()["answers"] == "nothing" {
            Err(AgentError::Failed("the connection broke".into()))
        } else {
            Ok(())
        }
    }
    fn log_path(&self, _cwd: &str, session_id: &str) -> Option<std::path::PathBuf> {
        crate::state_file(&format!("{session_id}.log")).ok()
    }
    fn usage_in_line(&self, line: &str) -> Option<UsageLine> {
        let w: Vec<&str> = line.split_whitespace().collect();
        let [at, id, model, input, output] = w[..] else { return None };
        let tokens = mu_core::usage::Tokens { input: input.parse().ok()?, output: output.parse().ok()?, requests: 1, ..Default::default() };
        Some(UsageLine { at: at.into(), usage: Some(MessageUsage { id: Some(id.into()), model: model.into(), tokens }) })
    }
    fn write_settings(&self, spec: &HookSpec) -> Result<Settings, String> {
        let write = |name: &str, extra: &str| {
            let p = spec.dir.join(name);
            std::fs::write(&p, format!("before-tool = \"{}\" hook pretool{extra}{}\n", spec.exe, spec.hook_args)).map(|()| p).map_err(|e| e.to_string())
        };
        Ok(Settings { worker: write("worker.conf", "")?, coordinator: write("coordinator.conf", " --mu")? })
    }
    fn read_event(&self, name: &str, input: &Value) -> HookInput {
        let text = || input["text"].as_str().unwrap_or("").to_string();
        let event = match name {
            "session-start" => Event::SessionStarted,
            "prompt" => Event::TurnStarted,
            "stop" => Event::TurnEnded { background: false },
            "notification" => Event::NeedsPermission(text()),
            "session-end" => Event::SessionEnded,
            "pretool" => Event::Tool(tool_call(input)),
            "ran" => Event::Ran(tool_call(input)),
            "permission" => Event::MayRun(tool_call(input)),
            _ => Event::Other,
        };
        HookInput { session_id: input["run"].as_str().unwrap_or("").into(), log: String::new(), event }
    }
    fn answer(&self, a: &Answer) -> String {
        let (verdict, why) = match a {
            Answer::Deny(w) => ("no", w),
            Answer::Allow(w) => ("yes", w),
            // it has no permission prompts
            Answer::AllowPrompt => ("yes", &String::new()),
            Answer::DenyPrompt(w) => ("no", w),
            Answer::KeepWorking(w) => ("continue", w),
            Answer::Wake(w) => ("wake", w),
        };
        json!({"verdict": verdict, "why": why}).to_string()
    }
    fn health(&self) -> Vec<Check> {
        vec![Check { name: "mock agent".into(), ok: true, detail: "built in".into(), fix: String::new() }]
    }
}

fn tool_call(input: &Value) -> ToolCall {
    match input["do"].as_str() {
        Some("shell") => ToolCall::Shell(input["line"].as_str().map(String::from)),
        Some("power") => ToolCall::PowerShell(input["line"].as_str().map(String::from)),
        Some("write") => ToolCall::Write(input["file"].as_str().unwrap_or("").into()),
        Some("read") => ToolCall::ReadFile(input["file"].as_str().unwrap_or("").into()),
        Some("some-shell") => ToolCall::AnyShell { command: input["line"].as_str().map(String::from), cwd: input["in"].as_str().unwrap_or("").into() },
        // an unknown step may run anything
        _ => ToolCall::OtherShell(input["line"].as_str().map(String::from)),
    }
}
