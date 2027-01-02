//! OpenAI Codex CLI as MUTHUR's agent CLI, through its server (`codex app-server`, which Codex calls experimental). Everything MUTHUR
//! knows about Codex's sessions, sandbox, permission requests, trust, hooks, logs and token usage is here.
//!
//! Workers run in that server. What protects them is what each is started with: it only reads, or changes files in its folder, and
//! everything else asks the user over the connection. MUTHUR's own session is a `codex` in the app's terminal with MUTHUR's hooks and
//! guard, which the user has to trust once in Codex. Before each start MUTHUR looks whether that trust and every switch it relies on
//! really count. Seen only offline, with a made-up model; never with a real account.
// icon.png: a prompt in a frame, drawn for MUTHUR
mod connection;
mod hooks;
mod usage;

use connection::{text_of, CallError, Connection, Opened, Version, CLIENT, TERMINAL};
use hooks::Standing;
use mu_core::agent_cli::*;
use mu_core::provider::{Field, Icon, Kind, Provider, Values};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// A program and what comes before its arguments, as `mu_core::resolve` gives it.
pub type Program = (PathBuf, Vec<PathBuf>);

/// What is kept while MUTHUR runs.
#[derive(Default)]
pub struct Server {
    /// The running server, once there is one.
    workers: Mutex<Option<Arc<Connection>>>,
    /// The id of MUTHUR's session in the terminal.
    terminal: Mutex<String>,
    /// While the user is asked to trust MUTHUR's hooks.
    trust: Mutex<Option<Trust>>,
    /// Messages to the terminal without an answer: (session, text, id). It is not known whether Codex took them.
    unsure: Mutex<Vec<(String, String, String)>>,
}

/// What says whether the user has trusted MUTHUR's hooks by now.
struct Trust {
    server: Arc<Connection>,
    flags: Vec<String>,
    commands: Vec<String>,
    cwd: PathBuf,
    asked: Instant,
}

/// When nobody has asked for this long, the user has left the terminal.
const TRUST_IDLE: Duration = Duration::from_secs(15);

fn end_when_left(held: &'static Server) {
    std::thread::spawn(move || loop {
        std::thread::sleep(TRUST_IDLE / 5);
        match lock(&held.trust).as_ref() {
            Some(t) if t.server.runs() && t.asked.elapsed() < TRUST_IDLE => {}
            // asked again, it is started again
            Some(t) => return t.server.quit(),
            None => return,
        }
    });
}

