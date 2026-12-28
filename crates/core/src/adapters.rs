//! The one list of all providers MUTHUR has: agent CLIs, task systems, code hosts and request channels. The exes list them when they start (`install`), so this crate never names an
//! implementation: dependencies point from the adapters (`crates/adapters/*`) to the interfaces here, never back.
use crate::agent_cli::AgentCli;
use crate::channel::RequestChannel;
use crate::code_host::CodeHost;
use crate::provider::{self, Capability, Category, Provider};
use crate::task_system::TaskSystem;
use std::sync::OnceLock;

pub struct Adapters {
    /// The first one is the default: it runs the coordinator, and every worker whose project names no other. Sessions
    /// stored without a CLI are its own, so it must stay the same one.
    pub agents: &'static [&'static dyn AgentCli],
    /// The first one owns every repo written without a host prefix (`owner/repo#7`), which is how all stored approvals,
    /// tasks and settings name theirs: it must stay the same one.
    pub hosts: &'static [&'static dyn CodeHost],
    /// Their order means nothing.
    pub tasks: &'static [&'static (dyn TaskSystem + Sync)],
    /// One of `tasks`: it holds those of every project that names no other (`task_system` in projects.yaml), and of new ones.
    pub default_tasks: &'static (dyn TaskSystem + Sync),
    /// Ways to answer MUTHUR's requests besides its window.
    pub channels: &'static [&'static dyn RequestChannel],
}

/// One provider of the list.
#[derive(Clone, Copy)]
pub enum Registered {
    Agent(&'static dyn AgentCli),
    Tasks(&'static (dyn TaskSystem + Sync)),
    Host(&'static dyn CodeHost),
    Channel(&'static dyn RequestChannel),
}

impl Registered {
    pub fn category(self) -> Category {
        match self {
            Registered::Agent(_) => Category::Agent,
            Registered::Tasks(_) => Category::Task,
            Registered::Host(_) => Category::CodeHost,
            Registered::Channel(_) => Category::RequestChannel,
        }
    }
    /// Its identity, look and settings.
    pub fn provider(self) -> &'static dyn Provider {
        match self {
            Registered::Agent(p) => p,
            Registered::Tasks(p) => p,
            Registered::Host(p) => p,
            Registered::Channel(p) => p,
        }
    }
    /// What it can and cannot do, of what a provider of its category may lack.
    pub fn capabilities(self) -> Vec<Capability> {
        let cap = |id, label, has| Capability { id, label, has };
        match self {
            Registered::Agent(p) => {
                let a = p.abilities();
                vec![
                    cap("coordinator", "run the MUTHUR session", a.coordinator),
                    cap("resume", "resume a parked session", a.resume),
                    cap("messages", "receive a message while it runs", a.messages),
                    cap("usage", "report token usage", a.usage),
                ]
            }
            Registered::Tasks(p) => {
                vec![cap("private_tasks", "keep tasks that only the user and MUTHUR write", !p.publishes())]
            }
            // a host that lacks something cannot be used
            Registered::Host(_) => vec![],
            Registered::Channel(p) => {
                let a = p.abilities();
                vec![
                    cap("approvals", "take a yes or no", a.decides),
                    cap("merges", "have the approval of a merge confirmed", a.decides && a.confirms),
                    cap("text", "take an answer in the user's own words", a.writes > 0),
                    cap("edits", "change a message when its request is over", a.edits),
                ]
            }
        }
    }
}

static INSTALLED: OnceLock<Adapters> = OnceLock::new();

/// Called once, first thing in `main`. A second call is ignored.
pub fn install(a: Adapters) {
    assert!(!a.agents.is_empty() && !a.hosts.is_empty() && !a.tasks.is_empty(), "MUTHUR needs at least one agent CLI, one code host and one task system");
    assert!(a.tasks.iter().any(|t| t.id() == a.default_tasks.id() && !t.publishes()), "the default task system is in the list and keeps tasks private");
    let mut ids: Vec<&str> = list(&a).map(|p| p.provider().id()).collect();
    ids.sort_unstable();
    assert!(ids.windows(2).all(|w| w[0] != w[1]), "two providers share an id: {ids:?}");
    for p in list(&a) {
        if let Err(e) = provider::check_declaration(p.provider()) {
            panic!("{e}");
        }
    }
    let _ = INSTALLED.set(a);
}

fn installed() -> &'static Adapters {
    // this crate's unit tests run against the real adapters (see lib.rs)
    #[cfg(test)]
    return INSTALLED.get_or_init(|| Adapters {
        agents: &[&crate::claude_adapter::CLAUDE_CODE],
        hosts: &[&crate::github_adapter::GitHub],
        tasks: &[&crate::beads_adapter::BEADS, &crate::github_adapter::ISSUES],
        default_tasks: &crate::beads_adapter::BEADS,
        channels: &[],
    });
    #[cfg(not(test))]
    INSTALLED.get().expect("mu_core::adapters::install was not called")
}

fn list(a: &Adapters) -> impl Iterator<Item = Registered> {
    let agents = a.agents.iter().map(|p| Registered::Agent(*p));
    let tasks = a.tasks.iter().map(|p| Registered::Tasks(*p));
    let hosts = a.hosts.iter().map(|p| Registered::Host(*p));
    agents.chain(tasks).chain(hosts).chain(a.channels.iter().map(|p| Registered::Channel(*p)))
}

/// Every provider, by category in the order of `Category::ALL`.
pub fn providers() -> impl Iterator<Item = Registered> {
    list(installed())
}

pub fn provider(id: &str) -> Option<Registered> {
    providers().find(|p| p.provider().id() == id)
}

pub fn agents() -> &'static [&'static dyn AgentCli] {
    installed().agents
}

pub fn default_agent() -> &'static dyn AgentCli {
    agents()[0]
}

pub fn agent(id: &str) -> Option<&'static dyn AgentCli> {
    agents().iter().copied().find(|a| a.id() == id)
}

pub fn hosts() -> &'static [&'static dyn CodeHost] {
    installed().hosts
}

/// The host of repos without a prefix.
pub fn default_host() -> &'static dyn CodeHost {
    hosts()[0]
}

pub fn host(id: &str) -> Option<&'static dyn CodeHost> {
    hosts().iter().copied().find(|h| h.id() == id)
}

/// The hosts the projects in `cfg` are on, and always the default one.
pub fn hosts_in_use(cfg: &serde_json::Value) -> Vec<&'static dyn CodeHost> {
    let named = |h: &dyn CodeHost| cfg["projects"].as_array().into_iter().flatten().any(|p| crate::pr::project_repo(p).is_some_and(|r| r.host.id() == h.id()));
    hosts().iter().copied().enumerate().filter(|(i, h)| *i == 0 || named(*h)).map(|(_, h)| h).collect()
}

/// The host whose command line program is `program` (lowercase, without `.exe`).
pub fn host_of_program(program: &str) -> Option<&'static dyn CodeHost> {
    hosts().iter().copied().find(|h| h.program() == program)
}

pub fn task_systems() -> &'static [&'static (dyn TaskSystem + Sync)] {
    installed().tasks
}

/// The task system new projects get a database of, and MUTHUR's instructions name where no project is meant.
pub fn default_task_system() -> &'static (dyn TaskSystem + Sync) {
    installed().default_tasks
}

/// The task system whose command line program is `program` (lowercase, without `.exe`).
pub fn task_system_of_program(program: &str) -> Option<&'static (dyn TaskSystem + Sync)> {
    task_systems().iter().copied().find(|t| t.program() == program)
}
