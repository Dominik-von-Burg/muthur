//! GitHub Copilot CLI as MUTHUR's agent CLI, through the server that GitHub's SDK uses too (`copilot --headless --stdio`). Everything
//! MUTHUR knows about Copilot's sessions, permission requests, hook payloads, trust, logs and token usage is here.
//!
//! Workers run in that server. MUTHUR's own session is a `copilot` in the app's terminal, which the server reaches only with Copilot's
//! session messages. A hook before a command that runs out of time lets the command through if it is otherwise allowed.
// icon.png: "copilot" of GitHub's Octicons (MIT)
mod connection;
mod hooks;
mod usage;

use connection::{CallError, Connection, Opened};
use mu_core::agent_cli::*;
use mu_core::provider::{Field, Icon, Kind, Provider, Values};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// A program and what comes before its arguments, as `mu_core::resolve` gives it.
pub type Program = (PathBuf, Vec<PathBuf>);

/// The running server, once there is one.
#[derive(Default)]
pub struct Server(Mutex<Option<Arc<Connection>>>);

impl Server {
    pub const fn none() -> Server {
        Server(Mutex::new(None))
    }
}

/// `program`: which one to start, `server`: where it is kept while it runs, from the first use on (the tests name others).
pub struct Copilot {
    pub program: fn() -> Result<Program, String>,
    pub server: fn() -> &'static Server,
}

pub const COPILOT: Copilot = Copilot { program: installed, server: shared };

fn shared() -> &'static Server {
    static SERVER: Server = Server::none();
    &SERVER
}

const NAME: &str = "GitHub Copilot";
/// Marks the sessions MUTHUR started among all of the user's.
const CLIENT: &str = "muthur";
/// The session that carries MUTHUR's messages to its terminal session. No model ever runs in it.
const COURIER: &str = "muthur-core";
/// All that MUTHUR's session may use. So it has nothing that starts subagents, workflows or sessions, also not under a new name.
const COORDINATOR_TOOLS: &[&str] = &[
    "powershell",
    "read_powershell",
    "stop_powershell",
    "list_powershell",
    "bash",
    "read_bash",
    "stop_bash",
    "list_bash",
    "view",
    "grep",
    "glob",
    "create",
    "edit",
    "ask_user",
    "send_session_message",
];
const PERMISSIONS: &str = "permissions";

const MODELS: Kind = Kind::Choice { options: &[], other: true };
const LEVELS: Kind = Kind::Choice { options: &[], other: true };

const SETTINGS: &[Field] = &[
    Field::new(
        PERMISSIONS,
        "Worker permissions",
        "What a worker may do without asking, besides what you allowed for good in Copilot itself for the project's repository. ask: only read. edits: also change files in its folder. all: everything, nothing is asked.",
        Kind::Choice { options: &["ask", "edits", "all"], other: false },
    )
    .default("ask"),
    Field::new(COORDINATOR_MODEL, "MUTHUR's model", "The model of the MUTHUR session, by its id in Copilot, from its next start on. Not set: the one chosen in Copilot.", MODELS).check(model_id),
    Field::new(COORDINATOR_EFFORT, "MUTHUR's thinking level", "The thinking level of the MUTHUR session, from its next start on. Not set: the model's own default.", LEVELS).check(model_id),
    Field::new(PATH, "Program", "The full path of Copilot's program. Not set: the one WinGet installed, else the copilot found on PATH.", Kind::File),
];

fn available_models(v: &Value) -> impl Iterator<Item = &Value> {
    v["models"].as_array().into_iter().flatten().filter(|m| m["policy"]["state"] != "disabled")
}

fn model_efforts(m: &Value) -> impl Iterator<Item = &str> {
    m["supportedReasoningEfforts"].as_array().into_iter().flatten().filter_map(Value::as_str)
}

fn model_id(m: &str) -> Result<(), String> {
    if !m.is_empty() && !m.starts_with('-') && m.chars().all(|c| c.is_ascii_alphanumeric() || "-._/".contains(c)) {
        Ok(())
    } else {
        Err(format!("'{m}' is no model id"))
    }
}

