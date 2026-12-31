//! The hooks of MUTHUR-launched sessions, whichever agent CLI runs them: `mu hook <event>` and `mu statusline`, plus the settings
//! files that wire them in (`write_settings`). A hook must never fail or print anything but a decision: every
//! error goes to state/hook.log and the exit code stays 0.
use crate::adapters;
use crate::agent_cli::{AgentCli, Answer, Event, HookInput, HookSpec, SessionRef, Settings, StatusLine, ToolCall};
use crate::call::{Call, Caller};
use crate::cmd;
use crate::config::{DEFAULT_CONTEXT_HARD_LIMIT, DEFAULT_CONTEXT_LIMIT};
use crate::guard;
use crate::ledger::{self, mu_state, now, set_mu_state};
use crate::permit;
use crate::refuse;
use crate::sessions::{self, Session};
use crate::status::{self, state_dir};
use serde_json::{json, Map, Value};
use std::io::Write;
use std::path::{Path, PathBuf};

const LOG: &str = "hook.log";
const LOG_MAX: u64 = 64 * 1024;
const EVENTS: [&str; 10] = ["session-start", "prompt", "stop", "notification", "session-end", "pretool", "ran", "denied", "permission", "after-turn"];
const HANDOFF: &str =
    "This session's context is full: a fresh session takes over after this turn. What is in no task and not in MUTHUR yet goes into state/handoff.md, which the next session is given.";

pub(crate) fn log(home: &Path, line: &str) {
    let path = state_dir(home).join(LOG);
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > LOG_MAX) {
        std::fs::remove_file(&path).ok();
    }
    std::fs::create_dir_all(state_dir(home)).ok();
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        writeln!(f, "{} {}", now(), line.replace('\n', " ")).ok();
    }
}

// ---- pure decisions ----

/// A renewal moves `rotate` in mu.json through requested, asked (for the handoff) and ready, one step at each end of MUTHUR's
/// turn: (the next step, what MUTHUR is told). None: no renewal is under way.
fn renewal(rotate: &str) -> Option<(&'static str, Option<&'static str>)> {
    match rotate {
        "requested" => Some(("asked", Some(HANDOFF))),
        "asked" | "ready" => Some(("ready", None)),
        _ => None,
    }
}

fn k(n: u64) -> String {
    if n >= 1000 {
        format!("{}k", (n + 500) / 1000)
    } else {
        n.to_string()
    }
}

pub fn statusline_text(tokens: u64, limit: u64) -> String {
    format!("MUTHUR \u{b7} ctx {}/{}", k(tokens), k(limit))
}

// ---- settings ----

/// Write the settings files that wire `agent`'s sessions to mu.exe, under state/settings (the default CLI) or
/// state/settings/<agent>.
pub fn write_settings(home: &Path, agent: &dyn AgentCli) -> Result<Settings, String> {
    let exe =
        status::mu_exe(home).ok_or_else(|| format!("{} is missing in {}: install the MUTHUR release again", crate::cmd::platform::MU, home.join("bin").display()))?.display().to_string();
    let exe = crate::paths::slashes(&exe);
    let mut dir = state_dir(home).join("settings");
    let mut hook_args = String::new();
    if agent.id() != adapters::default_agent().id() {
        dir = dir.join(agent.id());
        hook_args = format!(" --agent {}", agent.id());
    }
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    // Workers can register deliverables when useful; a task without a tool of its own can also be read and noted with MUTHUR.
    let agent_commands = adapters::task_systems()
        .iter()
        .flat_map(|t| t.agent_commands())
        .map(|c| c.to_string())
        .chain([crate::deliverable::command(), crate::status::mu_command("recurring complete")])
        .chain([crate::issue::command()])
        .collect();
    let coordinator_commands = adapters::hosts().iter().flat_map(|h| h.coordinator_commands()).copied().collect();
    agent.write_settings(&HookSpec { dir: &dir, exe: &exe, hook_args: &hook_args, agent_commands, coordinator_commands })
}

/// The commands MUTHUR's session runs without a permission prompt, besides `mu.exe`, once the guard let them pass.
fn coordinator_commands() -> Vec<&'static str> {
    let hosts = adapters::hosts().iter().flat_map(|h| h.coordinator_commands());
    hosts.chain(adapters::task_systems().iter().flat_map(|t| t.agent_commands())).copied().collect()
}

// ---- hook runtime ----

/// Find the registry entry for the incoming session: exact session_id, else the entry whose short_id is a prefix of it
/// (a CLI that picks the session id itself may first be registered by its short id only). Fills in the full id and transcript.
fn bind(cli: &dyn AgentCli, home: &Path, input: &HookInput) -> Result<Option<Session>, String> {
    let (sid, tp) = (input.session_id.as_str(), input.log.as_str());
    if sid.is_empty() {
        return Ok(None);
    }
    // only the CLI that runs a session speaks for it
    let matches = |s: &Session| s.session_id == sid && s.agent_id() == cli.id();
    let by_short = |s: &Session| s.agent_id() == cli.id() && !s.short_id.is_empty() && sid.starts_with(&s.short_id);
    let all = sessions::load(home)?;
    let found = all.iter().find(|s| matches(s)).or_else(|| all.iter().find(|s| by_short(s)));
    match found {
        None => Ok(None),
        Some(s) if s.session_id == sid && (tp.is_empty() || s.transcript == tp) => Ok(Some(s.clone())),
        Some(_) => sessions::update(home, |list| {
            let i = list.iter().position(matches).or_else(|| list.iter().position(by_short));
            Ok(i.map(|i| {
                list[i].session_id = sid.to_string();
                if !tp.is_empty() {
                    list[i].transcript = tp.to_string();
                }
                list[i].clone()
            }))
        }),
    }
}

/// The session is in `state` now; `also` sets what else its event says. One that ended stays so: its last hook may still be on its
/// way when MUTHUR ends it.
fn set_state(home: &Path, id: &str, state: &str, also: impl FnOnce(&mut Session)) -> Result<Session, String> {
    sessions::update(home, |list| {
        let s = list.iter_mut().find(|s| s.session_id == id).ok_or("session vanished from the registry")?;
        s.state = if s.ended() { "ended" } else { state }.into();
        s.state_at = now();
        s.waiting_for.clear();
        also(s);
        Ok(s.clone())
    })
}