impl Server {
    pub const fn none() -> Server {
        Server { workers: Mutex::new(None), terminal: Mutex::new(String::new()), trust: Mutex::new(None), unsure: Mutex::new(vec![]) }
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// `program`: which one to start, `server`: where it is kept while it runs, from the first use on (the tests name others).
pub struct Codex {
    pub program: fn() -> Result<Program, String>,
    pub server: fn() -> &'static Server,
}

pub const CODEX: Codex = Codex { program: installed, server: shared };

fn shared() -> &'static Server {
    static SERVER: Server = Server::none();
    &SERVER
}

const NAME: &str = "OpenAI Codex";
const PERMISSIONS: &str = "permissions";

/// Codex's features that no session of MUTHUR has. With the first one a model types into a program that runs, which asks nobody; the
/// second starts sessions MUTHUR does not know; the third works on without a turn that MUTHUR sees.
const OFF: [&str; 3] = ["unified_exec_tty", "multi_agent", "goals"];

const MODELS: Kind = Kind::Choice { options: &[], other: true };
const LEVELS: Kind = Kind::Choice { options: &[], other: true };

const SETTINGS: &[Field] = &[
    Field::new(
        PERMISSIONS,
        "Worker permissions",
        "Default (default) and Edit (edits) allow workspace edits. Checkout (checkout) also allows linked workers to edit the registered main checkout, including its source, shared Beads database and sibling worktrees. Ask (ask) allows read-only work. Committing, pushing and network access always ask.",
        Kind::Choice { options: &["default", "ask", "edits", "checkout"], other: false },
    )
    .default("default"),
    Field::new(COORDINATOR_MODEL, "MUTHUR's model", "The model of the MUTHUR session, by its id in Codex, from its next start on. Not set: the one chosen in Codex.", MODELS).check(model_id),
    Field::new(COORDINATOR_EFFORT, "MUTHUR's thinking level", "The thinking level of the MUTHUR session, from its next start on. Not set: the one chosen in Codex.", LEVELS).check(model_id),
    Field::new(PATH, "Program", "The full path of Codex's program. Not set: the codex found on PATH, else the one OpenAI's installer put in its folder.", Kind::File),
];

fn model_id(m: &str) -> Result<(), String> {
    if !m.is_empty() && !m.starts_with('-') && m.chars().all(|c| c.is_ascii_alphanumeric() || "-._/:".contains(c)) {
        Ok(())
    } else {
        Err(format!("'{m}' is no model id"))
    }
}

/// The program to run. OpenAI's installer may leave it off PATH.
fn installed() -> Result<Program, String> {
    let name = program_file(&CODEX);
    let found = mu_core::resolve(&name);
    let by_name = name == CODEX.program() && std::env::var_os("MU_CODEX").is_none_or(|v| v.is_empty());
    let own = std::env::var_os("LOCALAPPDATA").filter(|_| by_name && found.is_err()).map(|d| PathBuf::from(d).join("Programs/OpenAI/Codex/bin"));
    own.and_then(|d| mu_core::platform::program_in(&d, &name)).map_or(found, Ok)
}

fn shown(v: Version) -> String {
    format!("{}.{}.{}", v.0, v.1, v.2)
}

/// What a session is opened with, at its start and again when it is resumed. It begins without any right to write: Codex takes a
/// folder in which a session may write from its start for one that the user trusts, and writes that into the user's settings.
/// The right to write comes with each message (`message`).
fn options(c: &Connection, cwd: &Path) -> Result<Value, CallError> {
    // rules in a trusted folder let commands run outside the sandbox unasked, and anybody who can write to the repository can
    // write them. So no folder is trusted for this session; what the user's settings say stays as it is.
    let set = c.call("config/read", json!({"cwd": text_of(cwd)}))?;
    let folders = set["config"]["projects"].as_object().into_iter().flatten().map(|(k, _)| (k.clone(), json!({"trust_level": "untrusted"}))).collect();
    Ok(json!({
        "cwd": text_of(cwd),
        "approvalPolicy": "on-request",
        // else Codex may let a model of its own decide
        "approvalsReviewer": "user",
        "sandbox": "read-only",
        "config": {
            "projects": Value::Object(folders),
            // the user's own settings could open more
            "sandbox_workspace_write": {"writable_roots": [], "network_access": false},
            // their requests and tokens would come from sessions MUTHUR does not know
            "agents.enabled": false,
            "features": OFF.iter().map(|f| (f.to_string(), json!(false))).collect::<serde_json::Map<_, _>>(),
            // a session that MUTHUR lets go ends at once, with everything it started
            "thread_unload_delay_secs": 0,
        },
    }))
}

/// Grant only the registered project, and only to a worker Git lists in that checkout.
fn writable_roots(values: &Values, workspace: &str, cwd: &Path) -> Result<Vec<PathBuf>, String> {
    if values.text(PERMISSIONS) != Some("checkout") {
        return Ok(vec![]);
    }
    let canonical = mu_core::paths::canonical;
    let project = canonical(Path::new(workspace))?;
    let worker = canonical(cwd)?;
    if project == worker {
        return Ok(vec![]);
    }
    let list = mu_core::run_raw("git", &["-C", workspace, "worktree", "list", "--porcelain", "-z"])?;
    let mut trees = list.split('\0').filter_map(|field| field.strip_prefix("worktree ")).map(|p| canonical(Path::new(p)));
    if trees.next() != Some(Ok(project.clone())) || !worker.starts_with(&project) || !trees.any(|tree| tree == Ok(worker.clone())) {
        return Err(format!("Cannot verify {} as a linked worktree of the main checkout {}", worker.display(), project.display()));
    }
    let common = mu_core::run_in("git", &["rev-parse", "--path-format=absolute", "--git-common-dir"], &worker)?;
    let main_common = mu_core::run_in("git", &["rev-parse", "--path-format=absolute", "--git-common-dir"], &project)?;
    if canonical(Path::new(common.trim_end()))? != canonical(Path::new(main_common.trim_end()))? {
        return Err(format!("The Git common directory of {} differs from the registered project", worker.display()));
    }
    Ok(vec![project])
}

/// Err: Codex says that the session may do more unasked than MUTHUR said.
fn holds(v: &Value, writes: bool, roots: &[PathBuf]) -> Result<(), String> {
    let s = &v["sandbox"];
    let closed = |k: &str| s[k].is_null() || s[k] == false;
    let sandbox = match s["type"].as_str() {
        Some("readOnly") => roots.is_empty() && closed("networkAccess"),
        Some("workspaceWrite") => writes && closed("networkAccess") && ((roots.is_empty() && s["writableRoots"].is_null()) || s["writableRoots"] == json!(roots)),
        _ => false,
    };
    if sandbox && v["approvalPolicy"] == "on-request" && v["approvalsReviewer"] == "user" {
        return Ok(());
    }
    Err(format!("{NAME} did not take over MUTHUR's limits for the session (sandbox {s}, approval policy {}, reviewer {}). It was ended", v["approvalPolicy"], v["approvalsReviewer"]))
}

/// Err: one of the switches is not off, or Codex does not know it. `of`: the session, or nothing for the server's own flags.
fn switched_off(c: &Connection, of: Value) -> Result<(), String> {
    let all = pages(c, "experimentalFeature/list", of).map_err(CallError::text)?;
    let left: Vec<&str> = OFF.into_iter().filter(|f| !all.iter().any(|x| x["name"] == *f && x["enabled"] == false)).collect();
    if left.is_empty() {
        Ok(())
    } else {
        Err(format!("{NAME} did not switch off {}, and without that MUTHUR could not check everything the session does", left.join(", ")))
    }
}

/// Added to Codex's own instructions for MUTHUR's session; the rest is in the AGENTS.md of its folder, which Codex reads itself.
const HOW: &str = "Commands of mu, of the task system and of the code host need the network or write outside the sandbox: run each of them with escalated permissions (sandbox_permissions: require_escalated). MUTHUR's guard answers the permission request where it can; else the user does. Run one plain command in each call and leave the shell and the working folder as they are.";

/// The flags of MUTHUR's session, and the commands of its hooks. Everything it relies on is in them, so nothing is written into the
/// user's settings, and no other session has it.
fn terminal_flags(cwd: &Path, settings: &Path) -> Result<(Vec<String>, Vec<String>), String> {
    let (hooks, commands) = hooks::flags(settings)?;
    let how = format!(
        "{HOW} For status, inbox, agent list and task list, prefer the installed client at {:?} rather than looking it up on PATH. MUTHUR's local Codex rules name that exact executable.",
        hooks::packaged_client(cwd)
    );
    let mut set = vec![
        // only MUTHUR's own folder counts, no folder above it. It is said to be trusted here, else Codex asks at every start
        "project_root_markers=[]".to_string(),
        format!("projects={{{}={{trust_level=\"trusted\"}}}}", hooks::text(&text_of(cwd))),
        "sandbox_mode=\"read-only\"".into(),
        "approval_policy=\"on-request\"".into(),
        "approvals_reviewer=\"user\"".into(),
        "agents.enabled=false".into(),
        "web_search=\"disabled\"".into(),
        // the server that opens the conversation lets go of it at once
        "thread_unload_delay_secs=0".into(),
        format!("developer_instructions={}", hooks::text(&how)),
    ];
    set.extend(hooks);
    let mut flags: Vec<String> = OFF.iter().flat_map(|f| ["--disable".to_string(), f.to_string()]).collect();
    flags.extend(set.into_iter().flat_map(|s| ["-c".to_string(), s]));
    Ok((flags, commands))
}

/// Err: what the flags of MUTHUR's session come to is not what they say.
fn takes_over(config: &Value) -> Result<(), String> {
    let want = [
        ("/sandbox_mode", json!("read-only")),
        ("/approval_policy", json!("on-request")),
        ("/approvals_reviewer", json!("user")),
        ("/agents/enabled", json!(false)),
        ("/web_search", json!("disabled")),
    ];
    let left: Vec<String> = want.iter().filter(|(k, v)| config.pointer(k) != Some(v)).map(|(k, _)| k[1..].replace('/', ".")).collect();
    if left.is_empty() {
        Ok(())
    } else {
        Err(format!("{NAME} did not take over MUTHUR's settings for {}", left.join(", ")))
    }
}

/// Nothing can be asked of a model here, so nothing can be done in it but to trust the hooks.
const NO_MODEL: [&str; 4] =
    ["-c", "model_provider=\"mu_none\"", "-c", "model_providers.mu_none={name=\"none\",base_url=\"http://127.0.0.1:9/v1\",wire_api=\"responses\",request_max_retries=0,stream_max_retries=0}"];

const TRUST: &str = "OpenAI Codex runs MUTHUR's hooks only once you trust them, and without them nothing would check what MUTHUR does. In the terminal below choose \"Trust all and continue\", or look at them first. MUTHUR starts by itself then. Codex asks again after an update of MUTHUR that changes them.";

/// Give the session a message with its limits, all of them each time. A running turn hears it at its next step; an idle session begins one.
fn message(c: &Connection, session: &str, writes: bool, roots: &[PathBuf], effort: Option<&str>, text: &str) -> Result<(), CallError> {
    let sandbox = if writes {
        json!({"type": "workspaceWrite", "writableRoots": roots, "networkAccess": false, "excludeTmpdirEnvVar": false, "excludeSlashTmp": false})
    } else {
        json!({"type": "readOnly", "networkAccess": false})
    };
    let mut p = json!({"threadId": session, "input": [{"type": "text", "text": text}], "approvalPolicy": "on-request", "approvalsReviewer": "user", "sandboxPolicy": sandbox});
    if let Some(e) = effort {
        p["effort"] = json!(e);
    }
    c.call("turn/start", p)?;
    // for a session that runs this changes nothing: it says what counts there now
    let now = c.call("thread/resume", json!({"threadId": session, "excludeTurns": true}))?;
    holds(&now, writes, roots).map_err(|e| {
        c.close(session).ok();
        CallError::Lost(e)
    })
}

fn iso(secs: &Value) -> String {
    secs.as_i64().and_then(|s| jiff::Timestamp::from_second(s).ok()).map(|t| t.to_string()).unwrap_or_default()
}

impl Codex {
    fn server(&self) -> Result<Arc<Connection>, String> {
        let mut held = lock(&(self.server)().workers);
        if let Some(c) = held.as_ref().filter(|c| c.runs()) {
            return Ok(c.clone());
        }
        let c = Connection::start((self.program)()?, CLIENT, &[], true)?;
        *held = Some(c.clone());
        Ok(c)
    }

