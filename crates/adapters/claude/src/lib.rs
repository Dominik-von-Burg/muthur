//! Claude Code as MUTHUR's agent CLI, through the `claude` program. Everything MUTHUR knows about Claude Code's sessions,
//! settings files, hook payloads, trust, logs and token usage is here. (The status line, with the plan limits, is still read in
//! mu-core: only the coordinator has one, and it runs on Claude Code.)
mod hooks;
mod sessions;
mod trust;
mod usage;

use mu_core::agent_cli::*;
use mu_core::provider::{Field, Icon, Kind, Provider};
use serde_json::Value;
use std::path::{Path, PathBuf};

pub use sessions::{Cli, Process};

const MIN_VERSION: (u32, u32, u32) = (2, 1, 300);

/// Is the installed version new enough, what was found, and what to do if not.
fn version() -> (bool, String, String) {
    let (a, b, c) = MIN_VERSION;
    match mu_core::run_raw(&program(), &["--version"]) {
        Ok(v) => (trust::parse_version(&v).is_some_and(|x| x >= MIN_VERSION), v.trim().into(), format!("update Claude Code (needs {a}.{b}.{c} or newer): run `claude update`")),
        Err(e) => (false, e, "install Claude Code and put it on PATH".into()),
    }
}

/// `C`: how the `claude` program is run (the tests replace it).
pub struct ClaudeCode<C: Cli = Process>(pub C);

pub const CLAUDE_CODE: ClaudeCode = ClaudeCode(Process);

const ID: &str = "claude";
const MODELS: &[&str] = &["haiku", "sonnet", "opus", "fable"];
const PERMISSION_MODE: &str = "permission_mode";

const SETTINGS: &[Field] = &[
    Field::new(MODEL, "Worker model", "The model of a worker when MUTHUR chose none for its task: haiku, sonnet, opus, fable or a full claude-... id.", Kind::Choice { options: MODELS, other: true })
        .default("sonnet")
        .per_project()
        .check(known_model),
    Field::new(
        PERMISSION_MODE,
        "Worker permissions",
        "What a new worker may do without asking (Claude Code's --permission-mode).",
        Kind::Choice { options: &["default", "acceptEdits", "plan", "auto", "bypassPermissions", "dontAsk"], other: false },
    )
    .default("default")
    .per_project(),
    Field::new(COORDINATOR_MODEL, "MUTHUR's model", "The model of the MUTHUR session, from its next start on. Not set: Claude Code's own default.", Kind::Choice { options: MODELS, other: true })
        .check(known_model),
    // a model without the chosen level runs at its next lower one
    Field::new(
        COORDINATOR_EFFORT,
        "MUTHUR's thinking level",
        "The thinking level of the MUTHUR session, from its next start on. Not set: Claude Code's own default.",
        Kind::Choice { options: &["low", "medium", "high", "xhigh", "max"], other: false },
    ),
    Field::new(PATH, "Program", "The full path of Claude Code's program. Not set: the claude found on PATH.", Kind::File),
];

/// What `claude --model` accepts: an alias or a full `claude-...` id.
fn known_model(m: &str) -> Result<(), String> {
    if MODELS.contains(&m) || (m.starts_with("claude-") && m.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.')) {
        Ok(())
    } else {
        Err(format!("unknown model '{m}' - use haiku, sonnet, opus, fable or a full claude-... id"))
    }
}

/// The program to run.
fn program() -> String {
    program_file(&CLAUDE_CODE)
}

impl<C: Cli> Provider for ClaudeCode<C> {
    fn id(&self) -> &'static str {
        ID
    }
    fn name(&self) -> &'static str {
        "Claude Code"
    }
    fn icon(&self) -> Icon {
        Icon { png: include_bytes!("../icon.png"), tint: false }
    }
    fn settings(&self) -> &'static [Field] {
        SETTINGS
    }
}

