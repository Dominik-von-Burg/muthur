//! The one rule for shell commands of MUTHUR's session: it does no project work itself. What is recognised as work is refused:
//! changing files, building, running code, committing, pushing, merging. Every other command is left to the permissions of the
//! agent CLI. A guardrail, not a sandbox: a program that is not named here passes.
use super::{in_project, is_mu_cmd, is_secret, is_state_write, norm, project_roots, PolicyCtx, NO_SECRET, NO_WORK};
use crate::code_host::{CodeHost, HostCommand};
use crate::{adapters, paths, pr, shell};
use std::path::Path;

/// Change files or folders.
const WRITERS: &[&str] = &[
    "rm", "rmdir", "mv", "cp", "mkdir", "touch", "ln", "tee", "dd", "truncate", "chmod", "chown", "chgrp", "install", "rsync", "scp", "patch", "shred", "unlink", "vi", "vim", "nano", "emacs", "ed", "code",
    // cmd.exe and PowerShell, with their aliases
    "del", "erase", "rd", "md", "ren", "copy", "move", "ri", "ni", "mi", "ci", "cpi", "rni", "ac", "clc", "set-content", "add-content", "clear-content", "out-file", "new-item", "remove-item", "move-item",
    "copy-item", "rename-item", "set-item", "set-itemproperty", "new-itemproperty", "remove-itemproperty", "tee-object", "export-csv", "export-clixml", "expand-archive", "compress-archive",
];
/// Run whatever they are given.
const RUNNERS: &[&str] = &[
    "sh", "bash", "zsh", "dash", "fish", "cmd", "powershell", "pwsh", "python", "python3", "py", "node", "deno", "bun", "ruby", "perl", "php", "lua", "eval", "source", ".", "invoke-expression", "iex", "start",
    "start-process", "saps", "invoke-item", "ii",
];
/// Build, test, format or install.
const BUILDERS: &[&str] = &[
    "cargo", "rustc", "rustup", "rustfmt", "make", "gmake", "cmake", "ninja", "meson", "bazel", "msbuild", "dotnet", "go", "gofmt", "gcc", "g++", "clang", "cl", "javac", "mvn", "gradle", "npm", "npx", "pnpm", "yarn",
    "tsc", "webpack", "vite", "jest", "vitest", "eslint", "prettier", "pip", "pip3", "uv", "poetry", "pytest", "tox", "black", "ruff", "apt", "apt-get", "brew", "winget", "choco",
];
/// Run the command that follows their options.
const WRAPPERS: &[&str] = &["sudo", "doas", "timeout", "nice", "ionice", "stdbuf", "setsid", "xargs", "flock"];
const SCRIPTS: &[&str] = &[".sh", ".ps1", ".bat", ".cmd", ".py", ".js"];

/// Why a command line is refused; `dir`: the folder it runs in.
pub(super) fn refusal(line: &str, dir: &Path, c: &PolicyCtx) -> Option<String> {
    let mut dir = dir.to_path_buf();
    for call in shell::calls(line) {
        if !call.writes.iter().all(|w| !w.computed && may_write(&w.text, &dir, c) || is_nowhere(&w.text)) {
            return Some(NO_WORK.into());
        }
        if call.program.is_empty() {
            continue;
        }
        let words: Vec<String> = std::iter::once(paths::shell_word(&call.program)).chain(call.args.into_iter().map(|a| a.text)).collect();
        if let Some(why) = judge(&words, &dir, c) {
            return Some(why);
        }
        if matches!(words[0].to_ascii_lowercase().as_str(), "cd" | "pushd" | "set-location" | "sl") {
            if let Some(to) = words.iter().skip(1).find(|w| !w.starts_with('-') && *w != "/d") {
                dir = norm(to, &dir);
            }
        }
    }
    None
}

/// The code host a command line talks to, and what the command does there. None: not a code host's program.
fn host_command(t: &[String]) -> Option<(&'static dyn CodeHost, HostCommand)> {
    let host = adapters::host_of_program(&super::base_name(t.first()?))?;
    Some((host, host.command(&t[1..])))
}

fn is_nowhere(target: &str) -> bool {
    target == "/dev/null" || target.eq_ignore_ascii_case("nul") || target.eq_ignore_ascii_case("$null")
}

/// As the Write tool: only MUTHUR's own state files.
fn may_write(target: &str, dir: &Path, c: &PolicyCtx) -> bool {
    is_state_write(&norm(target, dir).to_string_lossy(), c)
}

/// It only asks a program what it is.
fn only_asks(args: &[String]) -> bool {
    !args.is_empty() && args.iter().all(|a| matches!(a.as_str(), "--version" | "-V" | "-v" | "--help" | "-h" | "version"))
}

/// `python3.12` is `python`.
fn unversioned(name: &str) -> &str {
    name.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.')
}

