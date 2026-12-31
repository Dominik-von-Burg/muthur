//! MUTHUR core: everything behind the `mu` CLI and the `mu-app` window (status, inbox, respond, approve, learn).
//! It reaches agent CLIs, task systems and code hosts only through their interfaces (`adapters`), and never does anything
//! about a PR.
pub mod action;
pub mod adapters;
pub mod agent_cli;
pub mod agents;
pub mod ask;
pub mod attach;
pub mod call;
pub mod channel;
pub mod checkin;
pub mod code_host;
pub mod config;
pub mod coordinator;
pub mod credentials;
pub mod deliverable;
pub mod desktop;
pub mod done;
pub mod exec;
pub mod guard;
pub mod guide;
pub mod hook;
pub mod inbox;
pub mod issue;
pub mod learn;
pub mod ledger;
pub mod limits;
pub mod observe;
#[cfg_attr(windows, path = "paths/windows.rs")]
#[cfg_attr(not(windows), path = "paths/linux.rs")]
pub mod paths;
// only text is worked on there, so its tests run here too
#[cfg(all(test, windows))]
#[path = "paths/linux.rs"]
#[allow(dead_code)]
mod linux_paths;
pub mod permit;
pub mod platform;
pub mod pr;
pub mod process;
pub mod project;
pub mod provider;
pub mod queue;
pub mod rec;
pub mod review;
pub mod service;
pub mod sessions;
pub mod shell;
pub mod snapshot;
pub mod sources;
pub mod starts;
pub mod status;
pub mod store;
pub mod task;
pub mod task_system;
pub mod tasks;
pub mod usage;
pub mod watch;

// The unit tests here use the real adapters. They are separate crates that depend on this one, so a test build compiles
// their source in as modules; a normal build cannot see them (the compiler keeps the dependency direction).
#[cfg(test)]
extern crate self as mu_core;
#[cfg(test)]
#[path = "../../adapters/beads/src/lib.rs"]
mod beads_adapter;
#[cfg(test)]
#[path = "../../adapters/claude/src/lib.rs"]
mod claude_adapter;
#[cfg(test)]
#[path = "../../adapters/github/src/lib.rs"]
mod github_adapter;

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// A JSON string value, or "" for anything else.
pub(crate) fn text(v: &serde_json::Value) -> &str {
    v.as_str().unwrap_or("")
}

/// The commands of `mu`.
pub use mu_protocol as cmd;
pub use mu_protocol::refuse;

pub(crate) fn path_dirs() -> Vec<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path).filter(|d| d.is_absolute()).collect()
}

/// Absolute program (plus leading arguments) of a command line tool. Never the current folder, never a shell.
pub fn resolve(name: &str) -> Result<(PathBuf, Vec<PathBuf>), String> {
    // an absolute program path (mu action run) is used as given; `x.exe` is looked up as `x`
    let p = Path::new(name);
    if p.is_absolute() {
        return if p.is_file() { Ok((p.to_path_buf(), vec![])) } else { Err(format!("{name} does not exist")) };
    }
    let name = name.strip_suffix(".exe").or_else(|| name.strip_suffix(".EXE")).unwrap_or(name);
    let var = format!("MU_{}", name.to_uppercase());
    if let Some(p) = std::env::var_os(&var).filter(|v| !v.is_empty()) {
        let p = PathBuf::from(p);
        if p.is_absolute() && p.is_file() {
            return Ok((p, vec![]));
        }
        return Err(format!("{var} must be the absolute path of an existing executable, got {}", p.display()));
    }
    for dir in path_dirs() {
        if let Some(found) = platform::program_in(&dir, name) {
            return Ok(found);
        }
    }
    Err(format!("cannot find {name} in the absolute folders on PATH - install it or set {var} to its full path"))
}

pub fn run_raw(name: &str, args: &[&str]) -> Result<String, String> {
    run_cmd(name, args, None, false)
}

/// Like `run_raw`, with the working directory `cwd` (for a program that starts in the current folder).
pub fn run_in(name: &str, args: &[&str], cwd: &Path) -> Result<String, String> {
    run_cmd(name, args, Some(cwd), false)
}

/// Launch a native worker CLI with the worker environment.
pub fn run_worker(name: &str, args: &[&str], cwd: &Path) -> Result<String, String> {
    run_cmd(name, args, Some(cwd), true)
}

fn run_cmd(name: &str, args: &[&str], cwd: Option<&Path>, worker: bool) -> Result<String, String> {
    let (prog, pre) = resolve(name)?;
    let mut cmd = Command::new(&prog);
    if let Some(d) = cwd {
        cmd.current_dir(d);
    }
    if worker {
        agent_cli::worker_environment(&mut cmd)?;
    }
    cmd.args(&pre).args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    platform::no_window(&mut cmd);
    let mut child = cmd.spawn().map_err(|e| format!("cannot start {name} ({}): {e}", prog.display()))?;
    let pipe = |p: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut b = vec![];
            if let Some(mut p) = p {
                p.read_to_end(&mut b).ok();
            }
            b
        })
    };
    let out_t = pipe(child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
    let err_t = pipe(child.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
    let secs: u64 = std::env::var("MU_TIMEOUT_SECS").ok().and_then(|s| s.parse().ok()).filter(|s| *s > 0).unwrap_or(120);
    let deadline = Instant::now() + Duration::from_secs(secs);
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if Instant::now() >= deadline => {
                child.kill().ok();
                child.wait().ok();
                return Err(format!("{name} timed out after {secs}s and was stopped - retry; check for a stuck {name} process"));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => return Err(format!("{name}: {e}")),
        }
    };
    let out = out_t.join().unwrap_or_default();
    let err = err_t.join().unwrap_or_default();
    if !status.success() {
        let err = String::from_utf8_lossy(&err);
        let last = err.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("command failed");
        return Err(format!("{name} failed: {}{}", last.trim().chars().take(300).collect::<String>(), failure_hint(name, last)));
    }
    Ok(String::from_utf8_lossy(&out).into_owned())
}

/// What to check after a tool failed, judged by its last line; nothing when that says nothing about the cause.
fn failure_hint(name: &str, last: &str) -> String {
    let l = last.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| l.contains(w));
    if has(&["auth", "log in", "login", "logged", "credential", "token", "401", "403"]) {
        format!(" - check that {name} is logged in")
    } else if has(&["not found", "no such", "does not exist", "could not resolve"]) {
        " - check the id and the workspace".into()
    } else if has(&["lock", "timeout", "timed out", "connection", "busy"]) {
        " - it may be busy: retry".into()
    } else {
        String::new()
    }
}

/// What a tool that printed nothing gets for an answer. Nothing is not "none": a list with no entries is printed as `[]`.
pub fn no_answer(name: &str) -> String {
    format!("{name} printed nothing where it should have answered - what it holds is unknown, nothing was concluded from it; retry")
}

/// The JSON a tool printed. Err: it failed, or it printed nothing or something else (never an empty list).
pub fn run_json(name: &str, args: &[&str]) -> Result<serde_json::Value, String> {
    json_answer(name, &run_raw(name, args)?)
}

pub fn json_answer(name: &str, text: &str) -> Result<serde_json::Value, String> {
    if text.trim().is_empty() {
        return Err(no_answer(name));
    }
    serde_json::from_str(text).map_err(|e| format!("{name} returned invalid JSON: {e}"))
}
