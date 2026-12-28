//! The window's side of the core service, which runs in this process. A request is made only from background jobs, since it may
//! take as long as a provider; `observe` answers at once. GitHub review has its own reader.
use eframe::egui;
pub use mu_core::desktop::Instruction::{self, *};
use mu_core::observe::Observer;
use mu_core::service::{NotStarted, Service};
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

static SERVICE: OnceLock<Service> = OnceLock::new();
/// The MUTHUR session whose terminal the closing window ended.
static LAST_SESSION: Mutex<Option<String>> = Mutex::new(None);

/// Once, before the window opens.
pub fn start(home: &Path) -> Result<(), NotStarted> {
    let service = Service::start(home)?;
    let _ = SERVICE.set(service);
    Ok(())
}

fn ask(what: Instruction) -> Result<serde_json::Value, String> {
    let service = SERVICE.get().ok_or("MUTHUR's core does not run")?;
    service.instruct(what).map_err(|e| e.trim_start_matches('\u{2}').to_string())
}

pub fn read<T: serde::de::DeserializeOwned>(what: Instruction) -> Result<T, String> {
    serde_json::from_value(ask(what)?).map_err(|e| format!("MUTHUR's answer cannot be read: {e}"))
}

pub fn submit(what: Instruction) -> Result<serde_json::Value, String> {
    ask(what)
}

/// What the core sees: the latest view, MUTHUR's session, the tokens of the workers. It wakes the window after each change.
pub fn observe() -> Option<&'static Observer> {
    SERVICE.get().map(Service::observe)
}

/// Hand over a request whose answer nobody needs.
pub fn send(what: Instruction) {
    std::thread::spawn(move || ask(what));
}

/// The window wants to close: nothing new is begun. Whether something is still running that must end first.
pub fn finishing(ctx: &egui::Context) -> bool {
    let Some(service) = SERVICE.get() else { return false };
    service.finish();
    let busy = service.unfinished() > 0;
    if busy {
        ctx.request_repaint_after(Duration::from_millis(100));
    }
    busy
}

/// The window closes and ended this session's terminal.
pub fn ended(session: String) {
    *LAST_SESSION.lock().unwrap_or_else(|e| e.into_inner()) = Some(session);
}

/// After the window is gone: record the end of its MUTHUR session, then stop the service. The window has waited for the
/// running changes (`finishing`); what still runs now, the user chose to cut off.
pub fn stop() {
    if let Some(id) = LAST_SESSION.lock().unwrap_or_else(|e| e.into_inner()).take() {
        let _ = ask(CloseMu(id));
    }
    if let Some(s) = SERVICE.get() {
        s.stop(Duration::ZERO);
    }
}
