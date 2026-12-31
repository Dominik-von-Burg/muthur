//! Deterministic guardrails for the MUTHUR session (the hook before a tool call): MUTHUR coordinates and never does project work,
//! and it never lets its context grow past the hard limit. A guardrail, not a sandbox: a determined model can evade it.
use crate::adapters;
use crate::agent_cli::{AgentCli, ToolCall};
use crate::paths;
use std::path::{Path, PathBuf};

mod powershell;
mod work;

pub const DELEGATE: &str = "MUTHUR coordinates and never edits files. Delegate: `mu task add <project> --title ... --description ... --start` (or tell the user which project it belongs to).";
const NO_READ: &str = "MUTHUR reads in a project only with its read-only file tools, and only what is really inside that project's folder. Anything else goes to its worker (mu help workers).";
const NO_SECRET: &str = "MUTHUR never reads files that usually hold secrets (.env, keys, credentials). If the question needs it, ask the project's worker.";
const NO_SEARCH: &str = "A search that prints file content could show secrets from a project: search for file names (not output_mode content), then read or search one file.";
const NO_SUBAGENT: &str = "This provider does not expose native subagents to MUTHUR. Project work goes to a worker (`mu agent start`).";
const NO_MCP: &str = "MUTHUR never uses connectors to external systems; a worker does that.";
const NO_WORK: &str = "MUTHUR does no project work itself: no changing files, building, running code, committing, pushing or merging. Delegate it to a worker (`mu agent start`). Reading and inspecting is not refused.";
const NO_SHELL: &str = "MUTHUR runs commands only in Bash or PowerShell; project work goes to a worker (`mu agent start`).";

pub struct PolicyCtx<'a> {
    /// The CLI that runs the session.
    pub cli: &'a dyn AgentCli,
    /// MUTHUR home (the folder with projects.yaml).
    pub home: PathBuf,
    /// MUTHUR's state folder: the only place MUTHUR may write.
    pub state: PathBuf,
    /// Project workspaces from projects.yaml (their worktrees live below them).
    pub workspaces: Vec<PathBuf>,
    /// Current context size in tokens (0 = unknown).
    pub tokens: u64,
    pub hard_limit: u64,
    /// MUTHUR's own repo (`mu_repo`): the only repo MUTHUR files or comments workflow issues on.
    pub mu_repo: Option<String>,
}

fn norm(p: &str, base: &Path) -> PathBuf {
    paths::normalize(p, base)
}

/// Files under state/ that only the core writes: the session registry (it decides whether the guard applies),
/// MUTHUR's runtime flags, limits, the hook log, the action store, what the user accepted, the queue, submission leases and
/// the locks.
fn is_control_file(p: &Path, c: &PolicyCtx) -> bool {
    // `issues` is MUTHUR's own state of issues: approvals of a task are in it
    if ["settings", "attempts", "issues"].iter().any(|d| paths::is_within(p, &c.state.join(d))) {
        return true;
    }
    let name = p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    name.starts_with("actions.") || ["sessions.json", "mu.json", "limits.json", "hook.log", "dismissed.json", "queue.json", "recurring-runs.json"].contains(&name.as_str()) || name.ends_with(".lock")
}

fn is_state_write(p: &str, c: &PolicyCtx) -> bool {
    let p = norm(p, &c.home);
    paths::is_within(&p, &c.state) && !is_control_file(&p, c)
}

// ---- reading project files ----

/// The folders of the projects, each as written in projects.yaml and as it resolves on disk. A workspace that holds
/// MUTHUR's home is left out: MUTHUR reads there anyway.
fn project_roots(c: &PolicyCtx) -> Vec<PathBuf> {
    let mine = |w: &&PathBuf| !paths::is_within(&c.home, w);
    c.workspaces.iter().filter(mine).flat_map(|w| [Some(w.clone()), paths::canonical(w).ok()]).flatten().collect()
}

fn in_project(p: &Path, roots: &[PathBuf]) -> bool {
    roots.iter().any(|w| paths::is_within(p, w))
}

/// Does `p` (in a project) name a file or folder that usually holds secrets? Judged below the project's folder, so
/// what the folder itself is called does not matter.
fn is_secret(p: &Path, roots: &[PathBuf]) -> bool {
    const NAMES: [&str; 12] = [".git", ".ssh", ".aws", ".azure", ".gnupg", ".kube", ".docker", ".npmrc", ".pypirc", ".netrc", "_netrc", "local.settings.json"];
    const STARTS: [&str; 5] = [".env", "id_rsa", "id_dsa", "id_ecdsa", "id_ed25519"];
    const ENDS: [&str; 12] = [".env", ".pem", ".key", ".pfx", ".p12", ".jks", ".keystore", ".ppk", ".kdbx", ".tfvars", ".tfstate", ".publishsettings"];
    let secret = |name: &str| {
        // Windows opens `.env.` and `.env ` as `.env`, and `name:stream` as a part of `name`
        let n = name.to_lowercase();
        let n = n.trim_end_matches(['.', ' ']);
        n.contains(':') || n.contains("secret") || n.contains("credential") || NAMES.contains(&n) || STARTS.iter().any(|s| n.starts_with(s)) || ENDS.iter().any(|e| n.ends_with(e))
    };
    roots.iter().filter(|w| paths::is_within(p, w)).any(|w| p.components().skip(w.components().count()).any(|part| secret(&part.as_os_str().to_string_lossy())))
}

/// Why MUTHUR may not see what is at `path`; `content`: lines of files would be shown. Outside the projects every
/// read is allowed, except a search over a folder that has a project below it.
fn read_refusal(path: &str, content: bool, c: &PolicyCtx) -> Option<&'static str> {
    let roots = project_roots(c);
    let spelled = norm(path, &c.home);
    // links and short names resolved; None: nothing there
    let real = paths::canonical(&spelled).ok();
    let folder = real.as_ref().is_some_and(|r| r.is_dir());
    if !in_project(&spelled, &roots) && !real.as_ref().is_some_and(|r| in_project(r, &roots)) {
        let above = |p: &Path| roots.iter().any(|w| paths::is_within(w, p));
        return (content && folder && (above(&spelled) || real.as_deref().is_some_and(above))).then_some(NO_SEARCH);
    }
    // in a project: it must exist and really lie in one
    let Some(real) = real.filter(|r| in_project(r, &roots)) else { return Some(NO_READ) };
    if is_secret(&spelled, &roots) || is_secret(&real, &roots) {
        return Some(NO_SECRET);
    }
    (content && folder).then_some(NO_SEARCH)
}

