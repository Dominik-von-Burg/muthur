//! Deterministic guardrails for the MUTHUR session (the hook before a tool call): MUTHUR coordinates and never does project work,
//! and it never lets its context grow past the hard limit. A guardrail, not a sandbox: a determined model can evade it.
use crate::adapters;
use crate::agent_cli::{AgentCli, ToolCall};
use crate::code_host::{CodeHost, HostCommand};
use crate::{paths, pr};
use std::path::{Path, PathBuf};

mod powershell;

pub const DELEGATE: &str = "MUTHUR coordinates and never edits files. Delegate: `mu task add <project> --title ... --description ... --start` (or tell the user which project it belongs to).";
const NO_READ: &str = "MUTHUR reads in a project only with its read-only file tools, and only what is really inside that project's folder. Anything else goes to its worker (mu help workers).";
const NO_SECRET: &str = "MUTHUR never reads files that usually hold secrets (.env, keys, credentials). If the question needs it, ask the project's worker.";
const NO_SEARCH: &str = "A search that prints file content could show secrets from a project: search for file names (not output_mode content), then read or search one file.";
const NO_SUBAGENT: &str = "MUTHUR only uses subagents on the smallest model to collect coordination data; project work goes to a worker (`mu agent start`).";
const NO_MCP: &str = "MUTHUR never uses connectors to external systems; a worker does that.";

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
    /// The merges the user approved (`Request::merge_grant`): the only merges allowed.
    pub grants: Vec<Grant>,
    /// MUTHUR's own repo (`mu_repo`): the only repo MUTHUR files or comments workflow issues on.
    pub mu_repo: Option<String>,
}

/// One approved merge. `repo` is MUTHUR's name for it (`pr::qualify`), which also says on which code host.
#[derive(Clone, Debug, PartialEq)]
pub struct Grant {
    /// The approval (action id).
    pub id: String,
    pub repo: String,
    pub number: String,
    pub sha: String,
    pub method: String,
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
    name.starts_with("actions.") || ["sessions.json", "mu.json", "limits.json", "hook.log", "dismissed.json", "queue.json"].contains(&name.as_str()) || name.ends_with(".lock")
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

// ---- Bash ----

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

/// The programs of the task systems, for a message. What the coordinator may do with one is `TaskSystem::coordinator_may`.
fn task_programs() -> String {
    let own = adapters::task_systems().iter().map(|t| t.program()).filter(|p| *p != crate::issue::PROGRAM);
    own.collect::<Vec<_>>().join(", ")
}

/// Those of the code hosts.
fn host_programs() -> String {
    adapters::hosts().iter().map(|h| h.program()).collect::<Vec<_>>().join(", ")
}

fn no_shell() -> String {
    let text = format!("MUTHUR runs commands only in Bash or PowerShell, and there only mu.exe, {}, {} and git that only reads; project work goes to a worker.", host_programs(), task_programs());
    crate::cmd::platform::named(&text).into_owned()
}

fn no_powershell() -> String {
    let text = format!(
        "MUTHUR runs one plain command in each PowerShell call: mu.exe, {}, {}, or git that only reads. A word with other characters than letters, digits and -_./\\:=+ goes in quotes as a whole ('a text'), without quotes or line breaks in it; for other programs than mu.exe also without & | < > ^ % !. No ;, &&, pipes, variables, brackets or redirects. Read files with the file tools; project work goes to a worker.",
        host_programs(),
        task_programs()
    );
    crate::cmd::platform::named(&text).into_owned()
}

fn no_any_shell() -> String {
    let text = format!(
        "This program does not say which shell runs a command, so MUTHUR runs one plain command in each call that means the same in every shell: skills/mu/mu.exe, {}, {}, or git that only reads, in MUTHUR's own folder. A word with other characters than letters, digits and -_./:=+ goes in double quotes as a whole (\"a text\"), without a line break, a quote, a backslash or & | < > ^ % ! $ ` in it. No ;, &&, pipes, variables, brackets or redirects. Write a text without these characters; project work goes to a worker.",
        host_programs(),
        task_programs()
    );
    crate::cmd::platform::named(&text).into_owned()
}

fn no_bash() -> String {
    format!("Use MUTHUR coordinator commands, {}, read-only {} or read-only git; editing, building and committing go to a worker (`mu agent start`). Merge a PR only with the merge_command of its recorded approval (mu action show <rid>).", task_programs(), host_programs())
}

pub const MERGE_ALONE: &str = "This merge is approved, but it must be the only thing in the call: run exactly the merge_command alone, as its own shell call (no cd, &&, ;, pipes, redirects, echo).";
fn no_issue(host: &dyn CodeHost) -> String {
    format!("MUTHUR files and comments workflow issues only on its own repo (mu_repo in projects.yaml): {}.", host.issue_rule())
}

/// The code host a command line talks to, and what the command does there. None: not a code host's program.
fn host_command(t: &[String]) -> Option<(&'static dyn CodeHost, HostCommand)> {
    let host = adapters::host_of_program(&base_name(t.first()?))?;
    Some((host, host.command(&t[1..])))
}

/// The host of a command line that merges a pull request, in any form.
fn merge_host(t: &[String]) -> Option<&'static dyn CodeHost> {
    host_command(t).and_then(|(h, c)| matches!(c, HostCommand::Merge(_)).then_some(h))
}

