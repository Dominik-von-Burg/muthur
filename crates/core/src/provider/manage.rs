//! All providers as the user sees and changes them: `mu provider`, and the same for the window (`desktop::Instruction`).
//!
//! Of the agent programs exactly one is in use, for MUTHUR's session and every worker (`AGENT_KEY`); the others are off.
//!
//! A provider that is switched off keeps its settings, and what runs on it goes on. Nothing new begins on it. One that a project
//! needs cannot be switched off, and one that is off cannot be chosen: so no project loses its provider.
use super::*;
use crate::adapters::{self, Registered};
use crate::agent_cli::AgentCli;
use crate::channel::{self, Connection};
use crate::task_system::TaskDb;
use crate::{cmd, config, pr, sessions, status};
use serde::{Deserialize, Serialize};

/// The key of the switch in a provider's block.
pub(crate) const ENABLED: &str = "enabled";

/// The setting that says which agent program MUTHUR uses, for its own session and every worker.
pub const AGENT_KEY: &str = "mu.agent_provider";

/// The ids of the agent CLIs that can be chosen: one that cannot run MUTHUR's session cannot do everything.
pub(crate) fn able_agents() -> Vec<&'static str> {
    adapters::agents().iter().filter(|a| a.abilities().coordinator).map(|a| a.id()).collect()
}

pub(crate) fn able_agent(id: &str) -> Result<&'static dyn AgentCli, String> {
    adapters::agent(id).filter(|a| a.abilities().coordinator).ok_or_else(|| refuse(format!("{id} cannot run MUTHUR and its workers - known: {}", able_agents().join(", "))))
}

/// Err: the setting names no agent CLI that can run MUTHUR, and what to do about it. Another one is never used in its place.
pub(crate) fn check_agent(cfg: &Value) -> Result<&'static dyn AgentCli, (String, String)> {
    let named = &cfg["mu"]["agent_provider"];
    let cli = if named.is_null() { Some(adapters::default_agent()) } else { named.as_str().and_then(|id| able_agent(id).ok()) };
    cli.ok_or_else(|| {
        (format!("{AGENT_KEY} in projects.yaml is {named}, which cannot run MUTHUR and its workers"), format!("mu config unset {AGENT_KEY} (then {} runs them)", adapters::default_agent().name()))
    })
}

/// The agent CLI of MUTHUR's session and of every worker.
pub fn chosen_agent(cfg: &Value) -> Result<&'static dyn AgentCli, String> {
    check_agent(cfg).map_err(|(says, fix)| refuse(format!("{says} - {fix}")))
}

/// The same for what only shows or looks: with an unusable setting the default one.
pub fn agent_in_use(cfg: &Value) -> &'static dyn AgentCli {
    check_agent(cfg).unwrap_or(adapters::default_agent())
}

/// Is `p` switched on? Without a usable value it is as it comes. Of the agent CLIs only the one in use is.
pub fn enabled(p: &(impl Provider + ?Sized), cfg: &Value) -> bool {
    if adapters::agent(p.id()).is_some() {
        return agent_in_use(cfg).id() == p.id();
    }
    cfg["providers"][p.id()][ENABLED].as_bool().unwrap_or(p.on_at_first())
}

/// Err: `p` is switched off, so nothing new begins on it.
pub fn check_enabled(p: &(impl Provider + ?Sized), cfg: &Value) -> Result<(), String> {
    if enabled(p, cfg) {
        return Ok(());
    }
    Err(refuse(format!("{} is switched off - when the user wants to use it: mu provider enable {}", p.name(), p.id())))
}

/// What needs `r` by the settings in `cfg`, a sentence each.
pub fn needed_by(r: Registered, cfg: &Value) -> Vec<String> {
    let id = r.provider().id();
    let mut out = vec![];
    for p in cfg["projects"].as_array().into_iter().flatten() {
        let project = p["id"].as_str().unwrap_or("?");
        let mut needs = |yes: bool, what: &str, key: &str| {
            if yes {
                out.push(format!("project {project}: {what} ({key})"));
            }
        };
        match r {
            // nothing in the settings needs a task system: `held_by` says when one must stay on
            Registered::Tasks(_) => {}
            Registered::Host(_) => needs(pr::project_repo(p).is_some_and(|r| r.host.id() == id), "it holds the pull requests", "pr"),
            Registered::Agent(_) | Registered::Channel(_) => {}
        }
    }
    out
}

/// Why task system `id` must stay on, by project: open tasks of MUTHUR's own are there, or it cannot be told.
fn held_by(id: &str, cfg: &Value) -> Vec<String> {
    let home = crate::status::find_home();
    let mut out = vec![];
    for p in cfg["projects"].as_array().into_iter().flatten() {
        let Some(project) = p["id"].as_str() else { continue };
        let open = || -> Result<usize, String> {
            let db = TaskDb::of(cfg, p)?;
            if !db.lost.is_empty() {
                return Err(db.lost.join("; "));
            }
            let Some((system, ws)) = db.all().find(|(s, _)| s.id() == id) else { return Ok(0) };
            if system.unread(ws) {
                return Err("its tasks were not read yet".into());
            }
            let (tasks, _) = system.read(ws)?;
            let own = crate::queue::own(&home, project)?;
            Ok(tasks.iter().filter(|t| !t.closed() && crate::status::is_mu(t, &tasks, &own)).count())
        };
        match open() {
            Ok(0) => {}
            Ok(n) => out.push(format!("project {project}: {n} open task(s) of MUTHUR's are there")),
            Err(e) => out.push(format!("project {project}: MUTHUR cannot tell whether it has open tasks there ({e})")),
        }
    }
    out
}

