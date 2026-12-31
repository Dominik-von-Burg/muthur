//! Which sessions are alive, over every agent CLI in use, and the joined worker states.
use super::*;

/// The agent CLIs a command deals with; the first one is the one in use.
#[derive(Clone)]
pub struct Agents<'a>(Vec<&'a dyn AgentCli>);

impl<'a> Agents<'a> {
    pub fn new(list: Vec<&'a dyn AgentCli>) -> Agents<'a> {
        assert!(!list.is_empty());
        Agents(list)
    }

    /// The CLI in use, and every other one that a registered session still runs on. The others are never called, so a CLI that is only built in cannot fail anything.
    pub fn in_use(home: &Path, cfg: &Value) -> Agents<'static> {
        let used = crate::provider::agent_in_use(cfg);
        let sessions = sessions::load(home);
        let left = |id: &str| sessions.as_ref().map_or(true, |l| l.iter().any(|s| !s.ended() && s.agent_id() == id));
        Agents(std::iter::once(used).chain(crate::adapters::agents().iter().copied().filter(|a| a.id() != used.id() && left(a.id()))).collect())
    }

    /// These and the CLIs that `references` (tasks' exec_thread) name.
    pub(super) fn and_named<'r>(&self, references: impl Iterator<Item = &'r str>) -> Agents<'a> {
        let mut all = self.clone();
        for (cli, _) in references.filter_map(split_ref) {
            if all.get(cli.id()).is_none() {
                all.0.push(cli);
            }
        }
        all
    }

    #[cfg(test)]
    pub(super) fn default(&self) -> &'a dyn AgentCli {
        self.0[0]
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = &'a dyn AgentCli> + '_ {
        self.0.iter().copied()
    }

    pub fn get(&self, id: &str) -> Option<&'a dyn AgentCli> {
        self.iter().find(|a| a.id() == id)
    }

    /// The CLI that runs `s`. Err: this MUTHUR does not know it, so nothing may be concluded about the session.
    pub fn of(&self, s: &Session) -> Result<&'a dyn AgentCli, String> {
        self.get(s.agent_id())
            .ok_or_else(|| refuse(format!("session {} runs on the agent CLI '{}', which this MUTHUR does not know - update MUTHUR, or end that session yourself", s.session_id, s.agent)))
    }

    /// The CLI of new workers: the one agent provider.
    pub(super) fn chosen(&self, ctx: &Ctx) -> Result<&'a dyn AgentCli, String> {
        let id = crate::provider::chosen_agent(&ctx.cfg)?.id();
        self.get(id).ok_or_else(|| format!("{id} is not in use"))
    }

    /// Every session of every CLI. One that cannot answer fails the whole listing: its sessions would look gone.
    pub fn list(&self) -> Result<Vec<Live>, String> {
        let mut all: Vec<Live> = vec![];
        for (i, a) in self.iter().enumerate() {
            let list = a.list().map_err(|e| if i == 0 { e } else { format!("{}: {e}", a.name()) })?;
            if let Some(l) = list.iter().find(|l| !l.session_id.is_empty() && all.iter().any(|o| o.session_id == l.session_id)) {
                return Err(format!("{} lists session {}, which another agent CLI lists too", a.name(), l.session_id));
            }
            all.extend(list);
        }
        Ok(all)
    }
}

pub fn live_map(agents: &Agents) -> Result<HashMap<String, Live>, String> {
    Ok(agents.list()?.into_iter().filter(|l| !l.session_id.is_empty()).map(|l| (l.session_id.clone(), l)).collect())
}

/// Is the session `uuid` running right now? Unknown (its CLI not runnable) counts as running, the safe answer.
pub fn is_live(ctx: &Ctx, uuid: &str) -> bool {
    live_map(&Agents::in_use(&ctx.home, &ctx.cfg)).map_or(true, |m| get_live(&m, uuid).is_some_and(|l| l.alive))
}

/// The live state of session `uuid` (`gone` when it is not listed). Err: a CLI could not be asked.
pub fn session_state(agents: &Agents, uuid: &str) -> Result<String, String> {
    Ok(get_live(&live_map(agents)?, uuid).map_or("gone".to_string(), |l| l.state.clone()))
}

/// Live sessions named `muthur` (chief#66: there must be exactly one). Background ones can be stopped.
pub fn live_mu(live: &HashMap<String, Live>) -> Vec<&Live> {
    let mut v: Vec<&Live> = live.values().filter(|l| l.alive && l.name == "muthur").collect();
    v.sort_by(|a, b| a.session_id.cmp(&b.session_id));
    v
}

