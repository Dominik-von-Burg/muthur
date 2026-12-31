//! Registry of the agent sessions MUTHUR launched (state/sessions.json): which session works on which
//! task. The only link between a task and a session; everything else lives in the task.
use crate::process::Process;
use crate::status::{lock, state_dir};
use crate::store;
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::Path;
use std::sync::Arc;

pub const FILE: &str = "sessions.json";

/// `role` of the coordinator's own session.
pub const COORDINATOR: &str = "mu";

/// One session. `role`: `COORDINATOR` | worker. `state`: starting | busy | idle | waiting | ended.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Session {
    /// The agent CLI that runs it (`AgentCli::id`); empty = the default one. Stored only when set.
    pub agent: String,
    pub session_id: String,
    pub short_id: String,
    pub name: String,
    pub role: String,
    pub project: String,
    pub task: String,
    pub cwd: String,
    pub worktree: String,
    pub transcript: String,
    pub started_at: String,
    pub ended_at: String,
    pub state: String,
    pub state_at: String,
    pub waiting_for: String,
    /// When its last turn began.
    pub turn_at: String,
    /// Something it started or scheduled was to wake it when its last turn ended. None: not known, or no turn has ended since it began.
    pub background: Option<bool>,
    /// When closing MUTHUR stopped it (`agents::closing`): while its process is gone, it is parked. Empty: it was not.
    pub closed_at: String,
    /// What the user allowed and it may be doing right now: `<request id> <command>`. Empty once its turn is over.
    pub acting: String,
    /// MUTHUR only: its process, from the app's report until its end is confirmed (`coordinator`).
    pub process: Option<Process>,
    /// MUTHUR only: the app whose window hosts it.
    pub host: Option<Process>,
}

fn s(v: &Value, k: &str) -> String {
    v[k].as_str().unwrap_or("").to_string()
}

impl Session {
    pub fn from_json(v: &Value) -> Session {
        Session {
            agent: s(v, "agent"),
            session_id: s(v, "session_id"),
            short_id: s(v, "short_id"),
            name: s(v, "name"),
            role: s(v, "role"),
            project: s(v, "project"),
            task: s(v, "task"),
            cwd: s(v, "cwd"),
            worktree: s(v, "worktree"),
            transcript: s(v, "transcript"),
            started_at: s(v, "started_at"),
            ended_at: s(v, "ended_at"),
            state: s(v, "state"),
            state_at: s(v, "state_at"),
            waiting_for: s(v, "waiting_for"),
            turn_at: s(v, "turn_at"),
            background: v["background"].as_bool(),
            closed_at: s(v, "closed_at"),
            acting: s(v, "acting"),
            process: Process::deserialize(&v["process"]).ok(),
            host: Process::deserialize(&v["host"]).ok(),
        }
    }

    pub fn to_json(&self) -> Value {
        let mut v = json!({"session_id": self.session_id, "short_id": self.short_id, "name": self.name, "role": self.role, "project": self.project,
            "task": self.task, "cwd": self.cwd, "worktree": self.worktree, "transcript": self.transcript, "started_at": self.started_at,
            "ended_at": self.ended_at, "state": self.state, "state_at": self.state_at, "waiting_for": self.waiting_for,
            "turn_at": self.turn_at, "background": self.background});
        if !self.agent.is_empty() {
            v["agent"] = json!(self.agent);
        }
        for (k, t) in [("closed_at", &self.closed_at), ("acting", &self.acting)] {
            if !t.is_empty() {
                v[k] = json!(t);
            }
        }
        for (k, p) in [("process", self.process), ("host", self.host)] {
            if let Some(p) = p {
                v[k] = json!(p);
            }
        }
        v
    }

    /// The id of the agent CLI that runs it.
    pub fn agent_id(&self) -> &str {
        if self.agent.is_empty() {
            crate::adapters::default_agent().id()
        } else {
            &self.agent
        }
    }

    pub fn ended(&self) -> bool {
        self.state == "ended" || !self.ended_at.is_empty()
    }
}

fn held(path: &Path) -> Result<Arc<Vec<Session>>, String> {
    store::read(path, |text| {
        let Some(text) = text else { return Ok(vec![]) };
        let v: Value = serde_json::from_str(text).map_err(|e| format!("{} is not valid JSON: {e}", path.display()))?;
        let sessions = v["sessions"].as_array().ok_or_else(|| format!("{}: expected a sessions array", path.display()))?;
        Ok(sessions.iter().map(Session::from_json).collect())
    })
}

/// All registered sessions (missing file = none).
pub fn load(home: &Path) -> Result<Vec<Session>, String> {
    Ok(held(&state_dir(home).join(FILE))?.to_vec())
}

