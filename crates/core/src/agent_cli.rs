//! The agent CLI port: what MUTHUR needs from the program that runs its coordinator and worker sessions. MUTHUR owns this
//! interface; the implementations are in `crates/adapters`. A new CLI is a new crate that implements
//! `AgentCli`, plus one line where the exes list their adapters.
//!
//! The rules stay in MUTHUR: which worker may start, what the coordinator may do, when a session counts as ended. An
//! adapter only translates: command lines, listings, events, answers. It never touches MUTHUR's state or a project's tasks.
use crate::provider::{self, Provider, Values};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// The settings MUTHUR itself knows the meaning of, by the id of their field. A CLI declares those that apply to it.
/// Model and thinking level of the MUTHUR session.
pub const COORDINATOR_MODEL: &str = "coordinator_model";
pub const COORDINATOR_EFFORT: &str = "coordinator_effort";
/// The file of its program, where it is not found by its name (`program_file`).
pub const PATH: &str = "path";

/// Its `Provider::id` is stored with every session it runs: task metadata `exec_thread` is `<id>:<session id>`.
pub trait AgentCli: Provider + Sync {
    /// The program that runs its sessions, without `.exe`. `MU_<PROGRAM>` names another file for it: that is how the tests
    /// keep a real one from ever being called.
    fn program(&self) -> &'static str;
    /// The environment variable in which a program that a session runs finds that session's id, if this CLI has one.
    fn session_var(&self) -> Option<&'static str> {
        None
    }
    /// The default when MUTHUR supplied no model. Empty delegates the choice to the provider.
    fn default_worker_model(&self) -> &str {
        ""
    }
    /// The account's worker models and their selectable thinking levels, when the provider exposes a catalog.
    fn worker_models(&self) -> Result<Option<Vec<WorkerModel>>, String> {
        Ok(None)
    }
    /// Coordinator choices; adapters may report a different catalog from workers.
    fn coordinator_models(&self) -> Result<Option<Vec<ModelChoice>>, String> { Ok(None) }
    fn abilities(&self) -> Abilities;
    /// Its wording in MUTHUR's instructions (`guide`).
    fn wording(&self) -> Wording;

    // ---- sessions ----

    /// Every session this CLI knows, also ended ones it still lists. An answer it cannot read is an error, never an empty
    /// list: a session missing from the list counts as gone.
    fn list(&self) -> Result<Vec<Live>, String>;
    /// Start a worker in the background and return once its id is known.
    fn start(&self, spec: &StartSpec) -> Result<Started, AgentError>;
    /// Ask a running session to end. MUTHUR looks at `list` afterwards; `Refused` means it was not even asked.
    fn stop(&self, session: &SessionRef) -> Result<(), AgentError>;
    /// What the user can check when a session keeps running after `stop`.
    fn stop_help(&self) -> &'static str {
        ""
    }
    /// Wake a parked session, or one that `stop` ended, under the same id.
    fn resume(&self, _spec: &ResumeSpec) -> Result<(), AgentError> {
        Err(AgentError::Unsupported("resume a session"))
    }
    /// Pass a message on to a running session, also in the middle of its turn. For a CLI whose sessions the coordinator cannot
    /// message with its own tools (`wording`). Ok: the CLI accepted it, which does not say that it was read. `Failed`: whether it
    /// arrived is not known.
    fn send(&self, _session: &SessionRef, _text: &str) -> Result<(), AgentError> {
        Err(AgentError::Unsupported("take a message from mu"))
    }
    /// A hook of this CLI can wake its idle coordinator (`Answer::Wake`), and its sessions hear by themselves when a worker stops.
    /// false: MUTHUR tells the coordinator both with `send`.
    fn hook_wakes(&self) -> bool {
        true
    }
    /// How soon the hooks of a new coordinator session must have reported. For a CLI that would run on without them, and so without
    /// the guard: MUTHUR then ends the session. None: this CLI does not start without its settings.
    fn reports_within(&self) -> Option<std::time::Duration> {
        None
    }
    /// The command of an interactive coordinator session, run in the app's terminal. Where the user first has to confirm something in
    /// this CLI, its command for that (`TerminalCommand::confirm`); nothing else can be done there.
    fn coordinator(&self, _spec: &CoordinatorSpec) -> Result<TerminalCommand, AgentError> {
        Err(AgentError::Unsupported("run the coordinator"))
    }

    /// Has the user confirmed by now what `coordinator` answered with `TerminalCommand::confirm`? Asked every second meanwhile.
    fn confirmed(&self) -> Result<bool, String> {
        Ok(true)
    }

    // ---- the session log (a file; None or false when there is none) ----

    fn log_path(&self, _cwd: &str, _session_id: &str) -> Option<PathBuf> {
        None
    }
    /// Has the session received its prompt?
    fn prompt_in_log(&self, _log: &Path) -> bool {
        false
    }
    /// The latest context and plan usage reported in the session log.
    fn status_in_log(&self, _log: &Path) -> StatusLine {
        StatusLine::default()
    }

    // ---- token usage (only with `Abilities::usage`; MUTHUR adds it up in `usage`) ----

    /// Every log file that holds usage of the session with log `log`: `log` itself first, then those of its subagents.
    fn usage_logs(&self, log: &Path) -> Vec<PathBuf> {
        vec![log.to_path_buf()]
    }
    /// One line of such a file. None: not readable.
    fn usage_in_line(&self, _line: &str) -> Option<UsageLine> {
        None
    }

    // ---- hooks: `mu hook <event>`, called by the CLI ----

    /// Write the settings files that make a session call MUTHUR's hooks.
    fn write_settings(&self, spec: &HookSpec) -> Result<Settings, String>;
    /// Read what the CLI sent with MUTHUR's hook event `name`.
    fn read_event(&self, name: &str, input: &Value) -> HookInput;
    /// What the CLI sent to `mu statusline`, for one with a status line that runs a command.
    fn read_status(&self, _input: &Value) -> StatusLine {
        StatusLine::default()
    }
    /// MUTHUR's answer in the form this CLI understands.
    fn answer(&self, answer: &Answer) -> String;
    /// The same with everything the hook's process says: an answer that is not text on stdout (`Answer::Wake`).
    fn reply(&self, answer: &Answer) -> Reply {
        Reply { stdout: self.answer(answer), stderr: String::new(), code: 0 }
    }

    // ---- health (`mu doctor`) ----

    /// Err: the coordinator may not run on what is installed, why, and what the user does about it. Its guard would not hold then.
    fn fit_to_coordinate(&self) -> Result<(), String> {
        Ok(())
    }
    /// Installed, new enough, logged in.
    fn health(&self) -> Vec<Check>;
    /// Why the CLI trusts `folder`, None when it does not: workers cannot start there.
    fn trusted_by(&self, _folder: &str) -> Option<String> {
        Some("no trust needed".into())
    }
    /// How the user makes it trust `folder`.
    fn trust_help(&self, _folder: &str) -> String {
        String::new()
    }
}