    /// Start MUTHUR's conversation on `c`, a server with the flags of its terminal, and let go of it. Its id.
    fn open_terminal(&self, c: &Connection, spec: &CoordinatorSpec) -> Result<String, String> {
        let v = c.call("thread/start", json!({"cwd": text_of(spec.cwd)})).map_err(CallError::text)?;
        let id = v["thread"]["id"].as_str().filter(|i| !i.is_empty()).ok_or_else(|| format!("{NAME} does not say which session it opened"))?.to_string();
        c.open(&id, Opened { cwd: spec.cwd.into(), ..Default::default() });
        holds(&v, false, &[])?;
        // only one with a name is on disk before its first message
        c.call("thread/name/set", json!({"threadId": id, "name": spec.name})).and_then(|_| c.close(&id)).map_err(CallError::text)?;
        Ok(id)
    }

    /// End a session as the server does with one it lets go. For the contract test.
    #[doc(hidden)]
    pub fn retire(&self, session: &str) {
        self.server().unwrap().close(session).unwrap();
    }

    /// Give MUTHUR's session in the terminal a message: Codex hands it over once the turn that runs is over. One that got no answer is
    /// looked for before it is sent again.
    fn queue(&self, session: &str, text: &str) -> Result<(), AgentError> {
        let mut unsure = lock(&(self.server)().unsure);
        let c = (self.program)().and_then(|p| Connection::start(p, TERMINAL, &[], false)).map_err(AgentError::NothingChanged)?;
        let mut send = || {
            if let Some(i) = unsure.iter().position(|(s, t, _)| s == session && t == text) {
                let came = self.has_message(&c, session, &unsure[i].2).map_err(|e| AgentError::Failed(e.text()))?;
                unsure.remove(i);
                if came {
                    return Ok(());
                }
            }
            let id = mu_core::sessions::new_uuid();
            match c.call("thread/queue/add", json!({"threadId": session, "clientUserMessageId": id, "input": [{"type": "text", "text": text}]})) {
                Ok(_) => Ok(()),
                Err(CallError::Said(e)) => Err(AgentError::NothingChanged(e)),
                Err(CallError::Lost(e)) => {
                    unsure.push((session.into(), text.into(), id));
                    Err(AgentError::Failed(format!("it is not known whether {NAME} took the message: {e}")))
                }
            }
        };
        let sent = send();
        c.quit();
        sent
    }