/// The approval a merge command line redeems, if it has the allowed form and matches one exactly: same host, repo,
/// number, head and method.
fn merge_grant<'a>(t: &[String], grants: &'a [Grant]) -> Option<&'a Grant> {
    let (host, HostCommand::Merge(Some(o))) = host_command(t)? else { return None };
    if !host.valid_repo(&o.repo) {
        return None;
    }
    let repo = pr::qualify(host, &o.repo);
    grants.iter().find(|g| g.number == o.number && g.sha == o.sha && g.method == o.method && g.repo.eq_ignore_ascii_case(&repo))
}

const GIT_READS: [&str; 11] = ["status", "log", "diff", "show", "rev-parse", "remote", "ls-remote", "describe", "shortlog", "blame", "for-each-ref"];

/// The git subcommand of a command line and the words after it, skipping `-C <dir>`, `-c <k=v>` and other flags before it.
fn git_sub(t: &[String]) -> Option<(&str, &[String])> {
    let mut i = 1;
    while let Some(a) = t.get(i) {
        if a == "-C" || a == "-c" {
            i += 2;
        } else if a.starts_with('-') {
            i += 1;
        } else {
            return Some((a.as_str(), &t[i + 1..]));
        }
    }
    None
}

/// git subcommands that only read in one form: `worktree list` (add, remove, move, prune, lock and repair write), and
/// `cat-file` asking for an object's type, size, existence or content (its other modes run filters or read a batch).
fn git_reads(sub: &str, rest: &[String]) -> bool {
    match sub {
        "worktree" => rest.first().is_some_and(|a| a == "list"),
        "cat-file" => rest.iter().any(|a| !a.starts_with('-')) && rest.iter().filter(|a| a.starts_with('-')).all(|a| matches!(a.as_str(), "-t" | "-s" | "-e" | "-p")),
        _ => GIT_READS.contains(&sub),
    }
}

/// `None` = allowed command, `Some(reason)` = denied.
fn bash_cmd_policy(t: &[String], c: &PolicyCtx) -> Option<String> {
    let Some(first) = t.first() else { return None };
    if is_mu_cmd(first) {
        return None;
    }
    if let Some((host, command)) = host_command(t) {
        return match command {
            HostCommand::Read => None,
            HostCommand::Merge(_) => merge_grant(t, &c.grants).is_none().then(|| host.merge_rule().into()),
            HostCommand::Issue(repo) => {
                let ok = repo.zip(c.mu_repo.as_deref()).is_some_and(|(r, mine)| pr::qualify(host, &r).eq_ignore_ascii_case(mine));
                (!ok).then(|| no_issue(host))
            }
            HostCommand::Other => Some(no_bash()),
        };
    }
    let b = base_name(first);
    if let Some(tasks) = adapters::task_system_of_program(&b) {
        return (!tasks.coordinator_may(&t[1..])).then(no_bash);
    }
    match b.as_str() {
        // read MUTHUR's own state files (state/mu.json, actions.json, ...), nothing else
        "cat" | "head" | "tail" | "type" => {
            let files: Vec<&String> = t.iter().skip(1).filter(|a| !a.starts_with('-') && !a.chars().all(|ch| ch.is_ascii_digit())).collect();
            (files.is_empty()
                || !files.iter().all(|f| {
                    let p = norm(f, &c.home);
                    paths::is_within(&p, &c.state) || c.cli.is_command_output(&p)
                }))
            .then(no_bash)
        }
        // a line between the output of two commands; never into a file, never with a command inside
        "echo" => t[1..].iter().any(|a| a.contains(['>', '<', '$', '`'])).then(no_bash),
        "git" => match git_sub(t) {
            Some((sub, rest)) if git_reads(sub, rest) => None,
            _ => Some(no_bash()),
        },
        _ => Some(no_bash()),
    }
}

/// Bash allowlist: every segment must be mu.exe (any path form), read-only code host commands (plus an approved merge and workflow
/// issues on MUTHUR's repo), read-only git, what the task system lets the coordinator run (`TaskSystem::coordinator_may`), cat/head/tail of files under state/, or a plain echo.
fn bash_policy(cmd: &str, c: &PolicyCtx) -> Option<String> {
    segments(cmd).iter().find_map(|seg| bash_cmd_policy(&tokens(seg), c))
}