/// What a CLI may lack. MUTHUR then does without, and says so.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Abilities {
    /// `coordinator`: it can run the MUTHUR session.
    pub coordinator: bool,
    /// `resume`. Without it a parked worker is replaced by a new one, which continues from the task's notes.
    pub resume: bool,
    /// The coordinator can send its running sessions a message, with its own tools or through `send`: `wording` says how. Without
    /// it a worker gets text only when it is started or resumed, and MUTHUR refuses to record a message as delivered.
    pub messages: bool,
    /// Its logs hold token usage (`usage_logs`, `usage_in_line`). Without it usage is reported as not available,
    /// never as zero.
    pub usage: bool,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct WorkerModel {
    pub model: String,
    pub efforts: Vec<String>,
}

/// A selectable coordinator model; absent effort metadata is not an empty list.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct ModelChoice {
    pub model: String,
    pub display_name: Option<String>,
    pub efforts: Option<Vec<String>>,
}

/// How MUTHUR's instructions name what only this CLI has. Each completes a sentence in `guide/*.md`.
pub struct Wording {
    /// Examples of model IDs: `a|b|c`.
    pub models: &'static str,
    pub model_help: &'static str,
    /// The tool that messages a session, as the verb in "<message> it".
    pub message: &'static str,
    /// Coordinator: how to message a worker (its session is named after the task ID).
    pub send: &'static str,
    /// Coordinator: how to hear, or see, that a worker stopped.
    pub idle_notice: &'static str,
    /// The user: how to open a worker's session in a terminal.
    pub attach: &'static str,
}