    /// Does the message `id` wait for the session, or has the session had it?
    fn has_message(&self, c: &Connection, session: &str, id: &str) -> Result<bool, CallError> {
        let waits = pages(c, "thread/queue/list", json!({"threadId": session}))?.iter().any(|m| m["clientUserMessageId"] == id);
        Ok(waits || usage::log_file(&c.home, session).and_then(|f| std::fs::read_to_string(f).ok()).is_some_and(|t| t.contains(id)))
    }

    /// Err: no session can run as asked. Nothing was started, and it may be tried again.
    fn check(&self, c: &Connection, model: &str, effort: Option<&str>) -> Result<(), String> {
        signed_in(c)?;
        has_model(c, model, effort)
    }

    /// What `start` and `resume` have in common once the session `v` is there: check it, then its first message.
    fn begin(
        &self,
        c: &Connection,
        v: &Value,
        mut o: Opened,
        values: &Values,
        effort: Option<&str>,
        prompt: &str,
        register: Option<&dyn Fn(&str) -> Result<(), String>>,
    ) -> Result<String, AgentError> {
        let id = v["thread"]["id"].as_str().unwrap_or("").to_string();
        if id.is_empty() {
            return Err(AgentError::Failed(format!("{NAME} does not say which session it opened")));
        }
        o.log = v["thread"]["path"].as_str().unwrap_or("").into();
        o.writes = matches!(values.text(PERMISSIONS), Some("default" | "edits" | "checkout"));
        let writes = o.writes;
        let roots = o.writable_roots.clone();
        c.open(&id, o);
        // nothing ran in it yet
        if let Err(e) = holds(v, false, &[]).and_then(|()| switched_off(c, json!({"threadId": id}))) {
            c.close(&id).ok();
            return Err(AgentError::NothingChanged(e));
        }
        let name = c.opened(&id).map(|o| o.name).unwrap_or_default();
        let named = if v["thread"]["name"] == name.as_str() { Ok(Value::Null) } else { c.call("thread/name/set", json!({"threadId": id, "name": name})) };
        let ready = named.map_err(|e| e.text()).and_then(|_| {
            if let Some(register) = register {
                register(&id)?;
            }
            Ok(())
        });
        ready.and_then(|_| message(c, &id, writes, &roots, effort, prompt).map_err(|e| e.text())).map_err(|e| {
            c.close(&id).ok();
            AgentError::Failed(e)
        })?;
        Ok(id)
    }
}

fn model_efforts(m: &Value) -> impl Iterator<Item = &str> {
    m["supportedReasoningEfforts"].as_array().into_iter().flatten().filter_map(|e| e["reasoningEffort"].as_str())
}

/// Err: this Codex does not have the model, or the model not this thinking level.
fn has_model(c: &Connection, model: &str, effort: Option<&str>) -> Result<(), String> {
    if model.is_empty() {
        return Ok(());
    }
    // Codex starts with any name and fails in the first turn
    let all = pages(c, "model/list", json!({"includeHidden": true})).map_err(CallError::text)?;
    let Some(m) = all.iter().find(|m| m["id"] == model || m["model"] == model) else {
        let ids: Vec<&str> = all.iter().filter(|m| m["hidden"] != true).filter_map(|m| m["id"].as_str()).collect();
        return Err(format!("this {NAME} has no model '{model}' - it has {}", ids.join(", ")));
    };
    let levels: Vec<&str> = model_efforts(m).collect();
    match effort {
        Some(e) if !levels.contains(&e) => Err(format!("the model '{model}' has no thinking level '{e}' - it has {}", levels.join(", "))),
        _ => Ok(()),
    }
}

fn trusted(c: &Connection, cwd: &Path, commands: &[String]) -> Result<Standing, String> {
    let listed = c.call("hooks/list", json!({"cwds": [text_of(cwd)]})).map_err(CallError::text)?;
    hooks::standing(&listed, commands).map_err(|e| format!("it would not run MUTHUR's hooks, so nothing would check what MUTHUR does: {e}"))
}

fn signed_in(c: &Connection) -> Result<(), String> {
    let v = c.call("account/read", json!({})).map_err(CallError::text)?;
    if v["requiresOpenaiAuth"] == true && v["account"].is_null() {
        Err(format!("{NAME} is not signed in - run `codex login`"))
    } else {
        Ok(())
    }
}

/// All entries of a listing. An answer that cannot be read is an error.
fn pages(c: &Connection, method: &str, mut p: Value) -> Result<Vec<Value>, CallError> {
    p["limit"] = json!(100);
    let mut all = vec![];
    loop {
        let v = c.call(method, p.clone())?;
        let data = v["data"].as_array().ok_or_else(|| CallError::Lost(format!("cannot read {NAME}'s answer to {method}")))?;
        all.extend(data.iter().cloned());
        let next = &v["nextCursor"];
        if next.is_null() || data.is_empty() || *next == p["cursor"] {
            return Ok(all);
        }
        p["cursor"] = next.clone();
    }
}

impl Provider for Codex {
    fn id(&self) -> &'static str {
        "codex"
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

impl AgentCli for Codex {
    fn program(&self) -> &'static str {
        "codex"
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
        signed_in(&c)?;
        let models = pages(&c, "model/list", json!({"includeHidden": false})).map_err(CallError::text)?;
        Ok(Some(models.iter().filter(|m| m["hidden"] != true).filter_map(|m| Some(mu_core::agent_cli::ModelChoice {
            model: m["id"].as_str()?.into(),
            display_name: m["displayName"].as_str().map(str::to_string),
            efforts: m["supportedReasoningEfforts"].as_array().map(|_| model_efforts(m).map(str::to_string).collect()),
        })).collect()))
    }

