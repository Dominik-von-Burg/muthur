//! MUTHUR's own data: what is in memory is the truth, the files are only its saved copy. A file is read when its content is
//! first asked for (the service asks for all of them when it starts) and never again. Only the service writes it.
//!
//! A change is saved in one of two ways. `save`: on disk before it returns, for the user's answers and approvals, settings and
//! whatever keeps something from being done twice; when that fails, nothing changed and the caller hears why. `later` and
//! `append`: by one thread, soon after; a failed one is retried until it works and `failures` names it meanwhile.
//!
//! One who changes a file holds its `status::lock`, so that no change is lost between `get` and `save`.
use crate::status::write_atomic;
use std::any::Any;
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Once};
use std::time::{Duration, Instant};

type Held = Arc<dyn Any + Send + Sync>;

/// Saves that failed are tried again after this long at the latest.
const RETRY: Duration = Duration::from_secs(5);
/// The least time between two attempts to save a file that failed: closing asks for one all the time.
const PAUSE: Duration = Duration::from_millis(500);

enum Pending {
    Replace(Vec<u8>),
    Append(Vec<u8>),
}

#[derive(Default)]
struct State {
    held: Option<Held>,
    pending: Option<Pending>,
    /// Why the last attempt to save it failed.
    failed: Option<String>,
    /// Not tried again before then.
    retry_at: Option<Instant>,
    #[cfg(test)]
    attempts: u32,
}

#[derive(Default)]
struct File {
    state: Mutex<State>,
    /// Held while the file is written, never while it is only read from memory: a slow disk holds up writers only.
    writing: Mutex<()>,
}

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

static FILES: Mutex<BTreeMap<PathBuf, Arc<File>>> = Mutex::new(BTreeMap::new());
/// Counts what was handed to the saver, to wake it.
static QUEUED: Mutex<u64> = Mutex::new(0);
static WAKE: Condvar = Condvar::new();

fn file(path: &Path) -> Arc<File> {
    locked(&FILES).entry(path.to_path_buf()).or_default().clone()
}

fn all() -> Vec<(PathBuf, Arc<File>)> {
    locked(&FILES).iter().map(|(p, f)| (p.clone(), f.clone())).collect()
}

/// The content of `path`: from memory, else what `load` makes of the disk, which is then held. An error is not held.
pub fn get<T: Send + Sync + 'static>(path: &Path, load: impl FnOnce() -> Result<T, String>) -> Result<Arc<T>, String> {
    get_repaired(path, || Ok((load()?, None)))
}

/// `get`, where `load` may also say what the file should hold instead: that is saved soon, and no change can come between.
pub fn get_repaired<T: Send + Sync + 'static>(path: &Path, load: impl FnOnce() -> Result<(T, Option<Vec<u8>>), String>) -> Result<Arc<T>, String> {
    let file = file(path);
    let mut state = locked(&file.state);
    if let Some(v) = state.held.clone().and_then(|v| v.downcast().ok()) {
        return Ok(v);
    }
    let (v, repaired) = load()?;
    let v = Arc::new(v);
    state.held = Some(v.clone());
    if let Some(bytes) = repaired {
        state.pending = Some(Pending::Replace(bytes));
        drop(state);
        wake();
    }
    Ok(v)
}

/// Is the content of `path` in memory?
pub fn holds(path: &Path) -> bool {
    locked(&file(path).state).held.is_some()
}

/// The text of `path` as `parse` reads it. None: there is no such file, which is not the same as an empty one.
pub fn read<T: Send + Sync + 'static>(path: &Path, parse: impl FnOnce(Option<&str>) -> Result<T, String>) -> Result<Arc<T>, String> {
    get(path, || match std::fs::read_to_string(path) {
        Ok(t) => parse(Some(&t)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => parse(None),
        Err(e) => Err(format!("{}: {e}", path.display())),
    })
}

fn put(path: &Path, pending: Pending) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    // tests make the disk slow with this
    if let Some(ms) = std::env::var("MU_SAVE_DELAY_MS").ok().and_then(|s| s.parse().ok()) {
        std::thread::sleep(Duration::from_millis(ms));
    }
    match pending {
        Pending::Replace(bytes) => write_atomic(path, &bytes),
        Pending::Append(bytes) => append_now(path, &bytes),
    }
}

/// Add `bytes` (whole lines) to the end of `path` and have them on disk. A line a crash left unfinished stays on its own.
pub fn append_now(path: &Path, bytes: &[u8]) -> Result<(), String> {
    append_then(path, bytes, std::fs::File::sync_data)
}

