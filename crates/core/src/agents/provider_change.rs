//! Change the one agent provider while sessions exist: nothing that works is stopped, and there is never a mix.
use super::*;
use crate::ledger::set_mu_state;
use crate::{config, coordinator, provider};
use serde::{Deserialize, Serialize};

/// What became of the user's choice.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Change {
    /// False: nothing was changed yet, the user must know the rest first.
    pub done: bool,
    /// Parked workers, as `task (project)`: their conversations end, their tasks go on in new sessions.
    pub parked: Vec<String>,
    /// MUTHUR's own session runs on another provider: it is replaced by a fresh one.
    pub restarts: bool,
}

/// While it is held no session begins and the provider does not change. Take it before the locks of the settings and of MUTHUR's
/// session.
pub(crate) fn hold(home: &Path) -> Result<status::Lock, String> {
    status::lock(&state_dir(home), "agent-provider").map_err(|e| format!("a session is being started or the agent provider changed just now, try again in a moment ({e})"))
}

/// Hold the provider for a session that begins on `cli`, until that one is registered. Err: it is another one by now.
pub(crate) fn hold_for(home: &Path, cli: &dyn AgentCli) -> Result<status::Lock, String> {
    let one = hold(home)?;
    // settings that cannot be read count as in `coordinator::start`: MUTHUR starts to repair them
    let now = config::load(home).map_or(Ok(crate::adapters::default_agent()), |cfg| provider::chosen_agent(&cfg))?;
    if now.id() != cli.id() {
        return Err(refuse("The agent provider was changed just now; nothing was started. Try again"));
    }
    Ok(one)
}

fn elsewhere(reg: &[Session], id: &str) -> Vec<Session> {
    reg.iter().filter(|s| !s.ended() && s.agent_id() != id).cloned().collect()
}

fn names(list: &[Session]) -> Vec<String> {
    list.iter().map(|s| format!("{} ({})", s.task, s.project)).collect()
}

/// Err: a worker runs, or may run, on another provider than `cli`.
pub(crate) fn check_alone(agents: &Agents, live: &HashMap<String, Live>, reg: &[Session], cli: &dyn AgentCli) -> Result<(), String> {
    let other: Vec<Session> = elsewhere(reg, cli.id()).into_iter().filter(|s| s.role == "worker" && (s.state == "starting" || is_alive(live, s))).collect();
    let Some(first) = other.first() else { return Ok(()) };
    let on = agents.of(first).map_or(first.agent_id(), |a| a.name());
    let (run, done) = if other.len() == 1 { ("runs", "it is done, or have MUTHUR stop it") } else { ("run", "they are done, or have MUTHUR stop each of them") };
    Err(refuse(format!("{} still {run} on {on}, and MUTHUR uses one agent provider for everything. Wait until {done} (mu agent stop {} {})", names(&other).join(", "), first.project, first.task)))
}

/// Use provider `id` from now on, for MUTHUR's session and every worker. `confirmed`: the user has seen what an answer that is not
/// `done` said.
pub fn change_provider(ctx: &Ctx, id: &str, confirmed: bool) -> Result<Change, String> {
    let cli = provider::able_agent(id)?;
    // before anything changes: MUTHUR could not go on there
    cli.fit_to_coordinate().map_err(refuse)?;
    let _one = hold(&ctx.home)?;
    let agents = Agents::in_use(&ctx.home, &ctx.cfg);
    let reg = sessions::load(&ctx.home)?;
    let left = elsewhere(&reg, id);
    let live = if left.is_empty() { HashMap::new() } else { live_map(&agents).map_err(|e| format!("cannot check for running workers, so nothing was changed: {e}"))? };
    check_alone(&agents, &live, &reg, cli)?;
    let (mu, parked): (Vec<Session>, Vec<Session>) = left.into_iter().partition(|s| s.role == sessions::COORDINATOR);
    let what = Change { done: false, parked: names(&parked), restarts: !mu.is_empty() };
    if !confirmed && (what.restarts || !parked.is_empty()) {
        return Ok(what);
    }
    config::set_agent_provider(&ctx.home, id)?;
    // from here on it is changed. A parked worker that is not ended now is when its task starts again (`start_with`)
    for s in &parked {
        let files = if s.cwd.is_empty() { String::new() } else { format!("; what it had not committed is still in {}", s.cwd) };
        if let Err(e) = stop_one(&agents, ctx, &live, s, &format!("MUTHUR now runs on {}, so this conversation is over and a new session goes on from the notes{files}", cli.name()), false) {
            crate::hook::log(&ctx.home, &format!("{} was not ended when the agent provider changed: {e}", s.task));
        }
    }
    if what.restarts {
        // the window sees that and asks for a fresh session, which begins on the new provider
        set_mu_state(&ctx.home, |m| drop(m.insert("rotate".into(), json!("ready"))))?;
    }
    Ok(Change { done: true, ..what })
}

