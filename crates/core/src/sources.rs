//! Which task systems a project has. Nobody sets it: each one says itself (`TaskSystem::find`), and MUTHUR keeps the last
//! answers in `state/task-sources.json`. A server is asked seldom, and a failed question less and less often; what could not
//! be told is never taken for no.
//!
//! `look` only reads what is kept, so no command and no window waits for a server. Only `refresh`, which the background
//! reading calls, asks git and servers, on a thread of its own; only what the user asked to be fresh waits for it.
use crate::task_system::{Found, Here, Note, TaskSystem};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

type System = &'static (dyn TaskSystem + Sync);

/// How long one who asked for fresh answers waits for a server.
const PATIENCE: Duration = Duration::from_secs(130);
/// The first wait after a failed question, doubled with each further one, up to `LONGEST_SECS`; an answer holds that long.
const RETRY_SECS: i64 = 60;
const LONGEST_SECS: i64 = 3600;
/// The entry with the repository of the folder's origin, next to those of the systems.
const ORIGIN: &str = "origin";

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Answer {
    /// What was asked about: another folder or repository starts anew.
    about: String,
    /// The last answer: it was there.
    there: bool,
    /// Where it was last found.
    place: Option<String>,
    /// ms
    tried: i64,
    /// Why the last question failed, and how many in a row did.
    error: Option<String>,
    fails: u32,
}

/// By project, then task system.
type State = BTreeMap<String, BTreeMap<String, Answer>>;

/// What a project has.
#[derive(Default)]
pub struct Sources {
    /// The systems with their `ws`, in the order of the adapters.
    pub there: Vec<(System, String)>,
    /// See `TaskDb::notes` and `TaskDb::lost`.
    pub notes: Vec<Note>,
    pub lost: Vec<String>,
    /// See `TaskDb::refused`.
    pub refused: Option<String>,
}

static RECHECK: AtomicI64 = AtomicI64::new(0);

fn now_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

/// The user asks for fresh answers: everything that was asked before now is asked again.
pub fn recheck() {
    RECHECK.store(now_ms(), Ordering::Relaxed);
}

/// When the user last asked for that, in ms.
pub fn rechecked_ms() -> i64 {
    RECHECK.load(Ordering::Relaxed)
}

fn retry_secs() -> i64 {
    std::env::var("MU_ISSUES_SECS").ok().and_then(|s| s.parse().ok()).unwrap_or(RETRY_SECS)
}

/// How long to wait after `fails` failures in a row, `first` after one.
pub fn backoff_secs(first: i64, fails: u32) -> i64 {
    first.saturating_mul(1 << fails.saturating_sub(1).min(20)).min(LONGEST_SECS)
}

fn file() -> PathBuf {
    crate::status::state_dir(&crate::status::find_home()).join("task-sources.json")
}

fn state() -> State {
    crate::store::read(&file(), |t| Ok(t.and_then(|t| serde_json::from_str(t).ok()).unwrap_or_default())).map(|s| State::clone(&s)).unwrap_or_default()
}

/// How often each project was forgotten. Whoever asks takes the number before reading what is kept (`forgotten`).
static FORGOTTEN: Mutex<BTreeMap<String, u64>> = Mutex::new(BTreeMap::new());

fn forgotten(project: &str) -> u64 {
    FORGOTTEN.lock().unwrap_or_else(|e| e.into_inner()).get(project).copied().unwrap_or_default()
}

/// Keep `answer`, unless the project was forgotten since `asked`: it was about what was kept before.
fn keep(project: &str, system: &str, answer: Answer, asked: u64) {
    let dir = crate::status::state_dir(&crate::status::find_home());
    let Ok(_lock) = crate::status::lock(&dir, "task-sources") else { return };
    if forgotten(project) != asked {
        return;
    }
    let mut s = state();
    s.entry(project.into()).or_default().insert(system.into(), answer);
    if let Ok(text) = serde_json::to_string_pretty(&s) {
        crate::store::later(&file(), s, text.into_bytes());
    }
}

/// Drop what is kept of project `id`: the next reading looks again, and nothing counts as lost.
pub fn forget(id: &str) -> Result<(), String> {
    let dir = crate::status::state_dir(&crate::status::find_home());
    let _lock = crate::status::lock(&dir, "task-sources")?;
    *FORGOTTEN.lock().unwrap_or_else(|e| e.into_inner()).entry(id.into()).or_default() += 1;
    let mut s = state();
    if s.remove(id).is_none() {
        return Ok(());
    }
    let text = serde_json::to_string_pretty(&s).map_err(|e| e.to_string())?;
    crate::store::save(&file(), s, text.as_bytes())
}