fn append_then(path: &Path, bytes: &[u8], sync: impl FnOnce(&std::fs::File) -> std::io::Result<()>) -> Result<(), String> {
    use std::io::{Read, Seek, SeekFrom};
    let failed = |e: std::io::Error| format!("{}: {e}", path.display());
    let mut f = std::fs::OpenOptions::new().create(true).read(true).append(true).open(path).map_err(failed)?;
    let mut last = [b'\n'];
    let before = f.metadata().map_err(failed)?.len();
    if before > 0 {
        f.seek(SeekFrom::End(-1)).and_then(|_| f.read_exact(&mut last)).map_err(failed)?;
    }
    let torn: &[u8] = if last[0] == b'\n' { b"" } else { b"\n" };
    f.write_all(&[torn, bytes].concat()).and_then(|_| sync(&f)).map_err(|e| {
        // what the caller is told has failed must not count at the next start; a handle that appends cannot cut
        let _ = std::fs::OpenOptions::new().write(true).open(path).and_then(|f| f.set_len(before));
        failed(e)
    })
}

/// Write `bytes` now; then `value` is the content. It failed: nothing changed.
pub fn save<T: Send + Sync + 'static>(path: &Path, value: T, bytes: &[u8]) -> Result<(), String> {
    let file = file(path);
    let _writing = locked(&file.writing);
    put(path, Pending::Replace(bytes.to_vec()))?;
    let mut state = locked(&file.state);
    state.held = Some(Arc::new(value));
    (state.pending, state.failed) = (None, None);
    drop(state);
    crate::observe::wrote(path);
    Ok(())
}

/// `value` is the content from now on; nothing is written for it here.
pub fn hold<T: Send + Sync + 'static>(path: &Path, value: T) {
    locked(&file(path).state).held = Some(Arc::new(value));
    crate::observe::wrote(path);
}

/// `value` is the content from now on; `bytes` are written soon.
pub fn later<T: Send + Sync + 'static>(path: &Path, value: T, bytes: Vec<u8>) {
    let file = file(path);
    let mut state = locked(&file.state);
    state.held = Some(Arc::new(value));
    state.pending = Some(Pending::Replace(bytes));
    drop(state);
    wake();
    crate::observe::wrote(path);
}

/// Add a line to a history or log, soon. What `path` holds in memory is not changed.
pub fn append(path: &Path, line: &str) {
    let file = file(path);
    let mut state = locked(&file.state);
    match &mut state.pending {
        Some(Pending::Append(b) | Pending::Replace(b)) => b.extend(format!("{line}\n").bytes()),
        None => state.pending = Some(Pending::Append(format!("{line}\n").into_bytes())),
    }
    drop(state);
    wake();
}

fn wake() {
    static SAVER: Once = Once::new();
    SAVER.call_once(|| drop(std::thread::spawn(saver)));
    *locked(&QUEUED) += 1;
    WAKE.notify_all();
}

/// Write what is pending of one file.
fn write_pending(path: &Path, file: &File) {
    let _writing = locked(&file.writing);
    let mine = {
        let mut state = locked(&file.state);
        if state.failed.is_some() && state.retry_at.is_some_and(|t| Instant::now() < t) {
            return;
        }
        state.pending.take()
    };
    let Some(mine) = mine else { return };
    let (bytes, appends) = match &mine {
        Pending::Replace(b) => (b.clone(), false),
        Pending::Append(b) => (b.clone(), true),
    };
    let done = put(path, mine);
    let mut state = locked(&file.state);
    match done {
        Ok(()) => {
            if state.failed.take().is_some() {
                drop(state);
                crate::observe::changed();
            }
        }
        Err(e) => {
            // kept for the next attempt, in front of what came meanwhile
            state.pending = Some(match (state.pending.take(), appends) {
                (Some(Pending::Replace(newer)), _) => Pending::Replace(newer),
                (Some(Pending::Append(newer)), true) => Pending::Append([bytes, newer].concat()),
                (Some(Pending::Append(newer)), false) => Pending::Replace([bytes, newer].concat()),
                (None, true) => Pending::Append(bytes),
                (None, false) => Pending::Replace(bytes),
            });
            state.retry_at = Some(Instant::now() + PAUSE);
            #[cfg(test)]
            {
                state.attempts += 1;
            }
            let new = state.failed.as_ref() != Some(&e);
            state.failed = Some(e.clone());
            drop(state);
            if new {
                if let Some(home) = path.ancestors().find(|a| a.file_name().is_some_and(|n| n == "state")).and_then(Path::parent) {
                    crate::hook::log(home, &format!("not saved, trying again: {e}"));
                }
                crate::observe::changed();
            }
        }
    }
}

fn saver() {
    let mut seen = 0;
    loop {
        let mut failed = false;
        for (path, file) in all() {
            write_pending(&path, &file);
            failed |= locked(&file.state).failed.is_some();
        }
        let queued = locked(&QUEUED);
        let queued = WAKE.wait_timeout_while(queued, if failed { RETRY } else { Duration::from_secs(3600) }, |n| *n == seen).unwrap_or_else(|e| e.into_inner()).0;
        seen = *queued;
    }
}