    fn wording(&self) -> Wording {
        Wording {
            models: "model-id",
            model_help: "Use mu agent models for the signed-in account’s model and thinking-level combinations.",
            message: "mu agent tell",
            send: "`mu agent tell <project> <task-id> \"<message>\"`",
            idle_notice: "`mu agent list` shows it as idle",
            attach: "a worker of OpenAI Codex has none: only the app",
        }
    }

    /// The sessions this server runs, and those of an earlier one: they are parked.
    fn list(&self) -> Result<Vec<Live>, String> {
        let c = self.server()?;
        let opened = c.all_opened();
        // of every model provider: without that field only the sessions of the one in use come
        let all = pages(&c, "thread/list", json!({"modelProviders": []})).map_err(CallError::text)?;
        let s = |v: &Value| v.as_str().unwrap_or("").to_string();
        let parked = |id: String| Live { agent: self.id(), session_id: id, kind: "background".into(), state: "parked".into(), ..Default::default() };
        let mut list: Vec<Live> =
            all.iter().filter(|t| t["originator"] == CLIENT).map(|t| Live { name: s(&t["name"]), cwd: s(&t["cwd"]), started_at: iso(&t["createdAt"]), ..parked(s(&t["id"])) }).collect();
        for (id, o) in opened {
            // not listed before its first message
            let i = list.iter().position(|l| l.session_id == id).unwrap_or_else(|| {
                list.push(parked(id.clone()));
                list.len() - 1
            });
            let l = &mut list[i];
            (l.state, l.waiting_for) = if c.asks(&id) {
                // its turn goes on. Any other state would count less than the turn that a hook reported in the same second
                ("busy".into(), "permission prompt".into())
            } else if o.turn.is_some() {
                ("busy".into(), String::new())
            } else {
                ("idle".into(), if o.failed.is_empty() { String::new() } else { format!("the last turn failed: {}", o.failed) })
            };
            (l.name, l.cwd, l.alive, l.pid) = (o.name, text_of(&o.cwd), true, c.pid());
        }
        Ok(list)
    }