/// What to tell MUTHUR before it may end its turn, if anything: the handoff of a renewal, else new answers.
fn on_stop(home: &Path) -> Result<Option<String>, String> {
    let Some((next, told)) = renewal(mu_state(home)["rotate"].as_str().unwrap_or("")) else {
        return ledger::tell_mu(home, "stop-hook");
    };
    set_mu_state(home, |m| drop(m.insert("rotate".into(), json!(next))))?;
    Ok(told.map(String::from))
}

/// (soft, hard) context limits: those of projects.yaml `mu:`, but no more than 75% and 90% of the model's `window`. Limits
/// it cannot reach would never renew MUTHUR. None: the window is not known.
pub fn limits(cfg: &Value, window: Option<u64>) -> (u64, u64) {
    let get = |k: &str, d: u64, share: u64| cfg["mu"][k].as_u64().filter(|n| *n > 0).unwrap_or(d).min(window.map_or(u64::MAX, |w| w / 100 * share));
    let soft = get("context_limit", DEFAULT_CONTEXT_LIMIT, 75);
    (soft, get("context_hard_limit", DEFAULT_CONTEXT_HARD_LIMIT, 90).max(soft))
}

/// `limits` for the MUTHUR session that runs: its status line told the window (`statusline`).
fn limits_now(home: &Path, cfg: &Value) -> (u64, u64) {
    limits(cfg, mu_state(home)["context_window"].as_u64())
}

fn load_cfg(home: &Path) -> Value {
    crate::config::load(home).unwrap_or(Value::Null)
}

/// Current context size of the MUTHUR session: the transcript tail (fresh), else what the status line last recorded.
fn mu_context(cli: &dyn AgentCli, home: &Path, s: &Session, input: &HookInput) -> u64 {
    let tp = if input.log.is_empty() { &s.transcript } else { &input.log };
    let log = if tp.is_empty() { cli.log_path(&s.cwd, &s.session_id) } else { Some(PathBuf::from(tp)) };
    let StatusLine { tokens: fresh, window, plan } = log.as_deref().map(|l| cli.status_in_log(l)).unwrap_or_default();
    if let Some(plan) = plan {
        crate::limits::store(home, &plan, jiff::Timestamp::now().as_second());
    }
    let tokens = fresh.unwrap_or_else(|| mu_state(home)["context_tokens"].as_u64().unwrap_or(0));
    if fresh.is_some() {
        set_mu_state(home, |m| {
            m.insert("context_tokens".into(), json!(tokens));
            m.insert("context_at".into(), json!(now()));
            // where no status line tells it
            if window.is_some() {
                m.insert("context_window".into(), json!(window));
                m.insert("context_limit".into(), json!(limits(&load_cfg(home), window).0));
            }
        })
        .ok();
    }
    tokens
}

/// Is the MUTHUR session's context full? Then it is to be renewed.
fn check_context(cli: &dyn AgentCli, home: &Path, s: &Session, input: &HookInput, cfg: &Value) -> Result<(), String> {
    if s.role == sessions::COORDINATOR && mu_context(cli, home, s, input) >= limits_now(home, cfg).0 {
        set_mu_state(home, request_renewal)?;
    }
    Ok(())
}

/// Ask for a renewal (handoff, then a fresh MUTHUR) unless one is already under way.
fn request_renewal(m: &mut Map<String, Value>) {
    if m.get("rotate").and_then(Value::as_str).unwrap_or("").is_empty() {
        m.insert("rotate".into(), json!("requested"));
    }
}

/// A worker's call is never denied: MUTHUR only relays a specific native permission decision the user made.
/// A workflow approval is not a native permission grant.
fn on_worker_call(home: &Path, s: &Session, call: &ToolCall) -> Option<Answer> {
    // what an unnamed shell makes of it is not certain: the user is asked, with what the CLI says then
    if matches!(call, ToolCall::AnyShell { .. }) {
        return None;
    }
    // the one call the user allowed once in the app, after the agent CLI's own check had refused it
    let allowed = permit::attempt(home, s, call).unwrap_or_else(|e| {
        log(home, &format!("pretool: requests unreadable, nothing allowed once: {e}"));
        None
    });
    allowed.map(|id| {
        log(home, &format!("pretool: a command of {} allowed once by the user ({id})", s.task));
        acting(home, s, &id, call);
        Answer::Allow(format!("allowed once by the user in MUTHUR's app ({id})"))
    })
}

/// The worker is about to do what the user allowed with request `id`. Until its turn is over it may still be doing it: if MUTHUR
/// closes meanwhile, the result is not known.
fn acting(home: &Path, s: &Session, id: &str, call: &ToolCall) {
    if let Some(what) = call.command_line() {
        set_acting(home, s, id, what);
    }
}

fn set_acting(home: &Path, s: &Session, id: &str, what: &str) {
    let done = sessions::update(home, |list| {
        list.iter_mut().filter(|x| x.session_id == s.session_id).for_each(|x| x.acting = format!("{id} {what}"));
        Ok(())
    });
    if let Err(e) = done {
        log(home, &format!("{id} is being carried out, which could not be saved: {e}"));
    }
}

