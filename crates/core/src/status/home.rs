//! MUTHUR home discovery, the projects.yaml seed, the state folder, locks and atomic writes.
pub use crate::cmd::home::{home_candidates, is_home, mu_skill_dir, MU_SKILL_DIR, WORKSPACE_DIR};
use std::collections::{btree_map::Entry, BTreeMap, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::Duration;

/// Seed for a new install's projects.yaml (runtime/projects.yaml). The release zip carries no projects.yaml, so unzipping
/// a new build over an install never overwrites the registry: MUTHUR writes this once, in a new install.
pub const PROJECTS_SEED: &str = include_str!("../../../../runtime/projects.yaml");

/// The copy of projects.yaml from before its last change.
pub fn projects_backup(home: &Path) -> PathBuf {
    state_dir(home).join("projects.yaml.bak")
}

/// projects.yaml is gone although MUTHUR has worked here before (chief#133): its projects and settings are lost, and an
/// empty registry would even make every running worker look like an orphan. None: it is there, or this is a new install.
/// Only the user decides how to go on (`mu config restore`).
pub fn projects_lost(home: &Path) -> Option<String> {
    let (state, file) = (state_dir(home), home.join("projects.yaml"));
    if crate::store::holds(&file) || file.exists() || !["sessions.json", "actions.json", "projects.yaml.bak"].iter().any(|f| state.join(f).is_file()) {
        return None;
    }
    let way = if projects_backup(home).is_file() {
        "MUTHUR kept a copy from before the last change: mu config restore brings it back"
    } else {
        "There is no copy in the state folder: put projects.yaml back from a backup of your own, or start without projects: mu config restore --empty"
    };
    Some(format!("projects.yaml is missing in {}, although MUTHUR has worked here before, so MUTHUR does not know your projects and settings. {way}", home.display()))
}

/// Write PROJECTS_SEED to `<home>/projects.yaml` in a new install; never touches an existing file, and never replaces a
/// lost one.
pub fn seed_projects(home: &Path) -> std::io::Result<bool> {
    let path = home.join("projects.yaml");
    if crate::store::holds(&path) || path.exists() || projects_lost(home).is_some() {
        return Ok(false);
    }
    match OpenOptions::new().write(true).create_new(true).open(&path) {
        Ok(mut f) => std::io::Write::write_all(&mut f, crate::cmd::platform::named(PROJECTS_SEED).as_bytes()).map(|()| true),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        Err(e) => Err(e),
    }
}

/// `cmd::home::find_home`. A new install gets its projects.yaml here (first start after unzipping).
pub fn find_home() -> PathBuf {
    let home = crate::cmd::home::find_home();
    if crate::cmd::home::installed().is_some_and(|d| d == home) {
        let _ = seed_projects(&home);
    }
    home
}

/// mu.exe for hooks and the statusline: the one next to the running exe, else `<home>/skills/mu/mu.exe`.
pub fn mu_exe(home: &Path) -> Option<PathBuf> {
    let name = crate::cmd::platform::MU;
    let beside = std::env::current_exe().ok().map(|e| e.with_file_name(name));
    beside.into_iter().chain(std::iter::once(mu_skill_dir(home).join(name))).find(|p| p.is_file())
}

/// `<mu.exe> <words>`, as a session types it from any folder.
pub fn mu_command(words: &str) -> String {
    let exe = mu_exe(&find_home()).map_or_else(|| crate::cmd::platform::MU.to_string(), |p| crate::paths::slashes(&p.display().to_string()));
    if exe.contains(char::is_whitespace) {
        format!("\"{exe}\" {words}")
    } else {
        format!("{exe} {words}")
    }
}

/// Local state folder (gitignored): env MU_STATE_DIR, else <home>/state.
pub fn state_dir(home: &Path) -> PathBuf {
    std::env::var("MU_STATE_DIR").ok().filter(|s| !s.is_empty()).map(PathBuf::from).unwrap_or_else(|| home.join("state"))
}

/// Who holds each lock (the first) and who waits for it, in the order they came. Windows would let the last one in first, and
/// under load the first would wait in vain.
static LINES: Mutex<BTreeMap<PathBuf, VecDeque<u64>>> = Mutex::new(BTreeMap::new());
static FREED: Condvar = Condvar::new();

/// Released when it is dropped.
pub struct Lock(PathBuf);

impl Drop for Lock {
    fn drop(&mut self) {
        let mut lines = LINES.lock().unwrap_or_else(|e| e.into_inner());
        let line = lines.entry(std::mem::take(&mut self.0));
        if let Entry::Occupied(mut line) = line {
            line.get_mut().pop_front();
            if line.get().is_empty() {
                line.remove();
            }
        }
        FREED.notify_all();
    }
}

/// Only one at a time does what `name` stands for in the state folder `dir`. Within this process: only the service writes there,
/// and there is one (`state/app.lock`, held until its process has ended). A process that dies holds nothing any more.
pub fn lock(dir: &Path, name: &str) -> Result<Lock, String> {
    lock_wait(dir, name, 30)
}

/// Like `lock`, waiting up to `secs` seconds for another holder.
pub fn lock_wait(dir: &Path, name: &str, secs: u64) -> Result<Lock, String> {
    fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let what = dir.join(name);
    let mut lines = LINES.lock().unwrap_or_else(|e| e.into_inner());
    let line = lines.entry(what.clone()).or_default();
    let me = line.back().map_or(0, |last| last + 1);
    line.push_back(me);
    let (mut lines, waited) = FREED.wait_timeout_while(lines, Duration::from_secs(secs), |l| l[&what].front() != Some(&me)).unwrap_or_else(|e| e.into_inner());
    if waited.timed_out() {
        lines.entry(what).or_default().retain(|n| *n != me);
        return Err(format!("MUTHUR has been busy with {name} for {secs}s - retry"));
    }
    Ok(Lock(what))
}

/// Write via a temp file in the same folder, then rename over the target.
pub fn write_atomic(path: &Path, content: &[u8]) -> Result<(), String> {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    // several threads of one process may write the same file
    static WRITES: AtomicU64 = AtomicU64::new(0);
    let tmp = path.with_file_name(format!("{name}.{}-{}.tmp", std::process::id(), WRITES.fetch_add(1, Ordering::Relaxed)));
    // flushed to disk before the rename, so a crash never leaves the target pointing at an empty file
    let written = File::create(&tmp).and_then(|mut f| f.write_all(content).and_then(|_| f.sync_all()));
    written.map_err(|e| {
        fs::remove_file(&tmp).ok();
        format!("{}: {e}", tmp.display())
    })?;
    fs::rename(&tmp, path).map_err(|e| {
        fs::remove_file(&tmp).ok();
        format!("{}: {e}", path.display())
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    use std::sync::Arc;

    #[test]
    fn a_lock_is_held_by_one_at_a_time_and_goes_with_its_holder() {
        let d = std::env::temp_dir().join(format!("mu-lock-{}", std::process::id()));
        let first = lock(&d, "a").unwrap();
        assert!(lock_wait(&d, "a", 0).err().unwrap().contains("busy with a"));
        assert!(lock_wait(&d, "b", 0).is_ok() && lock_wait(&d.join("other"), "a", 0).is_ok(), "only the same thing waits");
        let next = std::thread::spawn({
            let d = d.clone();
            move || lock(&d, "a").map(drop)
        });
        drop(first);
        assert_eq!(next.join().unwrap(), Ok(()), "whoever waited has it at once");
        let broken = std::thread::spawn({
            let d = d.clone();
            move || {
                let _held = lock(&d, "a");
                panic!("an error in the program (expected by this test)");
            }
        });
        assert!(broken.join().is_err() && lock_wait(&d, "a", 0).is_ok(), "an error lets go too");
        assert_eq!(fs::read_dir(&d).unwrap().filter(|e| e.as_ref().unwrap().file_type().unwrap().is_file()).count(), 0, "no lock files");
        fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn whoever_waits_longest_for_a_lock_is_next() {
        let d = std::env::temp_dir().join(format!("mu-turns-{}", std::process::id()));
        let first = lock(&d, "a").unwrap();
        let order = Arc::new(Mutex::new(vec![]));
        let all: Vec<_> = (0..30)
            .map(|i| {
                let (dir, order) = (d.clone(), order.clone());
                let t = std::thread::spawn(move || {
                    let _mine = lock(&dir, "a").unwrap();
                    order.lock().unwrap().push(i);
                });
                // the next one comes when this one stands in line, behind `first` and those before it
                while LINES.lock().unwrap()[&d.join("a")].len() < i + 2 {
                    std::thread::yield_now();
                }
                t
            })
            .collect();
        drop(first);
        all.into_iter().for_each(|t| t.join().unwrap());
        assert_eq!(*order.lock().unwrap(), (0..30).collect::<Vec<_>>());
        fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn fresh_unzip_is_a_home_and_gets_projects_seeded_once() {
        let t = std::env::temp_dir().join(format!("mu-seed-{}", std::process::id()));
        let ws = t.join(WORKSPACE_DIR);
        std::fs::create_dir_all(mu_skill_dir(&ws)).unwrap();
        assert!(!is_home(&ws));
        std::fs::write(ws.join("AGENTS.md"), "rules\n").unwrap();
        assert_eq!(home_candidates(&mu_skill_dir(&ws)).into_iter().find(|d| is_home(d)), Some(ws.clone()));
        assert!(seed_projects(&ws).unwrap());
        assert_eq!(std::fs::read_to_string(ws.join("projects.yaml")).unwrap(), crate::cmd::platform::named(PROJECTS_SEED));
        std::fs::write(ws.join("projects.yaml"), "projects: []\n").unwrap();
        assert!(!seed_projects(&ws).unwrap());
        assert_eq!(std::fs::read_to_string(ws.join("projects.yaml")).unwrap(), "projects: []\n");
        std::fs::remove_dir_all(&t).ok();
    }

    /// The template is committed and built into every release: nobody's settings belong in it.
    #[test]
    fn the_projects_seed_holds_nobodys_settings() {
        let seed: Value = serde_yaml::from_str(PROJECTS_SEED).unwrap();
        let keys: Vec<&str> = seed.as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(keys, ["attention_labels", "projects"], "leave personal settings commented out");
        assert_eq!(seed["projects"], serde_json::json!([]));
        assert_eq!(seed["attention_labels"], serde_json::json!([]));
    }
}