// ---- shell commands ----

/// Split a shell command into segments at `;` `|` `&` newline and subshell/backtick brackets outside quotes.
fn segments(cmd: &str) -> Vec<String> {
    let (mut out, mut cur, mut q) = (vec![], String::new(), None::<char>);
    for ch in cmd.chars() {
        match q {
            Some(c) => {
                if ch == c {
                    q = None;
                }
                cur.push(ch);
            }
            None if ch == '"' || ch == '\'' => {
                q = Some(ch);
                cur.push(ch);
            }
            None if ";|&\n\r()`".contains(ch) => out.push(std::mem::take(&mut cur)),
            None => cur.push(ch),
        }
    }
    out.push(cur);
    out.into_iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()
}

/// Split at whitespace outside quotes; quotes are removed, so a quoted path with spaces stays one word.
fn split_words(seg: &str) -> Vec<String> {
    let (mut out, mut cur, mut q, mut any) = (vec![], String::new(), None::<char>, false);
    for ch in seg.chars() {
        match q {
            Some(c) if ch == c => q = None,
            Some(_) => cur.push(ch),
            None if ch == '"' || ch == '\'' => {
                q = Some(ch);
                any = true;
            }
            None if ch.is_whitespace() => {
                if any || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
                any = false;
            }
            None => cur.push(ch),
        }
    }
    if any || !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn tokens(seg: &str) -> Vec<String> {
    let mut t: Vec<String> = split_words(seg).into_iter().map(|s| paths::shell_word(&s)).collect();
    // leading env assignments and harmless wrappers
    while t.first().is_some_and(|f| matches!(f.to_ascii_lowercase().as_str(), "sudo" | "time" | "nohup" | "command" | "env") || (f.contains('=') && !f.contains('/') && !f.starts_with('-'))) {
        t.remove(0);
    }
    t
}

fn base_name(tok: &str) -> String {
    let b = tok.rsplit('/').next().unwrap_or(tok).to_ascii_lowercase();
    b.strip_suffix(".exe").map(String::from).unwrap_or(b)
}

fn is_mu_cmd(first: &str) -> bool {
    let b = base_name(first);
    b == "mu" && (first.eq_ignore_ascii_case("mu") || first.eq_ignore_ascii_case("mu.exe") || first.contains('/'))
}

/// The words of a command that Bash, PowerShell and cmd.exe read the same way, run in MUTHUR's folder. None: it is not certain to be one.
/// On top of what PowerShell reads as it is written (`powershell::command`): Bash takes a backslash away, and cmd.exe knows no single
/// quotes and fills in and splits also within a text.
fn any_shell(cmd: &str, cwd: &str, home: &Path) -> Option<Vec<String>> {
    if cmd.contains(['\'', '\\', '$', '`']) || cmd.contains(powershell::CMD_READS) {
        return None;
    }
    let t = powershell::command(cmd)?;
    let real = |p: &Path| paths::canonical(p).ok();
    if cwd.is_empty() || real(Path::new(cwd)).is_none_or(|f| Some(f) != real(home)) {
        return None;
    }
    let program = &t[0];
    // cmd.exe checks the current folder before PATH.
    let first = program.strip_prefix("./").unwrap_or(program).split('/').next().unwrap_or("");
    let stem = |n: &str| n.split('.').next().unwrap_or("").to_lowercase();
    let hidden = std::fs::read_dir(home).ok()?.any(|entry| {
        entry.map_or(true, |f| {
            let name = f.file_name();
            stem(&name.to_string_lossy()) == stem(first) && !f.file_type().is_ok_and(|k| k.is_dir())
        })
    });
    if hidden {
        return None;
    }
    let plain = |w: &str| w.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c));
    // Bash would take `a=b/mu.exe` for a variable
    let known = if program.contains('/') { !program.contains('=') && own_program(program, &home.join("bin"), false) } else { plain(program) };
    known.then_some(t)
}

/// Is `program`, with forward slashes, MUTHUR's own in its folder `mu_dir`? No other file of that name, wherever it is.
fn own_program(program: &str, mu_dir: &Path, verified_mu: bool) -> bool {
    if program == crate::cmd::platform::MU_TYPED {
        return verified_mu;
    }
    program == paths::slashes(&mu_dir.join(crate::cmd::platform::MU).to_string_lossy())
}

/// Check the hook's PATH independently of the service environment.
pub fn verify_mu_path(bin: &Path, hook_path: &[PathBuf]) -> Result<(), &'static str> {
    if hook_path.is_empty() {
        return Err("the hook received no PATH");
    }
    let bin_path = paths::canonical(bin).map_err(|_| "the workspace bin directory is inaccessible")?;
    let mu = crate::cmd::platform::MU;
    for entry in hook_path {
        if !entry.is_absolute() {
            return Err("the hook PATH contains an empty or relative entry before workspace/bin");
        }
        let folder = match paths::canonical(entry) {
            Ok(folder) => folder,
            // a folder that is not there holds no other mu
            Err(_) if entry.symlink_metadata().is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) => continue,
            Err(_) => return Err("a hook PATH entry before workspace/bin cannot be resolved"),
        };
        if folder == bin_path {
            return bin.join(mu).symlink_metadata().ok().filter(|m| m.is_file())
                .map(|_| ()).ok_or("the packaged mu is missing, inaccessible or not a regular file");
        }
        if !crate::platform::clear_mu_prefix(&folder, mu) {
            return Err("an earlier hook PATH entry could shadow the packaged mu");
        }
    }
    Err("the hook PATH omits workspace/bin")
}

/// Native settings can also allow mu, so refuse a mismatched PATH before returning to the provider.
pub fn wrong_mu_path(call: &ToolCall, verified_mu: bool) -> bool {
    let calls_mu = |line: &str| crate::shell::calls(line).iter().any(|c| c.program == crate::cmd::platform::MU_TYPED);
    let bare = match call {
        ToolCall::Shell(Some(cmd)) | ToolCall::Watch(Some(cmd)) | ToolCall::AnyShell { command: Some(cmd), .. } => calls_mu(cmd),
        ToolCall::PowerShell(Some(cmd)) => calls_mu(&as_bash(cmd)),
        _ => false,
    };
    bare && !verified_mu
}