/// Save everything that waits, at most `patience` long. False: something is not on disk.
pub fn flush(patience: Duration) -> bool {
    let until = Instant::now() + patience;
    loop {
        // `writing` too: the saver may have taken something that it has not written yet
        let waiting = all().into_iter().filter(|(_, f)| matches!(f.writing.try_lock(), Err(std::sync::TryLockError::WouldBlock)) || locked(&f.state).pending.is_some()).count();
        if waiting == 0 {
            return true;
        }
        if Instant::now() >= until {
            return false;
        }
        wake();
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The changes under `home` that are not on disk yet because saving failed, one sentence each.
pub fn failures(home: &Path) -> Vec<String> {
    let state = crate::status::state_dir(home);
    all()
        .into_iter()
        .filter(|(p, _)| p.starts_with(home) || p.starts_with(&state))
        .filter_map(|(_, f)| locked(&f.state).failed.clone())
        .map(|e| format!("MUTHUR could not save a change and tries again: {e}"))
        .collect()
}

/// Read the files under `dir` again when they are next asked for, as after a restart: for tests that change them.
pub fn forget(dir: &Path) {
    flush(Duration::from_secs(10));
    locked(&FILES).retain(|p, _| !p.starts_with(dir));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mu-store-{tag}-{}", std::process::id()));
        std::fs::remove_dir_all(&d).ok();
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn text(path: &Path) -> Arc<String> {
        read(path, |t| Ok(t.unwrap_or_default().to_string())).unwrap()
    }

    #[test]
    fn a_file_is_read_once_and_saved_as_it_is_changed() {
        let d = dir("once");
        let p = d.join("a");
        std::fs::write(&p, "one").unwrap();
        assert_eq!(*text(&p), "one");
        std::fs::write(&p, "changed outside").unwrap();
        assert_eq!(*text(&p), "one", "memory is the truth");
        save(&p, "two".to_string(), b"two").unwrap();
        assert_eq!((text(&p).as_str(), std::fs::read_to_string(&p).unwrap().as_str()), ("two", "two"));
        later(&p, "three".to_string(), b"three".to_vec());
        assert_eq!(*text(&p), "three", "at once, before it is on disk");
        append(&d.join("log"), "x");
        append(&d.join("log"), "y");
        assert!(flush(Duration::from_secs(10)));
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "three");
        assert_eq!(std::fs::read_to_string(d.join("log")).unwrap(), "x\ny\n");
        forget(&d);
        std::fs::write(&p, "after a restart").unwrap();
        assert_eq!(*text(&p), "after a restart");
        forget(&d);
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn a_failed_save_changes_nothing_or_is_retried_and_named() {
        let d = dir("failed");
        let p = d.join("state").join("a");
        std::fs::create_dir_all(&p).unwrap(); // a folder: no file can replace it
        hold(&p, "old".to_string());
        assert!(save(&p, "new".to_string(), b"new").is_err());
        assert_eq!(*text(&p), "old", "not saved, so not changed");
        assert!(failures(&d).is_empty(), "the caller was told");
        later(&p, "new".to_string(), b"new".to_vec());
        assert_eq!(*text(&p), "new");
        assert!(!flush(Duration::from_millis(100)));
        assert!(failures(&d)[0].contains("could not save"), "{:?}", failures(&d));
        std::fs::remove_dir(&p).unwrap();
        assert!(flush(Duration::from_secs(10)), "tried again");
        assert!(failures(&d).is_empty());
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "new");
        forget(&d);
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn a_torn_line_stays_on_its_own() {
        let d = dir("torn");
        let p = d.join("log");
        std::fs::write(&p, "a\n{half").unwrap();
        append_now(&p, b"b\n").unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "a\n{half\nb\n");
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn an_empty_file_is_not_a_missing_one() {
        let d = dir("empty");
        let kind = |p: &Path| read(p, |t| Ok(t.map(String::from))).unwrap();
        std::fs::write(d.join("a"), "").unwrap();
        assert_eq!((kind(&d.join("a")).as_deref(), kind(&d.join("b")).as_deref()), (Some(""), None));
        forget(&d);
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn what_failed_to_be_appended_is_taken_back() {
        let d = dir("undone");
        let p = d.join("log");
        std::fs::write(&p, "a\n").unwrap();
        assert!(append_then(&p, b"b\n", |_| Err(std::io::Error::other("the disk says no"))).is_err());
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "a\n");
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn a_save_that_fails_is_not_tried_all_the_time() {
        let d = dir("pause");
        let p = d.join("a");
        std::fs::create_dir_all(&p).unwrap();
        later(&p, (), b"new".to_vec());
        assert!(!flush(Duration::from_millis(1200)));
        let attempts = locked(&file(&p).state).attempts;
        assert!((1..=4).contains(&attempts), "{attempts}");
        std::fs::remove_dir(&p).unwrap();
        assert!(flush(Duration::from_secs(10)));
        forget(&d);
        std::fs::remove_dir_all(&d).ok();
    }
}