/// One command, its program first.
fn judge(t: &[String], dir: &Path, c: &PolicyCtx) -> Option<String> {
    let (program, args) = t.split_first()?;
    if is_mu_cmd(program) {
        return None;
    }
    let name = super::base_name(program);
    let refused = || Some(NO_WORK.to_string());
    if let Some((host, command)) = host_command(t) {
        return match command {
            HostCommand::Read => None,
            HostCommand::Merge => Some("Delegate the merge to a worker. Pass along the reviewed pull request and the user’s decision.".into()),
            HostCommand::Issue(repo) => {
                let ok = repo.zip(c.mu_repo.as_deref()).is_some_and(|(r, mine)| pr::qualify(host, &r).eq_ignore_ascii_case(mine));
                (!ok).then(|| format!("MUTHUR files and comments workflow issues only on its own repo (mu_repo in projects.yaml): {}.", host.issue_rule()))
            }
            HostCommand::Other if only_asks(args) => None,
            HostCommand::Other => refused(),
        };
    }
    if let Some(tasks) = adapters::task_system_of_program(&name) {
        return (!tasks.coordinator_may(args)).then(|| NO_WORK.into());
    }
    if name == "git" {
        return if git_reads(args) { None } else { refused() };
    }
    // the rest of the words from the first one that is no option, number or placeholder
    let inner = |words: &[String]| {
        let at = words.iter().position(|w| !(w.starts_with('-') || w == "{}" || w.starts_with(|c: char| c.is_ascii_digit()) || w.contains('=')))?;
        judge(&words[at..], dir, c)
    };
    // left over from `env -i x`; `command -v x` only looks x up
    if name.starts_with('-') {
        return if name == "-v" { None } else { inner(args) };
    }
    if WRAPPERS.contains(&name.as_str()) {
        return inner(args);
    }
    let has = |pred: &dyn Fn(&str) -> bool| args.iter().any(|a| pred(a));
    let short = |a: &str, letter: char| a.starts_with('-') && !a.starts_with("--") && a.contains(letter);
    let work = match name.as_str() {
        "sed" => has(&|a| short(a, 'i') || a.starts_with("--in-place")),
        "sort" => has(&|a| short(a, 'o') || a.starts_with("--output")),
        "tar" => !args.first().is_some_and(|a| a.contains('t') && !a.contains(['x', 'c', 'r', 'u'])),
        "unzip" => !has(&|a| a == "-l" || a == "-Z"),
        "find" => {
            if has(&|a| a == "-delete" || a.starts_with("-fprint") || a == "-fls") {
                return refused();
            }
            let run = |a: &String| matches!(a.as_str(), "-exec" | "-execdir" | "-ok" | "-okdir");
            if let Some(why) = args.iter().enumerate().filter(|(_, a)| run(a)).find_map(|(i, _)| judge(&args[i + 1..], dir, c)) {
                return Some(why);
            }
            false
        }
        n if [WRITERS, RUNNERS, BUILDERS].iter().any(|list| list.contains(&n) || list.contains(&unversioned(n))) => !only_asks(args),
        n => {
            // a script, or a program that a project holds
            let path = program.replace('\\', "/");
            SCRIPTS.iter().any(|s| n.ends_with(s)) || path.contains('/') && in_project(&norm(&path, dir), &project_roots(c))
        }
    };
    if work {
        return refused();
    }
    // a file that usually holds secrets, named in a project
    let roots = project_roots(c);
    let secret = |a: &String| {
        let spelled = norm(a, dir);
        !a.starts_with('-')
            && paths::canonical(&spelled).is_ok_and(|real| (in_project(&spelled, &roots) || in_project(&real, &roots)) && (is_secret(&spelled, &roots) || is_secret(&real, &roots)))
    };
    args.iter().any(secret).then(|| NO_SECRET.into())
}

/// git, only in the forms that read.
fn git_reads(args: &[String]) -> bool {
    const ALWAYS: [&str; 17] = ["status", "log", "diff", "show", "rev-parse", "rev-list", "remote", "ls-remote", "ls-files", "ls-tree", "describe", "shortlog", "blame", "for-each-ref", "merge-base", "name-rev", "grep"];
    let mut i = 0;
    while let Some(a) = args.get(i) {
        match a.as_str() {
            "-C" | "-c" => i += 2,
            "--version" | "--help" => return true,
            a if a.starts_with('-') => i += 1,
            _ => break,
        }
    }
    let Some((sub, rest)) = args.get(i..).and_then(|a| a.split_first()) else { return false };
    if rest.iter().any(|a| a.starts_with("--output") || a.starts_with("--open-files-in-pager") || sub == "grep" && a.starts_with("-O")) {
        return false;
    }
    let first = rest.first().map(String::as_str);
    let all = |ok: &[&str]| rest.iter().all(|a| ok.contains(&a.as_str()) || a.starts_with("--sort=") || a.starts_with("--format="));
    match sub.as_str() {
        "worktree" => first == Some("list"),
        "stash" => matches!(first, Some("list" | "show")),
        "reflog" => matches!(first, None | Some("show")),
        "config" => rest.iter().any(|a| matches!(a.as_str(), "--get" | "--get-all" | "--get-regexp" | "--list" | "-l")),
        "branch" => all(&["-a", "-r", "-v", "-vv", "-l", "--all", "--remotes", "--list", "--show-current", "--merged", "--no-merged"]) || matches!(first, Some("--list" | "--contains")),
        "tag" => all(&["-l", "--list", "-n"]) || matches!(first, Some("-l" | "--list" | "--contains")),
        // its other modes run filters or read a batch
        "cat-file" => rest.iter().any(|a| !a.starts_with('-')) && rest.iter().filter(|a| a.starts_with('-')).all(|a| matches!(a.as_str(), "-t" | "-s" | "-e" | "-p")),
        sub => ALWAYS.contains(&sub),
    }
}