/// PowerShell read as far as the Bash reader can: a backslash is an ordinary character there, a backtick escapes, and a script
/// block holds commands.
fn as_bash(cmd: &str) -> String {
    cmd.replace('\\', "/").replace('`', "\\").replace(['{', '}'], ";")
}

/// May a call that passed the guard run without asking the user? Only one plain command: MUTHUR's own program in its folder
/// `mu_dir`, or one that begins with the words of `commands`. The rest is up to the CLI and the user's settings in it.
pub fn unasked(call: &ToolCall, mu_dir: &Path, commands: &[&str], verified_mu: bool) -> bool {
    // another program than MUTHUR's may be a `.cmd` file on Windows, which reads more into its arguments
    let (cmd, cmd_file) = match call {
        // plain words mean the same in Bash; a backslash does not
        ToolCall::Shell(Some(cmd)) if !cmd.contains('\\') => (cmd, false),
        ToolCall::PowerShell(Some(cmd)) => (cmd, true),
        ToolCall::AnyShell { command: Some(cmd), cwd } if mu_dir.parent().is_some_and(|home| any_shell(cmd, cwd, home).is_some()) => (cmd, true),
        _ => return false,
    };
    powershell::command(cmd).is_some_and(|t| {
        let listed = || commands.iter().any(|k| k.split(' ').enumerate().all(|(i, w)| t.get(i).is_some_and(|x| x == w)));
        own_program(&t[0], mu_dir, verified_mu) || listed() && !(cmd_file && t.iter().any(|w| w.contains(powershell::CMD_READS)))
    })
}

/// Does this call write MUTHUR's handoff, which its session may do unasked on every CLI? Exactly that file under its plain name, and it
/// really lies there: no `..`, no link, no other spelling. Whether it is refused was decided before.
pub fn writes_handoff(call: &ToolCall, home: &Path) -> bool {
    let ToolCall::Write(p) = call else { return false };
    let file = home.join("state").join("handoff.md");
    let p = paths::slashes(p);
    let plain = p == "state/handoff.md" || p == paths::slashes(&file.to_string_lossy());
    let Ok(real_home) = paths::canonical(home) else { return false };
    let real = real_home.join("state");
    plain
        && paths::canonical(&home.join("state")).is_ok_and(|s| s == real)
        && match std::fs::symlink_metadata(&file) {
            Ok(m) => m.is_file() && paths::canonical(&file).is_ok_and(|f| f == real.join("handoff.md")),
            Err(e) => e.kind() == std::io::ErrorKind::NotFound,
        }
}

fn only_mu_cmds(cmd: &str) -> bool {
    let segs = segments(cmd);
    !segs.is_empty() && segs.iter().all(|s| tokens(s).first().is_some_and(|f| is_mu_cmd(f)))
}

/// Why this shell call of the MUTHUR session is refused: it would save a text only in part and still report success (chief#109).
pub fn text_loss(call: &ToolCall) -> Option<&'static str> {
    let (ToolCall::Shell(Some(cmd)) | ToolCall::Watch(Some(cmd))) = call else { return None };
    crate::shell::calls(cmd).iter().find_map(|c| {
        let name = base_name(&c.program.replace('\\', "/"));
        adapters::task_system_of_program(name.strip_suffix(".cmd").unwrap_or(&name))?.loses_text(c)
    })
}

// ---- policy ----

/// `Some(reason)` = deny this tool call of the MUTHUR session.
pub fn mu_tool_policy(call: &ToolCall, c: &PolicyCtx) -> Option<String> {
    let handoff = c.state.join("handoff.md");
    if c.hard_limit > 0 && c.tokens >= c.hard_limit {
        let ok = match call {
            ToolCall::Write(p) if !p.is_empty() => {
                let (h, p) = (norm(&handoff.to_string_lossy(), &c.home), norm(p, &c.home));
                paths::is_within(&p, &h) && paths::is_within(&h, &p)
            }
            ToolCall::Shell(Some(cmd)) => only_mu_cmds(cmd),
            ToolCall::PowerShell(Some(cmd)) => powershell::command(cmd).is_some_and(|t| is_mu_cmd(&t[0])),
            ToolCall::AnyShell { command: Some(cmd), cwd } => any_shell(cmd, cwd, &c.home).is_some_and(|t| is_mu_cmd(&t[0])),
            _ => false,
        };
        if ok && coordinator_policy(call, c).is_none() {
            return None;
        }
        let k = |n: u64| format!("{}k", (n + 500) / 1000);
        return Some(format!(
            "Context is at {} (hard limit {}): what is in no task and not in MUTHUR yet goes into state/handoff.md, then end your turn. The app starts a fresh MUTHUR.",
            k(c.tokens),
            k(c.hard_limit)
        ));
    }
    coordinator_policy(call, c)
}