/// PowerShell: exactly one command that `powershell::command` understands, under the rules of Bash, and of these programs only:
/// `cat`, `echo` and the like are PowerShell's own commands there.
fn powershell_policy(cmd: &str, c: &PolicyCtx) -> Option<String> {
    let Some(t) = powershell::command(cmd) else { return Some(no_powershell()) };
    let b = base_name(&t[0]);
    let known = b == "git" || adapters::host_of_program(&b).is_some() || adapters::task_system_of_program(&b).is_some();
    if is_mu_cmd(&t[0]) || known && !t.iter().any(|w| w.contains(powershell::CMD_READS)) {
        bash_cmd_policy(&t, c)
    } else {
        Some(no_powershell())
    }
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
    // cmd.exe looks into the folder before PATH, for every ending it knows, and takes `skills/mu/mu.exe` for the program `skills`
    let first = program.strip_prefix("./").unwrap_or(program).split('/').next().unwrap_or("");
    let stem = |n: &str| n.split('.').next().unwrap_or("").to_lowercase();
    let hidden = std::fs::read_dir(home).ok()?.any(|f| f.map_or(true, |f| stem(&f.file_name().to_string_lossy()) == stem(first) && !f.file_type().is_ok_and(|k| k.is_dir())));
    if hidden {
        return None;
    }
    let plain = |w: &str| w.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c));
    // Bash would take `a=b/mu.exe` for a variable
    let known = if program.contains('/') { !program.contains('=') && own_program(program, &crate::status::mu_skill_dir(home)) } else { plain(program) };
    known.then_some(t)
}

/// Is `program`, with forward slashes, MUTHUR's own in its folder `mu_dir`? No other file of that name, wherever it is.
fn own_program(program: &str, mu_dir: &Path) -> bool {
    let own = [format!("skills/mu/{}", crate::cmd::platform::MU), paths::slashes(&mu_dir.join(crate::cmd::platform::MU).to_string_lossy())];
    own.iter().any(|o| o == program.strip_prefix("./").unwrap_or(program))
}

/// May a call that passed the guard run without asking the user? Only one plain command: MUTHUR's own program in its folder
/// `mu_dir`, or one that begins with the words of `commands`. The rest is up to the CLI and the user's settings in it.
pub fn unasked(call: &ToolCall, mu_dir: &Path, commands: &[&str]) -> bool {
    let cmd = match call {
        // plain words mean the same in Bash; a backslash does not
        ToolCall::Shell(Some(cmd)) if !cmd.contains('\\') => cmd,
        ToolCall::PowerShell(Some(cmd)) | ToolCall::AnyShell { command: Some(cmd), .. } => cmd,
        _ => return false,
    };
    powershell::command(cmd).is_some_and(|t| own_program(&t[0], mu_dir) || commands.iter().any(|k| k.split(' ').enumerate().all(|(i, w)| t.get(i).is_some_and(|x| x == w))))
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

/// The words of every segment of a shell call's command line, whichever tool runs it.
fn shell_commands(call: &ToolCall) -> Vec<Vec<String>> {
    let (ToolCall::Shell(Some(cmd)) | ToolCall::Watch(Some(cmd)) | ToolCall::PowerShell(Some(cmd)) | ToolCall::OtherShell(Some(cmd)) | ToolCall::AnyShell { command: Some(cmd), .. }) = call else {
        return vec![];
    };
    segments(cmd).iter().map(|s| tokens(s)).collect()
}

/// Direct native merge attempts in shell calls. Other project commands retain their ordinary permissions.
pub fn merge_attempt(call: &ToolCall) -> bool {
    shell_commands(call).iter().any(|t| merge_host(t).is_some())
}

/// Why this shell call of the MUTHUR session is refused: it would save a text only in part and still report success (chief#109).
pub fn text_loss(call: &ToolCall) -> Option<&'static str> {
    let (ToolCall::Shell(Some(cmd)) | ToolCall::Watch(Some(cmd))) = call else { return None };
    crate::shell::calls(cmd).iter().find_map(|c| {
        let name = base_name(&c.program.replace('\\', "/"));
        adapters::task_system_of_program(name.strip_suffix(".cmd").unwrap_or(&name))?.loses_text(c)
    })
}

/// The approval a Bash call (or a plain PowerShell call) of a registered session redeems when it is exactly one approved merge (one segment):
/// the hook then answers allow, so the agent CLI's own permission prompt or auto-mode classifier never blocks a merge the user
/// approved. Everything else keeps the normal permission flow. An `AnyShell` call must have passed `mu_tool_policy` before, which
/// looks at how each shell reads it.
pub fn approved_merge<'a>(call: &ToolCall, grants: &'a [Grant]) -> Option<&'a Grant> {
    if let ToolCall::PowerShell(Some(cmd)) | ToolCall::AnyShell { command: Some(cmd), .. } = call {
        return merge_grant(&powershell::command(cmd)?, grants);
    }
    let ToolCall::Shell(Some(cmd)) = call else { return None };
    let segs = segments(cmd);
    let [seg] = segs.as_slice() else { return None };
    merge_grant(&tokens(seg), grants)
}