fn on_pretool(cli: &dyn AgentCli, home: &Path, s: &Session, input: &HookInput, call: &ToolCall, cfg: &Value, caller: &Caller) -> Result<Option<Answer>, String> {
    if s.role == "worker" {
        return Ok(on_worker_call(home, s, call));
    }
    if let Some(cmd) = call.command_line() {
        crate::observe::will_run(cfg, cmd);
    }
    if s.role != sessions::COORDINATOR {
        return Ok(None);
    }
    if let Some(why) = guard::text_loss(call) {
        return Ok(Some(Answer::Deny(why.into())));
    }
    let hard = limits_now(home, cfg).1;
    let tokens = mu_context(cli, home, s, input);
    let workspaces = cfg["projects"].as_array().map(|a| a.iter().filter_map(|p| p["workspace"].as_str()).map(PathBuf::from).collect()).unwrap_or_default();
    let mu_repo = crate::checkin::mu_repo(cfg);
    let c = guard::PolicyCtx { cli, home: home.to_path_buf(), state: state_dir(home), workspaces, tokens, hard_limit: hard, mu_repo };
    let reason = guard::mu_tool_policy(call, &c);
    if tokens >= hard {
        // best effort: a failed renewal request must never drop the decision (the Stop hook and the status line ask again)
        if let Err(e) = set_mu_state(home, request_renewal) {
            log(home, &format!("pretool: renewal request failed: {e}"));
        }
    }
    if let Some(r) = reason {
        return Ok(Some(Answer::Deny(r)));
    }
    let bin = home.join("bin");
    let verification = guard::verify_mu_path(&bin, &caller.hook_path);
    let verified_mu = verification.is_ok();
    if let Some(reason) = verification.err().filter(|_| guard::wrong_mu_path(call, verified_mu)) {
        return Ok(Some(Answer::Deny(format!("MUTHUR cannot verify mu on PATH because {reason}."))));
    }
    let permitted = guard::unasked(call, &bin, &coordinator_commands(), verified_mu) || guard::writes_handoff(call, home);
    Ok(permitted.then(|| Answer::Allow("MUTHUR's guard allows this".into())))
}

/// The guard's answer for a session that runs with MUTHUR's settings but is not a registered MUTHUR: a second session named
/// MUTHUR (one started from a slash command or agent view, or left from an app that has ended) would otherwise run unguarded.
pub const NOT_REGISTERED_MU: &str =
    "This session runs with MUTHUR's settings but is not the MUTHUR that mu-app started, so MUTHUR's guard does not cover it. Stop here: close this session and use the MUTHUR in mu-app.";

/// Where no hook of its CLI can wake MUTHUR's session, the core watches from its start and after each turn, and wakes it, as
/// `Event::AfterTurn` does in a hook.
fn watch_for(cli: &dyn AgentCli, home: &Path, s: &Session) {
    let Some(cli) = adapters::agent(cli.id()).filter(|c| s.role == sessions::COORDINATOR && !c.hook_wakes()) else { return };
    let (home, s) = (home.to_path_buf(), s.clone());
    std::thread::spawn(move || {
        let session = SessionRef { session_id: &s.session_id, short_id: &s.short_id };
        crate::watch::deliver(&home, &s.session_id, |text| cli.send(&session, text));
    });
}

/// `mu_settings`: the session runs with the coordinator's settings.
fn handle_as(cli: &dyn AgentCli, home: &Path, input: &HookInput, cfg: &Value, mu_settings: bool, caller: &Caller) -> Result<Option<Answer>, String> {
    let guarding = mu_settings && matches!(input.event, Event::Tool(_));
    let Some(s) = bind(cli, home, input)? else {
        if guarding {
            log(home, &format!("pretool: denied for unregistered session {} with MUTHUR's settings", if input.session_id.is_empty() { "?" } else { &input.session_id }));
            return Ok(Some(Answer::Deny(NOT_REGISTERED_MU.into())));
        }
        return Ok(None);
    };
    if guarding && s.role != sessions::COORDINATOR {
        return Ok(Some(Answer::Deny(NOT_REGISTERED_MU.into())));
    }
    let id = s.session_id.clone();
    // MUTHUR is stopping it, or did: nothing is allowed any more, and its end is no end of the worker (`agents::closing`)
    if !s.closed_at.is_empty() {
        return Ok(None);
    }
    match &input.event {
        Event::SessionStarted => {
            set_state(home, &id, "idle", |_| {})?;
            watch_for(cli, home, &s);
        }
        Event::TurnStarted => {
            set_state(home, &id, "busy", |s| s.turn_at = now())?;
            check_context(cli, home, &s, input, cfg)?;
        }
        Event::Tool(call) => return on_pretool(cli, home, &s, input, call, cfg, caller),
        // a worker's permission requests come as `Event::Asks`
        Event::MayRun(call) if s.role == sessions::COORDINATOR => {
            let answer = match on_pretool(cli, home, &s, input, call, cfg, caller)? {
                Some(Answer::Allow(_)) => Some(Answer::AllowPrompt),
                Some(Answer::Deny(why)) => Some(Answer::DenyPrompt(why)),
                _ => None,
            };
            if answer.is_none() {
                set_state(home, &id, "waiting", |s| s.waiting_for = call.command_line().unwrap_or("a permission").into())?;
            }
            return Ok(answer);
        }
        Event::MayRun(_) => {}
        Event::Ran(call) => {
            // the user has answered
            if s.role == sessions::COORDINATOR && s.state == "waiting" {
                set_state(home, &id, "busy", |_| {})?;
            }
            if let (sessions::COORDINATOR, Some(cmd)) = (s.role.as_str(), call.command_line()) {
                crate::observe::ran(cfg, cmd);
            }
        }
        Event::TurnEnded { background } => {
            if s.role == sessions::COORDINATOR {
                crate::observe::turn_over();
                // its last answer may have filled it, and not every CLI has a status line that says so
                check_context(cli, home, &s, input, cfg)?;
            }
            if s.role == "worker" {
                permit::turn_ended(home, &id, *background);
            }
            let out = if s.role == sessions::COORDINATOR { on_stop(home)? } else { None };
            let s = match out {
                None => set_state(home, &id, "idle", |s| {
                    s.background = *background;
                    if !background {
                        s.acting.clear();
                    }
                })?,
                Some(_) => set_state(home, &id, "busy", |_| {})?,
            };
            // Both observers can read the session as soon as they wake.
            if s.role == "worker" {
                crate::observe::look_at(&s.project);
                crate::watch::worker_stopped(home, &s);
            } else if out.is_none() {
                watch_for(cli, home, &s);
            }
            return Ok(out.map(Answer::KeepWorking));
        }
        Event::NeedsPermission(what) => {
            set_state(home, &id, "waiting", |s| s.waiting_for = what.clone())?;
        }
        Event::Refused(r) => {
            if s.role == "worker" && !s.ended() {
                permit::refused(home, &s, r)?;
            }
        }
        Event::Asks(r) => {
            if s.role == "worker" && !s.ended() {
                let answer = permit::ask(home, &s, r, caller)?;
                if let Some((id, Answer::AllowPrompt)) = &answer {
                    set_acting(home, &s, id, &r.text);
                }
                return Ok(answer.map(|(_, a)| a));
            }
        }
        Event::AfterTurn => {
            let text = if s.role == sessions::COORDINATOR { crate::watch::wait(home, &id, caller) } else { permit::wait(home, &id, caller) };
            return Ok(text.map(Answer::Wake));
        }
        Event::Idle => {
            set_state(home, &id, "idle", |_| {})?;
        }
        Event::SessionEnded => {
            let ended = set_state(home, &id, "ended", |s| {
                if s.ended_at.is_empty() {
                    s.ended_at = now();
                }
            })?;
            permit::session_ended(home, &id);
            if let Err(e) = crate::usage::snapshot_session(home, &ended) {
                log(home, &format!("usage snapshot for {id} failed: {e}"));
            }
        }
        Event::Other => {}
    }
    Ok(None)
}

