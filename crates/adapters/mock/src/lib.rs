//! A second agent CLI, code host and task system, and a request channel, for tests only: they prove that MUTHUR's interfaces do not assume Claude
//! Code, GitHub or Beads. They differ from the real ones on purpose (names, ids, command lines, payloads, answers). `contract` holds
//! the checks every adapter must pass. Never part of mu.exe or mu-app.exe.
mod agent;
mod channel;
pub mod contract;
mod host;
mod tasks;

pub use agent::MockAgent;
pub use channel::MockChannel;
pub use host::MockHost;
pub use tasks::MockTasks;

use serde_json::Value;
use std::path::PathBuf;

const ICON: mu_core::provider::Icon = mu_core::provider::Icon { png: include_bytes!("../icon.png"), tint: true };

/// `$MU_MOCK_DIR/<name>`: the state a test can read and change.
fn state_file(name: &str) -> Result<PathBuf, String> {
    let dir = std::env::var_os("MU_MOCK_DIR").filter(|d| !d.is_empty()).ok_or("MU_MOCK_DIR is not set")?;
    Ok(PathBuf::from(dir).join(name))
}

fn load(name: &str) -> Result<Value, String> {
    match std::fs::read_to_string(state_file(name)?) {
        Ok(t) => serde_json::from_str(&t).map_err(|e| format!("{name}: {e}")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Value::Null),
        Err(e) => Err(format!("{name}: {e}")),
    }
}

fn save(name: &str, v: &Value) -> Result<(), String> {
    std::fs::write(state_file(name)?, v.to_string()).map_err(|e| format!("{name}: {e}"))
}