/// The program to run. The `copilot` on PATH may be only the launcher of an editor.
fn installed() -> Result<Program, String> {
    let name = program_file(&COPILOT);
    let by_name = name == COPILOT.program() && std::env::var_os("MU_COPILOT").is_none_or(|v| v.is_empty());
    let winget = std::env::var_os("LOCALAPPDATA").filter(|_| by_name).map(|d| PathBuf::from(d).join("Microsoft/WinGet/Links"));
    winget.and_then(|d| mu_core::platform::program_in(&d, &name)).map_or_else(|| mu_core::resolve(&name), Ok)
}

impl Copilot {
    fn server(&self) -> Result<Arc<Connection>, String> {
        let mut held = (self.server)().0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = held.as_ref().filter(|c| c.runs()) {
            return Ok(c.clone());
        }
        let c = Connection::start((self.program)()?)?;
        *held = Some(c.clone());
        Ok(c)
    }

    /// End a session as the server does with one it lets go. For the contract test.
    #[doc(hidden)]
    pub fn retire(&self, session: &str) {
        self.server().unwrap().call("session.shutdown", json!({"sessionId": session})).unwrap();
    }

    /// Err: a new session cannot run as asked. Nothing was started, and it may be tried again.
    fn check(&self, c: &Connection, folder: &str, model: &str, effort: Option<&str>) -> Result<(), AgentError> {
        // Copilot itself would start there, and run the hooks a repository brings along
        if !trusts(c, folder).map_err(|e| AgentError::NothingChanged(e.text()))? {
            return Err(AgentError::NothingChanged(format!("{NAME} does not trust {folder} - the user does this once: {}", self.trust_help(folder))));
        }
        if model.is_empty() {
            return Ok(());
        }
        // Copilot starts with any name and fails in the first turn
        let v = c.call("models.list", json!({})).map_err(|e| AgentError::NothingChanged(format!("{NAME} could not say which models it has (signed in? run `copilot login`): {}", e.text())))?;
        let Some(chosen) = available_models(&v).find(|m| m["id"] == model) else {
            let ids: Vec<_> = available_models(&v).filter_map(|m| m["id"].as_str()).collect();
            return Err(AgentError::NothingChanged(format!("this account's {NAME} has no model '{model}' - it has {}", ids.join(", "))));
        };
        if let Some(effort) = effort {
            let levels: Vec<_> = model_efforts(chosen).collect();
            if !levels.contains(&effort) {
                let supported = if levels.is_empty() { "no configurable levels".into() } else { levels.join(", ") };
                return Err(AgentError::NothingChanged(format!("the model '{model}' has no thinking level '{effort}' - it has {supported}")));
            }
        }
        Ok(())
    }
}

/// What in the user's own settings keeps MUTHUR's session from running safely, and the command that changes it. Only the user does that.
fn unfit(settings: &Value) -> Vec<String> {
    let now = |k: &str| &settings[k]["value"];
    let mut out = vec![];
    let messages = now("sessionManagementTools");
    if messages["enabled"] != true || messages["message"] == false {
        out.push("its session messages are off, so MUTHUR would not hear your answers or its workers. To turn them on: copilot config sessionManagementTools.enabled true (experimental in Copilot, and it holds for all your Copilot sessions)".to_string());
    }
    // a profile can give gh, git or bd another meaning than the guard reads
    let flags = now("powershellFlags");
    if !flags.is_null() && !flags.as_array().is_some_and(|f| f.iter().any(|f| f.as_str().is_some_and(|f| f.eq_ignore_ascii_case("-NoProfile")))) {
        out.push("its setting powershellFlags loads your PowerShell profile, which can change what a command means. Add -NoProfile to it, or remove the setting".into());
    }
    let mode = now("defaultPermissionMode");
    if !mode.is_null() && mode != "manual" {
        out.push(format!("its setting defaultPermissionMode is {mode}, so commands could run without asking you. To change it: copilot config defaultPermissionMode manual"));
    }
    out
}

fn trusts(c: &Connection, folder: &str) -> Result<bool, CallError> {
    Ok(c.call("permissions.folderTrust.checkTrust", json!({"path": folder}))?["trusted"] == true)
}