/// The live entry of a session id; a short (8 hex) id matches the full id that starts with it.
pub(super) fn get_live<'a>(live: &'a HashMap<String, Live>, id: &str) -> Option<&'a Live> {
    live.get(id).or_else(|| if id.len() == 8 { live.values().find(|l| l.session_id.starts_with(id)) } else { None })
}

pub(super) fn live_state(live: &HashMap<String, Live>, s: &Session) -> String {
    live_of(live, s).map_or("gone".to_string(), |l| state_of(l, s).to_string())
}

/// What its CLI says, except for a session that MUTHUR stopped when it closed: CLIs list such a one differently, and it is parked.
fn state_of<'a>(l: &'a Live, s: &Session) -> &'a str {
    if !l.alive && !s.closed_at.is_empty() {
        "parked"
    } else {
        &l.state
    }
}

pub(super) fn is_alive(live: &HashMap<String, Live>, s: &Session) -> bool {
    live_of(live, s).is_some_and(|l| l.alive)
}

/// The live entry of a registered session, on its own CLI.
pub(super) fn live_of<'a>(live: &'a HashMap<String, Live>, s: &Session) -> Option<&'a Live> {
    get_live(live, &s.session_id).filter(|l| l.agent == s.agent_id())
}

/// The session `s` runs and is at rest: its turn is over, and nothing it started and no permission prompt is left.
pub(super) fn at_rest(live: &HashMap<String, Live>, s: &Session) -> bool {
    live_of(live, s).is_some_and(|l| l.alive && ["idle", "waiting"].contains(&l.state.as_str()) && !l.waiting_for.contains("permission")) && s.background != Some(true)
}

/// Live observations are authoritative for activity. Registry data only
/// associates sessions with tasks. No clock-based fallback to stale activity.
/// Per task with a live worker: its state; `@<task>`: that worker's session.
pub fn worker_states(reg: &[Session], live: Option<&HashMap<String, Live>>) -> HashMap<(String, String), String> {
    let mut states = HashMap::new();
    if live.is_none() {
        states.insert((String::new(), String::new()), "unknown".into());
    }
    for s in reg.iter().filter(|s| s.role == "worker" && !s.task.is_empty()) {
        let key = (s.project.clone(), s.task.clone());
        let Some(map) = live else {
            states.insert(key, "unknown".into());
            continue;
        };
        let Some(l) = live_of(map, s) else {
            if !s.ended() && s.state == "starting" {
                states.entry(key).or_insert_with(|| "starting".into());
            }
            continue;
        };
        if !l.alive {
            if state_of(l, s) == "parked" && !s.ended() {
                states.entry(key).or_insert_with(|| "parked".into());
            }
            continue;
        }
        let owner = (s.project.clone(), format!("@{}", s.task));
        let state = if s.ended() || states.contains_key(&owner) {
            "conflict"
        } else if !l.waiting_for.is_empty() {
            "waiting"
        } else {
            l.state.as_str()
        };
        states.insert(key, state.into());
        states.insert(owner, s.session_id.clone());
    }
    states
}

pub fn current_workers(home: &Path) -> HashMap<(String, String), String> {
    joined(home, &status::Listed::now(home, &Agents::in_use(home, &Value::Null)))
}

/// `worker_states` of the sessions registered now, from this answer of the agent CLIs. The answer may be some seconds old:
/// what MUTHUR recorded of a session after it was asked for (it started, was resumed, a hook told its state, it ended) counts
/// instead. So a worker that started meanwhile is not gone, and its task not free.
pub fn joined(home: &Path, listed: &status::Listed) -> HashMap<(String, String), String> {
    let now = brought_up(home, listed);
    let Ok(reg) = now.registered else { return worker_states(&[], None) };
    worker_states(&reg, now.live.ok().as_ref())
}