/// What the agent reported in its status line or transcript. None: not told.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StatusLine {
    pub tokens: Option<u64>,
    pub window: Option<u64>,
    /// How much of the user's plan is used.
    pub plan: Option<crate::limits::Plan>,
}

/// What one line of a session's log says about usage.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UsageLine {
    /// ISO time, empty when the line has none.
    pub at: String,
    pub usage: Option<MessageUsage>,
}

/// The tokens of one model answer. A later line with the same `id` replaces an earlier one.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MessageUsage {
    pub id: Option<String>,
    pub model: String,
    pub tokens: crate::usage::Tokens,
}

#[derive(Clone, Debug, PartialEq)]
pub enum AgentError {
    /// This CLI cannot do that.
    Unsupported(&'static str),
    /// Not done, for a reason the user has to resolve.
    Refused(String),
    /// Verified that nothing changed: refused, but it may be tried again.
    NothingChanged(String),
    /// Failed; what happened is not known.
    Failed(String),
}

/// As `action::submit` reads it.
impl From<AgentError> for String {
    fn from(e: AgentError) -> String {
        match e {
            AgentError::Unsupported(what) => crate::refuse(format!("this agent CLI cannot {what}")),
            AgentError::Refused(m) => crate::refuse(m),
            AgentError::NothingChanged(m) => format!("SAFE_START:{}", crate::refuse(m)),
            AgentError::Failed(m) => m,
        }
    }
}

/// One session as its CLI reports it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Live {
    /// `AgentCli::id`
    pub agent: &'static str,
    pub session_id: String,
    /// A second, shorter name some CLIs use for the session, else empty.
    pub short_id: String,
    /// `background` or `interactive` (somebody's terminal)
    pub kind: String,
    pub name: String,
    /// busy | idle | waiting | parked | stopped | failed. A session at a permission prompt whose CLI does not tell MUTHUR so
    /// through the `notification` hook is `busy` with `waiting_for`, not `waiting`: a `busy` that a hook recorded in the same
    /// second replaces every other state, and the prompt with it, until the next listing (`agents/live.rs`, `brought_up`).
    pub state: String,
    /// its process runs
    pub alive: bool,
    /// What it waits for, else empty. A permission prompt has the word `permission` in it. MUTHUR shows a session with this as
    /// waiting, whatever `state` says.
    pub waiting_for: String,
    pub cwd: String,
    pub pid: u64,
    /// ISO time, empty when unknown
    pub started_at: String,
}

pub struct SessionRef<'a> {
    pub session_id: &'a str,
    pub short_id: &'a str,
}

pub struct StartSpec<'a> {
    /// Register an ID known before the first turn, so even immediate events reach this worker.
    pub register: &'a dyn Fn(&str) -> Result<(), String>,
    /// The task id: the session is listed, and messaged, under this name.
    pub name: &'a str,
    pub prompt: &'a str,
    pub cwd: &'a Path,
    /// The project's folder (`cwd` may be a worktree below it).
    pub workspace: &'a str,
    /// Checked with `check_model`; empty: use the provider’s default.
    pub model: &'a str,
    /// The requested thinking level, or the model’s default.
    pub effort: Option<&'a str>,
    /// The CLI's own settings as they count for the project.
    pub values: &'a Values,
    pub settings: &'a Path,
    /// A folder the worker may read besides its own, if the CLI allows it.
    pub shared: &'a Path,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Started {
    pub session_id: String,
    pub short_id: String,
}

pub struct ResumeSpec<'a> {
    pub workspace: &'a str,
    pub session: SessionRef<'a>,
    pub cwd: &'a Path,
    pub prompt: &'a str,
    /// These three as a new worker would get them now, for a CLI that does not keep them for a session.
    pub values: &'a Values,
    pub settings: &'a Path,
    pub shared: &'a Path,
}