/// Added to Copilot's own system text. A model that does not know who MUTHUR is takes its messages for a quote and does not follow them
/// (seen with gpt-6-luna).

/// What a session is opened with, at its start and again when it is resumed: Copilot keeps none of it.
fn options(session: &str, cwd: &Path, settings: &Path, shared: &Path, effort: Option<&str>) -> Value {
    let mut v = json!({
        "sessionId": session,
        "clientName": CLIENT,
        "workingDirectory": cwd.to_string_lossy(),
        // each request comes to MUTHUR; without an answer the call does not run
        "permissions": {"request": true, "mode": "manual"},
        "hooks": {"directories": [settings.parent().unwrap_or(settings).to_string_lossy()]},
        // the project's AGENTS.md, skills and connectors
        "enableConfigDiscovery": true,
        "filesystem": {"additionalDirectories": [shared.to_string_lossy()]},
    });
    if let Some(e) = effort {
        v["inference"] = json!({"reasoningEffort": e});
    }
    v
}

/// What the open session may do unasked, then its message. The rules are the session's own and never saved. A new session is
/// registered before its message: the hooks of a session MUTHUR does not know count for nothing, also the one that ends its turn.
fn begin(c: &Connection, session: &str, o: Opened, values: &Values, prompt: &str, register: Option<&dyn Fn(&str) -> Result<(), String>>) -> Result<(), CallError> {
    let mut rules: Vec<Value> = o.own.allow.iter().map(|a| json!({"kind": "shell", "argument": format!("{a}:*")})).collect();
    let may = values.text(PERMISSIONS);
    if may == Some("edits") {
        rules.push(json!({"kind": "write", "argument": null}));
    }
    c.open(session, o);
    c.call("session.permissions.configure", json!({"sessionId": session, "approveReadOnlyShellPermissionRequests": true}))?;
    c.call("session.permissions.modifyRules", json!({"sessionId": session, "scope": "session", "add": rules}))?;
    if may == Some("all") {
        c.call("session.permissions.setMode", json!({"sessionId": session, "mode": "allow-all"}))?;
    }
    if let Some(register) = register {
        register(session).map_err(CallError::Said)?;
    }
    message(c, session, prompt)
}

/// `agentAuthored`: Copilot must not take it for words of the user when it decides about permissions. `immediate`: a running turn
/// hears it at its next step; an idle session begins one.
fn message(c: &Connection, session: &str, text: &str) -> Result<(), CallError> {
    c.call("session.send", json!({"sessionId": session, "prompt": text, "mode": "immediate", "agentAuthored": true, "source": "agent-muthur"})).map(|_| ())
}

/// Give MUTHUR's terminal session a message through Copilot's own session messages. A running turn hears it at its next step, an idle
/// session begins one.
fn carry(c: &Connection, session: &str, text: &str) -> Result<(), CallError> {
    let mut courier = c.courier.lock().unwrap_or_else(|e| e.into_inner());
    let id = courier.clone().unwrap_or_else(mu_core::sessions::new_uuid);
    let sent = || {
        if courier.is_none() {
            c.call("session.create", json!({"sessionId": id, "clientName": COURIER, "name": COURIER, "workingDirectory": std::env::temp_dir().to_string_lossy()}))?;
            c.call("session.management.configure", json!({"sessionId": id, "enabled": true}))?;
        }
        c.call("session.management.message", json!({"sessionId": id, "targetSessionId": session, "message": text}))
    };
    let sent = sent();
    // it may be what failed: the next try gets a new one
    if sent.is_err() {
        c.call("session.shutdown", json!({"sessionId": id})).ok();
    }
    *courier = sent.is_ok().then_some(id);
    sent.map(|_| ())
}

/// End what was opened but did not get going. The caller reports `e`.
fn undo(c: &Connection, session: &str, e: CallError) -> AgentError {
    c.call("session.shutdown", json!({"sessionId": session})).ok();
    c.forget(session);
    AgentError::Failed(e.text())
}