fn coordinator_policy(call: &ToolCall, c: &PolicyCtx) -> Option<String> {
    match call {
        ToolCall::Write(p) => (p.is_empty() || !is_state_write(p, c)).then(|| DELEGATE.into()),
        ToolCall::Connector => Some(NO_MCP.into()),
        ToolCall::Subagent { available } => (!available).then(|| NO_SUBAGENT.into()),
        ToolCall::Shell(cmd) | ToolCall::Watch(cmd) => cmd.as_ref().map_or(Some(NO_WORK.into()), |cmd| work::refusal(cmd, &c.home, c)),
        ToolCall::PowerShell(cmd) => cmd.as_ref().map_or(Some(NO_WORK.into()), |cmd| work::refusal(&as_bash(cmd), &c.home, c)),
        ToolCall::AnyShell { command, cwd } => command.as_ref().map_or(Some(NO_WORK.into()), |cmd| {
            let dir = if cwd.is_empty() { c.home.clone() } else { norm(cwd, &c.home) };
            // a path as cmd.exe and PowerShell write it
            let cmd = if cmd.contains(":\\") || cmd.starts_with(".\\") { cmd.replace('\\', "/") } else { cmd.clone() };
            work::refusal(&cmd, &dir, c)
        }),
        // every other shell may read a line in a way of its own
        ToolCall::OtherShell(_) => Some(NO_SHELL.into()),
        ToolCall::ReadFile(p) => read_refusal(p, true, c).map(Into::into),
        ToolCall::Search { path, content } => read_refusal(path, *content, c).map(Into::into),
        // names only
        ToolCall::ListFiles => None,
        // any other tool that names a path gets nothing in a project
        ToolCall::Other(paths) => {
            let roots = project_roots(c);
            paths.iter().any(|p| in_project(&norm(p, &c.home), &roots)).then(|| NO_READ.into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::local;
    use serde_json::{json, Value};
    // the calls below are written as Claude Code sends them
    fn call(tool: &str, input: &Value) -> ToolCall {
        let input: Value = serde_json::from_str(&local(&input.to_string())).unwrap();
        match crate::adapters::default_agent().read_event("pretool", &json!({"tool_name": tool, "tool_input": input})).event {
            crate::agent_cli::Event::Tool(c) => c,
            e => panic!("{e:?}"),
        }
    }
    fn mu_tool_policy(tool: &str, input: &Value, c: &PolicyCtx) -> Option<String> {
        super::mu_tool_policy(&call(tool, input), c)
    }
    fn ctx(tokens: u64) -> PolicyCtx<'static> {
        PolicyCtx {
            cli: adapters::default_agent(),
            home: local("C:/mu/home").into(),
            state: local("C:/mu/home/state").into(),
            workspaces: vec![local("C:/work/demo_app").into(), local("C:/work/plan").into()],
            tokens,
            hard_limit: 200_000,
            mu_repo: Some("acme/muthur".into()),
        }
    }
    #[test]
    fn coordinator_delegates_merges() {
        for tool in ["Bash", "PowerShell"] {
            let c = call(tool, &json!({"command": "gh pr merge 7 -R acme/alpha --merge"}));
            assert!(super::mu_tool_policy(&c, &ctx(1000)).unwrap().contains("Delegate the merge"));
            assert!(!unasked(&c, Path::new("."), &["gh pr view"], false));
            assert!(super::mu_tool_policy(&c, &ctx(250_000)).is_some());
        }
    }

    #[test]
    fn workflow_issues_only_on_mu_repo() {
        assert!(!denied("Bash", json!({"command": "gh issue create -R acme/muthur --title x --body y --label bug"})));
        assert!(!denied("Bash", json!({"command": "gh issue comment 5 --repo ACME/muthur --body y"})));
        assert!(!denied("Bash", json!({"command": "gh issue list -R acme/muthur --state all --search 'agent list'"})));
        for c in ["gh issue create -R acme/alpha --title x --body y", "gh issue create --title x --body y", "gh issue close 5 -R acme/muthur", "gh issue edit 5 -R acme/muthur"] {
            assert!(denied("Bash", json!({"command": c})), "{c}");
        }
        let mut c = ctx(1000);
        c.mu_repo = None;
        assert!(mu_tool_policy("Bash", &json!({"command": "gh issue create -R acme/muthur --title x"}), &c).is_some());
    }
    /// Whatever is refused in Bash is refused in PowerShell too: checked with every command of these tests.
    fn pol(tool: &str, input: Value) -> Option<String> {
        let why = mu_tool_policy(tool, &input, &ctx(1000));
        // a backtick escapes in PowerShell, so what it holds in Bash is only text there
        if let (true, "Bash", Some(cmd)) = (why.is_some(), tool, input["command"].as_str().filter(|c| !c.contains('`'))) {
            for cmd in [cmd.to_string(), local(cmd), cmd.replace('"', "'")] {
                assert!(powershell(&cmd, &ctx(1000)).is_some(), "refused in Bash, not in PowerShell: {cmd}");
            }
        }
        why
    }
    fn denied(tool: &str, input: Value) -> bool {
        pol(tool, input).is_some()
    }

    #[test]
    fn edits_only_in_state() {
        assert!(!denied("Write", json!({"file_path": "C:/mu/home/state/handoff.md"})));
        assert_eq!(denied("Edit", json!({"file_path": "C:\\mu\\home\\STATE\\x.md"})), !cfg!(windows));
        assert!(!denied("Write", json!({"file_path": "state/handoff.md"})), "relative = MUTHUR home");
        assert!(!denied("Write", json!({"file_path": "/c/mu/home/state/a.md"})));
        assert_eq!(pol("Edit", json!({"file_path": "C:/mu/home/AGENTS.md"})).as_deref(), Some(DELEGATE));
        assert!(denied("Write", json!({"file_path": "C:/work/demo_app/x.py"})));
        assert!(denied("MultiEdit", json!({"file_path": "C:/mu/home/state/../AGENTS.md"})));
        assert!(denied("NotebookEdit", json!({"notebook_path": "C:/tmp/x.ipynb"})));
        assert!(denied("Write", json!({})));
        assert!(denied("Write", json!({"file_path": "C:/mu/home/state/settings/mu.json"})));
        assert!(denied("Edit", json!({"file_path": "C:/mu/home/state/actions.json"})), "the action store is written by mu.exe only");
        assert!(denied("Edit", json!({"file_path": "C:/mu/home/state/actions.jsonl"})), "the action store is written by mu.exe only");
        assert!(denied("Edit", json!({"file_path": "C:/mu/home/state/Actions.lock"})), "the action store is written by mu.exe only");
        assert!(denied("Write", json!({"file_path": "C:/mu/home/state/dismissed.json"})), "human acceptance is recorded only by the acceptance command");
        // mu.exe's control files: the registry decides whether the guard applies at all
        for f in ["sessions.json", "SESSIONS.JSON", "mu.json", "limits.json", "hook.log", "mu.lock", "sessions.lock", "submission.lock", "attempts/r12", "settings/worker.json"] {
            let p = format!("C:/mu/home/state/{f}");
            assert_eq!(pol("Write", json!({"file_path": p})).as_deref(), Some(DELEGATE), "{f}");
        }
        assert!(denied("Edit", json!({"file_path": "state/./sessions.json"})));
        for f in ["handoff.md", "maintenance-summary.md", "notes/sessions.md"] {
            assert!(!denied("Write", json!({"file_path": format!("C:/mu/home/state/{f}")})), "{f}");
        }
    }

    #[test]
    fn a_shell_that_is_not_known_is_denied() {
        assert_eq!(pol("PowerShell", json!({"command": "./mu.exe status"})), None);
        for c in ["git -C C:/work/demo_app push", "Remove-Item C:/work/demo_app -Recurse", "./mu.exe status; rm x"] {
            assert!(denied("PowerShell", json!({"command": c})), "{c}");
        }
        assert!(denied("SomeFutureShell", json!({"command": "./mu.exe status"})));
        assert!(denied("PowerShell", json!({})));
        assert_eq!(pol("SomeFutureShell", json!({"command": "cargo build"})).as_deref(), Some(NO_SHELL), "any tool with a command line");
    }

    #[test]
    fn reads_outside_projects_only() {
        if cfg!(windows) {
            assert_eq!(pol("Read", json!({"file_path": "C:\\work\\DEMO_APP\\a.py"})).as_deref(), Some(NO_READ));
        }
        for p in ["C:/work/demo_app/a.py", "/c/work/demo_app/.claude/worktrees/t-1/a.py", "C:/work/plan"] {
            assert_eq!(pol("Read", json!({"file_path": p})).as_deref(), Some(NO_READ), "{p}");
        }
        assert!(denied("Grep", json!({"pattern": "x", "path": "C:/work/plan/src"})));
        assert!(denied("LSP", json!({"file_path": "C:/work/demo_app/a.py"})), "only the read-only file tools");
        assert!(!denied("Glob", json!({"pattern": "**/*.rs"})));
        // invented paths in no project workspace: MUTHUR's own files, a temp file, any other folder
        let temp = std::env::temp_dir().join("a.txt").to_string_lossy().into_owned();
        for p in ["C:/mu/home/AGENTS.md", "state/attachments/x.png", temp.as_str(), "C:/work/other/a"] {
            assert!(!denied("Read", json!({"file_path": p})), "{p}");
        }
    }

    #[test]
    fn project_files_can_be_read_but_not_secrets_or_outside() {
        let dir = std::env::temp_dir().join(format!("mu-guard-read-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (ws, outside) = (dir.join("work/secrets-app"), dir.join("elsewhere"));
        for f in ["src/a.rs", "src/.env", ".env.local", "deploy/server.PEM", "credentials.json", ".git/config", "config/secrets/db.yaml"] {
            let p = ws.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, "x").unwrap();
        }
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("o.txt"), "x").unwrap();
        let link = crate::platform::link_folder;
        link(&ws.join("way-out"), &outside);
        link(&ws.join("harmless"), &ws.join("config/secrets"));
        link(&dir.join("way-in"), &ws);
        let mut c = ctx(1000);
        c.workspaces = vec![ws.clone()];
        let at = |f: &str| format!("{}/{f}", paths::display(&ws));
        let why = |tool: &str, input: Value| super::mu_tool_policy(&call(tool, &input), &c);
        let read = |p: String| why("Read", json!({"file_path": p}));
        let grep = |p: String, mode: &str| why("Grep", json!({"pattern": "x", "path": p, "output_mode": mode}));

        assert_eq!(read(at("src/a.rs")), None, "the folder's own name is no secret");
        assert_eq!(grep(at("src/a.rs"), "content"), None);
        assert_eq!(grep(at("src"), "files_with_matches"), None);
        assert_eq!(grep(at(""), "count"), None);
        assert_eq!(why("Grep", json!({"pattern": "x", "path": at("src")})), None, "file names is the default");
        assert_eq!(why("Glob", json!({"pattern": "**/*", "path": at("")})), None);

        // Windows drops a dot at the end of a name
        let dotted = if cfg!(windows) { ".env.local." } else { ".env.local" };
        for f in ["src/.env", ".env.local", dotted, "deploy/server.PEM", "credentials.json", ".git/config", "config/secrets/db.yaml", "harmless/db.yaml"] {
            assert_eq!(read(at(f)).as_deref(), Some(NO_SECRET), "{f}");
            assert_eq!(grep(at(f), "content").as_deref(), Some(NO_SECRET), "{f}");
        }
        for p in [at(""), at("src"), paths::display(&dir.join("work")), paths::display(&dir)] {
            assert_eq!(grep(p.clone(), "content").as_deref(), Some(NO_SEARCH), "{p}");
        }
        assert_eq!(read(paths::display(&dir.join("way-in/.env.local"))).as_deref(), Some(NO_SECRET), "a link into the project");
        for p in [at("way-out/o.txt"), at("missing.rs")] {
            assert_eq!(read(p.clone()).as_deref(), Some(NO_READ), "{p}");
        }
        // `..` out of the project is judged by where it ends: outside, as any other path there
        assert_eq!(read(at("../../elsewhere/o.txt")), None);
        assert_eq!(grep(paths::display(&outside), "content"), None);

        for f in ["src/a.rs", "new.rs", "src/.env"] {
            for tool in ["Write", "Edit", "MultiEdit"] {
                assert_eq!(why(tool, json!({"file_path": at(f)})).as_deref(), Some(DELEGATE), "{tool} {f}");
            }
        }
        // the shell reads too, but not a file that usually holds secrets
        for cmd in [format!("cat \"{}\"", at("src/a.rs")), format!("grep x \"{}\" | head -5", at("src/a.rs")), format!("cd \"{}\" && ls -la && cat src/a.rs", at(""))] {
            assert_eq!(why("Bash", json!({"command": cmd})), None, "{cmd}");
        }
        for cmd in [format!("cat \"{}\"", at(".env.local")), format!("cd \"{}\" && cat .env.local", at("")), format!("head < \"{}\"", at("credentials.json"))] {
            assert_eq!(why("Bash", json!({"command": cmd})).as_deref(), Some(NO_SECRET), "{cmd}");
        }
        for cmd in [format!("cd \"{}\" && echo x > src/a.rs", at("")), format!("sed -i s/a/b/ \"{}\"", at("src/a.rs")), format!("\"{}\"", at("src/a.rs"))] {
            assert_eq!(why("Bash", json!({"command": cmd})).as_deref(), Some(NO_WORK), "{cmd}");
        }
        // the links first: removing the tree must not follow them
        for link in [ws.join("way-out"), ws.join("harmless"), dir.join("way-in")] {
            crate::platform::unlink_folder(&link);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn monitor_follows_the_bash_rule() {
        assert!(!denied("Monitor", json!({"command": "./mu.exe agent list"})));
        assert!(!denied("Monitor", json!({"command": "tail -f C:/work/demo_app/log.txt"})));
        assert!(denied("Monitor", json!({"command": "cargo watch"})));
        assert!(denied("Monitor", json!({})));
    }

    /// The CLI does not say which shell runs a command: only what Bash, PowerShell and cmd.exe read the same way passes.
    #[test]
    fn a_shell_that_is_not_named_runs_only_what_every_shell_reads_the_same() {
        let home = std::env::temp_dir().join(format!("mu-guard-any-{}", std::process::id()));
        std::fs::create_dir_all(home.join("sub")).unwrap();
        let home = paths::canonical(&home).unwrap();
        let c = PolicyCtx { home: home.clone(), state: home.join("state"), ..ctx(1000) };
        let run = |cmd: &str, cwd: &Path| ToolCall::AnyShell { command: Some(cmd.into()), cwd: cwd.display().to_string() };
        let said = |cmd: &str| super::mu_tool_policy(&run(cmd, &home), &c);
        let mu = crate::cmd::platform::MU_TYPED;
        for cmd in [
            format!("{mu} startup"),
            format!("{mu}.exe startup"),
            format!("{mu} agent list --json"),
            format!("{mu} respond r1 --text \"Yes, do (it): 100; #3 @x {{a}} [b] * ? ~\""),
            "bd note t-1 'a b'".into(),
            "gh pr view 3 -R x/y".into(),
            "git -C C:\\work\\demo_app diff".into(),
            ".\\mu.exe startup".into(),
            format!("{mu} status & dir"),
            "type state/mu.json".into(),
        ] {
            assert_eq!(said(&cmd), None, "{cmd}");
        }
        for cmd in ["git push", "cargo build", "del x", "bd list & git commit -m x", "bd list > x", "cmd /c del x", ""] {
            assert_eq!(said(cmd).is_some(), !cmd.is_empty(), "{cmd}");
        }
        assert_eq!(super::mu_tool_policy(&ToolCall::AnyShell { command: None, cwd: home.display().to_string() }, &c), Some(NO_WORK.into()));
        // the guard says yes only to what every shell reads the same, run in MUTHUR's folder
        let dir = home.join("bin");
        let may = |cmd: &str, cwd: &Path| unasked(&run(cmd, cwd), &dir, &["bd", "gh pr view"], true);
        assert!(may("bd list", &home));
        for cmd in ["bd note t-1 'a b'", "bd note t-1 \"%PATH%\"", "bd list; calc", "git push"] {
            assert!(!may(cmd, &home), "{cmd}");
        }
        for cwd in [home.join("sub"), home.join("none"), std::env::temp_dir(), PathBuf::new()] {
            assert!(!may("bd list", &cwd), "{cwd:?}");
        }
        // cmd.exe would run these instead of the program on PATH
        for f in ["gh.bat", "BD.cmd", "bd", "gh.com.exe"] {
            std::fs::write(home.join(f), "").unwrap();
            let line = if f.to_lowercase().starts_with("gh") { "gh pr view 3" } else { "bd list" };
            assert!(!may(line, &home), "{f}");
            std::fs::remove_file(home.join(f)).unwrap();
        }
        std::fs::create_dir_all(home.join("bin")).unwrap();
        std::fs::write(home.join("bin").join(crate::cmd::platform::MU), "").unwrap();
        let bare = run(&format!("{mu} status"), &home);
        assert_eq!(super::verify_mu_path(&dir, &[]), Err("the hook received no PATH"));
        assert!(super::verify_mu_path(&dir, std::slice::from_ref(&home)).is_err());
        assert!(super::verify_mu_path(&dir, std::slice::from_ref(&dir)).is_ok());
        assert!(super::wrong_mu_path(&bare, false));
        assert!(!super::wrong_mu_path(&bare, true));
        assert!(unasked(&bare, &dir, &[], true));
        assert!(super::wrong_mu_path(&run(&format!("bd list; {mu} status"), &home), false));
        std::fs::write(home.join("mu.bat"), "").unwrap();
        assert!(!unasked(&bare, &dir, &[], true), "cmd.exe would run that one");
        std::fs::remove_file(home.join("mu.bat")).unwrap();
        assert!(!unasked(&run(&format!("{mu} status"), &home), &dir, &[], false) && unasked(&run("bd list", &home), &dir, &["bd"], false) && !unasked(&run("gh pr view 3", &home), &dir, &["bd"], false));
        // A merge belongs to the worker, even when the command names a reviewed head.
        let merge = format!("gh pr merge 7 -R acme/alpha --merge --match-head-commit {}", "a".repeat(40));
        assert!(said(&merge).unwrap().contains("Delegate the merge"));
        assert!(!unasked(&run(&merge, &home), &dir, &["bd", "gh pr view"], false));
        // the hard limit leaves mu.exe only
        let full = PolicyCtx { tokens: 210_000, ..c };
        assert_eq!(super::mu_tool_policy(&run(&format!("{mu} status"), &home), &full), None);
        for (cmd, cwd) in [("bd list".to_string(), &home), (format!("{mu} status & calc"), &home), (format!("{mu} status"), &home.join("sub"))] {
            assert!(super::mu_tool_policy(&run(&cmd, cwd), &full).is_some_and(|why| why.contains("hard limit")), "{cmd}");
        }
        std::fs::remove_dir_all(&home).unwrap();
    }

    fn powershell(cmd: &str, c: &PolicyCtx) -> Option<String> {
        super::mu_tool_policy(&ToolCall::PowerShell(Some(cmd.into())), c)
    }

    #[test]
    fn mu_startup_passes_in_every_form_and_shell() {
        for c in [
            "mu startup",
            "mu.exe startup",
            "mu startup --json",
            "./bin/mu.exe startup",
            ".\\bin\\mu.exe startup",
            "\"C:/mu/home/bin/mu.exe\" startup",
            "& \"C:\\mu\\home\\bin\\mu.exe\" startup",
            "mu startup 2>&1",
            "mu startup | head -50",
            "mu startup | Select-Object -First 50",
            "mu startup; mu inbox",
            "cd C:/mu/home && mu startup",
        ] {
            assert_eq!(powershell(c, &ctx(1000)), None, "PowerShell: {c}");
            let home = ctx(1000).home.display().to_string();
            assert_eq!(super::mu_tool_policy(&ToolCall::AnyShell { command: Some(c.into()), cwd: home }, &ctx(1000)), None, "unnamed shell: {c}");
        }
        for c in ["mu startup", "mu.exe startup", "./bin/mu.exe startup", "\"C:/mu/home/bin/mu.exe\" startup", "MU_X=1 mu startup 2>/dev/null | head"] {
            assert_eq!(pol("Bash", json!({"command": c})), None, "Bash: {c}");
        }
    }

    #[test]
    fn powershell_reads_and_does_no_work() {
        for c in [
            "./mu.exe status",
            "mu respond r1 --text 'cargo build; git push & more > x'",
            "gh issue create -R acme/muthur --title 'a title' --body y",
            "bd -C C:/work/demo_app list --json",
            "git -C C:\\work\\demo_app diff",
            "git for-each-ref '--format=%(refname)' refs/heads",
            "Get-Content state/mu.json | Select-String session",
            "Get-ChildItem C:\\work | Where-Object { $_.Name -like 'd*' } | ForEach-Object { $_.Name }",
            "Get-Command mu; $env:PATH -split ';'",
            "git log -n5 2>$null",
        ] {
            assert_eq!(powershell(c, &ctx(1000)), None, "{c}");
        }
        for c in [
            "git push",
            "git commit -m x",
            "gh api user",
            "gh issue create -R acme/alpha --title x",
            "Remove-Item x",
            "Get-ChildItem | ForEach-Object { Remove-Item $_ }",
            "cargo build",
            "mu status; cargo build",
            "mu status > C:\\work\\demo_app\\a.md",
            "Set-Content -Path x -Value y",
            "'x' | Out-File a.txt",
            "$(git push)",
            "& C:\\work\\demo_app\\build.ps1",
            "pwsh -c ls",
        ] {
            assert!(powershell(c, &ctx(1000)).is_some(), "{c}");
        }
        assert_eq!(super::mu_tool_policy(&ToolCall::PowerShell(None), &ctx(1000)), Some(NO_WORK.into()));
        // no `.cmd` file gets an argument of its own to read without the user
        assert!(!unasked(&ToolCall::PowerShell(Some("bd note t-1 'a & calc'".into())), &ctx(1000).home.join("bin"), &["bd"], false));
        // the hard limit leaves mu.exe only
        assert_eq!(powershell("./mu.exe status", &ctx(210_000)), None);
        for c in ["bd list", "mu status; cargo build", "mu status\ncargo build"] {
            assert!(powershell(c, &ctx(210_000)).is_some_and(|why| why.contains("hard limit")), "{c}");
        }
    }

    #[test]
    fn what_the_guard_lets_run_unasked() {
        let dir = ctx(1000).home.join("bin");
        assert!(super::wrong_mu_path(&ToolCall::Shell(Some("mu status".into())), false));
        let may = |call: &ToolCall| unasked(call, &dir, &["gh pr view", "bd"], false);
        let both = |cmd: &str| [ToolCall::PowerShell(Some(cmd.into())), ToolCall::Shell(Some(cmd.into()))].map(|x| may(&x));
        let exe = local("C:/mu/home/bin/mu.exe status");
        for cmd in [exe.as_str(), "gh pr view 3", "bd list"] {
            assert_eq!(both(&crate::cmd::platform::named(cmd)), [true; 2], "{cmd}");
        }
        for cmd in [".\\mu.exe status", ".\\mu.exe agent list"] {
            assert_eq!(both(&crate::cmd::platform::named(cmd)), [false, false], "a workspace file cannot stand in for the packaged CLI: {cmd}");
        }
        for cmd in [
            "mu status",
            "mu.exe status",
            "other/mu.exe status",
            "nested/other/mu.exe status",
            "C:/tmp/gh pr view 3",
            "tools/bd list",
            "gh.exe pr view 3",
            "gh pr list",
            "gh issue create -R a/b",
            "git status",
            "bd list; bd x",
            "bd list > x",
            "bdx list",
        ] {
            assert_eq!(both(cmd), [false; 2], "{cmd}");
        }
        for call in
            [ToolCall::Write("state/handoff.md".into()), ToolCall::ReadFile("x".into()), ToolCall::Other(vec![]), ToolCall::OtherShell(Some("bd list".into())), ToolCall::Watch(Some("bd list".into()))]
        {
            assert!(!may(&call), "{call:?}");
        }
    }

    #[test]
    fn bash_reads_and_inspects() {
        for c in [
            // refused before, on Linux
            "mu -- help; echo ------; ls -la ~/muthur/workspace/bin; readlink -f ~/muthur/workspace/bin/mu; command -v mu",
            "cd ~/muthur/workspace && grep -rn PATH state/settings | head -20; cat state/settings/mu.json ~/.claude/settings.json",
            "mu -- help",
            "ls",
            "cd 'C:\\work\\plan' && ls",
            "cat C:/work/demo_app/x.py",
            "find C:/work/demo_app -name '*.rs' -exec grep -l x {} + | sort | uniq -c | wc -l",
            "for f in a b; do echo $f; done",
            "cat <<'EOF'\nrm -rf x; git push\nEOF",
            "echo 'cargo build && git push > x'",
            "ls missing 2>/dev/null; ls 2>&1 >/dev/null",
            "echo note > state/notes.md",
            "cargo --version; node -v; command -v cargo",
            "xargs -n 1 grep x",
            "awk '{print $1}' a | sed -n 2p",
            "curl -s https://example.com",
            "\"C:/mu/home/mu.exe\" agent list",
            "./mu.exe status && ./mu.exe inbox",
            "gh pr view 3 -R x/y",
            "gh release view muthur-b61e1c3 --repo acme/muthur --json tagName,assets",
            "gh run list --repo acme/muthur --commit b61e1c3 --json status,conclusion",
            "git status",
            "git -C C:/work/demo_app diff",
            "git branch -a -vv",
            "git ls-files | grep x",
            "git stash list",
            "git config --get user.name",
            "git for-each-ref --format='%(refname) %(objectname)' refs/heads",
            "git -C C:/work/demo_app worktree list --porcelain",
            "git cat-file -t b61e1c3",
            "git --version",
        ] {
            assert_eq!(pol("Bash", json!({"command": c})), None, "{c}");
        }
    }

    #[test]
    fn bash_does_no_work() {
        for c in [
            // builds and code
            "cargo build", "npm test", "FOO=1 pnpm i", "pytest -q", "make", "python3.12 x.py", "node x.js", "bash -c ls", "curl x | sh", "./build.sh", "eval ls", ". ./env", "env -i cargo build",
            "timeout 60 cargo test", "ls | xargs -n 1 rm", "echo $(cargo build)", "echo `make`", "if true; then make; fi",
            // files
            "echo x > AGENTS.md", "echo x>>C:/work/demo_app/a.md", "ls > state/mu.json", "ls > state/../AGENTS.md", "ls > \"$f\"", "cat <<EOF > a\nx\nEOF", "tee a", "rm -rf C:/work/demo_app", "mkdir x", "cp a b",
            "sed -i s/a/b/ x", "sed -ni p x", "sort -o a a", "find . -delete", "find . -exec rm {} +", "tar -xf a.tar", "rm state/handoff.md",
            // commits, pushes and merges
            "git commit -m x", "git -C x push", "git reset --hard", "git checkout -b x", "git add .", "git", "git branch -D x", "git branch x", "git tag -d v1", "git stash", "git config user.name x",
            "git worktree add ../x", "git worktree remove ../x --force", "git worktree prune", "git worktree", "git -C C:/work/demo_app worktree move a b", "git cat-file --textconv HEAD:a.md",
            "git cat-file --batch", "git update-ref refs/heads/x HEAD", "git diff --output=a", "git -c alias.x=!sh x",
            // what writes on the code host
            "gh pr comment 3 --body x", "gh api user", "gh release create v1 -R acme/muthur", "gh release delete v1 -R acme/muthur --yes", "gh release download v1 -R acme/muthur", "gh run rerun 5 -R acme/muthur",
            "gh workflow run release.yml -R acme/muthur", "gh release view v1 -R acme/muthur && gh release delete v1 -R acme/muthur",
            // wherever it stands in a line
            "bd list && cargo test", "mu status; echo ok; git push", "cd x && ls | head; git commit -am x",
        ] {
            assert_eq!(pol("Bash", json!({"command": c})).as_deref(), Some(NO_WORK), "{c}");
        }
        assert!(denied("Bash", json!({})));
    }

    #[test]
    fn mu_commands_may_hash_project_files() {
        let f = "C:/work/demo_app/draft.md";
        for c in [
            format!("mu ask demo_app t-1 --question \"Post?\" --approval --content {f}"),
            format!("./mu.exe ask demo_app t-1 --question x --content \"{f}\""),
            format!("\"C:/mu/home/mu.exe\" ask demo_app t-1 --question x --content {f}"),
            format!("mu ask demo_app t-1 --question x --content C:\\work\\demo_app\\draft.md"),
            format!("\"C:/x/my MUTHUR/workspace/mu.exe\" ask demo_app t-1 --question x --content {f}"),
            format!("MU_X=1 mu ask demo_app t-1 --question x --content {f}"),
        ] {
            assert!(!denied("Bash", json!({"command": c})), "{c}");
        }
        assert_eq!(pol("Read", json!({"file_path": f})).as_deref(), Some(NO_READ));
    }

    #[test]
    fn subagents_mcp_and_the_rest() {
        assert!(!denied("Agent", json!({"model": "haiku", "prompt": "x"})));
        assert!(!denied("Task", json!({"model": "claude-haiku-5-5"})));
        assert!(!denied("Agent", json!({"model": "sonnet"})));
        assert!(!denied("Agent", json!({"model": "opus"})));
        assert!(!denied("Agent", json!({"prompt": "x"})));
        let unavailable = ToolCall::Subagent { available: false };
        assert_eq!(super::mu_tool_policy(&unavailable, &ctx(1000)).as_deref(), Some(NO_SUBAGENT));
        assert!(!unasked(&call("Agent", &json!({"model": "opus"})), Path::new("."), &[], false));
        assert_eq!(pol("mcp__claude_ai_Atlassian__search", json!({})).as_deref(), Some(NO_MCP));
        for t in ["WebFetch", "WebSearch", "SendMessage", "ListAgents", "TodoWrite", "Skill", "ToolSearch"] {
            assert!(!denied(t, json!({"url": "https://x"})), "{t}");
        }
    }

    #[test]
    fn mu_home_inside_a_workspace_is_not_blocked() {
        let mut c = ctx(0);
        c.workspaces.push(local("C:/mu").into());
        assert!(mu_tool_policy("Read", &json!({"file_path": "C:/mu/home/AGENTS.md"}), &c).is_none());
    }

    #[test]
    fn hard_limit_denies_all_but_the_handoff() {
        let c = ctx(210_000);
        let why = mu_tool_policy("Read", &json!({"file_path": "C:/x/a"}), &c).unwrap();
        assert!(why.starts_with("Context is at 210k (hard limit 200k): ") && why.contains("state/handoff.md"), "{why}");
        assert!(mu_tool_policy("SendMessage", &json!({}), &c).is_some());
        assert!(mu_tool_policy("Bash", &json!({"command": "bd list"}), &c).is_some());
        assert!(mu_tool_policy("Bash", &json!({"command": "mu status && cargo build"}), &c).is_some());
        assert!(mu_tool_policy("Write", &json!({"file_path": "C:/mu/home/state/other.md"}), &c).is_some());
        assert!(mu_tool_policy("Write", &json!({"file_path": "C:/mu/home/state/handoff.md"}), &c).is_none());
        assert!(mu_tool_policy("Edit", &json!({"file_path": "state/handoff.md"}), &c).is_none());
        assert!(mu_tool_policy("Bash", &json!({"command": "./mu.exe status"}), &c).is_none());
        assert!(mu_tool_policy("Bash", &json!({"command": "\"C:/x/mu.exe\" respond r1"}), &c).is_none());
        assert!(mu_tool_policy("Read", &json!({"file_path": "C:/x/a"}), &ctx(199_999)).is_none());
    }
}