/// The listing with the registry of now, and with what that recorded since (`joined`).
pub fn brought_up(home: &Path, listed: &status::Listed) -> status::Listed {
    let registered = sessions::load(home);
    let (Ok(reg), Ok(live)) = (&registered, &listed.live) else { return status::Listed { registered, ..listed.clone() } };
    // Older registry entries can have only whole seconds. Use the full timestamp when available.
    let later = |t: &str| {
        t.parse::<jiff::Timestamp>().is_ok_and(|t| {
            t >= listed.at || (t.subsec_nanosecond() == 0 && t.as_second() == listed.at.as_second())
        })
    };
    let mut live = live.clone();
    for s in reg.iter().filter(|s| s.role == "worker" && !s.session_id.is_empty() && (later(&s.state_at) || later(&s.started_at) || later(&s.ended_at))) {
        // stopped when MUTHUR closed, or about to be: whether it is gone is its CLI's to say
        if !s.closed_at.is_empty() && !s.ended() {
            continue;
        }
        let id = get_live(&live, &s.session_id).map_or(s.session_id.clone(), |l| l.session_id.clone());
        if s.ended() {
            live.remove(&id);
            continue;
        }
        // in the same second either may be the newer one. A session that has just worked and is listed without a process ended
        // its process after that; one that MUTHUR has just started is not listed as running yet
        let same = [&s.state_at, &s.started_at].iter().all(|t| t.parse::<jiff::Timestamp>().is_ok_and(|t| t.as_second() <= listed.at.as_second()));
        if same && s.state != "starting" && live.get(&id).is_some_and(|l| !l.alive) {
            continue;
        }
        // the CLI may not list it yet: `worker_states` knows such a one, and one that it lists as running is
        if s.state == "starting" && live.get(&id).is_none_or(|l| l.alive) {
            continue;
        }
        let known = live.entry(id).or_insert_with_key(|id| Live { session_id: id.clone(), agent: crate::adapters::agent(s.agent_id()).map_or("", |a| a.id()), ..Default::default() });
        known.alive = true;
        // a permission prompt is the CLI's to tell when no hook did
        if s.state != "waiting" && known.waiting_for.contains("permission") && s.state == known.state {
            continue;
        }
        // only a permission prompt makes a session wait in the registry; its words there are the prompt's own
        (known.state, known.waiting_for) = (s.state.clone(), if s.state == "waiting" { "permission prompt".into() } else { String::new() });
    }
    status::Listed { at: listed.at, registered, live: Ok(live) }
}

#[cfg(test)]
mod tests {
    use super::fake::agents;
    use super::*;
    use crate::sessions::Session;

    #[test]
    fn sessions_without_an_id_are_left_out() {
        assert_eq!(live_map(&agents(vec![json!({"sessionId": "u1", "pid": 1, "status": "busy"}), json!({"name": "no id"})])).unwrap().len(), 1);
    }

    #[test]
    fn live_mu_counts_running_sessions_named_mu() {
        let m = live_map(&agents(vec![
            json!({"sessionId": "a", "name": "muthur", "kind": "interactive", "pid": 1, "status": "busy"}),
            json!({"sessionId": "b", "name": "muthur", "kind": "background", "pid": 2, "status": "idle", "state": "done"}),
            json!({"sessionId": "c", "name": "muthur", "kind": "background", "state": "done"}),
            json!({"sessionId": "d", "name": "muthur-12", "kind": "background", "pid": 3, "status": "busy"}),
        ]))
        .unwrap();
        assert_eq!(live_mu(&m).iter().map(|l| l.session_id.as_str()).collect::<Vec<_>>(), ["a", "b"]);
    }