/// The host and repository of project `p`: by its `pr` setting, else the origin of its folder as last seen.
fn repo_of(p: &Value, known: Option<&BTreeMap<String, Answer>>) -> Option<(String, String)> {
    if let Some(r) = crate::pr::project_repo(p) {
        return Some((r.host.id().to_string(), r.repo));
    }
    let origin = known?.get(ORIGIN).filter(|a| Some(a.about.as_str()) == p["workspace"].as_str())?;
    origin.place.as_deref()?.split_once(' ').map(|(h, r)| (h.to_string(), r.to_string()))
}

/// Does the origin of `p`'s folder say which repository it has? Not when `pr` already does.
fn by_origin(p: &Value) -> Option<(&str, &str)> {
    let (id, ws) = (p["id"].as_str()?, p["workspace"].as_str()?);
    (crate::pr::project_repo(p).is_none() && std::path::Path::new(ws).join(".git").exists()).then_some((id, ws))
}

/// The URL of the origin of `ws`; None: git says there is no such remote. Err: git could not answer.
fn origin_url(ws: &str) -> Result<Option<String>, String> {
    let git = |args: &[&str]| crate::run_raw("git", &[&["-C", ws, "remote"], args].concat());
    if !git(&[])?.lines().any(|l| l.trim() == "origin") {
        return Ok(None);
    }
    git(&["get-url", "origin"]).map(Some)
}

/// Ask git for the origin of `p`, as seldom as a server. What was known stays while git cannot answer.
fn see_origin(p: &Value) {
    let Some((id, ws)) = by_origin(p) else { return };
    let since = forgotten(id);
    let mut a = state().get(id).and_then(|a| a.get(ORIGIN)).filter(|a| a.about == ws).cloned().unwrap_or(Answer { about: ws.into(), ..Default::default() });
    if a.tried > 0 && !due(&a) {
        return;
    }
    a.tried = now_ms();
    match origin_url(ws) {
        Ok(url) => {
            a.place = url.and_then(|u| crate::adapters::hosts().iter().find_map(|h| h.repo_of_remote(&u).map(|r| format!("{} {r}", h.id()))));
            (a.there, a.error, a.fails) = (a.place.is_some(), None, 0);
        }
        Err(e) => a = answered(a, Found::Unknown(e)),
    }
    keep(id, ORIGIN, a, since);
}

/// The project before `p` in projects.yaml with the same repository: its tasks on a server show there only.
fn shown_in<'a>(cfg: &'a Value, p: &Value, repo: &(String, String), all: &State) -> Option<&'a str> {
    let same = |r: (String, String)| r.0 == repo.0 && r.1.eq_ignore_ascii_case(&repo.1);
    cfg["projects"].as_array()?.iter().take_while(|x| x["id"] != p["id"]).find(|x| repo_of(x, x["id"].as_str().and_then(|id| all.get(id))).is_some_and(same))?["id"].as_str()
}

/// The questions under way, so that a server that hangs gets no second one.
static ASKING: Mutex<BTreeSet<(String, String)>> = Mutex::new(BTreeSet::new());

/// Takes its question out of `ASKING` when it ends, however it ends.
struct UnderWay((String, String));

impl Drop for UnderWay {
    fn drop(&mut self) {
        asking().remove(&self.0);
    }
}

fn asking() -> std::sync::MutexGuard<'static, BTreeSet<(String, String)>> {
    ASKING.lock().unwrap_or_else(|e| e.into_inner())
}