/// Err: `mu config` changed the provider although a session needs a word from the user first.
pub(crate) fn check_no_session_elsewhere(home: &Path, id: &str) -> Result<(), String> {
    let left = elsewhere(&sessions::load(home)?, id);
    if left.is_empty() {
        return Ok(());
    }
    let what: Vec<String> = left.iter().map(|s| if s.role == sessions::COORDINATOR { "MUTHUR's own session".into() } else { format!("{} ({})", s.task, s.project) }).collect();
    Err(refuse(format!("{} still belongs to the agent provider in use now. The user changes it in the app (Integrations), which says what becomes of each one; nothing was changed", what.join(", "))))
}

/// Before MUTHUR's session starts on `cli`: no worker may run on another provider.
pub(crate) fn check_before_mu(home: &Path, cfg: &Value, cli: &dyn AgentCli) -> Result<(), String> {
    let reg = sessions::load(home)?;
    if elsewhere(&reg, cli.id()).iter().all(|s| s.role != "worker") {
        return Ok(());
    }
    let agents = Agents::in_use(home, cfg);
    let live = live_map(&agents).map_err(|e| format!("cannot check for running workers: {e}"))?;
    check_alone(&agents, &live, &reg, cli)
}

/// Is MUTHUR's own session one of another provider? Then it is about to be replaced.
pub(super) fn check_mu(home: &Path, reg: &[Session], cli: &dyn AgentCli) -> Result<(), String> {
    match elsewhere(reg, cli.id()).iter().any(|s| s.role == sessions::COORDINATOR) {
        true => Err(refuse(format!("MUTHUR's own session is not on {} yet: it must be started again first ({})", cli.name(), coordinator::cli(home).name()))),
        false => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_provider_does_not_change_while_a_session_begins() {
        let home = std::env::temp_dir().join(format!("mu-hold-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let cli = crate::adapters::default_agent();
        std::fs::write(home.join("projects.yaml"), format!("mu:\n  agent_provider: {}\nprojects: []\n", cli.id())).unwrap();
        let held = hold_for(&home, cli).unwrap();
        let change = {
            let home = home.clone();
            std::thread::spawn(move || config::put(&home, None, provider::AGENT_KEY, None, false))
        };
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(!change.is_finished() && config::load(&home).unwrap()["mu"]["agent_provider"] == cli.id(), "it waits");
        // other settings do not
        config::put(&home, None, "timezone", Some("UTC"), false).unwrap();
        drop(held);
        assert_eq!(change.join().unwrap().unwrap()["changed"], true);
        assert!(config::load(&home).unwrap()["mu"]["agent_provider"].is_null());
        std::fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn nothing_begins_on_a_provider_that_is_not_chosen_any_more() {
        let home = std::env::temp_dir().join(format!("mu-hold2-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join("projects.yaml"), "mu:\n  agent_provider: another\nprojects: []\n").unwrap();
        assert!(hold_for(&home, crate::adapters::default_agent()).is_err());
        assert!(hold(&home).is_ok(), "and it holds nothing");
        std::fs::remove_dir_all(&home).ok();
    }
}