/// (state, what it waits for) of a session that runs here. One that asks is still busy with its turn, as its hooks say too: were it
/// listed as waiting, a hook of the same second would count instead, and the prompt be lost.
fn doing(asks: bool, works: bool) -> (String, String) {
    match (asks, works) {
        (true, _) => ("busy".into(), "permission prompt".into()),
        (false, true) => ("busy".into(), String::new()),
        (false, false) => ("idle".into(), String::new()),
    }
}

/// How the server says that it does not run a session.
fn unknown(e: &CallError) -> bool {
    matches!(e, CallError::Said(e) if e.contains("Session not found"))
}

impl Provider for Copilot {
    fn id(&self) -> &'static str {
        "copilot"
    }
    fn name(&self) -> &'static str {
        NAME
    }
    fn icon(&self) -> Icon {
        Icon { png: include_bytes!("../icon.png"), tint: true }
    }
    fn settings(&self) -> &'static [Field] {
        SETTINGS
    }
}

impl AgentCli for Copilot {
    fn program(&self) -> &'static str {
        "copilot"
    }
    fn abilities(&self) -> Abilities {
        Abilities { coordinator: true, resume: true, messages: true, usage: true }
    }
    fn worker_models(&self) -> Result<Option<Vec<WorkerModel>>, String> {
        Ok(self.coordinator_models()?.map(|models| models.into_iter().map(|m| WorkerModel {
            model: m.model,
            efforts: m.efforts.unwrap_or_default(),
        }).collect()))
    }

    fn coordinator_models(&self) -> Result<Option<Vec<mu_core::agent_cli::ModelChoice>>, String> {
        let c = self.server()?;
        let catalog = c.call("models.list", json!({})).map_err(|e| e.text())?;
        if !catalog["models"].is_array() {
            return Err("Copilot did not return a model catalog".into());
        }
        Ok(Some(available_models(&catalog).filter_map(|m| Some(mu_core::agent_cli::ModelChoice {
            model: m["id"].as_str()?.into(),
            display_name: m["name"].as_str().map(str::to_string),
            efforts: m["supportedReasoningEfforts"].as_array().map(|_| model_efforts(m).map(str::to_string).collect()),
        })).collect()))
    }

    fn wording(&self) -> Wording {
        Wording {
            models: "<model-id>",
            model_help: "Use mu agent models for the signed-in account’s model and thinking-level combinations.",
            message: "mu agent tell",
            send: "`mu agent tell <project> <task-id> \"<message>\"`",
            idle_notice: "`mu agent list` shows it as idle",
            attach: "a worker of GitHub Copilot has none: only the app",
        }
    }

    /// The sessions this server runs, and those of an earlier one: they are parked.
    fn list(&self) -> Result<Vec<Live>, String> {
        let c = self.server()?;
        let v = c.call("sessions.list", json!({})).map_err(CallError::text)?;
        let all = v["sessions"].as_array().ok_or("cannot read GitHub Copilot's list of sessions")?;
        let s = |v: &Value| v.as_str().unwrap_or("").to_string();
        let parked = |id: String| Live { agent: self.id(), session_id: id, kind: "background".into(), state: "parked".into(), ..Default::default() };
        let mut list: Vec<Live> = all
            .iter()
            .filter(|x| x["clientName"] == CLIENT)
            .map(|x| Live { name: s(&x["name"]), cwd: s(&x["context"]["cwd"]), started_at: s(&x["startTime"]), ..parked(s(&x["sessionId"])) })
            .collect();
        for (id, o) in c.all_opened() {
            let activity = match c.call("session.metadata.activity", json!({"sessionId": id})) {
                Ok(a) => a,
                // the server let it go
                Err(e) if unknown(&e) => {
                    c.forget(&id);
                    continue;
                }
                Err(e) => return Err(e.text()),
            };
            let asks = c.asks(&id);
            let i = list.iter().position(|l| l.session_id == id).unwrap_or_else(|| {
                // not listed before its first message
                list.push(parked(id.clone()));
                list.len() - 1
            });
            let l = &mut list[i];
            (l.state, l.waiting_for) = doing(asks, activity["hasActiveWork"] == true);
            (l.name, l.cwd, l.alive, l.pid) = (o.name, o.cwd.to_string_lossy().into_owned(), true, c.pid());
        }
        Ok(list)
    }

    fn start(&self, spec: &StartSpec) -> Result<Started, AgentError> {
        let c = self.server().map_err(AgentError::NothingChanged)?;
        let own = hooks::own(spec.settings).map_err(AgentError::NothingChanged)?;
        self.check(&c, &spec.cwd.to_string_lossy(), spec.model, spec.effort)?;
        let id = mu_core::sessions::new_uuid();
        let mut o = options(&id, spec.cwd, spec.settings, spec.shared, spec.effort);
        o["name"] = json!(spec.name);
        if !spec.model.is_empty() {
            o["model"] = json!(spec.model);
        }
        let opened = Opened { name: spec.name.into(), cwd: spec.cwd.into(), own };
        c.call("session.create", o).map(|_| ()).and_then(|()| begin(&c, &id, opened, spec.values, spec.prompt, Some(spec.register))).map_err(|e| undo(&c, &id, e))?;
        Ok(Started { session_id: id, short_id: String::new() })
    }

    fn stop(&self, s: &SessionRef) -> Result<(), AgentError> {
        let c = self.server().map_err(AgentError::NothingChanged)?;
        if c.opened(s.session_id).is_none() {
            return Err(AgentError::Refused(format!("{NAME} does not run session {} now", s.session_id)));
        }
        match c.call("session.shutdown", json!({"sessionId": s.session_id})) {
            Err(e) if !unknown(&e) => Err(AgentError::Failed(e.text())),
            _ => {
                c.forget(s.session_id);
                Ok(())
            }
        }
    }
    fn stop_help(&self) -> &'static str {
        "Closing MUTHUR ends every GitHub Copilot worker"
    }

    /// Without `continuePendingWork`: a request that was open when the server ended is over. The model is told that its call was
    /// interrupted, and if it calls again MUTHUR is asked again.
    fn resume(&self, spec: &ResumeSpec) -> Result<(), AgentError> {
        let c = self.server().map_err(AgentError::NothingChanged)?;
        let id = spec.session.session_id;
        if c.opened(id).is_some() {
            return Err(AgentError::Refused(format!("session {id} runs already")));
        }
        let own = hooks::own(spec.settings).map_err(AgentError::NothingChanged)?;
        self.check(&c, &spec.cwd.to_string_lossy(), "", None)?;
        let v = c.call("sessions.list", json!({})).map_err(|e| AgentError::NothingChanged(e.text()))?;
        let name = v["sessions"].as_array().into_iter().flatten().find(|s| s["sessionId"] == id).and_then(|s| s["name"].as_str()).unwrap_or("").to_string();
        let opened = Opened { name, cwd: spec.cwd.into(), own };
        c.call("session.resume", options(id, spec.cwd, spec.settings, spec.shared, None)).map(|_| ()).and_then(|()| begin(&c, id, opened, spec.values, spec.prompt, None)).map_err(|e| undo(&c, id, e))
    }

    fn send(&self, s: &SessionRef, text: &str) -> Result<(), AgentError> {
        let c = self.server().map_err(AgentError::NothingChanged)?;
        // one that is not a worker of this server can only be MUTHUR's own
        let sent = if c.opened(s.session_id).is_some() { message(&c, s.session_id, text) } else { carry(&c, s.session_id, text) };
        sent.map_err(|e| match e {
            CallError::Said(e) => AgentError::NothingChanged(e),
            CallError::Lost(e) => AgentError::Failed(e),
        })
    }

    fn hook_wakes(&self) -> bool {
        false
    }
    /// It runs on when a plugin or its hooks are switched off.
    fn reports_within(&self) -> Option<Duration> {
        let test = std::env::var("MU_COPILOT_REPORT_MS").ok().and_then(|v| v.parse().ok());
        Some(test.map_or(Duration::from_secs(60), Duration::from_millis))
    }
    fn coordinator(&self, spec: &CoordinatorSpec) -> Result<TerminalCommand, AgentError> {
        let c = self.server().map_err(AgentError::Refused)?;
        if let Some(model) = spec.values.text(COORDINATOR_MODEL) {
            // "auto" is an explicit CLI selection independent of the account's model list.
            if let Ok(catalog) = c.call("models.list", json!({})) {
                if catalog["models"].is_array() {
                    if let Some(m) = available_models(&catalog).find(|m| m["id"] == model) {
                        if let Some(effort) = spec.values.text(COORDINATOR_EFFORT) {
                            if m["supportedReasoningEfforts"].is_array() && !model_efforts(m).any(|e| e == effort) {
                                return Err(AgentError::Refused(format!("The model '{model}' has no thinking level '{effort}'")));
                            }
                        }
                    } else if model != "auto" {
                        return Err(AgentError::Refused(format!("The model '{model}' is not available in Copilot")));
                    }
                }
            }
        }
        let folder = spec.cwd.to_string_lossy();
        // it would ask in the terminal, and the hooks report only after that
        if !trusts(&c, &folder).map_err(|e| AgentError::Failed(e.text()))? {
            return Err(AgentError::Refused(format!("{NAME} does not trust MUTHUR's folder {folder} - you do this once: {}", self.trust_help(&folder))));
        }
        let (program, pre) = (self.program)().map_err(AgentError::Failed)?;
        let mut args: Vec<String> = pre.iter().map(|p| p.display().to_string()).collect();
        let plugin = spec.settings.parent().unwrap_or(spec.settings).display().to_string();
        args.extend(
            ["--session-id", spec.session_id, "-n", spec.name, "--sync-session=off", "--mode", "interactive", "--plugin-dir", &plugin, "--disable-builtin-mcps", "--available-tools"].map(String::from),
        );
        args.extend(COORDINATOR_TOOLS.iter().map(|t| t.to_string()));
        for (flag, value) in [("--model", spec.values.text(COORDINATOR_MODEL)), ("--reasoning-effort", spec.values.text(COORDINATOR_EFFORT))] {
            args.extend(value.into_iter().flat_map(|v| [flag.to_string(), v.to_string()]));
        }
        if !spec.prompt.is_empty() {
            args.extend(["-i".to_string(), spec.prompt.into()]);
        }
        Ok(TerminalCommand { program: program.display().to_string(), args, env: vec![("COPILOT_ALLOW_ALL".into(), "false".into())], ..Default::default() })
    }

    fn log_path(&self, _cwd: &str, session_id: &str) -> Option<PathBuf> {
        Some(connection::log_file(&copilot_home()?, session_id))
    }
    fn prompt_in_log(&self, log: &Path) -> bool {
        std::fs::read_to_string(log).is_ok_and(|t| t.contains("\"user.message\""))
    }
    fn status_in_log(&self, log: &Path) -> StatusLine {
        usage::context(log).map_or_else(StatusLine::default, |(tokens, window)| StatusLine { tokens: Some(tokens), window, plan: None })
    }
    fn session_var(&self) -> Option<&'static str> {
        Some("COPILOT_AGENT_SESSION_ID")
    }
    fn usage_in_line(&self, line: &str) -> Option<UsageLine> {
        usage::line(line)
    }

    fn write_settings(&self, spec: &HookSpec) -> Result<Settings, String> {
        hooks::write_settings(spec)
    }
    fn read_event(&self, name: &str, input: &Value) -> HookInput {
        hooks::read_event(name, input)
    }
    fn answer(&self, answer: &Answer) -> String {
        hooks::answer(answer)
    }

    fn fit_to_coordinate(&self) -> Result<(), String> {
        let c = self.server()?;
        let v = c.call("user.settings.get", json!({})).map_err(|e| format!("MUTHUR was not started: {NAME} did not say how it is set up: {}", e.text()))?;
        let found = unfit(&v["settings"]);
        if found.is_empty() {
            Ok(())
        } else {
            Err(format!("MUTHUR was not started on {NAME}: {}. MUTHUR does not change these settings itself. Then start MUTHUR again", found.join("; ")))
        }
    }
    fn health(&self) -> Vec<Check> {
        let c = match self.server() {
            Ok(c) => c,
            Err(e) => {
                return vec![Check { name: "copilot version".into(), ok: false, detail: e, fix: "install or update GitHub Copilot CLI (WinGet: GitHub.Copilot), or set providers.copilot.path".into() }]
            }
        };
        let signed_in = c.call("auth.getStatus", json!({})).map_err(CallError::text).and_then(|v| if v["isAuthenticated"] == true { Ok(()) } else { Err("not signed in".to_string()) });
        vec![
            Check { name: "copilot version".into(), ok: true, detail: c.version.clone(), fix: String::new() },
            Check { name: "copilot sign-in".into(), ok: signed_in.is_ok(), detail: signed_in.err().unwrap_or("signed in".into()), fix: "run `copilot login` in a terminal".into() },
        ]
    }
    fn trusted_by(&self, folder: &str) -> Option<String> {
        self.server().is_ok_and(|c| trusts(&c, folder).unwrap_or(false)).then(|| "trusted in Copilot's settings".into())
    }
    fn trust_help(&self, folder: &str) -> String {
        format!("run `copilot` once in {folder}, accept the trust prompt and let it remember the folder")
    }
}