    #[test]
    fn worker_states_joined_with_live() {
        let now = now_iso();
        let w = |id: &str, task: &str, state: &str, at: &str| Session {
            session_id: id.into(),
            role: "worker".into(),
            project: "p".into(),
            task: task.into(),
            state: state.into(),
            started_at: at.into(),
            ..Default::default()
        };
        let old = "2026-01-01T00:00:00Z";
        let reg = vec![
            w("u1", "t1", "busy", old),
            w("u2", "t2", "idle", old),      // alive, no turn running
            w("u3", "t3", "busy", old),      // not listed any more: no worker
            w("u4", "t4", "starting", &now), // just launched, not listed yet
            w("u5", "t5", "idle", old),      // alive and at a permission prompt
            w("u6", "t6", "busy", old),      // stopped
            w("u9", "t9", "idle", old),      // parked: retired while it waited
            Session { state: "ended".into(), ..w("u7", "t7", "busy", old) },
            Session { role: crate::sessions::COORDINATOR.into(), ..w("u8", "t8", "busy", old) },
        ];
        let live = live_map(&agents(vec![
            json!({"sessionId": "u1", "pid": 1, "status": "busy"}),
            json!({"sessionId": "u2", "pid": 2, "status": "idle", "state": "blocked"}),
            json!({"sessionId": "u9", "kind": "background", "state": "blocked"}),
            json!({"sessionId": "u5", "pid": 5, "status": "waiting", "waitingFor": "permission prompt"}),
            json!({"sessionId": "u6", "state": "stopped"}),
        ]))
        .unwrap();
        let m = worker_states(&reg, Some(&live));
        let get = |t: &str| m.get(&("p".to_string(), t.to_string())).map(String::as_str);
        assert_eq!((get("t1"), get("t2"), get("t3"), get("t4"), get("t5")), (Some("busy"), Some("waiting"), None, Some("starting"), Some("waiting")));
        assert_eq!((get("t6"), get("t7"), get("t8"), get("t9")), (None, None, None, Some("parked")));
        assert_eq!(reg.iter().filter(|s| at_rest(&live, s)).map(|s| s.task.as_str()).collect::<Vec<_>>(), ["t2"], "not in a turn, at a permission prompt or without a process");
        assert!(!at_rest(&live, &Session { background: Some(true), ..w("u2", "t2", "idle", old) }), "something it started still runs");
        let m = worker_states(&reg, None);
        assert_eq!(m.get(&("p".to_string(), "t3".to_string())).map(String::as_str), Some("unknown"));
        let reg = vec![w("u1", "t", "idle", old), w("u2", "t", "busy", old)];
        assert_eq!(worker_states(&reg, Some(&live)).get(&("p".into(), "t".into())).map(String::as_str), Some("conflict"));
    }

    /// The answer of the agent CLI is up to some seconds old when it is joined with the registry.
    #[test]
    fn what_a_worker_did_after_the_listing_counts() {
        if std::env::var("MU_STATE_DIR").is_ok_and(|s| !s.is_empty()) {
            return;
        }
        let home = std::env::temp_dir().join(format!("mu-joined-{}", std::process::id()));
        std::fs::remove_dir_all(&home).ok();
        let (old, new) = ("2026-01-01T00:00:00Z", "2026-01-01T00:01:00Z");
        let w = |id: &str, state: &str, at: &str| Session {
            session_id: format!("{id}-session"),
            role: "worker".into(),
            project: "p".into(),
            task: id.into(),
            state: state.into(),
            started_at: old.into(),
            state_at: at.into(),
            ..Default::default()
        };
        for s in [
            w("new", "busy", new),
            w("resumed", "starting", new),
            w("turn", "idle", new),
            Session { waiting_for: "Allow Bash(x)?".into(), ..w("asks", "waiting", new) },
            Session { ended_at: new.into(), ..w("stopped", "ended", new) },
            w("same", "idle", old),
            w("gone", "busy", old),
            w("retired", "idle", "2026-01-01T00:00:30Z"),
        ] {
            sessions::upsert(&home, s).unwrap();
        }
        let live = live_map(&agents(vec![
            json!({"sessionId": "resumed-session", "kind": "background", "state": "blocked"}),
            json!({"sessionId": "turn-session", "pid": 1, "status": "busy"}),
            json!({"sessionId": "asks-session", "pid": 1, "status": "busy"}),
            json!({"sessionId": "stopped-session", "pid": 1, "status": "busy"}),
            json!({"sessionId": "same-session", "pid": 1, "status": "busy"}),
            json!({"sessionId": "retired-session", "kind": "background", "state": "blocked"}),
        ]));
        let listed = status::Listed { at: "2026-01-01T00:00:30Z".parse().unwrap(), registered: Ok(vec![]), live };
        let m = joined(&home, &listed);
        let get = |t: &str| m.get(&("p".to_string(), t.to_string())).map(String::as_str);
        assert_eq!((get("new"), get("resumed"), get("turn"), get("asks")), (Some("busy"), Some("starting"), Some("idle"), Some("waiting")));
        assert_eq!((get("stopped"), get("same"), get("gone")), (None, Some("busy"), None), "what is older is the CLI's to say");
        let asks = brought_up(&home, &listed).live.unwrap()["asks-session"].waiting_for.clone();
        assert!(asks.contains("permission"), "whatever the prompt says: {asks}");
        assert_eq!(get("retired"), Some("parked"), "its process ended in the second of its last turn");
        assert_eq!(crate::queue::running(&m, "p"), 5, "a started worker takes its slot at once");
        std::fs::remove_dir_all(&home).ok();
    }
}