    fn start(&self, spec: &StartSpec) -> Result<Started, AgentError> {
        let c = self.server().map_err(AgentError::NothingChanged)?;
        let own = hooks::own(spec.settings).map_err(AgentError::NothingChanged)?;
        self.check(&c, spec.model, spec.effort).map_err(AgentError::NothingChanged)?;
        let mut o = options(&c, spec.cwd).map_err(|e| AgentError::NothingChanged(e.text()))?;
        if !spec.model.is_empty() {
            o["model"] = json!(spec.model);
        }
        let writable_roots = writable_roots(spec.values, spec.workspace, spec.cwd).map_err(AgentError::NothingChanged)?;
        let v = c.call("thread/start", o).map_err(|e| match e {
            CallError::Said(e) => AgentError::NothingChanged(e),
            CallError::Lost(e) => AgentError::Failed(e),
        })?;
        let session_id =
            self.begin(&c, &v, Opened { name: spec.name.into(), cwd: spec.cwd.into(), writable_roots, own, ..Default::default() }, spec.values, spec.effort, spec.prompt, Some(spec.register))?;
        Ok(Started { session_id, short_id: String::new() })
    }

    fn stop(&self, s: &SessionRef) -> Result<(), AgentError> {
        let c = self.running(s)?;
        c.close(s.session_id).map_err(|e| AgentError::Failed(e.text()))
    }
    fn stop_help(&self) -> &'static str {
        "Closing MUTHUR ends every OpenAI Codex worker"
    }

    /// A request that was open when the server ended is over: Codex tells the model that its call was aborted, and if it calls
    /// again the user is asked again.
    fn resume(&self, spec: &ResumeSpec) -> Result<(), AgentError> {
        let c = self.server().map_err(AgentError::NothingChanged)?;
        let id = spec.session.session_id;
        if c.opened(id).is_some() {
            return Err(AgentError::Refused(format!("session {id} runs already")));
        }
        let own = hooks::own(spec.settings).map_err(AgentError::NothingChanged)?;
        // it keeps its model
        self.check(&c, "", None).map_err(AgentError::NothingChanged)?;
        let mut o = options(&c, spec.cwd).map_err(|e| AgentError::NothingChanged(e.text()))?;
        (o["threadId"], o["excludeTurns"]) = (json!(id), json!(true));
        let writable_roots = writable_roots(spec.values, spec.workspace, spec.cwd).map_err(AgentError::NothingChanged)?;
        let v = c.call("thread/resume", o).map_err(|e| match e {
            CallError::Said(e) => AgentError::NothingChanged(e),
            CallError::Lost(e) => AgentError::Failed(e),
        })?;
        let name = v["thread"]["name"].as_str().unwrap_or("").to_string();
        self.begin(&c, &v, Opened { name, cwd: spec.cwd.into(), writable_roots, own, ..Default::default() }, spec.values, None, spec.prompt, None).map(drop)
    }