fn input_of(call: &Call) -> Value {
    serde_json::from_str(&call.input).unwrap_or(Value::Null)
}

fn statusline(home: &Path, input: &Value, cfg: &Value) -> Result<String, String> {
    let cli = crate::coordinator::cli(home);
    let StatusLine { tokens, window: told, plan } = cli.read_status(input);
    if let Some(plan) = plan {
        crate::limits::store(home, &plan, jiff::Timestamp::now().as_second());
    }
    let session = bind(cli, home, &cli.read_event("statusline", input))?.filter(|s| s.role == sessions::COORDINATOR);
    let cur = mu_state(home);
    // a last word of the session before says nothing about the window of the one that runs
    let runs = session.as_ref().is_some_and(|s| cur["session_id"].as_str().is_none_or(|id| id == s.session_id));
    let window = told.or(cur["context_window"].as_u64());
    let limit = limits(cfg, window).0;
    let shown = tokens.unwrap_or_else(|| cur["context_tokens"].as_u64().unwrap_or(0));
    if session.is_some() && (tokens.is_some() || runs && told.is_some()) {
        set_mu_state(home, |m| {
            if runs {
                m.insert("context_window".into(), json!(window));
                m.insert("context_limit".into(), json!(limit));
            }
            if let Some(t) = tokens {
                m.insert("context_tokens".into(), json!(t));
                m.insert("context_at".into(), json!(now()));
                if t >= limit {
                    request_renewal(m);
                }
            }
        })?;
    }
    Ok(format!("{}\n", statusline_text(shown, limit)))
}

/// `mu statusline`. Never fails: errors go to state/hook.log.
pub fn status_line(call: &Call) -> Result<Value, String> {
    let home = status::find_home();
    let text = statusline(&home, &input_of(call), &load_cfg(&home)).unwrap_or_else(|e| {
        log(&home, &format!("statusline: {e}"));
        "MUTHUR\n".into()
    });
    Ok(Value::String(text))
}

/// `mu hook <event>`. Never fails: errors go to state/hook.log.
pub fn run(c: &cmd::Hook, call: &Call) -> Result<Value, String> {
    let home = status::find_home();
    let event = c.event.as_deref().unwrap_or("");
    if !EVENTS.contains(&event) {
        return Err(refuse(format!("unknown hook event '{event}' (one of: {})", EVENTS.join(", "))));
    }
    // an unknown CLI is an error (exit 2) before anything is read: there is no form to answer in
    let cli = match c.agent.as_deref() {
        Some(id) => adapters::agent(id).ok_or_else(|| refuse(format!("unknown agent CLI '{id}'")))?,
        None => adapters::default_agent(),
    };
    let input = input_of(call);
    let mu_settings = c.mu;
    let out = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let input = cli.read_event(event, &input);
        if event == "pretool" && !matches!(input.event, Event::Tool(_)) {
            return Err("the tool call could not be read".into());
        }
        handle_as(cli, &home, &input, &load_cfg(&home), mu_settings, &call.caller)
    }));
    let answer = out.unwrap_or_else(|_| Err("panic".into())).unwrap_or_else(|e| {
        log(&home, &format!("{event}: {e}"));
        fallback(event, &e, mu_settings)
    });
    let Some(reply) = answer.map(|a| cli.reply(&a)) else { return Ok(Value::String(String::new())) };
    if reply.code != 0 {
        // how this CLI's hooks speak besides stdout (`Answer::Wake`)
        call.say(&reply.stderr);
        call.exit(reply.code);
    }
    Ok(Value::String(reply.stdout))
}