pub struct CoordinatorSpec<'a> {
    pub session_id: &'a str,
    pub name: &'a str,
    /// The folder it runs in.
    pub cwd: &'a Path,
    pub settings: &'a Path,
    /// Empty: start without one.
    pub prompt: &'a str,
    /// The CLI's own settings.
    pub values: &'a Values,
}

#[derive(Default)]
pub struct TerminalCommand {
    pub program: String,
    pub args: Vec<String>,
    /// Environment variables it needs.
    pub env: Vec<(String, String)>,
    /// The session's id, from a CLI that picks it itself. None: the one of the `CoordinatorSpec`.
    pub session_id: Option<String>,
    /// This is no session yet: the user confirms something in it, and this tells them what and why. MUTHUR ends it once
    /// `confirmed` says so, and then asks again.
    pub confirm: Option<String>,
}

pub struct HookSpec<'a> {
    /// The folder for the settings files.
    pub dir: &'a Path,
    /// mu.exe, with forward slashes.
    pub exe: &'a str,
    /// What the hook commands need at the end so that MUTHUR knows which CLI calls (empty for the default one).
    pub hook_args: &'a str,
    /// Command prefixes every session uses without a permission prompt (the task system, `mu deliverable add`).
    pub agent_commands: Vec<String>,
    /// Command prefixes the coordinator uses without a permission prompt, besides MUTHUR's own.
    pub coordinator_commands: Vec<&'static str>,
}

pub struct Settings {
    pub worker: PathBuf,
    pub coordinator: PathBuf,
}

#[derive(Clone, Debug, PartialEq)]
pub struct HookInput {
    pub session_id: String,
    /// The session's log file, empty when unknown.
    pub log: String,
    pub event: Event,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    SessionStarted,
    /// A prompt arrived: a turn begins.
    TurnStarted,
    /// `background`: something the session started or scheduled will wake it. None: the CLI does not say.
    TurnEnded {
        background: Option<bool>,
    },
    /// The session waits for the user to allow something.
    NeedsPermission(String),
    /// The CLI shows the user a permission prompt for this call and waits for MUTHUR's answer meanwhile (`Answer::AllowPrompt`,
    /// `Answer::DenyPrompt`, or none: only its own prompt decides).
    Asks(Refusal),
    /// Asked in the background when a turn ended: MUTHUR may wake the session later (`Answer::Wake`).
    AfterTurn,
    Idle,
    /// Before a tool runs. MUTHUR answers.
    Tool(ToolCall),
    /// This CLI is about to ask the user about a call, and takes the guard's yes only now, not before (`Event::Tool`). MUTHUR answers with
    /// `Answer::AllowPrompt` or `Answer::DenyPrompt`, or not at all: then the user is asked.
    MayRun(ToolCall),
    /// The tool is done, well or not.
    Ran(ToolCall),
    SessionEnded,
    Other,
}

/// A tool call that waits at a native permission prompt.
#[derive(Clone, Debug, PartialEq)]
pub struct Refusal {
    /// The tool as the CLI names it.
    pub tool: String,
    pub call: ToolCall,
    /// What the user reads: the command line, or the tool's input.
    pub text: String,
    /// The check's reason; at a prompt what the session says the call is for.
    pub reason: String,
    /// The folder the call ran in, empty when unknown.
    pub cwd: String,
}

/// A tool call, as far as MUTHUR's guard cares. An adapter that is not sure reports the stricter kind.
#[derive(Clone, Debug, PartialEq)]
pub enum ToolCall {
    /// Writes a file (empty: not named).
    Write(String),
    /// Bash, or a shell that reads a line as Bash does.
    Shell(Option<String>),
    /// The same shell, watched in the background.
    Watch(Option<String>),
    /// PowerShell. The guard reads only one plain command there.
    PowerShell(Option<String>),
    /// A command line for Bash, PowerShell or cmd.exe in the folder `cwd`, and the CLI does not say for which of them. The guard reads
    /// only what means the same in all three.
    AnyShell { command: Option<String>, cwd: String },
    /// A command line for a shell that is not known.
    OtherShell(Option<String>),
    /// Starts a subagent; `available`: exposed to the coordinator by this provider.
    Subagent { available: bool },
    /// Reaches a system outside this machine through a connector.
    Connector,
    /// Anything else, such as reading and searching: the CLI's own permissions decide.
    Other,
}