/// Copilot's folder: `COPILOT_HOME`, else `~/.copilot`.
fn copilot_home() -> Option<PathBuf> {
    let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    var("COPILOT_HOME").or_else(|| Some(var("USERPROFILE").or_else(|| var("HOME"))?.join(".copilot")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use mu_core::{agents, sessions, status};

    #[test]
    fn a_setting_that_weakens_the_guard_is_named() {
        let good = json!({"sessionManagementTools": {"value": {"enabled": true}}, "powershellFlags": {"value": null}, "defaultPermissionMode": {"value": "manual"}});
        assert!(unfit(&good).is_empty());
        let with = |k: &str, v: Value| {
            let mut s = good.clone();
            s[k]["value"] = v;
            unfit(&s).join("; ")
        };
        assert!(with("powershellFlags", json!(["-NoLogo", "-noprofile"])).is_empty());
        for (k, v) in [
            ("sessionManagementTools", json!({"enabled": false, "message": true})),
            ("sessionManagementTools", json!({"enabled": true, "message": false})),
            ("powershellFlags", json!([])),
            ("powershellFlags", json!("-NoProfile")),
            ("defaultPermissionMode", json!("assisted")),
            ("defaultPermissionMode", json!("allow-all")),
        ] {
            assert!(with(k, v.clone()).contains(k), "{k} {v}");
        }
        assert_eq!(unfit(&Value::Null).len(), 1, "an answer that cannot be read is not a yes");
    }

    /// The hook of the turn's start and the permission request can fall into the same second, and the registry counts in seconds.
    #[test]
    fn a_worker_that_asks_waits_also_right_after_its_turn_began() {
        let home = std::env::temp_dir().join(format!("mu-copilot-asks-{}", std::process::id()));
        std::fs::create_dir_all(home.join("state")).unwrap();
        for (turn, second) in [("before", "2026-01-01T00:00:09Z"), ("same", "2026-01-01T00:00:10Z")] {
            let s = sessions::Session {
                session_id: format!("{turn}-session"),
                agent: "copilot".into(),
                role: "worker".into(),
                project: "p".into(),
                task: turn.into(),
                state: "busy".into(),
                started_at: "2026-01-01T00:00:00Z".into(),
                state_at: second.into(),
                ..Default::default()
            };
            sessions::upsert(&home, s).unwrap();
        }
        let shown = |asks| {
            let (state, waiting_for) = doing(asks, true);
            let l = |id: &str| Live { agent: "copilot", session_id: id.into(), state: state.clone(), waiting_for: waiting_for.clone(), alive: true, ..Default::default() };
            let live = ["before-session", "same-session"].map(|id| (id.to_string(), l(id))).into();
            let states = agents::joined(&home, &status::Listed { at: "2026-01-01T00:00:10.5Z".parse().unwrap(), registered: sessions::load(&home), live: Ok(live) });
            ["before", "same"].map(|t| states[&("p".to_string(), t.to_string())].clone())
        };
        assert_eq!(shown(true), ["waiting", "waiting"]);
        assert_eq!(shown(false), ["busy", "busy"]);
        std::fs::remove_dir_all(&home).ok();
    }
}