/// Why a merge in this shell call is refused: an approved merge that is not the whole call gets told to run it
/// alone (accepting it there would auto-allow the rest of the call).
pub fn merge_refusal(call: &ToolCall, grants: &[Grant]) -> &'static str {
    let calls = shell_commands(call);
    if calls.iter().any(|t| merge_grant(t, grants).is_some()) {
        return MERGE_ALONE;
    }
    calls.iter().find_map(|t| merge_host(t)).unwrap_or_else(adapters::default_host).merge_rule()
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
        if ok {
            return None;
        }
        let k = |n: u64| format!("{}k", (n + 500) / 1000);
        return Some(format!(
            "Context is at {} (hard limit {}): what is in no task and not in MUTHUR yet goes into state/handoff.md, then end your turn. The app starts a fresh MUTHUR.",
            k(c.tokens),
            k(c.hard_limit)
        ));
    }
    match call {
        ToolCall::Write(p) => (p.is_empty() || !is_state_write(p, c)).then(|| DELEGATE.into()),
        ToolCall::Connector => Some(NO_MCP.into()),
        ToolCall::Subagent { small } => (!small).then(|| NO_SUBAGENT.into()),
        ToolCall::Shell(cmd) | ToolCall::Watch(cmd) => cmd.as_ref().map_or(Some(no_bash()), |cmd| bash_policy(cmd, c)),
        ToolCall::PowerShell(cmd) => cmd.as_ref().map_or(Some(no_powershell()), |cmd| powershell_policy(cmd, c)),
        ToolCall::AnyShell { command, cwd } => match command.as_deref().filter(|cmd| any_shell(cmd, cwd, &c.home).is_some()) {
            // what is left are the programs that PowerShell may run
            Some(cmd) => powershell_policy(cmd, c).map(|why| if why == no_powershell() { no_any_shell() } else { why }),
            None => Some(no_any_shell()),
        },
        // every other shell bypasses the allowlist
        ToolCall::OtherShell(_) => Some(no_shell()),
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
    const NO_MERGE: &str = crate::github_adapter::MERGE_RULE;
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
    fn approved_merge<'a>(tool: &str, input: &Value, c: &'a PolicyCtx) -> Option<&'a Grant> {
        super::approved_merge(&call(tool, input), &c.grants)
    }
    fn merge_refusal(input: &Value, c: &PolicyCtx) -> &'static str {
        super::merge_refusal(&call("Bash", input), &c.grants)
    }

    fn ctx(tokens: u64) -> PolicyCtx<'static> {
        PolicyCtx {
            cli: adapters::default_agent(),
            home: local("C:/mu/home").into(),
            state: local("C:/mu/home/state").into(),
            workspaces: vec![local("C:/work/demo_app").into(), local("C:/work/plan").into()],
            tokens,
            hard_limit: 200_000,
            grants: vec![Grant { id: "r7".into(), repo: "acme/alpha".into(), number: "7".into(), sha: SHA.into(), method: "squash".into() }],
            mu_repo: Some("acme/muthur".into()),
        }
    }
    const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa1";

    #[test]
    fn merges_only_against_a_recorded_approval() {
        let ok = format!("gh pr merge 7 -R acme/alpha --squash --match-head-commit {SHA}");
        for c in [
            ok.clone(),
            format!("gh pr merge 7 --repo ACME/alpha --squash --match-head-commit {}", SHA.to_uppercase()),
            format!("gh pr merge --squash --match-head-commit={SHA} 7 --repo=acme/alpha"),
            format!("gh pr merge 7 -R acme/alpha -s --match-head-commit {SHA}"),
            format!("\"C:/Program Files/GitHub CLI/gh.exe\" pr merge 7 -R acme/alpha --squash --match-head-commit {SHA}"),
            format!("{ok} && skills/mu/mu.exe status"),
        ] {
            assert!(!denied("Bash", json!({"command": c})), "{c}");
        }
        assert_eq!(approved_merge("Bash", &json!({"command": ok}), &ctx(1000)).map(|g| g.id.as_str()), Some("r7"));
        assert!(approved_merge("Bash", &json!({"command": format!("{ok} && mu status")}), &ctx(1000)).is_none(), "allow only a lone merge");
        assert_eq!(approved_merge("PowerShell", &json!({"command": ok}), &ctx(1000)).map(|g| g.id.as_str()), Some("r7"));
        assert!(mu_tool_policy("Bash", &json!({"command": ok}), &ctx(250_000)).is_some_and(|why| why.contains("hard limit")), "the hard limit denies it");
        for c in [format!("cd /c/x && {ok}"), format!("git rev-parse HEAD; {ok}; echo done"), format!("{ok} | cat")] {
            assert_eq!(merge_refusal(&json!({"command": c}), &ctx(1000)), MERGE_ALONE, "{c}");
        }
        assert_eq!(merge_refusal(&json!({"command": "cd x && gh pr merge 8 --merge"}), &ctx(1000)), NO_MERGE);
        let other = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb2";
        for c in [
            "gh pr merge 7 --merge".to_string(),
            format!("gh pr merge 7 -R acme/alpha --squash --match-head-commit {other}"),
            format!("gh pr merge 7 -R acme/alpha --merge --match-head-commit {SHA}"),
            format!("gh pr merge 8 -R acme/alpha --squash --match-head-commit {SHA}"),
            format!("gh pr merge 7 -R acme/beta --squash --match-head-commit {SHA}"),
            format!("gh pr merge 7 -R acme/alpha --squash"),
            format!("gh pr merge 7 -R acme/alpha --squash --match-head-commit {}", &SHA[..7]),
            format!("{ok} --admin"),
            format!("{ok} --auto"),
            format!("{ok} --delete-branch"),
            format!("gh pr merge 7 -R acme/alpha --squash --merge --match-head-commit {SHA}"),
            format!("gh pr merge https://github.com/acme/alpha/pull/7 --squash --match-head-commit {SHA}"),
            format!("gh pr merge 7 7 -R acme/alpha --squash --match-head-commit {SHA}"),
        ] {
            assert_eq!(pol("Bash", json!({"command": c})).as_deref(), Some(NO_MERGE), "{c}");
            assert!(approved_merge("Bash", &json!({"command": c}), &ctx(1000)).is_none(), "{c}");
        }
        let mut none = ctx(1000);
        none.grants.clear();
        assert_eq!(mu_tool_policy("Bash", &json!({"command": ok}), &none).as_deref(), Some(NO_MERGE), "no approval, no merge");
        assert_eq!(pol("PowerShell", json!({"command": ok})), None, "the same in PowerShell");
        assert_eq!(mu_tool_policy("PowerShell", &json!({"command": ok}), &none).as_deref(), Some(NO_MERGE));
    }

    #[test]
    fn a_merge_is_seen_in_every_shell() {
        let ok = format!("gh pr merge 7 -R acme/alpha --squash --match-head-commit {SHA}");
        for tool in ["Bash", "Monitor", "PowerShell"] {
            assert!(merge_attempt(&call(tool, &json!({"command": ok}))), "{tool}");
        }
        // Monitor passes the allowlist like Bash, but an approved merge runs only as a Bash call: the hook refuses it
        assert!(approved_merge("Monitor", &json!({"command": ok}), &ctx(1000)).is_none());
        assert_eq!(super::merge_refusal(&call("Monitor", &json!({"command": ok})), &ctx(1000).grants), MERGE_ALONE);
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
        if let (true, "Bash", Some(cmd)) = (why.is_some(), tool, input["command"].as_str()) {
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
        assert_eq!(pol("PowerShell", json!({"command": "skills/mu/mu.exe status"})), None);
        for c in ["gh pr merge 3 --merge", "git -C C:/work/demo_app push", "Remove-Item C:/work/demo_app -Recurse", "skills/mu/mu.exe status; ls"] {
            assert!(denied("PowerShell", json!({"command": c})), "{c}");
        }
        assert!(denied("SomeFutureShell", json!({"command": "skills/mu/mu.exe status"})));
        assert!(denied("PowerShell", json!({})));
        assert_eq!(pol("SomeFutureShell", json!({"command": "cargo build"})).as_deref(), Some(&*no_shell()), "any tool with a command line");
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
        for cmd in [format!("cat \"{}\"", at("src/a.rs")), format!("grep x \"{}\"", at("src/a.rs"))] {
            assert_eq!(why("Bash", json!({"command": cmd})).as_deref(), Some(&*no_bash()), "{cmd}");
        }
        // the links first: removing the tree must not follow them
        for link in [ws.join("way-out"), ws.join("harmless"), dir.join("way-in")] {
            crate::platform::unlink_folder(&link);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_output_of_a_background_command_is_read_where_the_cli_says_it_is() {
        let cat = |file: &str| json!({"command": format!("cat '{}'", paths::slashes(&std::env::temp_dir().join(file).to_string_lossy()))});
        assert!(!denied("Bash", cat("claude/abc/def/tasks/b5e6.output")));
        assert!(denied("Bash", cat("claude/abc/def/tasks/b5e6.txt")) && denied("Bash", cat("other/tasks/b5e6.output")));
    }

    #[test]
    fn monitor_follows_the_bash_allowlist() {
        assert!(!denied("Monitor", json!({"command": "skills/mu/mu.exe agent list"})));
        assert!(denied("Monitor", json!({"command": "tail -f C:/work/demo_app/log.txt"})));
        assert!(denied("Monitor", json!({})));
    }

    /// The CLI does not say which shell runs a command: only what Bash, PowerShell and cmd.exe read the same way passes.
    #[test]
    fn a_shell_that_is_not_named_runs_only_what_every_shell_reads_the_same() {
        let home = std::env::temp_dir().join(format!("mu-guard-any-{}", std::process::id()));
        std::fs::create_dir_all(home.join("sub")).unwrap();
        let home = paths::canonical(&home).unwrap();
        let grant = Grant { id: "r1".into(), repo: "acme/alpha".into(), number: "7".into(), sha: "a".repeat(40), method: "merge".into() };
        let c = PolicyCtx { home: home.clone(), state: home.join("state"), grants: vec![grant], ..ctx(1000) };
        let run = |cmd: &str, cwd: &Path| ToolCall::AnyShell { command: Some(cmd.into()), cwd: cwd.display().to_string() };
        let said = |cmd: &str| super::mu_tool_policy(&run(cmd, &home), &c);
        let own = format!("{}/skills/mu/{}", paths::slashes(&home.to_string_lossy()), crate::cmd::platform::MU);
        let mu = format!("skills/mu/{}", crate::cmd::platform::MU);
        for cmd in [
            format!("{mu} status"),
            format!("./{mu} agent list --json"),
            format!("\"{own}\" respond r1 --text \"Yes, do (it): 100; #3 @x {{a}} [b] * ? ~\""),
            // like in the other shells; it asks the user
            "mu status".into(),
            "gh pr view 3 -R x/y".into(),
            "bd -C C:/work/demo_app list --json".into(),
            "git -C C:/work/demo_app diff".into(),
            format!("gh pr merge 7 -R acme/alpha --merge --match-head-commit {}", "a".repeat(40)),
        ] {
            assert_eq!(said(&cmd), None, "{cmd}");
        }
        for cmd in [
            // cmd.exe knows no single quotes, and a backslash is taken away in Bash or keeps a quote from ending elsewhere
            "bd note t-1 'a b'",
            "bd note t-1 'a' 'b'",
            "bd note t-1 \"it's\"",
            "bd note t-1 \"a\\\"",
            "bd note t-1 \"a \\\" b\"",
            "bd -C C:\\work\\demo_app list",
            "skills\\mu\\mu.exe status",
            // filled in, or the start of something else, also within a text and at the end of the line
            "bd note t-1 %PATH%",
            "bd note t-1 \"%PATH%\"",
            "bd note t-1 \"!PATH!\"",
            "bd list ^",
            "bd note t-1 \"a ^\"",
            "bd note t-1 \"$HOME\"",
            "bd note t-1 \"`x`\"",
            "bd note t-1 \"a & calc\"",
            "bd note t-1 \"a | b\"",
            "bd note t-1 \"a > b\"",
            "bd list & calc",
            "bd list && calc",
            "bd list | more",
            "bd list > x",
            "bd list\ncalc",
            "bd list\r\ncalc",
            "bd list; calc",
            "bd note t-1 \"a\nb\"",
            "bd note t-1 \u{201c}a\u{201d}",
            // commands and aliases of a shell, other programs, and a program of that name somewhere else
            "cat state/mu.json",
            "type state/mu.json",
            "echo x",
            "gc state/mu.json",
            "del x",
            "dir",
            "cargo build",
            "gh.exe:x pr view 3",
            "C:/tmp/gh.exe pr view 3",
            "tools/bd list",
            "mux status",
            "a=b/mu.exe status",
            "C:/tmp/mu.exe status",
            "skills/mu/../x/mu.exe status",
            "",
            " ",
        ] {
            assert_eq!(said(cmd).as_deref(), Some(&*no_any_shell()), "{cmd}");
        }
        // read, but the programs' rules refuse it
        for cmd in ["git push", "gh api user", "gh pr merge 7 --merge"] {
            assert!(said(cmd).is_some_and(|why| why != no_any_shell()), "{cmd}");
        }
        assert_eq!(super::mu_tool_policy(&ToolCall::AnyShell { command: None, cwd: home.display().to_string() }, &c), Some(no_any_shell()));
        // only in MUTHUR's folder: relative paths and what cmd.exe finds first depend on it
        for cwd in [home.join("sub"), home.join("none"), std::env::temp_dir(), PathBuf::new()] {
            assert_eq!(super::mu_tool_policy(&run("bd list", &cwd), &c), Some(no_any_shell()), "{cwd:?}");
        }
        // cmd.exe would run these instead of the program on PATH
        for f in ["gh.bat", "BD.cmd", "git.exe", "bd", "gh.com.exe"] {
            std::fs::write(home.join(f), "").unwrap();
            let program = f.split('.').next().unwrap().to_lowercase();
            assert_eq!(said(&format!("{program} status")), Some(no_any_shell()), "{f}");
            std::fs::remove_file(home.join(f)).unwrap();
        }
        for f in ["skills.bat", "SKILLS.exe"] {
            std::fs::write(home.join(f), "").unwrap();
            for cmd in [format!("{mu} status"), format!("./{mu} status")] {
                assert_eq!(said(&cmd), Some(no_any_shell()), "{f}");
            }
            std::fs::remove_file(home.join(f)).unwrap();
        }
        std::fs::create_dir_all(home.join("skills/mu")).unwrap();
        assert_eq!(said(&format!("{mu} status")), None, "the folder itself is no program");
        // a yes without the user only for what they are never asked about, and the approved merge counts only as it was approved
        let dir = home.join("skills/mu");
        assert!(unasked(&run(&format!("{mu} status"), &home), &dir, &[]) && unasked(&run("bd list", &home), &dir, &["bd"]) && !unasked(&run("gh pr view 3", &home), &dir, &["bd"]));
        let merge = format!("gh pr merge 7 -R acme/alpha --merge --match-head-commit {}", "a".repeat(40));
        assert!(super::approved_merge(&run(&merge, &home), &c.grants).is_some() && super::approved_merge(&run(&merge.replace("merge 7", "merge 8"), &home), &c.grants).is_none());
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
    fn powershell_runs_one_plain_command() {
        for c in [
            "skills/mu/mu.exe status",
            ".\\skills\\mu\\mu.exe agent list --json",
            "mu respond r1 --text 'cargo build; git push & more'",
            "mu ask demo_app t-1 --question x --content C:/work/demo_app/d.md",
            "gh pr view 3 -R x/y",
            "gh issue create -R acme/muthur --title 'a title' --body y",
            "bd -C C:/work/demo_app list --json",
            "git -C C:/work/demo_app diff",
            "git for-each-ref '--format=(refname)' refs/heads",
        ] {
            assert_eq!(powershell(c, &ctx(1000)), None, "{c}");
        }
        // read, but the programs' rules refuse it
        for c in ["git push", "git commit -m x", "gh api user", "gh issue create -R acme/alpha --title x", "gh pr merge 7 --merge"] {
            assert!(powershell(c, &ctx(1000)).is_some_and(|why| why != no_powershell()), "{c}");
        }
        // PowerShell's own commands, other programs, and what a .cmd file would read
        for c in [
            "cat state/mu.json",
            "type state/mu.json",
            "echo x",
            "Get-Content state/mu.json",
            "Remove-Item x",
            "cargo build",
            "mux status",
            "C:/tmp/mu-evil.exe x",
            "bd note t-1 'a & calc'",
            "gh pr view '%PATH%'",
        ] {
            assert_eq!(powershell(c, &ctx(1000)), Some(no_powershell()), "{c}");
        }
        assert_eq!(super::mu_tool_policy(&ToolCall::PowerShell(None), &ctx(1000)), Some(no_powershell()));
        // the hard limit leaves mu.exe only
        assert_eq!(powershell("skills/mu/mu.exe status", &ctx(210_000)), None);
        for c in ["bd list", "mu status; cargo build", "mu status\ncargo build"] {
            assert!(powershell(c, &ctx(210_000)).is_some_and(|why| why.contains("hard limit")), "{c}");
        }
    }

    #[test]
    fn what_the_guard_lets_run_unasked() {
        let dir = ctx(1000).home.join("skills/mu");
        let may = |call: &ToolCall| unasked(call, &dir, &["gh pr view", "bd"]);
        let both = |cmd: &str| [ToolCall::PowerShell(Some(cmd.into())), ToolCall::Shell(Some(cmd.into()))].map(|x| may(&x));
        let exe = local("C:/mu/home/skills/mu/mu.exe status");
        for cmd in ["skills/mu/mu.exe status", "./skills/mu/mu.exe respond r1 --text 'a b'", exe.as_str(), "gh pr view 3", "bd list"] {
            assert_eq!(both(&crate::cmd::platform::named(cmd)), [true; 2], "{cmd}");
        }
        for cmd in ["skills\\mu\\mu.exe status", ".\\skills\\mu\\mu.exe agent list"] {
            assert_eq!(both(&crate::cmd::platform::named(cmd)), [true, false], "a backslash means the same in PowerShell only: {cmd}");
        }
        for cmd in [
            "mu status",
            "other/mu.exe status",
            "skills/mu/other/mu.exe status",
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
    fn powershell_merges_only_with_the_exact_approval() {
        let ok = format!("gh pr merge 7 -R acme/alpha --squash --match-head-commit {SHA}");
        let ps = |c: &str| ToolCall::PowerShell(Some(c.into()));
        assert_eq!(super::approved_merge(&ps(&ok), &ctx(1000).grants).map(|g| g.id.as_str()), Some("r7"));
        assert_eq!(powershell(&ok, &ctx(1000)), None);
        for c in [format!("{ok}; mu status"), format!("{ok}\ncargo build"), format!("{ok} && mu status"), format!("{ok} --admin"), format!("& {ok}"), format!("{ok} $x"), ok.replace("7 -R", "8 -R")] {
            assert!(super::approved_merge(&ps(&c), &ctx(1000).grants).is_none(), "{c}");
            assert!(powershell(&c, &ctx(1000)).is_some() && merge_attempt(&ps(&c)), "{c}");
        }
    }

    #[test]
    fn bash_allowlist() {
        for c in [
            "bd -C C:/work/demo_app list --json",
            "skills/mu/mu.exe status && ./skills/mu/mu.exe inbox",
            "\"C:/mu/home/skills/mu/mu.exe\" agent list",
            "\"C:/x/my MUTHUR/workspace/skills/mu/mu.exe\" ask demo_app t-1 --question x --content C:/work/demo_app/d.md",
            "gh pr view 3 -R x/y",
            "mu respond r1 --text \"cargo build; git push\"",
            "git status",
            "git log --oneline",
            "git -C C:/work/demo_app diff",
            "FOO=1 mu status",
            "cat state/mu.json",
            "mu help workers alpha; echo ------; mu help requests alpha",
            "tail -n 5 C:/mu/home/state/requests.json",
            // what verifies a release, and where a worker's branch and worktree are
            "gh release view muthur-b61e1c3 --repo acme/muthur --json tagName,assets",
            "gh release list -R acme/muthur",
            "gh run list --repo acme/muthur --commit b61e1c384c483c043090b819c42ed10ce551fd22 --json status,conclusion",
            "gh run view 51449679084 -R acme/muthur",
            "git for-each-ref --format='%(refname) %(objectname)' refs/heads",
            "git -C C:/work/demo_app for-each-ref refs/remotes/origin",
            "git worktree list",
            "git -C C:/work/demo_app worktree list --porcelain",
            "git cat-file -t b61e1c3",
            "git -C C:/work/demo_app cat-file -e b61e1c384c483c043090b819c42ed10ce551fd22",
        ] {
            assert!(!denied("Bash", json!({"command": c})), "{c}");
        }
        assert_eq!(denied("Bash", json!({"command": "\"C:\\x\\my MUTHUR\\workspace\\skills\\mu\\mu.exe\" status"})), !cfg!(windows));
        for c in ["cargo build", "npm test", "FOO=1 pnpm i", "pytest -q", "make", "git commit -m x", "git -C x push", "git reset --hard", "bd list && cargo test", "git checkout -b x"] {
            assert_eq!(pol("Bash", json!({"command": c})).as_deref(), Some(&*no_bash()), "{c}");
        }
        for c in [
            "gh pr comment 3 --body x",
            "gh api user",
            "ls",
            "cat C:/work/demo_app/x.py",
            "cat state/../AGENTS.md",
            "cat",
            "cat state/mu.json x.py",
            "cd 'C:\\work\\plan' && ls",
            "bd list; ls C:/work/other",
            "mu status; cat x",
            "echo x > AGENTS.md",
            "echo x>>C:/work/demo_app/a.md",
            "echo $(cargo build)",
            "echo `make`",
            "mu status; echo ok; ls",
            "git",
            "git branch -D x",
            // only the reading form of what was added
            "git worktree add ../x",
            "git worktree remove ../x --force",
            "git worktree prune",
            "git worktree",
            "git -C C:/work/demo_app worktree move a b",
            "git cat-file --textconv HEAD:a.md",
            "git cat-file --batch",
            "git cat-file -t",
            "git update-ref refs/heads/x HEAD",
            "git tag -d v1",
            "gh release create v1 -R acme/muthur",
            "gh release edit v1 -R acme/muthur --draft=false",
            "gh release upload v1 a.zip -R acme/muthur",
            "gh release delete v1 -R acme/muthur --yes",
            "gh release download v1 -R acme/muthur",
            "gh run rerun 5 -R acme/muthur",
            "gh run cancel 5 -R acme/muthur",
            "gh run delete 5 -R acme/muthur",
            "gh run download 5 -R acme/muthur",
            "gh workflow run release.yml -R acme/muthur",
            "gh release view v1 -R acme/muthur && gh release delete v1 -R acme/muthur",
            "python x.py",
            "pwsh -c ls",
            "sha256sum a.md",
            "mux status",
            "C:/tmp/mu-evil.exe x",
        ] {
            assert_eq!(pol("Bash", json!({"command": c})).as_deref(), Some(&*no_bash()), "{c}");
        }
        assert!(denied("Bash", json!({})));
    }

    #[test]
    fn mu_commands_may_hash_project_files() {
        let f = "C:/work/demo_app/draft.md";
        for c in [
            format!("mu ask demo_app t-1 --question \"Post?\" --approval --content {f}"),
            format!("skills/mu/mu.exe ask demo_app t-1 --question x --content \"{f}\""),
            format!("\"C:/mu/home/skills/mu/mu.exe\" ask demo_app t-1 --question x --content {f}"),
            format!("mu ask demo_app t-1 --question x --content C:\\work\\demo_app\\draft.md"),
            format!("\"C:/x/my MUTHUR/workspace/skills/mu/mu.exe\" ask demo_app t-1 --question x --content {f}"),
            format!("MU_X=1 mu ask demo_app t-1 --question x --content {f}"),
        ] {
            assert!(!denied("Bash", json!({"command": c})), "{c}");
        }
        assert_eq!(pol("Read", json!({"file_path": f})).as_deref(), Some(NO_READ));
        assert!(denied("Bash", json!({"command": format!("cat {f}")})));
    }

    #[test]
    fn subagents_mcp_and_the_rest() {
        assert!(!denied("Agent", json!({"model": "haiku", "prompt": "x"})));
        assert!(!denied("Task", json!({"model": "claude-haiku-5-5"})));
        assert_eq!(pol("Agent", json!({"model": "sonnet"})).as_deref(), Some(NO_SUBAGENT));
        assert!(denied("Agent", json!({"prompt": "x"})));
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
        assert!(mu_tool_policy("Bash", &json!({"command": "skills/mu/mu.exe status"}), &c).is_none());
        assert!(mu_tool_policy("Bash", &json!({"command": "\"C:/x/skills/mu/mu.exe\" respond r1"}), &c).is_none());
        assert!(mu_tool_policy("Read", &json!({"file_path": "C:/x/a"}), &ctx(199_999)).is_none());
    }
}