impl ToolCall {
    /// The command line it runs, in whichever shell. None: it runs none, or does not say which.
    pub fn command_line(&self) -> Option<&str> {
        match self {
            ToolCall::Shell(cmd) | ToolCall::PowerShell(cmd) | ToolCall::OtherShell(cmd) | ToolCall::AnyShell { command: cmd, .. } => cmd.as_deref(),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Answer {
    /// Refuse the tool call, with the reason the agent sees.
    Deny(String),
    /// Run the tool call without asking the user again.
    Allow(String),
    /// A yes to one permission prompt, the user's or the guard's (`Event::MayRun`): this call only.
    AllowPrompt,
    /// A no there, with what the session is told.
    DenyPrompt(String),
    /// Do not end the turn: do this first.
    KeepWorking(String),
    /// Wake the idle session with this text, as a notice from MUTHUR's hook, never as words of the user.
    Wake(String),
}

/// What a hook's process prints and exits with.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Reply {
    pub stdout: String,
    pub stderr: String,
    pub code: i32,
}

/// One line of `mu doctor`.
#[derive(Clone, Debug, PartialEq)]
pub struct Check {
    pub name: String,
    pub ok: bool,
    pub detail: String,
    pub fix: String,
}

/// Err: why a session of `cli` cannot run on `model`.
pub fn check_model(cli: &dyn AgentCli, model: &str) -> Result<(), String> {
    let f = provider::field(cli, COORDINATOR_MODEL).ok_or_else(|| format!("{} has no choice of models", cli.name()))?;
    f.parse(model).map(|_| ()).map_err(|e| if e.starts_with("must ") { format!("the model {e}") } else { e })
}

pub fn check_effort(cli: &dyn AgentCli, effort: &str) -> Result<(), String> {
    let field = provider::field(cli, COORDINATOR_EFFORT).ok_or_else(|| format!("{} has no choice of thinking levels", cli.name()))?;
    field.parse(effort).map(|_| ()).map_err(|e| format!("thinking level '{effort}': {e}"))
}

/// The program of `cli` as `run_raw` and `resolve` take it: its name, or the file the user set for it. `MU_<PROGRAM>` wins.
pub fn program_file(cli: &dyn AgentCli) -> String {
    let named = std::env::var_os(format!("MU_{}", cli.program().to_uppercase())).is_some_and(|v| !v.is_empty());
    if named {
        return cli.program().into();
    }
    provider::saved(cli).text(PATH).unwrap_or(cli.program()).to_string()
}

/// `<agent>:<session id>`, how a task names its session.
pub fn reference(agent: &dyn AgentCli, session_id: &str) -> String {
    format!("{}:{session_id}", agent.id())
}

/// The session a task names, None when it is not one of a CLI MUTHUR knows.
pub fn split_ref(reference: &str) -> Option<(&'static dyn AgentCli, &str)> {
    let (id, session) = reference.split_once(':')?;
    Some((crate::adapters::agent(id)?, session))
}

/// Keep the coordinator's workspace bin off worker PATH. The provider's own
/// lifecycle hooks invoke the packaged client by absolute path.
pub fn worker_environment(cmd: &mut std::process::Command) -> Result<(), String> {
    let home = crate::status::find_home();
    let bin = home.join("bin");
    let canonical_bin = crate::paths::canonical(&bin).ok();
    if let Some(path) = std::env::var_os("PATH") {
        let entries = std::env::split_paths(&path).filter(|entry| {
            *entry != bin && canonical_bin.as_ref().is_none_or(|bin| {
                crate::paths::canonical(entry).as_ref().ok() != Some(bin)
            })
        });
        cmd.env("PATH", std::env::join_paths(entries).map_err(|e| format!("worker PATH: {e}"))?);
    }
    cmd.env(crate::cmd::ipc::WORKER_MARKER, "1");
    Ok(())
}