/// Ask the servers about project `p` of `cfg` what is old, and for their tasks. Only the background reading calls this: it
/// does not wait, except for what the user asked to be fresh.
pub fn refresh(cfg: &Value, p: &Value) {
    // this crate's unit tests run the real adapters, and no test reaches a real server
    if cfg!(test) {
        return;
    }
    see_origin(p);
    let since = forgotten(p["id"].as_str().unwrap_or(""));
    let all = state();
    let (Some(id), Some(ws)) = (p["id"].as_str(), p["workspace"].as_str()) else { return };
    let Some(repo) = repo_of(p, all.get(id)) else { return };
    if shown_in(cfg, p, &repo, &all).is_some() {
        return;
    }
    let mut waited = vec![];
    for &system in crate::adapters::task_systems() {
        if !system.remote() || !crate::provider::enabled(system, cfg) {
            continue;
        }
        let about = repo.1.to_lowercase();
        let before = all.get(id).and_then(|a| a.get(system.id())).filter(|a| a.about == about).cloned().unwrap_or(Answer { about, ..Default::default() });
        let key = (id.to_string(), system.id().to_string());
        if rechecked_ms() > 0 && before.tried <= rechecked_ms() {
            waited.push(key.clone());
        }
        if !asking().insert(key.clone()) {
            continue;
        }
        let (here, ws) = (Here { ws: ws.into(), repo: Some(repo.clone()) }, ws.to_string());
        std::thread::spawn(move || {
            // also when the question panics: else the project is not asked again, and each --fresh waits its full time
            let under_way = UnderWay(key);
            let key = &under_way.0;
            let mut a = before;
            let mut asked = false;
            if due(&a) {
                a.tried = now_ms();
                a = answered(a, system.find(&here));
                keep(&key.0, &key.1, a.clone(), since);
                asked = true;
            }
            let place = a.place.clone().filter(|_| a.there);
            if let Some(place) = &place {
                asked |= system.refresh(place);
            }
            drop(under_way);
            if asked {
                crate::observe::tasks_changed(&ws);
                crate::observe::tasks_changed(place.as_deref().unwrap_or(&ws));
            }
        });
    }
    let until = Instant::now() + PATIENCE;
    while waited.iter().any(|k| asking().contains(k)) && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// `before` with what was answered now. A question that failed keeps what was known.
fn answered(mut before: Answer, now: Found) -> Answer {
    match now {
        Found::Yes(place) => (before.there, before.place, before.error, before.fails) = (true, Some(place), None, 0),
        Found::No => (before.there, before.error, before.fails) = (false, None, 0),
        Found::Unknown(e) => (before.error, before.fails) = (Some(e), before.fails + 1),
    }
    before
}

fn due(a: &Answer) -> bool {
    let retry = retry_secs();
    let wait = match &a.error {
        Some(_) => backoff_secs(retry, a.fails.max(1)),
        None => retry.saturating_mul(LONGEST_SECS / RETRY_SECS),
    };
    a.tried <= rechecked_ms() || !(0..wait.saturating_mul(1000)).contains(&(now_ms() - a.tried))
}

/// What project `p` of `cfg` has, by what is kept and what its folder shows. Asks no server.
pub fn look(cfg: &Value, p: &Value) -> Sources {
    let (id, ws) = (p["id"].as_str().unwrap_or(""), p["workspace"].as_str().unwrap_or(""));
    let mut out = Sources::default();
    let since = forgotten(id);
    let all = state();
    let mut known = all.get(id).cloned().unwrap_or_default();
    let repo = repo_of(p, Some(&known));
    // without it nothing on a server can be looked for, so it is not "nothing there"
    if repo.is_none() && by_origin(p).is_some() {
        match known.get(ORIGIN).filter(|a| a.about == ws) {
            None => out.notes.push(Note::of("its git repository is not read yet".into())),
            Some(a) => out.notes.extend(a.error.as_ref().map(|e| Note { line: "its git repository could not be read".into(), why: Some(e.clone()) })),
        }
    }
    let here = Here { ws: ws.into(), repo: repo.clone() };
    // a database that cannot be told of is not missing
    let mut unsure = vec![];
    for &system in crate::adapters::task_systems() {
        let name = system.name();
        let about = if system.remote() { repo.as_ref().map(|r| r.1.to_lowercase()) } else { Some(ws.to_string()) };
        let Some(about) = about else { continue };
        let before = known.remove(system.id()).filter(|a| a.about == about).unwrap_or(Answer { about, ..Default::default() });
        if !crate::provider::enabled(system, cfg) {
            if before.there {
                out.notes.push(Note::of(format!("{name} is switched off: its tasks are not shown")));
            }
            continue;
        }
        if let Some((r, first)) = repo.as_ref().filter(|_| system.remote()).and_then(|r| Some((r, shown_in(cfg, p, r, &all)?))) {
            if before.there || all.get(first).and_then(|p| p.get(system.id())).is_some_and(|a| a.there) {
                out.notes.push(Note::of(format!("the tasks of {name} in {} are shown in project {first}", r.1)));
            }
            continue;
        }
        let was = before.there;
        let now = if system.remote() {
            before
        } else if !ws.is_empty() && !std::path::Path::new(ws).is_dir() {
            answered(before, Found::Unknown(format!("the folder {ws} does not exist")))
        } else {
            let a = answered(before, system.find(&here));
            if a.there != was {
                keep(id, system.id(), a.clone(), since);
            }
            a
        };
        let place = now.place.clone().unwrap_or_else(|| ws.to_string());
        if let Some(e) = now.error.as_ref().filter(|_| !system.remote()) {
            unsure.push(format!("MUTHUR cannot tell whether this project has {name}: {e}"));
        }
        match &now.error {
            // a local system that cannot be told is read, and reading says what is wrong
            Some(_) if !system.remote() => out.there.push((system, place)),
            _ if now.there => out.there.push((system, place)),
            Some(e) => out.notes.push(Note { line: format!("{name} could not be checked"), why: Some(e.clone()) }),
            None if system.remote() && now.tried == 0 => out.notes.push(Note::of(format!("{name} is not checked yet"))),
            // it was there: gone for a database, and for a server only when MUTHUR keeps something of it
            None if now.place.is_some() && (!system.publishes() || system.existing(&place).is_ok_and(|x| x.is_some())) => out.lost.push(format!(
                "{name} was set up for this project ({place}) and is gone, so its tasks are missing - set it up again; if that was on purpose: {} project recheck {id}",
                mu_protocol::platform::named("mu.exe")
            )),
            None => {}
        }
    }
    if out.there.is_empty() && out.notes.is_empty() && out.lost.is_empty() {
        let names: Vec<&str> = crate::adapters::task_systems().iter().map(|t| t.name()).collect();
        out.notes.push(Note::of(format!("no task list ({})", names.join(" or "))));
    }
    out.refused = refusal(cfg, id, &out, unsure);
    out
}

/// Why MUTHUR creates no task of its own in project `id`, which has `found`.
fn refusal(cfg: &Value, id: &str, found: &Sources, unsure: Vec<String>) -> Option<String> {
    if !found.lost.is_empty() {
        return Some(found.lost.join("; "));
    }
    if !unsure.is_empty() {
        return Some(unsure.join("; "));
    }
    if found.there.iter().any(|(s, _)| s.takes_new_tasks()) {
        return None;
    }
    let system = crate::adapters::default_task_system();
    let name = system.name();
    if !crate::provider::enabled(system, cfg) {
        return Some(format!("{name} is switched off (mu provider enable {})", system.id()));
    }
    let writes = system.setup_writes(&crate::task_system::Setup { prefix: id, import: true, stealth: false });
    Some(format!("{name} is not set up in this project. When the user wants it: {} project setup-tasks {id} ({writes})", mu_protocol::platform::named("mu.exe")))
}

/// The systems that were found in some project, and always the default one. Asks nobody.
pub fn in_use() -> Vec<System> {
    let s = state();
    let found = |id: &str| s.values().any(|p| p.get(id).is_some_and(|a| a.there));
    let default = crate::adapters::default_task_system().id();
    crate::adapters::task_systems().iter().copied().filter(|t| t.id() == default || found(t.id())).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_question_waits_longer_each_time_and_keeps_what_was_known() {
        assert_eq!([1, 2, 3, 7, 40].map(|n| backoff_secs(60, n)), [60, 120, 240, 3600, 3600]);
        let there = answered(Answer::default(), Found::Yes("o/r".into()));
        let failed = answered(answered(there, Found::Unknown("no".into())), Found::Unknown("no".into()));
        assert!(failed.there && failed.fails == 2 && failed.place.as_deref() == Some("o/r"));
        let none = answered(failed, Found::No);
        assert!(!none.there && none.error.is_none() && none.fails == 0);
    }

    #[test]
    fn an_answer_from_before_a_project_was_forgotten_is_not_kept() {
        let id = "forgotten-while-asked";
        let asked = forgotten(id);
        keep(id, "a", Answer::default(), asked);
        assert!(state().contains_key(id));
        forget(id).unwrap();
        keep(id, "a", Answer::default(), asked);
        assert!(!state().contains_key(id));
        keep(id, "a", Answer::default(), forgotten(id));
        assert!(state().contains_key(id));
        forget(id).unwrap();
    }
}