/// What a failed hook prints. MUTHUR's session has a guard before each tool call, and a guard that cannot decide denies (fails
/// closed); every other hook, also a worker's, stays silent so a session is never blocked by MUTHUR's own trouble.
fn fallback(event: &str, e: &str, mu_settings: bool) -> Option<Answer> {
    (event == "pretool" && mu_settings).then(|| Answer::Deny(format!("MUTHUR's guard could not check this call ({e}); tell the user, MUTHUR cannot fix it itself (state/hook.log has the details).")))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Workers are not told about MUTHUR's program, in no text a hook gives them.
    #[test]
    fn no_worker_text_names_mu_exe() {
        let wake = permit::wake_text(&permit::Permit { text: "deploy".into(), ..Default::default() });
        assert!(!wake.contains("mu.exe") && !wake.contains("`MUTHUR "), "{wake}");
    }

    #[test]
    fn a_renewal_asks_for_the_handoff_once() {
        assert_eq!(renewal("requested"), Some(("asked", Some(HANDOFF))));
        assert_eq!(renewal("asked"), Some(("ready", None)));
        assert_eq!((renewal("ready"), renewal("")), (Some(("ready", None)), None));
    }

    #[test]
    fn statusline_parts() {
        assert_eq!(statusline_text(45100, 150_000), "MUTHUR \u{b7} ctx 45k/150k");
        assert_eq!(statusline_text(900, 150_000), "MUTHUR \u{b7} ctx 900/150k");
    }

    // the payloads below are written as Claude Code sends them, and the answers as it reads them
    fn handle_as(h: &Path, event: &str, input: &Value, cfg: &Value, mu: bool) -> Result<String, String> {
        let cli = adapters::default_agent();
        super::handle_as(cli, h, &cli.read_event(event, input), cfg, mu, &Caller::default()).map(|a| a.map(|a| cli.answer(&a)).unwrap_or_default())
    }
    fn handle(h: &Path, event: &str, input: &Value, cfg: &Value) -> Result<String, String> {
        handle_as(h, event, input, cfg, false)
    }
    fn bind(h: &Path, input: &Value) -> Result<Option<Session>, String> {
        super::bind(adapters::default_agent(), h, &adapters::default_agent().read_event("prompt", input))
    }
    fn fallback(event: &str, e: &str, mu: bool) -> String {
        super::fallback(event, e, mu).map(|a| adapters::default_agent().answer(&a)).unwrap_or_default()
    }

    fn temp_home(tag: &str) -> Option<PathBuf> {
        if std::env::var("MU_STATE_DIR").is_ok_and(|s| !s.is_empty()) {
            return None;
        }
        let home = std::env::temp_dir().join(format!("mu-hook-{tag}-{}", std::process::id()));
        std::fs::remove_dir_all(&home).ok();
        std::fs::create_dir_all(state_dir(&home)).unwrap();
        Some(home)
    }

    #[test]
    fn bind_by_short_id_fills_in_the_full_id() {
        let Some(h) = temp_home("bind") else { return };
        sessions::upsert(&h, Session { session_id: "wrong-uuid".into(), short_id: "abcd1234".into(), role: "worker".into(), project: "p".into(), task: "p-1".into(), ..Default::default() }).unwrap();
        let full = "abcd1234-0000-4000-8000-000000000000";
        assert!(bind(&h, &json!({"session_id": "ffff0000-0000-4000-8000-000000000000"})).unwrap().is_none());
        let s = bind(&h, &json!({"session_id": full, "transcript_path": "C:/t.jsonl"})).unwrap().unwrap();
        assert_eq!((s.session_id.as_str(), s.transcript.as_str(), s.task.as_str()), (full, "C:/t.jsonl", "p-1"));
        assert_eq!(sessions::find(&h, full).unwrap().unwrap().transcript, "C:/t.jsonl");
        assert_eq!(sessions::load(&h).unwrap().len(), 1);
        std::fs::remove_dir_all(&h).ok();
    }

    #[test]
    fn worker_hook_flow() {
        let Some(h) = temp_home("flow") else { return };
        let full = "abcd1234-0000-4000-8000-000000000000";
        sessions::upsert(&h, Session { short_id: "abcd1234".into(), role: "worker".into(), project: "p".into(), task: "p-1".into(), ..Default::default() }).unwrap();
        ledger::record(&h, "decision", "p-1", "p", Some("p-1"), "User: option A", None).unwrap();
        let ev = |e: &str, extra: Value| {
            let mut v = json!({"session_id": full});
            v.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            handle(&h, e, &v, &Value::Null).unwrap()
        };
        assert_eq!(ev("prompt", json!({})), "");
        assert_eq!(sessions::find(&h, full).unwrap().unwrap().state, "busy");
        assert_eq!(ev("stop", json!({"background_tasks": [{"id": "build"}]})), "");
        let worker = sessions::find(&h, full).unwrap().unwrap();
        assert!(worker.state == "idle" && worker.background);
        ev("prompt", json!({}));
        assert_eq!(ev("stop", json!({})), "", "nothing is known about its project, so it is let go");
        let worker = sessions::find(&h, full).unwrap().unwrap();
        assert!(worker.state == "idle" && !worker.background);
        ev("notification", json!({"notification_type": "permission_prompt", "message": "Allow Bash?"}));
        let s = sessions::find(&h, full).unwrap().unwrap();
        assert_eq!((s.state.as_str(), s.waiting_for.as_str()), ("waiting", "Allow Bash?"));
        assert_eq!(handle(&h, "stop", &json!({"session_id": "unknown"}), &Value::Null).unwrap(), "");
        ev("session-end", json!({}));
        assert!(sessions::find(&h, full).unwrap().unwrap().ended());
        std::fs::remove_dir_all(&h).ok();
    }

    #[test]
    fn limits_from_config() {
        assert_eq!(limits(&Value::Null, None), (250_000, 300_000));
        assert_eq!(limits(&json!({"mu": {"context_limit": 90000, "context_hard_limit": 120000}}), None), (90_000, 120_000));
        assert_eq!(limits(&json!({"mu": {"context_limit": 400000}}), None), (400_000, 400_000), "hard is never below soft");
    }

    #[test]
    fn limits_fit_the_window_of_the_model() {
        assert_eq!(limits(&Value::Null, Some(200_000)), (150_000, 180_000));
        assert_eq!(limits(&Value::Null, Some(1_000_000)), (250_000, 300_000));
        assert_eq!(limits(&json!({"mu": {"context_limit": 90000, "context_hard_limit": 120000}}), Some(200_000)), (90_000, 120_000), "a lower one of the user stays");
        assert_eq!(limits(&json!({"mu": {"context_limit": 900000, "context_hard_limit": 950000}}), Some(1_000_000)), (750_000, 900_000));

        // the status line tells the window: before the first answer, and again when the model changes
        let Some(h) = temp_home("window") else { return };
        for id in ["old", "c1"] {
            sessions::upsert(&h, Session { session_id: id.into(), role: sessions::COORDINATOR.into(), ..Default::default() }).unwrap();
        }
        set_mu_state(&h, |m| drop(m.insert("session_id".into(), json!("c1")))).unwrap();
        let line = |id: &str, window: Value, used: Value| statusline(&h, &json!({"session_id": id, "context_window": {"context_window_size": window, "current_usage": used}}), &Value::Null).unwrap();
        let used = |n: u64| json!({"input_tokens": n});
        let known = || (mu_state(&h)["context_window"].clone(), mu_state(&h)["context_limit"].clone(), mu_state(&h)["rotate"].as_str().unwrap_or("").to_string());
        assert_eq!(line("c1", Value::Null, used(1000)), "MUTHUR \u{b7} ctx 1k/250k\n");
        assert_eq!(known(), (Value::Null, json!(250_000), String::new()), "not known: the configured limit counts");
        line("c1", json!(1_000_000), Value::Null);
        assert_eq!(known(), (json!(1_000_000), json!(250_000), String::new()));
        assert_eq!(line("c1", json!(1_000_000), used(160_000)), "MUTHUR \u{b7} ctx 160k/250k\n");
        assert_eq!(known().2, "");
        // the session before does not change it, a smaller model does, and its limit is reached at once
        line("old", json!(500_000), Value::Null);
        assert_eq!(known().0, json!(1_000_000));
        assert_eq!(line("c1", json!(200_000), used(160_000)), "MUTHUR \u{b7} ctx 160k/150k\n");
        assert_eq!(known(), (json!(200_000), json!(150_000), "requested".into()));
        // the guard counts with the window too
        let tp = h.join("t.jsonl");
        std::fs::write(&tp, json!({"type": "assistant", "message": {"usage": {"input_tokens": 185_000}}}).to_string() + "\n").unwrap();
        let out = handle(&h, "pretool", &json!({"session_id": "c1", "transcript_path": tp.to_string_lossy(), "tool_name": "SendMessage", "tool_input": {}}), &Value::Null).unwrap();
        assert!(out.contains("hard limit 180k"), "{out}");
        std::fs::remove_dir_all(&h).ok();
    }

    #[test]
    fn mu_guard_and_renewal_flow() {
        let Some(h) = temp_home("guard") else { return };
        let bin = h.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join(crate::cmd::platform::MU), "").unwrap();
        let mut caller = Caller::default();
        caller.hook_path = vec![bin];
        let cli = adapters::default_agent();
        let from_coordinator = |event: &str, input: &Value, mu: bool, cfg: &Value| {
            super::handle_as(cli, &h, &cli.read_event(event, input), cfg, mu, &caller)
                .map(|a| a.map(|a| cli.answer(&a)).unwrap_or_default())
        };
        let tp = h.join("t.jsonl");
        let line = |n: u64| json!({"type": "assistant", "message": {"usage": {"input_tokens": 1, "cache_read_input_tokens": n, "cache_creation_input_tokens": 0}}}).to_string();
        std::fs::write(&tp, format!("{}\n", line(1000))).unwrap();
        sessions::upsert(&h, Session { session_id: "c1".into(), role: sessions::COORDINATOR.into(), ..Default::default() }).unwrap();
        sessions::upsert(&h, Session { session_id: "w1".into(), role: "worker".into(), project: "p".into(), task: "p-1".into(), ..Default::default() }).unwrap();
        let cfg = json!({"mu": {"context_limit": 5000, "context_hard_limit": 9000}, "projects": [{"workspace": crate::platform::local("C:/code/demo_app")}]});
        let call = |sid: &str, tool: &str, ti: Value| {
            from_coordinator(
                "pretool",
                &json!({"session_id": sid, "transcript_path": tp.to_string_lossy(), "tool_name": tool, "tool_input": serde_json::from_str::<Value>(&crate::platform::local(&ti.to_string())).unwrap()}),
                false,
                &cfg,
            )
            .unwrap()
        };
        assert!(call("c1", "Read", json!({"file_path": "C:/code/demo_app/a.py"})).contains("\"permissionDecision\":\"deny\""));
        assert_eq!(call("c1", "Read", json!({"file_path": "C:/elsewhere/a.py"})), "");
        assert_eq!(call("w1", "Read", json!({"file_path": "C:/code/demo_app/a.py"})), "", "ordinary worker tools retain their permissions");
        assert_eq!(call("zz", "Write", json!({"file_path": "C:/x"})), "", "unknown sessions are never guarded");
        // chief#66: with MUTHUR's settings (pretool --mu) an unregistered session or a worker gets nothing; the registered MUTHUR is guarded as usual
        let as_mu = |sid: &str, tool: &str| from_coordinator("pretool", &json!({"session_id": sid, "tool_name": tool, "tool_input": {"command": "mu status"}}), true, &cfg).unwrap();
        assert!(as_mu("zz", "Bash").contains(NOT_REGISTERED_MU), "a second MUTHUR nobody registered is denied");
        assert!(as_mu("w1", "Bash").contains(NOT_REGISTERED_MU), "a worker with MUTHUR's settings is denied");
        assert!(as_mu("c1", "Bash").contains("\"permissionDecision\":\"allow\""), "the registered MUTHUR keeps its allowed commands");
        assert!(handle_as(&h, "pretool", &json!({"session_id": "c1", "tool_name": "Bash", "tool_input": {"command": "mu status"}}), &cfg, true).unwrap().contains("cannot verify mu on PATH"), "a hook without its PATH must be denied");
        assert_eq!(handle_as(&h, "stop", &json!({"session_id": "zz"}), &cfg, true).unwrap(), "", "only the guard denies");
        assert_eq!(mu_state(&h)["rotate"].as_str().unwrap_or(""), "");
        // soft limit: the next prompt requests the renewal
        std::fs::write(&tp, format!("{}\n", line(6000))).unwrap();
        handle(&h, "prompt", &json!({"session_id": "c1", "transcript_path": tp.to_string_lossy()}), &cfg).unwrap();
        assert_eq!(mu_state(&h)["rotate"], "requested");
        assert_eq!(mu_state(&h)["context_tokens"], 6001);
        // hard limit: everything is denied except the handoff, and the renewal is requested
        set_mu_state(&h, |m| {
            m.insert("rotate".into(), json!(""));
        })
        .unwrap();
        std::fs::write(&tp, format!("{}\n", line(9500))).unwrap();
        let out = call("c1", "SendMessage", json!({}));
        assert!(out.contains("Context is at 10k (hard limit 9k)"), "{out}");
        assert_eq!(mu_state(&h)["rotate"], "requested");
        assert!(call("c1", "Write", json!({"file_path": state_dir(&h).join("handoff.md").to_string_lossy()})).contains("\"allow\""), "without asking the user");
        assert!(call("c1", "Bash", json!({"command": "mu status"})).contains("\"permissionDecision\":\"allow\""));
        // the Stop hook still blocks once with the handoff instruction, then marks the renewal ready
        let stop = |active: bool| handle(&h, "stop", &json!({"session_id": "c1", "stop_hook_active": active}), &cfg).unwrap();
        assert!(stop(false).contains("state/handoff.md"));
        assert_eq!(mu_state(&h)["rotate"], "asked", "not ready while the handoff is being written");
        // the limit is still exceeded: that starts nothing over
        handle(&h, "prompt", &json!({"session_id": "c1", "transcript_path": tp.to_string_lossy()}), &cfg).unwrap();
        assert_eq!(mu_state(&h)["rotate"], "asked");
        assert_eq!(stop(true), "");
        assert_eq!(mu_state(&h)["rotate"], "ready");
        // the answer that fills it is seen at the end of its own turn
        set_mu_state(&h, |m| drop(m.insert("rotate".into(), json!("")))).unwrap();
        std::fs::write(&tp, format!("{}\n", line(1000))).unwrap();
        assert_eq!(stop(false), "");
        assert_eq!(mu_state(&h)["context_tokens"], 1001);
        std::fs::write(&tp, format!("{}\n", line(6000))).unwrap();
        assert!(stop(false).contains("state/handoff.md"));
        std::fs::remove_dir_all(&h).ok();
    }

    /// The guard's yes gives a permission. In Bash it gives none that the settings of the default CLI do not give already, and
    /// in PowerShell the same commands get it.
    #[test]
    fn the_guards_yes_permits_nothing_new() {
        let Some(h) = temp_home("permits") else { return };
        let dir = h.join("bin");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(crate::cmd::platform::MU), "").unwrap();
        let cli = adapters::default_agent();
        let settings: Value = serde_json::from_str(&std::fs::read_to_string(write_settings(&h, cli).unwrap().coordinator).unwrap()).unwrap();
        let rules: Vec<String> = settings["permissions"]["allow"].as_array().unwrap().iter().filter_map(|r| r.as_str()?.strip_prefix("Bash(")?.strip_suffix(":*)").map(String::from)).collect();
        assert!(rules.len() > 10, "{rules:?}");
        let ruled = |cmd: &str| rules.iter().any(|r| cmd == r || cmd.starts_with(&format!("{r} ")));
        let s = Session { session_id: "c1".into(), role: sessions::COORDINATOR.into(), ..Default::default() };
        let mut caller = Caller::default();
        caller.hook_path = vec![dir.clone()];
        let yes = |call: ToolCall| {
            matches!(on_pretool(cli, &h, &s, &HookInput { session_id: "c1".into(), log: String::new(), event: Event::Other }, &call, &json!({"mu_repo": "acme/muthur"}), &caller), Ok(Some(Answer::Allow(_))))
        };
        let exe = crate::paths::slashes(&dir.join(crate::cmd::platform::MU).to_string_lossy());
        let mu = crate::cmd::platform::MU;
        // every rule itself, the same with an argument, and what comes close to one
        let mut commands: Vec<String> = rules
            .iter()
            .flat_map(|r| {
                [r.clone(), format!("{r} x"), format!("{r} 'a b'"), format!("{r}x"), format!("x/{r}"), format!("{r} x; {r} y"), format!("{r} x > y"), format!("{r} \"$(x)\""), format!("X=1 {r}")]
            })
            .collect();
        commands.extend([format!("{mu} status"), format!("./{mu} status"), format!("{exe} status"), format!("x/{mu} status")]);
        commands.extend(
            [
                "mu status",
                "git status",
                "git push",
                "git log -1",
                "cat state/mu.json",
                "echo x",
                "gh api user",
                "gh pr close 3",
                "gh pr merge 7 --merge",
                "gh issue create -R acme/muthur --title x",
                "gh issue create -R acme/other --title x",
                "bd show t-1",
                "cargo build",
                "nested/other/mu.exe status",
                "nested/../mu/mu.exe status",
            ]
            .map(String::from),
        );
        let (mut given, mut plain) = (0, 0);
        for cmd in &commands {
            let (bash, power) = (yes(ToolCall::Shell(Some(cmd.clone()))), yes(ToolCall::PowerShell(Some(cmd.clone()))));
            assert!(!bash || ruled(cmd), "this would no longer ask the user: {cmd}");
            assert!(!power || bash, "PowerShell gets no more than Bash: {cmd}");
            plain += u32::from(power);
            given += u32::from(bash);
        }
        assert!(given > 10 && plain > 10, "{given} {plain}");
        for call in [ToolCall::ReadFile("state/handoff.md".into()), ToolCall::ReadFile("x".into()), ToolCall::ListFiles] {
            assert!(!yes(call.clone()), "{call:?}");
        }
        // the one thing the settings do not permit: the handoff, so that a renewal waits for nobody. The user decided that
        let write = |p: &str| yes(ToolCall::Write(p.into()));
        let state = state_dir(&h);
        let handoff = state.join("handoff.md").to_string_lossy().into_owned();
        let own = ["state/handoff.md".to_string(), handoff.clone(), crate::paths::slashes(&handoff)];
        for there in [false, true] {
            if there {
                std::fs::write(&handoff, "x").unwrap();
            }
            for p in &own {
                assert!(write(p), "{p}");
            }
            let near = format!("{}/state/../state/handoff.md", crate::paths::slashes(&h.to_string_lossy()));
            for p in [
                "",
                "handoff.md",
                "state/other.md",
                "state/mu.json",
                "state/attachments/handoff.md",
                "state/handoff.md.",
                "state/handoff.md:x",
                "state/handoff.md ",
                "state/HANDOFF.md",
                "./state/handoff.md",
                "state/./handoff.md",
                "state//handoff.md",
                "state/../state/handoff.md",
                "x/state/handoff.md",
                "~/state/handoff.md",
                "projects.yaml",
                &near,
            ] {
                assert!(!write(p), "{p}");
            }
        }
        // a worker gets no such yes
        let w = Session { session_id: "w1".into(), role: "worker".into(), project: "p".into(), task: "t".into(), ..Default::default() };
        assert_eq!(on_worker_call(&h, &w, &ToolCall::Write(handoff.clone())), None);
        // the limit comes first: there the handoff may still be written, and nothing else
        set_mu_state(&h, |m| drop(m.insert("context_tokens".into(), json!(9_000_000)))).unwrap();
        assert!(write(&handoff) && !yes(ToolCall::Shell(Some("git status".into()))));
        // a link in its place leads elsewhere
        std::fs::remove_file(&handoff).unwrap();
        std::fs::write(h.join("other.md"), "x").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(h.join("other.md"), &handoff).unwrap();
        #[cfg(unix)]
        assert!(!write(&handoff));
        // so does a folder
        std::fs::remove_file(&handoff).ok();
        std::fs::create_dir(&handoff).unwrap();
        assert!(!write(&handoff));
        std::fs::remove_dir_all(&h).ok();
    }

    #[test]
    fn workflow_approval_never_answers_native_tool_permission() {
        let Some(h) = temp_home("trust-approval") else { return };
        let worker = Session { session_id: "worker".into(), role: "worker".into(), project: "p".into(), task: "p-1".into(), ..Default::default() };
        let sha = "a".repeat(40);
        ledger::update(&h, |st| {
            st.counter += 1;
            st.requests.push(ledger::Request {
                id: "r1".into(), kind: "approval".into(), project: "p".into(), task: Some("p-1".into()),
                reference: "acme/alpha#7".into(), sha: Some(sha.clone()), phase: ledger::Phase::Open,
                recorded_at: now(), binding: json!({"operation": "merge", "approved": true, "method": "merge"}),
                ..Default::default()
            });
            Ok(())
        }).unwrap();
        let cmd = ledger::get(&h, "r1").unwrap().merge_command().unwrap();
        for call in [ToolCall::Shell(Some(cmd.clone())), ToolCall::PowerShell(Some(cmd.clone())), ToolCall::OtherShell(Some(cmd.clone()))] {
            assert_eq!(on_worker_call(&h, &worker, &call), None);
        }
        assert_eq!(ledger::get(&h, "r1").unwrap().phase, ledger::Phase::Open);
        std::fs::remove_dir_all(&h).ok();
    }

    /// If MUTHUR closes meanwhile, the result of an allowed command is unknown (`agents/closing.rs`), whichever shell runs it.
    #[test]
    fn what_a_worker_was_allowed_is_recorded_in_every_shell() {
        let Some(h) = temp_home("acting") else { return };
        let cmd = "deploy --live";
        for (kind, call) in [("bash", ToolCall::Shell(Some(cmd.into()))), ("powershell", ToolCall::PowerShell(Some(cmd.into()))), ("other", ToolCall::OtherShell(Some(cmd.into())))] {
            let s = Session { session_id: kind.into(), role: "worker".into(), project: "p".into(), task: kind.into(), ..Default::default() };
            sessions::upsert(&h, s.clone()).unwrap();
            assert_eq!(on_worker_call(&h, &s, &call), None, "{kind}: not allowed yet");
            permit::refused(&h, &s, &crate::agent_cli::Refusal { tool: kind.into(), call: call.clone(), text: cmd.into(), reason: "why".into(), cwd: "C:/ws".into() }).unwrap();
            let p = permit::open(&h).pop().unwrap();
            permit::allow(&h, ledger::By::App, &p.id, &p.digest).unwrap();
            assert!(matches!(on_worker_call(&h, &s, &call), Some(Answer::Allow(_))), "{kind}");
            assert_eq!(sessions::find(&h, kind).unwrap().unwrap().acting, format!("{} {cmd}", p.id), "{kind}");
        }
        std::fs::remove_dir_all(&h).ok();
    }

    #[test]
    fn a_late_hook_does_not_reopen_a_session() {
        let Some(h) = temp_home("late") else { return };
        sessions::upsert(&h, Session { session_id: "c1".into(), role: sessions::COORDINATOR.into(), state: "ended".into(), ended_at: now(), ..Default::default() }).unwrap();
        for state in ["idle", "busy", "waiting"] {
            assert_eq!(set_state(&h, "c1", state, |_| {}).unwrap().state, "ended", "{state}");
        }
        std::fs::remove_dir_all(&h).ok();
    }

    #[test]
    fn guard_fails_closed() {
        assert!(fallback("pretool", "sessions.json: bad", true).contains("\"permissionDecision\":\"deny\""));
        assert_eq!(fallback("pretool", "sessions.json: bad", false), "", "a worker is never denied");
        for ev in ["session-start", "prompt", "stop", "notification", "session-end"] {
            assert_eq!(fallback(ev, "x", true), "", "{ev}");
        }
        let Some(h) = temp_home("closed") else { return };
        // a registry that cannot be read: the pretool hook errs (and `run` turns that into a deny)
        std::fs::write(state_dir(&h).join("sessions.json"), "{not json").unwrap();
        assert!(handle(&h, "pretool", &json!({"session_id": "c1", "tool_name": "Read", "tool_input": {}}), &Value::Null).is_err());
        // at the hard limit with mu.json unwritable, the deny still stands
        std::fs::remove_file(state_dir(&h).join("sessions.json")).unwrap();
        sessions::upsert(&h, Session { session_id: "c1".into(), role: sessions::COORDINATOR.into(), ..Default::default() }).unwrap();
        let tp = h.join("t.jsonl");
        std::fs::write(&tp, json!({"type": "assistant", "message": {"usage": {"input_tokens": 9500}}}).to_string() + "\n").unwrap();
        std::fs::create_dir_all(state_dir(&h).join("mu.json")).unwrap(); // a folder: every write of mu.json fails
        let cfg = json!({"mu": {"context_limit": 5000, "context_hard_limit": 9000}});
        let out = handle(&h, "pretool", &json!({"session_id": "c1", "transcript_path": tp.to_string_lossy(), "tool_name": "SendMessage", "tool_input": {}}), &cfg).unwrap();
        assert!(out.contains("hard limit 9k"), "{out}");
        assert!(std::fs::read_to_string(state_dir(&h).join(LOG)).unwrap().contains("renewal request failed"));
        std::fs::remove_dir_all(&h).ok();
    }
}