/// Err: with the change from `old` to `new` something would need a provider that is switched off.
pub(crate) fn check_needs(old: &Value, new: &Value) -> Result<(), String> {
    for r in adapters::providers() {
        let p = r.provider();
        if enabled(p, new) {
            continue;
        }
        let (now, before) = (needed_by(r, new), needed_by(r, old));
        if matches!(r, Registered::Tasks(_)) && enabled(p, old) {
            let held = held_by(p.id(), old);
            if !held.is_empty() {
                return Err(refuse(format!("{} is in use and stays on: {}. Finish or close them first; nothing was changed", p.name(), held.join("; "))));
            }
        }
        if enabled(p, old) && !now.is_empty() {
            return Err(refuse(format!("{} is in use and stays on: {}. Choose another provider there first; nothing was changed", p.name(), now.join("; "))));
        }
        if now.iter().any(|n| !before.contains(n)) {
            return check_enabled(p, new);
        }
    }
    Ok(())
}

/// One provider with everything that can be shown.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct View {
    pub id: String,
    pub name: String,
    /// `Category::id`
    pub category: String,
    pub enabled: bool,
    /// An agent CLI that can be chosen for all of MUTHUR (`agents::change_provider`).
    pub choosable: bool,
    /// Why it cannot be switched off now.
    pub needed_by: Vec<String>,
    /// How many sessions run on it, or are parked.
    pub sessions: usize,
    /// (what it may lack, whether it has it)
    pub capabilities: Vec<(String, bool)>,
    /// How a request channel stands; null for everything else.
    pub connection: Option<Connection>,
    pub settings: Vec<Setting>,
}

/// One setting of a provider, for all projects or for the one that was asked for.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Setting {
    pub id: String,
    pub label: String,
    pub description: String,
    /// `text`, `secret`, `bool`, `number`, `choice`, `choices`, `file` or `folder`.
    pub kind: String,
    pub options: Vec<String>,
    /// A value that is not among the options is possible too.
    pub other: bool,
    pub range: Option<(i64, i64)>,
    pub required: bool,
    pub per_project: bool,
    /// Only projects have it.
    pub project_only: bool,
    /// What is stored here, null when nothing is. Never a secret.
    pub stored: Value,
    /// What counts, null when nothing does. Never a secret.
    pub value: Value,
    /// Of a secret: whether the user entered one. Null when the credential store does not say; then `problem` does.
    pub saved: Option<bool>,
    /// The stored value cannot be used, and why.
    pub problem: Option<String>,
}

fn setting(home: &Path, p: &dyn Provider, f: &Field, cfg: &Value, project: Option<&Value>, values: &Values) -> Setting {
    let (kind, options, other, range): (_, &[&str], _, _) = match f.kind {
        Kind::Text => ("text", &[], true, None),
        Kind::Secret => ("secret", &[], true, None),
        Kind::Bool => ("bool", &[], false, None),
        Kind::Number(lo, hi) => ("number", &[], true, Some((lo, hi))),
        Kind::Choice { options, other } => ("choice", options, other, None),
        Kind::Choices { options, other } => ("choices", options, other, None),
        Kind::File => ("file", &[], true, None),
        Kind::Folder => ("folder", &[], true, None),
    };
    let stored = match (f.entry, project) {
        _ if f.secret() => &Value::Null,
        (Some(k), Some(e)) => &e[k],
        (Some(_), None) => &Value::Null,
        (None, e) => &e.unwrap_or(cfg)["providers"][p.id()][f.id],
    };
    let secret = f.secret().then(|| crate::credentials::secret(home, p, f.id).map(|s| s.is_some()));
    let (saved, store) = match secret {
        Some(Ok(there)) => (Some(there), None),
        Some(Err(e)) => (None, Some(e)),
        None => (None, None),
    };
    Setting {
        id: f.id.into(),
        label: f.label.into(),
        description: f.description.into(),
        kind: kind.into(),
        options: options.iter().map(|o| o.to_string()).collect(),
        other,
        range,
        required: f.required,
        per_project: f.per_project,
        project_only: f.entry.is_some(),
        stored: stored.clone(),
        value: values.get(f.id).cloned().unwrap_or(Value::Null),
        saved,
        problem: values.problems.iter().find(|(id, _)| *id == f.id).map(|(_, why)| why.clone()).or(store),
    }
}

