//! Test doubles shared by the agents tests: a fake `claude` CLI and a context in a scratch home.
use super::*;
use crate::claude_adapter::{ClaudeCode, Cli};

thread_local! {
    /// Short ids the fake `claude stop` stopped in this test (each test runs on its own thread).
    static STOPPED: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(vec![]) };
}

pub(super) struct Fake(pub Vec<Value>);
impl Cli for Fake {
    /// The entries, minus the pid of a session `stop` ended (it then reads as Claude Code lists a stopped one).
    fn agents(&self) -> Result<Vec<Value>, String> {
        let stopped = STOPPED.with(|s| s.borrow().clone());
        Ok(self
            .0
            .iter()
            .cloned()
            .map(|mut a| {
                if a["id"].as_str().is_some_and(|id| stopped.iter().any(|x| x == id)) {
                    a["pid"] = json!(0);
                    a["state"] = json!("stopped");
                    a["status"] = Value::Null;
                }
                a
            })
            .collect())
    }
    fn launch(&self, _: &Path, _: &[String]) -> Result<String, String> {
        Ok("backgrounded \u{b7} 1a2b3c4d \u{b7} x".into())
    }
    fn stop(&self, short_id: &str) -> Result<(), String> {
        STOPPED.with(|s| s.borrow_mut().push(short_id.to_string()));
        Ok(())
    }
}

/// Claude Code with `cli` as its program, as the only agent CLI.
pub(super) fn with(cli: impl Cli + 'static) -> Agents<'static> {
    Agents::new(vec![Box::leak(Box::new(ClaudeCode(cli)))])
}

pub(super) fn agents(entries: Vec<Value>) -> Agents<'static> {
    with(Fake(entries))
}

/// One session as Claude Code lists it.
pub(super) fn live(entry: Value) -> Live {
    agents(vec![entry]).list().unwrap().remove(0)
}

pub(super) fn ctx(cfg: Value) -> Ctx {
    Ctx { home: std::env::temp_dir().join("mu-agents-test"), cfg, local: jiff::tz::TimeZone::UTC, now: jiff::Timestamp::now(), by: Default::default() }
}