    fn hook_wakes(&self) -> bool {
        false
    }
    fn reports_within(&self) -> Option<Duration> {
        let test = std::env::var("MU_CODEX_REPORT_MS").ok().and_then(|v| v.parse().ok());
        Some(test.map_or(Duration::from_secs(60), Duration::from_millis))
    }
    fn session_var(&self) -> Option<&'static str> {
        Some("CODEX_THREAD_ID")
    }
    fn fit_to_coordinate(&self) -> Result<(), String> {
        let c = self.server().map_err(|e| format!("MUTHUR was not started: {e}"))?;
        signed_in(&c).map_err(|e| format!("MUTHUR was not started on {NAME}: {e}"))
    }
    fn coordinator(&self, spec: &CoordinatorSpec) -> Result<TerminalCommand, AgentError> {
        hooks::write_coordinator_rules(spec.cwd).map_err(AgentError::Refused)?;
        let (mut flags, commands) = terminal_flags(spec.cwd, spec.settings).map_err(AgentError::Refused)?;
        for (key, field) in [("model", COORDINATOR_MODEL), ("model_reasoning_effort", COORDINATOR_EFFORT)] {
            flags.extend(spec.values.text(field).into_iter().flat_map(|v| ["-c".to_string(), format!("{key}={}", hooks::text(v))]));
        }
        let (program, pre) = (self.program)().map_err(AgentError::Failed)?;
        // it ends here when it does not know a switch
        let not = |e: String| AgentError::Refused(format!("MUTHUR was not started on {NAME}: {e}"));
        let c = Connection::start((program.clone(), pre.clone()), TERMINAL, &flags, false).map_err(not)?;
        let (model, effort) = (spec.values.text(COORDINATOR_MODEL).unwrap_or(""), spec.values.text(COORDINATOR_EFFORT));
        let looked = has_model(&c, model, effort)
            .and_then(|()| c.call("config/read", json!({"cwd": text_of(spec.cwd)})).map_err(CallError::text))
            .and_then(|v| takes_over(&v["config"]))
            .and_then(|()| switched_off(&c, json!({})))
            .and_then(|()| trusted(&c, spec.cwd, &commands));
        let mut args: Vec<String> = pre.iter().map(|p| p.display().to_string()).collect();
        let command = |args: Vec<String>| TerminalCommand { program: program.display().to_string(), args, ..Default::default() };
        let held = (self.server)();
        match looked {
            Err(e) => {
                c.quit();
                Err(not(e))
            }
            Ok(Standing::Untrusted) => {
                let new = Trust { server: c, flags: flags.clone(), commands, cwd: spec.cwd.into(), asked: Instant::now() };
                if let Some(old) = lock(&held.trust).replace(new) {
                    old.server.quit();
                }
                end_when_left(held);
                args.extend(flags.into_iter().chain(NO_MODEL.map(String::from)).chain(["--no-daemon".into()]));
                Ok(TerminalCommand { confirm: Some(TRUST.into()), ..command(args) })
            }
            Ok(Standing::Trusted) => {
                let id = self.open_terminal(&c, spec);
                c.quit();
                let id = id.map_err(not)?;
                *lock(&held.terminal) = id.clone();
                // a server of its own for this terminal, not the one of the user's other sessions
                args.extend(flags.into_iter().chain(["--no-daemon".into(), "resume".into(), id.clone()]));
                args.extend((!spec.prompt.is_empty()).then(|| spec.prompt.to_string()));
                Ok(TerminalCommand { session_id: Some(id), ..command(args) })
            }
        }
    }
    fn confirmed(&self) -> Result<bool, String> {
        let held = (self.server)();
        let mut trust = lock(&held.trust);
        let t = trust.as_mut().ok_or("nothing waits for the user's trust")?;
        t.asked = Instant::now();
        if !t.server.runs() {
            t.server = Connection::start((self.program)()?, TERMINAL, &t.flags, false)?;
            end_when_left(held);
        }
        let done = trusted(&t.server, &t.cwd, &t.commands)? == Standing::Trusted;
        if done {
            t.server.quit();
            *trust = None;
        }
        Ok(done)
    }

    fn send(&self, s: &SessionRef, text: &str) -> Result<(), AgentError> {
        if *lock(&(self.server)().terminal) == s.session_id {
            return self.queue(s.session_id, text);
        }
        let c = self.running(s)?;
        let opened = c.opened(s.session_id).ok_or_else(|| AgentError::Refused("Session closed".into()))?;
        message(&c, s.session_id, opened.writes, &opened.writable_roots, None, text).map_err(|e| match e {
            CallError::Said(e) => AgentError::NothingChanged(e),
            CallError::Lost(e) => AgentError::Failed(e),
        })
    }

    fn log_path(&self, _cwd: &str, session_id: &str) -> Option<PathBuf> {
        let running = lock(&(self.server)().workers).clone();
        // it says where, before the file is there
        if let Some(o) = running.as_ref().and_then(|c| c.opened(session_id)).filter(|o| !o.log.is_empty()) {
            return Some(o.log.into());
        }
        usage::log_file(&running.map(|c| c.home.clone()).filter(|h| !h.as_os_str().is_empty()).or_else(connection::home)?, session_id)
    }
    fn prompt_in_log(&self, log: &Path) -> bool {
        std::fs::read_to_string(log).is_ok_and(|t| t.contains("\"task_started\""))
    }
    fn status_in_log(&self, log: &Path) -> StatusLine {
        usage::status(log)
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

    fn health(&self) -> Vec<Check> {
        let check = |name: &str, r: Result<String, String>, fix: &str| Check { name: name.into(), ok: r.is_ok(), detail: r.unwrap_or_else(|e| e), fix: fix.into() };
        let c = match self.server() {
            Ok(c) => c,
            Err(e) => return vec![check("codex version", Err(e), "install or update OpenAI Codex CLI, or set providers.codex.path")],
        };
        let version = Ok(format!("{} (experimental: MUTHUR was not tried with a real Codex account)", shown(c.version)));
        let mut all = vec![
            check("codex version", version, "install or update OpenAI Codex CLI"),
            check("codex sign-in", signed_in(&c).map(|()| "signed in".into()), "run `codex login` in a terminal"),
        ];
        if c.on_windows {
            let ready = c.call("windowsSandbox/readiness", json!({})).map_err(CallError::text);
            all.push(check(
                "codex sandbox",
                ready.map(|v| if v["status"] == "ready" { "set up".into() } else { "not set up in Codex: a worker asks before every command, also one that only reads".into() }),
                "look at the sandbox in Codex itself",
            ));
        }
        all
    }
    fn trusted_by(&self, _folder: &str) -> Option<String> {
        Some("no trust needed: a worker does not load the project's own Codex settings and rules".into())
    }
}