/// Every provider in the order of the list; with `project`, only the settings that a project can have, as they are there.
pub fn views(home: &Path, project: Option<&str>) -> Result<Vec<View>, String> {
    let cfg = config::load(home)?;
    let entry = project.map(|id| config::entry(&cfg, id)).transpose()?;
    let running = sessions::load(home)?;
    let stand = channel::standings(home);
    Ok(adapters::providers()
        .map(|r| {
            let p = r.provider();
            let values = values(p, &cfg, entry);
            View {
                id: p.id().into(),
                name: p.name().into(),
                category: r.category().id().into(),
                enabled: enabled(p, &cfg),
                choosable: able_agents().contains(&p.id()),
                needed_by: needed_by(r, &cfg),
                sessions: if r.category() == Category::Agent { running.iter().filter(|s| !s.ended() && s.agent_id() == p.id()).count() } else { 0 },
                capabilities: r.capabilities().iter().map(|c| (c.label.to_string(), c.has)).collect(),
                connection: (r.category() == Category::RequestChannel).then(|| stand.iter().find(|(id, _)| *id == p.id()).map_or(Connection::Off, |(_, s)| s.connection.clone())),
                settings: p.settings().iter().filter(|f| entry.is_none() || f.per_project).map(|f| setting(home, p, f, &cfg, entry, &values)).collect(),
            }
        })
        .collect())
}

/// Switch a provider on or off.
pub fn switch(home: &Path, id: &str, on: bool, dry: bool) -> Result<Value, String> {
    let p = find(id)?;
    if adapters::agent(p.id()).is_some() {
        return Err(refuse(format!("MUTHUR uses one agent program for its own session and every worker, so none is switched on or off by itself. The user chooses it in the app (Integrations), or: mu config set {AGENT_KEY} {}", able_agents().join("|"))));
    }
    let mut out = config::switch(home, p.id(), (on != p.on_at_first()).then_some(on), dry)?;
    out["provider"] = json!(p.id());
    out["enabled"] = json!(on);
    Ok(out)
}

/// Store one setting (None: back to what counts without it), for all projects or for one.
pub fn put(home: &Path, id: &str, field: &str, value: Option<&str>, project: Option<&str>, dry: bool) -> Result<Value, String> {
    let p = find(id)?;
    let k = super::field(p, field).map_or_else(|| format!("providers.{id}.{field}"), |f| key(p, f));
    config::put(home, project, &k, value, dry)
}

fn usage(command: &str, args: &str) -> String {
    refuse(format!("usage: mu provider {command} {args} - see mu provider {command} --help"))
}

/// `mu provider list`
pub fn list(c: &cmd::ProviderList) -> Result<Value, String> {
    let all = views(&status::find_home(), None)?;
    if c.json {
        return serde_json::to_value(all).map_err(|e| e.to_string());
    }
    // a task system is in use where some project has it
    let cfg = status::load()?.cfg;
    let found: Vec<&str> = cfg["projects"].as_array().into_iter().flatten().flat_map(|p| crate::sources::look(&cfg, p).there).map(|(s, _)| s.id()).collect();
    let mut out = String::new();
    for cat in Category::ALL {
        let here: Vec<&View> = all.iter().filter(|v| v.category == cat.id()).collect();
        if here.is_empty() {
            continue;
        }
        out += &format!("{}\n", cat.title());
        for v in here {
            let state = if v.enabled { "on" } else { "off" };
            let used = if v.needed_by.is_empty() && !found.contains(&v.id.as_str()) { "" } else { ", in use" };
            let wrong = v.settings.iter().filter(|s| s.problem.is_some()).count();
            let wrong = if wrong == 0 { String::new() } else { format!(", {wrong} setting(s) cannot be used") };
            out += &format!("  {:<14} {} ({state}{used}{wrong})\n", v.id, v.name);
        }
    }
    Ok(Value::String(out))
}

/// `mu provider show`
pub fn show(c: &cmd::ProviderShow) -> Result<Value, String> {
    let Some(id) = c.id.as_deref() else { return Err(usage("show", "<provider>")) };
    find(id)?;
    let view = views(&status::find_home(), c.project.as_deref())?.into_iter().find(|v| v.id == id);
    serde_json::to_value(view).map_err(|e| e.to_string())
}

/// `mu provider enable|disable`
pub fn turn(id: Option<&str>, on: bool, dry: bool) -> Result<Value, String> {
    let id = id.ok_or_else(|| usage(if on { "enable" } else { "disable" }, "<provider>"))?;
    switch(&status::find_home(), id, on, dry)
}

/// `mu provider set`
pub fn set(c: &cmd::ProviderSet) -> Result<Value, String> {
    let (Some(id), Some(field), Some(value)) = (c.id.as_deref(), c.setting.as_deref(), c.value.as_deref()) else {
        return Err(usage("set", "<provider> <setting> <value>"));
    };
    put(&status::find_home(), id, field, Some(value), c.project.as_deref(), c.dry_run)
}

/// `mu provider unset`
pub fn unset(c: &cmd::ProviderUnset) -> Result<Value, String> {
    let (Some(id), Some(field)) = (c.id.as_deref(), c.setting.as_deref()) else { return Err(usage("unset", "<provider> <setting>")) };
    put(&status::find_home(), id, field, None, c.project.as_deref(), c.dry_run)
}