/// Read-modify-write under the registry lock. `f` returns its own result.
pub fn update<T>(home: &Path, f: impl FnOnce(&mut Vec<Session>) -> Result<T, String>) -> Result<T, String> {
    let dir = state_dir(home);
    let _l = lock(&dir, "sessions")?;
    let path = dir.join(FILE);
    let old = held(&path)?;
    let mut list = old.to_vec();
    let out = f(&mut list)?;
    if list != *old {
        let body = json!({"sessions": list.iter().map(Session::to_json).collect::<Vec<_>>()});
        let bytes = serde_json::to_string_pretty(&body).unwrap_or_default().into_bytes();
        // who works on what keeps a task from getting a second worker: on disk at once. What a session does right now can follow
        let bound = |l: &[Session]| l.iter().map(|s| (s.session_id.clone(), s.role.clone(), s.project.clone(), s.task.clone(), s.closed_at.clone(), s.process, s.host)).collect::<Vec<_>>();
        if bound(&old) == bound(&list) {
            store::later(&path, list, bytes);
        } else {
            store::save(&path, list, &bytes)?;
        }
    }
    Ok(out)
}

/// Insert or replace (by session_id).
pub fn upsert(home: &Path, s: Session) -> Result<(), String> {
    update(home, |list| {
        match list.iter_mut().find(|x| x.session_id == s.session_id) {
            Some(x) => *x = s,
            None => list.push(s),
        }
        Ok(())
    })
}

pub fn find(home: &Path, session_id: &str) -> Result<Option<Session>, String> {
    Ok(load(home)?.into_iter().find(|s| s.session_id == session_id))
}

/// The current MUTHUR (coordinator) session, if any is registered and not ended.
pub fn mu(home: &Path) -> Result<Option<Session>, String> {
    let mut v: Vec<Session> = load(home)?.into_iter().filter(|s| s.role == COORDINATOR && !s.ended()).collect();
    v.sort_by(|a, b| b.started_at.cmp(&a.started_at));
    Ok(v.into_iter().next())
}

/// A random RFC 4122 version-4 UUID (for a session MUTHUR names itself), from the OS-seeded hasher.
pub fn new_uuid() -> String {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    let mut b = [0u8; 16];
    for (i, chunk) in b.chunks_mut(8).enumerate() {
        let mut h = RandomState::new().build_hasher();
        h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
        h.write_usize(i);
        h.write_u32(std::process::id());
        chunk.copy_from_slice(&h.finish().to_le_bytes());
    }
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uuid_shape() {
        let (a, b) = (new_uuid(), new_uuid());
        assert_ne!(a, b);
        assert_eq!(a.len(), 36);
        assert_eq!(&a[14..15], "4");
        assert!("89ab".contains(&a[19..20]));
    }

    #[test]
    fn a_missing_or_invalid_sessions_array_is_not_an_empty_registry() {
        let path = std::env::temp_dir().join(format!("mu-invalid-sessions-{}.json", std::process::id()));
        for text in ["{}", r#"{"sessions":"damaged"}"#] {
            std::fs::write(&path, text).unwrap();
            assert!(held(&path).is_err());
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn roundtrip_and_update() {
        let home = std::env::temp_dir().join(format!("mu-sessions-{}", std::process::id()));
        if std::env::var("MU_STATE_DIR").is_ok_and(|s| !s.is_empty()) {
            return;
        }
        std::fs::create_dir_all(&home).unwrap();
        let keys = |s: &Session| s.to_json().as_object().unwrap().contains_key("agent");
        assert!(!keys(&Session::default()), "the default CLI is not written");
        let other = Session { agent: "other".into(), ..Default::default() };
        assert_eq!((keys(&other), Session::from_json(&other.to_json())), (true, other));
        let hosted = Session { process: Some(Process { pid: 7, started: 134_000_000_000_000_001 }), host: Some(Process { pid: 8, started: 0 }), ..Default::default() };
        assert_eq!(Session::from_json(&hosted.to_json()), hosted);
        let s = Session { session_id: "u1".into(), role: "worker".into(), project: "p".into(), task: "p-1".into(), started_at: "2026-12-16T10:00:00Z".into(), ..Default::default() };
        upsert(&home, s.clone()).unwrap();
        upsert(&home, Session { session_id: "u2".into(), role: COORDINATOR.into(), started_at: "2026-12-16T11:00:00Z".into(), ..Default::default() }).unwrap();
        assert_eq!(find(&home, "u1").unwrap().unwrap(), s);
        assert_eq!(mu(&home).unwrap().unwrap().session_id, "u2");
        upsert(&home, Session { state: "ended".into(), ..s }).unwrap();
        assert!(find(&home, "u1").unwrap().unwrap().ended());
        std::fs::remove_dir_all(&home).ok();
    }
}