impl Codex {
    /// The server, when it runs this session.
    fn running(&self, s: &SessionRef) -> Result<Arc<Connection>, AgentError> {
        let c = self.server().map_err(AgentError::NothingChanged)?;
        if c.opened(s.session_id).is_none() {
            return Err(AgentError::Refused(format!("{NAME} does not run session {} now", s.session_id)));
        }
        Ok(c)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_with_wider_limits_does_not_count() {
        let say = |sandbox: Value, policy: &str, reviewer: &str| json!({"sandbox": sandbox, "approvalPolicy": policy, "approvalsReviewer": reviewer});
        let write = |roots: Value, network: Value| json!({"type": "workspaceWrite", "writableRoots": roots, "networkAccess": network});
        let ask = |s: Value| say(s, "on-request", "user");
        assert_eq!(holds(&ask(json!({"type": "readOnly", "networkAccess": false})), false, &[]), Ok(()));
        assert_eq!(holds(&ask(write(json!([]), json!(false))), true, &[]), Ok(()));
        let roots = [PathBuf::from("project")];
        for reported in [json!([]), json!(["other"]), json!(["project", "other"])] {
            assert!(holds(&ask(write(reported, json!(false))), true, &roots).is_err());
        }
        // Codex gives less where it has no sandbox
        assert_eq!(holds(&ask(json!({"type": "readOnly"})), true, &[]), Ok(()));
        for (v, writes) in [
            (ask(write(json!([]), json!(false))), false),
            (ask(write(json!([]), json!(true))), true),
            (ask(write(json!(["C:/"]), json!(false))), true),
            (ask(json!({"type": "readOnly", "networkAccess": true})), true),
            (ask(json!({"type": "dangerFullAccess"})), true),
            (ask(json!({"type": "externalSandbox", "networkAccess": "restricted"})), true),
            (ask(Value::Null), true),
            (say(json!({"type": "readOnly"}), "never", "user"), true),
            (say(json!({"type": "readOnly"}), "on-request", "auto_review"), true),
            (Value::Null, true),
        ] {
            assert!(holds(&v, writes, &[]).is_err(), "{v}");
        }
    }
}