impl<C: Cli> AgentCli for ClaudeCode<C> {
    fn program(&self) -> &'static str {
        "claude"
    }
    fn abilities(&self) -> Abilities {
        Abilities { coordinator: true, resume: true, messages: true, usage: true }
    }
    fn wording(&self) -> Wording {
        Wording {
            models: "haiku|sonnet|opus",
            message: "SendMessage",
            send: "`SendMessage` to the session named after the task ID; `ListAgents` shows it",
            idle_notice: "`SendMessage` with `notify_when_idle` for its session",
            attach: "`claude attach <short-id>`",
            alone: "alone, as its own Bash call (no `cd`, `&&`, `;`, pipe, redirect or `echo`)",
        }
    }
    fn list(&self) -> Result<Vec<Live>, String> {
        Ok(self.0.agents()?.iter().map(sessions::classify).collect())
    }
    fn start(&self, spec: &StartSpec) -> Result<Started, AgentError> {
        sessions::start(&self.0, spec)
    }
    fn stop(&self, s: &SessionRef) -> Result<(), AgentError> {
        // `claude stop` takes only the short id
        if s.short_id.is_empty() {
            return Err(AgentError::Refused(format!(
                "worker {} is running but its short id is unknown, so it cannot be stopped; nothing was changed (stop it with `claude agents`, then retry)",
                s.session_id
            )));
        }
        self.0.stop(s.short_id).map_err(|e| AgentError::Failed(format!("`claude stop {}` said {}", s.short_id, e.trim())))
    }
    fn stop_help(&self) -> &'static str {
        "Check `claude daemon status` (Claude Code's background service must run)"
    }
    fn resume(&self, spec: &ResumeSpec) -> Result<(), AgentError> {
        sessions::resume(&self.0, spec)
    }
    fn coordinator(&self, spec: &CoordinatorSpec) -> Result<TerminalCommand, AgentError> {
        let (program, pre) = mu_core::resolve(&program()).map_err(AgentError::Failed)?;
        let mut args: Vec<String> = pre.iter().map(|p| p.display().to_string()).collect();
        args.extend(["--session-id".into(), spec.session_id.into(), "-n".into(), spec.name.into()]);
        args.extend(["--settings".into(), spec.settings.display().to_string()]);
        for (flag, value) in [("--model", spec.values.text(COORDINATOR_MODEL)), ("--effort", spec.values.text(COORDINATOR_EFFORT))] {
            args.extend(value.into_iter().flat_map(|v| [flag.to_string(), v.to_string()]));
        }
        if !spec.prompt.is_empty() {
            args.push(spec.prompt.into());
        }
        Ok(TerminalCommand { program: program.display().to_string(), args, ..Default::default() })
    }
    /// `~/.claude/projects/<slug>/<session>.jsonl`; slug = cwd with every char outside [A-Za-z0-9] replaced by '-'.
    fn log_path(&self, cwd: &str, session_id: &str) -> Option<PathBuf> {
        let slug: String = cwd.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
        Some(home_dir()?.join(".claude").join("projects").join(slug).join(format!("{session_id}.jsonl")))
    }
    fn prompt_in_log(&self, log: &Path) -> bool {
        std::fs::read_to_string(log).is_ok_and(|t| t.contains("\"type\":\"user\""))
    }
    /// The window is in the status line only.
    fn context_in_log(&self, log: &Path) -> Option<Context> {
        hooks::transcript_context(log).map(|tokens| Context { tokens, window: None })
    }
    fn is_command_output(&self, path: &Path) -> bool {
        hooks::is_task_output(path, &std::env::temp_dir())
    }
    fn read_status(&self, input: &Value) -> StatusLine {
        hooks::read_status(input)
    }
    fn usage_logs(&self, log: &Path) -> Vec<PathBuf> {
        usage::logs(log)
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
    fn reply(&self, answer: &Answer) -> Reply {
        hooks::reply(answer)
    }
    fn session_var(&self) -> Option<&'static str> {
        Some("CLAUDE_CODE_SESSION_ID")
    }
    fn fit_to_coordinate(&self) -> Result<(), String> {
        match version() {
            (true, ..) => Ok(()),
            (false, found, fix) => Err(format!("MUTHUR was not started, because its guard needs a newer Claude Code or cannot find it. Found: {found}. What to do: {fix}. Then start MUTHUR again")),
        }
    }
    fn health(&self) -> Vec<Check> {
        let (ok, detail, fix) = version();
        let version = Check { name: "claude version".into(), ok, detail, fix };
        let agents = match self.0.agents() {
            Ok(a) => Check { name: "claude agents".into(), ok: true, detail: format!("{} session(s) listed", a.len()), fix: String::new() },
            Err(e) => Check { name: "claude agents".into(), ok: false, detail: e, fix: "run `claude agents --json` in a terminal and fix what it reports".into() },
        };
        vec![version, agents]
    }
    fn trusted_by(&self, folder: &str) -> Option<String> {
        trust::trusted_by(&trust::claude_json()?, folder).map(|k| format!("trusted via {k}"))
    }
    fn trust_help(&self, folder: &str) -> String {
        format!("run `claude` once in {folder} (cd with exactly this capitalisation: Claude Code compares it) and accept the trust prompt")
    }
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).filter(|v| !v.is_empty()).map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_names() {
        for ok in ["sonnet", "claude-haiku-5-5"] {
            assert_eq!(check_model(&CLAUDE_CODE, ok), Ok(()));
        }
        assert!(check_model(&CLAUDE_CODE, "gpt-5").is_err() && check_model(&CLAUDE_CODE, "opus; rm").is_err());
    }

    #[test]
    fn log_path_from_the_folder() {
        let p = CLAUDE_CODE.log_path("C:\\mu\\.apps\\home", "abc").unwrap();
        assert!(p.to_string_lossy().replace('\\', "/").ends_with(".claude/projects/C--mu--apps-home/abc.jsonl"), "{}", p.display());
    }
}
