//! What the service sees, for the window and for whoever asks: it holds the last readings of the programs outside and puts
//! the view together from them and MUTHUR's own state, again whenever something changed.
//!
//! MUTHUR writes its own state in this process only, so each write says so (`wrote`, `tasks_changed`): the view follows
//! within milliseconds and reads no program. The programs outside cannot say anything. They are asked in turn, each source on
//! its own thread, so one that is slow or hangs holds up neither the others nor the view.
//!
//! There is only ever one view, the latest. Whoever shows it is woken and takes that one; it never adds up changes, so a missed
//! or merged event does no harm, and nothing piles up while a window is slow or minimized.
use crate::agents::{self, Agents};
use crate::deliverable::Deliverable;
use crate::desktop::Permission;
use crate::snapshot::Snapshot;
use crate::status::{self, Ctx, Listed, Old, Read, Readings};
use crate::task_system::TaskDb;
use crate::{coordinator, hook, ledger, limits, sessions, starts, usage};
use jiff::Timestamp;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// How long after a reading the next one of the same source begins, when nothing said that it changed.
const TASKS_EVERY: Duration = Duration::from_secs(20);
const SESSIONS_EVERY: Duration = Duration::from_secs(5);
/// A reading that has run this long may hang: what starts and ends by itself no longer waits for it.
const HANGS: Duration = Duration::from_secs(10);
/// The last answer of a source that does not answer now is named as old from this age on.
const OLD: Duration = Duration::from_secs(60);
/// How many projects' tasks are read at the same time. All at once, the programs slow each other down on a slow computer until
/// several look hung. One that does hang (`HANGS`) no longer counts, so it holds up no other.
const AT_ONCE: usize = 3;
/// How long a command waits for a reading before it answers with the last one, named as old.
const PATIENCE: Duration = Duration::from_secs(130);

pub type TaskKey = (String, String);

/// A deliverable, and whether its file is there.
#[derive(Clone, Debug)]
pub struct DItem {
    pub d: Deliverable,
    pub exists: bool,
    /// The original is gone and the copy MUTHUR kept is used.
    pub copied: bool,
}

/// What the workers do, and what there is to open.
#[derive(Clone, Default)]
pub struct Activity {
    pub deliverables: HashMap<TaskKey, Vec<DItem>>,
    /// Workers that wait at a prompt, and for what.
    pub waiting: HashMap<TaskKey, String>,
    /// Commands of workers that need the user's permission.
    pub permissions: Vec<Permission>,
    /// `agents::worker_states`; None until the sessions were listed once.
    pub workers: Option<HashMap<TaskKey, String>>,
    /// project id -> workspace folder
    pub workspaces: HashMap<String, PathBuf>,
    /// project id -> where its tasks are
    pub tasks: HashMap<String, TaskDb>,
    /// The provider that runs the worker of a task.
    pub agents: HashMap<TaskKey, &'static str>,
}

impl Activity {
    /// The provider that holds the task `id` of `project`.
    pub fn task_provider(&self, project: &str, id: &str) -> Option<&'static str> {
        self.tasks.get(project).map(|db| db.on(id).system.id())
    }
}

/// Everything at one moment.
pub struct View {
    pub snapshot: Arc<Snapshot>,
    pub activity: Arc<Activity>,
    /// Completed answers for work not yet accepted; presentation only, never active instructions.
    pub retained_answers: Result<Vec<ledger::Request>, String>,
    /// MUTHUR's own state is at least as new as this.
    pub at: Instant,
    /// When the shown reading of each project's tasks began.
    pub read: HashMap<String, Instant>,
}

impl View {
    /// The tasks of `project` are at least as new as `at`.
    pub fn read_since(&self, project: &str, at: Instant) -> bool {
        self.read.get(project).is_some_and(|t| *t >= at)
    }
}

/// What the terminal of MUTHUR's session needs to know.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MuState {
    /// The session all this is about.
    pub session_id: String,
    /// starting | busy | idle | waiting | ended; empty: not registered.
    pub state: String,
    pub waiting_for: String,
    /// The answers it was not told about: (request id, when it was recorded).
    pub pending: Vec<(String, String)>,
    pub ctx_tokens: Option<u64>,
    pub ctx_limit: Option<u64>,
    pub signal: coordinator::Signal,
    /// The plan limits last reported.
    pub limits: Vec<limits::Window>,
}

fn mu_now(home: &Path, session_id: &str) -> MuState {
    let session = sessions::find(home, session_id).ok().flatten();
    let flags = ledger::mu_state(home);
    MuState {
        session_id: session_id.into(),
        state: session.as_ref().map(|s| s.state.clone()).unwrap_or_default(),
        waiting_for: session.map(|s| s.waiting_for).unwrap_or_default(),
        pending: ledger::pending_for_mu(home).unwrap_or_default().into_iter().map(|r| (r.id, r.recorded_at)).collect(),
        ctx_tokens: flags["context_tokens"].as_u64(),
        ctx_limit: flags["context_limit"].as_u64(),
        signal: coordinator::signal(home, session_id),
        limits: limits::load(home, Timestamp::now().as_second()).map(|(w, _)| w).unwrap_or_default(),
    }
}

/// One source outside: when it was last asked and when it is asked again.
#[derive(Default)]
struct Source {
    /// The running reading began then.
    running: Option<Instant>,
    /// When the last one began and ended.
    last: Option<(Instant, Instant)>,
    /// Asked for then: a reading that began earlier does not do.
    wanted: Option<Instant>,
    /// Something is known to have changed then.
    changed: Option<Instant>,
    /// The commands of MUTHUR's session that may change it and still run, so any reading may be too early. Each ends with its
    /// own `ran`; one that was refused or stopped has none and ends with the turn.
    open: Vec<String>,
    /// Since when the last answer is old; None: it is not.
    behind: Option<Timestamp>,
    /// Why the last reading failed, while the window keeps showing an earlier one.
    failed: Option<String>,
}

impl Source {
    /// The last reading has everything up to `at`.
    fn has(&self, at: Instant) -> bool {
        self.last.is_some_and(|(began, _)| began > at)
    }

    /// When the next reading begins; None: one is running. One that was never read is due `now`.
    fn due(&self, now: Instant, every: Duration) -> Option<Instant> {
        let next = self.last.map_or(now, |(_, ended)| ended + every);
        self.running.is_none().then(|| self.wanted.filter(|w| !self.has(*w)).map_or(next, |w| w.min(next)))
    }

    fn want(&mut self, at: Instant) {
        self.wanted = self.wanted.max(Some(at));
    }

    fn change(&mut self) {
        self.changed = Some(Instant::now());
        self.want(Instant::now());
    }

    /// This command is over. Another one, also one with the same words, goes on.
    fn ran(&mut self, command: &str) {
        if let Some(i) = self.open.iter().position(|c| c == command) {
            self.open.swap_remove(i);
        }
        self.change();
    }

    /// The last answer has to have everything up to then; None: any will do.
    fn needs(&self, asked: Instant, fresh: bool) -> Option<Instant> {
        if fresh || !self.open.is_empty() {
            Some(asked)
        } else {
            self.changed
        }
    }

    fn begin(&mut self) {
        self.running = Some(Instant::now());
    }

    fn hangs(&self, after: Duration) -> bool {
        self.running.is_some_and(|b| b.elapsed() >= after)
    }

    /// When the last answer becomes old, while the source does not answer.
    fn old_at(&self, after: Duration) -> Option<Instant> {
        self.running.and(self.last).map(|(began, _)| began + after)
    }

    fn old(&self, after: Duration) -> bool {
        self.old_at(after).is_some_and(|t| t <= Instant::now())
    }

    /// The reading that just ended gave no answer, only why: the earlier one is kept.
    fn fail(&mut self, why: String) {
        self.behind.get_or_insert_with(Timestamp::now);
        self.failed = Some(why);
    }

    fn answered(&mut self) {
        (self.behind, self.failed) = (None, None);
    }

    /// Since when the last answer is old, and why; None: it is not.
    fn stale(&mut self, after: Duration) -> Option<Old> {
        if self.failed.is_none() && !self.old(after) {
            return None;
        }
        Some(Old { since: *self.behind.get_or_insert_with(Timestamp::now), why: self.failed.clone() })
    }

    fn end(&mut self) -> Instant {
        let now = Instant::now();
        let began = self.running.take().unwrap_or(now);
        self.last = Some((began, now));
        began
    }
}

enum News {
    Tasks(String, Read),
    Sessions(Listed),
}

#[derive(Default)]
struct State {
    /// MUTHUR's own state changed.
    changed: bool,
    mu_changed: bool,
    projects: HashMap<String, Source>,
    sessions: Source,
    /// Task systems whose tasks changed, by their `ws`: which project that is is looked up later.
    written: HashSet<String>,
    news: Vec<News>,
    /// The last answers, all in the view that `tried` tells of.
    held: Readings,
    /// The last reading of each project's tasks that worked: the window goes on showing it while later ones fail.
    kept: HashMap<String, Arc<Read>>,
    /// Whose answer the view shows as old (`old_ones`).
    shown_old: HashMap<String, Old>,
    view: Option<Arc<View>>,
    /// Why the last view could not be put together.
    error: Option<String>,
    /// When the last attempt began.
    tried: Option<Instant>,
    /// Counts the views and errors.
    version: u64,
    /// Tasks were read, and nobody has looked yet at what may start or end by itself.
    owed: bool,
    mu_session: String,
    mu: MuState,
    over: bool,
    /// Something was told since the last look at what there is to do.
    told: bool,
}

type Wake = Box<dyn Fn() + Send + Sync>;

struct Shared {
    home: PathBuf,
    state: Mutex<State>,
    /// Something to do, or a new view.
    turn: Condvar,
    /// Called after every new view. It must return at once.
    woken: Mutex<Vec<Arc<Wake>>>,
    every: (Duration, Duration),
    hangs: Duration,
    old: Duration,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn tell(&self, f: impl FnOnce(&mut State)) {
        let mut s = self.state();
        f(&mut s);
        s.told = true;
        drop(s);
        self.turn.notify_all();
    }

    fn wake(&self) {
        self.turn.notify_all();
        let all: Vec<_> = self.woken.lock().unwrap_or_else(|e| e.into_inner()).clone();
        all.iter().for_each(|w| w());
    }
}

/// The observer of this process's service: what `wrote` and the others tell. Outside of a service nobody listens.
static HERE: OnceLock<Mutex<Option<Arc<Shared>>>> = OnceLock::new();

fn here() -> Option<Arc<Shared>> {
    HERE.get()?.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// `path` was saved or what it holds has changed (`store`). A file of MUTHUR's state: the view follows.
pub(crate) fn wrote(path: &Path) {
    crate::channel::wrote(path);
    let Some(o) = here() else { return };
    if !path.starts_with(&o.home) && !path.starts_with(status::state_dir(&o.home)) {
        return;
    }
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    // these two are written every few seconds while MUTHUR works; `ledger::set_mu_state` says when its flags changed
    let own = ![ledger::MU_FILE, limits::FILE].contains(&name.as_str());
    o.tell(|s| {
        s.changed |= own;
        s.mu_changed = true;
    });
}

/// MUTHUR's own state changed in a way `wrote` does not see.
pub(crate) fn changed() {
    if let Some(o) = here() {
        o.tell(|s| s.changed = true);
    }
}

/// MUTHUR changed tasks in the task system at `ws`.
pub(crate) fn tasks_changed(ws: &str) {
    if let Some(o) = here() {
        o.tell(|s| {
            s.written.insert(ws.into());
        });
    }
}

/// The tasks of `project` may have changed: read them now.
pub(crate) fn look_at(project: &str) {
    if let Some(o) = here() {
        o.tell(|s| s.projects.entry(project.into()).or_default().change());
    }
}

/// MUTHUR's session is about to run this command line. When it calls a project's task system, no earlier reading of that
/// project counts for `held` until the command `ran`: the project whose folder the command names, else every one that uses
/// the program. (A worker's changes are read when its turn ends.)
pub(crate) fn will_run(cfg: &serde_json::Value, command: &str) {
    let Some(o) = here() else { return };
    let projects = touched(cfg, command);
    if !projects.is_empty() {
        o.tell(|s| projects.into_iter().for_each(|p| s.projects.entry(p).or_default().open.push(command.into())));
    }
}

/// This command is over, well or not: read what it may have changed.
pub(crate) fn ran(cfg: &serde_json::Value, command: &str) {
    let Some(o) = here() else { return };
    let projects = touched(cfg, command);
    if !projects.is_empty() {
        o.tell(|s| projects.into_iter().for_each(|p| s.projects.entry(p).or_default().ran(command)));
    }
}

/// A turn of MUTHUR's session is over: so is every command of it, also one that was refused or stopped.
pub(crate) fn turn_over() {
    if let Some(o) = here() {
        o.tell(|s| {
            for p in s.projects.values_mut().filter(|p| !p.open.is_empty()) {
                p.open.clear();
                p.change();
            }
        });
    }
}

/// The task system of `project` has not answered for a while: what goes on by itself does not wait for it.
pub(crate) fn hangs(project: &str) -> bool {
    here().is_some_and(|o| o.state().projects.get(project).is_some_and(|p| p.hangs(o.hangs)))
}

/// The last answers of the programs outside, for these projects and, with `sessions`, of the agent CLIs. Waits only for a
/// source that never answered or that is known to have changed since, and not once that one hangs: then the last answer is
/// named as `old`. `fresh`: for a new answer of each. None: nobody observes here.
pub(crate) fn held(projects: &[&str], sessions: bool, fresh: bool) -> Option<Readings> {
    let o = here()?;
    let asked = Instant::now();
    // what MUTHUR wrote is first given to its projects
    let mut s = o.turn.wait_timeout_while(o.state(), PATIENCE, |s| !s.written.is_empty() && !s.over).unwrap_or_else(|e| e.into_inner()).0;
    let mut needed: Vec<(Option<&str>, Option<Instant>)> = projects.iter().map(|id| (Some(*id), s.projects.entry(id.to_string()).or_default().needs(asked, fresh))).collect();
    if sessions {
        needed.push((None, s.sessions.needs(asked, fresh)));
    }
    for (id, at) in needed.iter().filter_map(|(id, at)| Some((id, (*at)?))) {
        match id {
            Some(id) => s.projects.entry(id.to_string()).or_default().want(at),
            None => s.sessions.want(at),
        }
    }
    s.told = true;
    o.turn.notify_all();
    let missing = |s: &State, (id, at): &(Option<&str>, Option<Instant>)| {
        let source = id.map_or(Some(&s.sessions), |id| s.projects.get(id));
        !source.is_some_and(|p| at.is_none_or(|t| p.has(t)) && p.last.is_some_and(|(_, ended)| s.tried.is_some_and(|t| t >= ended)))
    };
    let source = |s: &State, id: Option<&str>| id.map_or(s.sessions.running, |id| s.projects.get(id).and_then(|p| p.running));
    while !s.over {
        let patience = |n: &(Option<&str>, Option<Instant>)| {
            let hangs = source(&s, n.0).filter(|_| !fresh).map(|b| (b + o.hangs).saturating_duration_since(Instant::now()));
            PATIENCE.saturating_sub(asked.elapsed()).min(hangs.unwrap_or(PATIENCE))
        };
        let Some(left) = needed.iter().filter(|n| missing(&s, n)).map(patience).max().filter(|d| !d.is_zero()) else { break };
        s = o.turn.wait_timeout(s, left).unwrap_or_else(|e| e.into_inner()).0;
    }
    let mut held = s.held.clone();
    held.projects.retain(|id, _| projects.contains(&id.as_str()));
    held.sessions = held.sessions.filter(|_| sessions);
    // a command is told of a failed reading as it is; only what has not answered yet is old
    held.old = old_ones(&mut s, o.old);
    held.old.retain(|id, old| {
        old.why = None;
        let source = if id.is_empty() { Some(&s.sessions).filter(|_| sessions) } else { s.projects.get(id).filter(|_| projects.contains(&id.as_str())) };
        source.is_some_and(|x| x.old(o.old))
    });
    // asked for, and not in the answer
    for (id, _) in needed.iter().filter(|n| missing(&s, n)) {
        held.old.entry(id.unwrap_or_default().to_string()).or_insert_with(|| Old { since: Timestamp::now(), why: None });
    }
    Some(held)
}

/// Whose last answer is old: project ids, and "" for the sessions.
fn old_ones(s: &mut State, after: Duration) -> HashMap<String, Old> {
    let sessions = s.sessions.stale(after).map(|o| (String::new(), o));
    s.projects.iter_mut().filter_map(|(id, p)| Some((id.clone(), p.stale(after)?))).chain(sessions).collect()
}

fn touched(cfg: &serde_json::Value, command: &str) -> Vec<String> {
    let word = |c: char| !(c.is_alphanumeric() || "-_.".contains(c));
    let words: HashSet<&str> = command.split(word).map(|w| w.trim_end_matches(".exe")).collect();
    let flat = |s: &str| s.replace("\\\\", "/").replace('\\', "/").to_lowercase();
    let command = flat(command);
    let using: Vec<(&str, String)> = cfg["projects"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|p| TaskDb::of(cfg, p).is_ok_and(|db| db.all().any(|(s, _)| words.contains(s.program()))))
        .filter_map(|p| Some((p["id"].as_str()?, flat(p["workspace"].as_str()?))))
        .collect();
    let named: Vec<String> = using.iter().filter(|(_, ws)| !ws.is_empty() && command.contains(ws.trim_end_matches('/'))).map(|(id, _)| id.to_string()).collect();
    if !named.is_empty() {
        return named;
    }
    using.iter().map(|(id, _)| id.to_string()).collect()
}

/// Part of the service (`Service::observe`).
pub struct Observer {
    shared: Arc<Shared>,
    turns: Mutex<Option<JoinHandle<()>>>,
}

impl Observer {
    pub(crate) fn start(home: &Path) -> Observer {
        // tests must not take a reading for an event, or wait for one
        let secs = |name: &str, default| std::env::var(name).ok().and_then(|s| s.parse().ok()).map_or(default, Duration::from_secs);
        let every = (secs("MU_TASKS_EVERY_SECS", TASKS_EVERY), secs("MU_SESSIONS_EVERY_SECS", SESSIONS_EVERY));
        let (hangs, old) = (secs("MU_HANGS_SECS", HANGS), secs("MU_OLD_SECS", OLD));
        let shared = Arc::new(Shared {
            home: home.into(),
            state: Mutex::new(State { changed: true, mu_changed: true, ..Default::default() }),
            turn: Condvar::new(),
            woken: Mutex::default(),
            every,
            hangs,
            old,
        });
        *HERE.get_or_init(Mutex::default).lock().unwrap_or_else(|e| e.into_inner()) = Some(shared.clone());
        let s = shared.clone();
        let turns = std::thread::spawn(move || turns(&s));
        Observer { shared, turns: Mutex::new(Some(turns)) }
    }

    /// Call `wake` after every new view. It must return at once: ask for a repaint, set a flag.
    pub fn on_change(&self, wake: impl Fn() + Send + Sync + 'static) {
        self.shared.woken.lock().unwrap_or_else(|e| e.into_inner()).push(Arc::new(Box::new(wake)));
    }

    /// The latest view and why it could not be renewed, when they are newer than `seen`; and their number.
    #[allow(clippy::type_complexity)]
    pub fn newer(&self, seen: u64) -> Option<(u64, Option<Arc<View>>, Option<String>)> {
        let s = self.shared.state();
        (s.version > seen).then(|| (s.version, s.view.clone(), s.error.clone()))
    }

    /// Ask every source again.
    pub fn refresh(&self) {
        self.shared.tell(|s| {
            let now = Instant::now();
            s.projects.values_mut().for_each(|p| p.want(now));
            s.sessions.want(now);
            s.changed = true;
        });
    }

    /// Since when the longest running reading of tasks runs.
    pub fn reading_since(&self) -> Option<Instant> {
        self.shared.state().projects.values().filter_map(|p| p.running).min()
    }

    /// From now on `mu` is about this session.
    pub fn watch_mu(&self, session_id: &str) {
        self.shared.tell(|s| {
            s.mu_session = session_id.into();
            s.mu_changed = true;
        });
    }

    pub fn mu(&self) -> MuState {
        self.shared.state().mu.clone()
    }

    /// Once a second, the tokens of every task's worker sessions so far and whether none of them reports any. Only what
    /// was appended to their logs is read; the logs are the agent CLI's, which cannot say when they grow.
    pub fn follow_usage(&self, tell: impl Fn(&HashMap<TaskKey, (u64, bool)>) + Send + 'static) {
        let o = self.shared.clone();
        std::thread::spawn(move || {
            let mut tails: HashMap<String, usage::Follow> = HashMap::new();
            let (mut list, mut ended, mut seen) = (vec![], HashMap::new(), None);
            for round in 0u64.. {
                let version = {
                    let s = o.state();
                    if s.over {
                        return;
                    }
                    s.version
                };
                if seen != Some(version) {
                    seen = Some(version);
                    list = sessions::load(&o.home).unwrap_or_default().into_iter().filter(|s| s.role == "worker" && !s.task.is_empty()).collect();
                    ended = usage::snapshot_tokens(&o.home);
                    tails.retain(|id, _| list.iter().any(|s| s.session_id == *id));
                }
                let mut totals: HashMap<TaskKey, (u64, bool)> = HashMap::new();
                for s in &list {
                    // subagent logs appear while a session runs: look for new ones every few seconds
                    let n = tails.entry(s.session_id.clone()).or_default().poll(s, round % 5 == 0);
                    let t = totals.entry((s.project.clone(), s.task.clone())).or_insert((0, true));
                    t.0 += n.or_else(|| ended.get(&s.session_id).copied()).unwrap_or(0);
                    t.1 &= !usage::available(s);
                }
                tell(&totals);
                std::thread::sleep(Duration::from_secs(1));
            }
        });
    }

    /// Ask every source again and wait for the view with all their answers: for the tests.
    pub fn look(&self, patience: Duration) -> Result<Arc<View>, String> {
        let asked = Instant::now();
        self.refresh();
        let mut s = self.shared.state();
        loop {
            let ids: Option<Vec<String>> = status::load().ok().map(|c| status::projects(&c).iter().filter_map(|p| p["id"].as_str().map(String::from)).collect());
            let Some(ids) = ids else { return Err(status::load().err().unwrap_or_default()) };
            let shown = |source: Option<&Source>| source.and_then(|x| x.last).is_some_and(|(began, ended)| began >= asked && s.tried.is_some_and(|t| t >= ended));
            if shown(Some(&s.sessions)) && ids.iter().all(|p| shown(s.projects.get(p))) {
                return s.error.clone().map_or_else(|| s.view.clone().ok_or("there is no view".into()), Err);
            }
            let left = patience.checked_sub(asked.elapsed()).ok_or("the programs did not answer in time")?;
            s = self.shared.turn.wait_timeout(s, left).unwrap_or_else(|e| e.into_inner()).0;
        }
    }

    /// Ends with the turn it is in: nothing of the state is written after this.
    pub(crate) fn stop(&self) {
        self.shared.tell(|s| s.over = true);
        if let Some(t) = self.turns.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = t.join();
        }
        let mut here = HERE.get_or_init(Mutex::default).lock().unwrap_or_else(|e| e.into_inner());
        if here.as_ref().is_some_and(|h| Arc::ptr_eq(h, &self.shared)) {
            *here = None;
        }
    }
}

/// What one turn does, taken out of the state so that nobody waits for it.
struct Turn {
    news: Vec<News>,
    view: bool,
    /// Look at what may start or end by itself.
    kick: bool,
    mu: Option<String>,
}

/// Wait until there is something to do; begin the readings that are due. None: it is over.
fn next(o: &Arc<Shared>) -> Option<Turn> {
    loop {
        // not under the lock: the window must not wait for the disk
        o.state().told = false;
        let ctx = status::load().map(|ctx| (Agents::in_use(&ctx.home, &ctx.cfg), ctx));
        let mut s = o.state();
        if s.over {
            return None;
        }
        let mut wait = o.every.0;
        if let Ok((agents, ctx)) = &ctx {
            wait = begin_due(o, &mut s, ctx, agents);
        }
        let old = old_ones(&mut s, o.old) != s.shown_old;
        if s.changed || s.mu_changed || old || !s.news.is_empty() {
            let view = std::mem::take(&mut s.changed) || old || !s.news.is_empty();
            let mu = std::mem::take(&mut s.mu_changed) || view;
            return Some(Turn { news: std::mem::take(&mut s.news), view, kick: false, mu: mu.then(|| s.mu_session.clone()) });
        }
        // once per round of readings, and not before the sessions were listed: a worker may be finished
        if s.owed && s.sessions.last.is_some() && s.projects.values().all(|p| p.running.is_none() || p.hangs(o.hangs)) {
            s.owed = false;
            return Some(Turn { news: vec![], view: false, kick: true, mu: None });
        }
        let now = Instant::now();
        let hang = s.projects.values().filter(|_| s.owed).filter_map(|p| p.running).map(|b| b + o.hangs);
        let soon = s.projects.values().chain([&s.sessions]).filter_map(|p| p.old_at(o.old)).chain(hang).filter(|t| *t > now).min();
        wait = soon.map_or(wait, |t| wait.min(t - now));
        // what is asked for meanwhile is seen after the wait
        drop(o.turn.wait_timeout_while(s, wait, |s| !s.told).unwrap_or_else(|e| e.into_inner()));
    }
}

/// How many more projects' tasks may be read now (`AT_ONCE`).
fn free<'a>(projects: impl Iterator<Item = &'a Source>, hangs: Duration) -> usize {
    AT_ONCE.saturating_sub(projects.filter(|p| p.running.is_some() && !p.hangs(hangs)).count())
}

/// Begin what is due; returns how long until the next one is.
fn begin_due(o: &Arc<Shared>, s: &mut State, ctx: &Ctx, agents: &Agents<'static>) -> Duration {
    let projects = status::projects(ctx);
    let ids: Vec<&str> = projects.iter().filter_map(|p| p["id"].as_str()).collect();
    s.projects.retain(|id, p| ids.contains(&id.as_str()) || p.running.is_some());
    s.kept.retain(|id, _| ids.contains(&id.as_str()));
    let written = std::mem::take(&mut s.written);
    let now = Instant::now();
    let mut next = now + o.every.0;
    let mut free = free(s.projects.values(), o.hangs);
    // those that waited longest first
    let mut projects = projects;
    projects.sort_by_key(|p| p["id"].as_str().and_then(|id| s.projects.get(id)).and_then(|x| x.last).map(|(_, ended)| ended));
    let mut full = false;
    for p in projects {
        let Some(id) = p["id"].as_str() else { continue };
        let source = s.projects.entry(id.into()).or_default();
        if !written.is_empty() && TaskDb::of(&ctx.cfg, p).is_ok_and(|db| db.all().any(|(_, ws)| written.contains(ws))) {
            source.change();
        }
        match source.due(now, o.every.0) {
            Some(at) if at <= now && free == 0 => full = true,
            Some(at) if at <= now => {
                free -= 1;
                source.begin();
                let (o, cfg, p, id) = (o.clone(), ctx.cfg.clone(), p.clone(), id.to_string());
                std::thread::spawn(move || {
                    let read = Read::now(&cfg, &p);
                    o.tell(|s| s.news.push(News::Tasks(id, read)));
                });
            }
            Some(at) => next = next.min(at),
            None => {}
        }
    }
    // the next one that ends tells; one that hangs does not, and then makes room
    if full {
        next = s.projects.values().filter_map(|p| p.running).map(|b| b + o.hangs).filter(|t| *t > now).fold(next, Instant::min);
    }
    match s.sessions.due(now, o.every.1) {
        Some(at) if at <= now => {
            s.sessions.begin();
            let (o, agents, home) = (o.clone(), agents.clone(), ctx.home.clone());
            std::thread::spawn(move || {
                let listed = Listed::now(&home, &agents);
                o.tell(|s| s.news.push(News::Sessions(listed)));
            });
        }
        Some(at) => next = next.min(at),
        None => {}
    }
    next.saturating_duration_since(now).max(Duration::from_millis(1))
}

fn turns(o: &Arc<Shared>) {
    let mut began: HashMap<String, Instant> = HashMap::new();
    while let Some(turn) = next(o) {
        if turn.kick {
            let view = o.state().view.clone();
            starts::kick(&o.home, view.is_some_and(|v| finished(&v.snapshot)));
            continue;
        }
        let mut fresh = vec![];
        let readings = {
            let mut s = o.state();
            for n in turn.news {
                match n {
                    News::Tasks(id, read) => {
                        let read = Arc::new(read);
                        let kept = s.kept.contains_key(&id);
                        s.owed = true;
                        s.held.projects.insert(id.clone(), read.clone());
                        let source = s.projects.entry(id.clone()).or_default();
                        let start = source.end();
                        match &read.tasks {
                            // nothing new is known of it: the window goes on with what was read, named as old
                            Err(why) if kept => source.fail(why.clone()),
                            tasks => {
                                source.answered();
                                began.insert(id.clone(), start);
                                if tasks.is_ok() {
                                    s.kept.insert(id.clone(), read.clone());
                                }
                                fresh.push(id);
                            }
                        }
                    }
                    News::Sessions(listed) => {
                        s.sessions.end();
                        s.sessions.answered();
                        s.held.sessions = Some(listed);
                    }
                }
            }
            let mut shown = s.held.clone();
            if turn.view {
                s.shown_old = old_ones(&mut s, o.old);
                shown.old = s.shown_old.clone();
                for (id, _) in s.projects.iter().filter(|(_, p)| p.failed.is_some()) {
                    shown.projects.extend(s.kept.get(id).map(|r| (id.clone(), r.clone())));
                }
            }
            shown
        };
        if let Some(id) = turn.mu {
            let mu = mu_now(&o.home, &id);
            let mut s = o.state();
            let new = s.mu != mu;
            s.mu = mu;
            drop(s);
            if new && !turn.view {
                o.wake();
            }
        }
        if turn.view {
            let at = Instant::now();
            let old = o.state().view.clone();
            let work = std::panic::AssertUnwindSafe(|| view(&readings, &fresh, old.as_deref(), at, &began));
            let made = std::panic::catch_unwind(work).unwrap_or_else(|_| Err("MUTHUR's view could not be put together because of an error in its program".into()));
            if let Err(e) = &made {
                hook::log(&o.home, &format!("view: {e}"));
            }
            let mut s = o.state();
            match made {
                Ok(v) => (s.view, s.error) = (Some(Arc::new(v)), None),
                Err(e) => s.error = Some(e.trim_start_matches('\u{2}').to_string()),
            }
            s.tried = Some(at);
            s.version += 1;
            drop(s);
            o.wake();
        }
    }
}

/// A worker whose task is closed is at rest.
fn finished(s: &Snapshot) -> bool {
    let closed = s.data["projects"].as_object().into_iter().flatten().flat_map(|(_, p)| p["closed_since"].as_array().into_iter().flatten());
    closed.filter_map(|t| t["worker"].as_str()).any(|w| ["idle", "waiting"].contains(&w))
}

fn view(readings: &Readings, fresh: &[String], old: Option<&View>, at: Instant, read: &HashMap<String, Instant>) -> Result<View, String> {
    let ctx = status::load()?;
    let mut snapshot = Snapshot::of(&ctx, readings)?;
    if !fresh.is_empty() {
        ledger::settle(&snapshot.inbox, &ctx, fresh)?;
    }
    snapshot.present(&ctx, old.map(|v| &*v.snapshot))?;
    let activity = activity(&ctx, readings, &snapshot.data);
    let retained_answers = ledger::retained_answers(&ctx.home, &snapshot);
    Ok(View { snapshot: Arc::new(snapshot), activity: Arc::new(activity), retained_answers, at, read: read.clone() })
}

/// `data`: the status data of the same readings.
fn activity(ctx: &Ctx, readings: &Readings, data: &Value) -> Activity {
    let workers = readings.sessions.as_ref().map(|s| agents::joined(&ctx.home, s));
    let registered = sessions::load(&ctx.home).unwrap_or_default();
    Activity {
        deliverables: with_pull_requests(group_deliverables(crate::deliverable::all(&ctx.home), look), data),
        waiting: waiting_workers(&registered),
        permissions: workers.as_ref().map(|w| crate::desktop::permissions(&ctx.home, &Agents::in_use(&ctx.home, &ctx.cfg), w)).unwrap_or_default(),
        workers,
        workspaces: status::projects(ctx).iter().filter_map(|p| Some((p["id"].as_str()?.to_string(), PathBuf::from(p["workspace"].as_str()?)))).collect(),
        tasks: status::projects(ctx).iter().filter_map(|p| Some((p["id"].as_str()?.to_string(), TaskDb::of(&ctx.cfg, p).ok()?))).collect(),
        agents: running_agents(&registered),
    }
}

/// (is there something to open, is it the copy): looked at here, so that the window does not wait for the disk.
fn look(d: &Deliverable) -> (bool, bool) {
    let exists = d.exists();
    (exists, exists && d.copy.is_some() && !d.path.is_file())
}

fn group_deliverables(all: Vec<Deliverable>, look: impl Fn(&Deliverable) -> (bool, bool)) -> HashMap<TaskKey, Vec<DItem>> {
    let mut m: HashMap<TaskKey, Vec<DItem>> = HashMap::new();
    for d in all {
        let (exists, copied) = look(&d);
        m.entry((d.project.clone(), d.task.clone())).or_default().push(DItem { d, exists, copied });
    }
    m
}

/// Each finished task's own pull request goes into its list by itself: MUTHUR knows it from the task.
fn with_pull_requests(mut m: HashMap<TaskKey, Vec<DItem>>, data: &Value) -> HashMap<TaskKey, Vec<DItem>> {
    for (project, p) in data["projects"].as_object().into_iter().flatten() {
        for t in p["delivered_tasks"].as_array().into_iter().flatten() {
            let (Some(id), Some(spec)) = (t["id"].as_str(), t["pr"].as_str()) else { continue };
            let key = (project.clone(), id.to_string());
            let listed: Vec<&Deliverable> = m.get(&key).into_iter().flatten().map(|i| &i.d).collect();
            if let Some(d) = crate::deliverable::pull_request(project, id, spec, &listed) {
                m.entry(key).or_default().push(DItem { d, exists: true, copied: false });
            }
        }
    }
    m
}

/// Live worker sessions waiting for the user, by (project, task).
fn waiting_workers(list: &[sessions::Session]) -> HashMap<TaskKey, String> {
    list.iter().filter(|s| s.role == "worker" && s.state == "waiting" && !s.ended() && !s.task.is_empty()).map(|s| ((s.project.clone(), s.task.clone()), s.waiting_for.clone())).collect()
}

/// By which provider each worker that did not end runs, by (project, task).
fn running_agents(list: &[sessions::Session]) -> HashMap<TaskKey, &'static str> {
    let workers = list.iter().filter(|s| s.role == "worker" && !s.ended() && !s.task.is_empty());
    workers.filter_map(|s| Some(((s.project.clone(), s.task.clone()), crate::adapters::agent(s.agent_id())?.id()))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn dv(p: &str, t: &str, n: &str) -> Deliverable {
        Deliverable { id: n.into(), project: p.into(), task: t.into(), name: n.into(), path: PathBuf::from(n), copy: None, url: None, registered_at: String::new() }
    }

    #[test]
    fn deliverables_group_by_project_and_task() {
        let m = group_deliverables(vec![dv("p", "t1", "a"), dv("p", "t1", "b"), dv("p", "t2", "c"), dv("q", "t1", "d")], |d| (d.name != "b", false));
        assert_eq!(m[&("p".to_string(), "t1".to_string())].len(), 2);
        assert!(!m[&("p".to_string(), "t1".to_string())][1].exists, "existence comes from the callback");
        assert_eq!(m[&("q".to_string(), "t1".to_string())].len(), 1);
        assert_eq!(m.len(), 3);
    }

    #[test]
    fn a_finished_task_lists_its_pull_request_once() {
        let done = |id: &str, pr: Value| json!({"id": id, "status": "closed", "pr": pr});
        let data = json!({"projects": {"p": {"delivered_tasks": [done("t1", json!("o/r#7")), done("t2", json!("o/r#8")), done("t3", Value::Null), done("t4", json!("nohost:x#1"))],
            "in_progress": [{"id": "t5", "pr": "o/r#9"}]}}});
        let page = |t: &str, url: String| Deliverable { url: Some(url), ..dv("p", t, "registered") };
        let registered = vec![dv("p", "t1", "report"), page("t1", crate::pr::url("o/r", "70")), page("t2", crate::pr::url("O/R", "8") + "/")];
        let m = with_pull_requests(group_deliverables(registered, |_| (true, false)), &data);
        let names = |t: &str| m.get(&("p".to_string(), t.to_string())).into_iter().flatten().map(|i| i.d.name.as_str()).collect::<Vec<_>>();
        assert_eq!(names("t1"), ["report", "registered", "Pull request o/r#7"]);
        assert_eq!(m[&("p".to_string(), "t1".to_string())][2].d.url, Some(crate::pr::url("o/r", "7")));
        assert_eq!(names("t2"), ["registered"]);
        assert!(["t3", "t4", "t5"].iter().all(|t| names(t).is_empty()));
    }

    #[test]
    fn only_live_waiting_workers() {
        let s = |role: &str, state: &str, ended: &str, task: &str| sessions::Session {
            role: role.into(),
            state: state.into(),
            ended_at: ended.into(),
            project: "p".into(),
            task: task.into(),
            waiting_for: "permission prompt".into(),
            ..Default::default()
        };
        let w = waiting_workers(&[
            s("worker", "waiting", "", "t1"),
            s("worker", "busy", "", "t2"),
            s("mu", "waiting", "", "t3"),
            s("worker", "waiting", "2026-01-01T00:00:00Z", "t4"),
            s("worker", "waiting", "", ""),
        ]);
        assert_eq!(w.into_iter().collect::<Vec<_>>(), [(("p".to_string(), "t1".to_string()), "permission prompt".to_string())]);
    }

    #[test]
    fn a_worker_is_known_by_the_provider_that_runs_it() {
        let s = |agent: &str, ended: &str, task: &str| sessions::Session {
            role: "worker".into(),
            agent: agent.into(),
            ended_at: ended.into(),
            project: "p".into(),
            task: task.into(),
            ..Default::default()
        };
        let all = running_agents(&[s("", "", "t1"), s("", "2026-01-01T00:00:00Z", "t2"), s("gone", "", "t3"), s("", "", "")]);
        assert_eq!(all.into_iter().collect::<Vec<_>>(), [(("p".to_string(), "t1".to_string()), crate::adapters::default_agent().id())], "one stored without a name is the default's");
    }

    #[test]
    fn a_task_is_known_by_the_provider_that_holds_it() {
        let [own, other] = [false, true].map(|public| crate::adapters::task_systems().iter().copied().find(|t| t.publishes() == public).unwrap());
        let mut db = TaskDb::only(own, "C:/a".into());
        db.others = vec![(other, "acme/web".into())];
        let a = Activity { tasks: [("a".to_string(), db)].into(), ..Default::default() };
        assert_eq!((a.task_provider("a", "acme.web-7"), a.task_provider("a", "a-1"), a.task_provider("b", "b-1")), (Some(other.id()), Some(own.id()), None));
    }

    #[test]
    fn what_the_terminal_needs_to_know_of_its_session() {
        if std::env::var("MU_STATE_DIR").is_ok_and(|s| !s.is_empty()) {
            return;
        }
        let home = std::env::temp_dir().join(format!("mu-now-{}", std::process::id()));
        std::fs::remove_dir_all(&home).ok();
        let dir = status::state_dir(&home);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(ledger::MU_FILE), r#"{"context_tokens":45200,"context_limit":150000,"session_id":"u1","rotate":"ready","shutdown":""}"#).unwrap();
        for reference in ["x", "y"] {
            ledger::record(&home, "decision", reference, "p", None, "User: A", None).unwrap();
        }
        ledger::mark_mu_notified(&home, &["r2".into()], "watch").unwrap();
        sessions::upsert(&home, sessions::Session { session_id: "u1".into(), role: sessions::COORDINATOR.into(), state: "idle".into(), ..Default::default() }).unwrap();
        let m = mu_now(&home, "u1");
        assert_eq!((m.state.as_str(), m.signal, m.ctx_tokens, m.ctx_limit), ("idle", coordinator::Signal::Renew, Some(45200), Some(150000)));
        assert_eq!(m.pending.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(), ["r1"]);
        assert!(!m.pending[0].1.is_empty());
        let other = mu_now(&home, "nope");
        assert_eq!((other.state.as_str(), other.signal), ("", coordinator::Signal::None));
        std::fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn a_failed_reading_is_old_since_it_failed_until_one_answers() {
        let hour = Duration::from_secs(3600);
        let mut s = Source::default();
        s.begin();
        s.end();
        assert_eq!(s.stale(hour), None);
        s.begin();
        s.end();
        s.fail("bd timed out".into());
        let first = s.stale(hour).unwrap();
        assert_eq!(first.why.as_deref(), Some("bd timed out"));
        // the next try, under way or failed too, does not start the time anew
        s.begin();
        assert_eq!(s.stale(hour).unwrap().since, first.since);
        s.end();
        s.fail("bd failed".into());
        assert_eq!(s.stale(hour).unwrap(), Old { since: first.since, why: Some("bd failed".into()) });
        s.answered();
        assert_eq!(s.stale(hour), None);
    }

    #[test]
    fn only_so_many_projects_are_read_at_once_and_one_that_hangs_does_not_count() {
        let running = |n: usize| (0..n).map(|_| Source { running: Some(Instant::now()), ..Source::default() }).collect::<Vec<_>>();
        let hour = Duration::from_secs(3600);
        assert_eq!((free(running(0).iter(), hour), free(running(1).iter(), hour), free(running(5).iter(), hour)), (AT_ONCE, AT_ONCE - 1, 0));
        assert_eq!(free(running(5).iter(), Duration::ZERO), AT_ONCE);
    }

    #[test]
    fn a_source_is_read_again_only_for_what_came_after_it_began() {
        let hour = Duration::from_secs(3600);
        let mut s = Source::default();
        let now = Instant::now();
        assert_eq!(s.due(now, hour), Some(now), "never read");
        s.begin();
        assert_eq!(s.due(Instant::now(), hour), None, "one at a time");
        s.end();
        assert!(s.due(Instant::now(), hour).unwrap() > Instant::now() + hour / 2);
        assert!(s.changed.is_none());
        // several changes close together are one reading
        (0..5).for_each(|_| s.want(Instant::now()));
        assert!(s.due(Instant::now(), hour).unwrap() <= Instant::now());
        s.begin();
        // a change while it runs may be missing in it
        s.want(Instant::now());
        assert_eq!(s.due(Instant::now(), hour), None);
        s.end();
        assert!(s.due(Instant::now(), hour).unwrap() <= Instant::now(), "so it is read once more");
        s.begin();
        s.end();
        assert!(s.due(Instant::now(), hour).unwrap() > Instant::now());
        // only a source that does not answer now has an old answer
        assert!(!s.old(Duration::ZERO) && !s.hangs(Duration::ZERO));
        s.begin();
        assert!(s.old(Duration::ZERO) && s.hangs(Duration::ZERO) && !s.old(hour) && !s.hangs(hour));
    }

    #[test]
    fn a_command_ends_only_itself() {
        let mut s = Source::default();
        let read = |s: &mut Source| {
            // a reading of the same tick of the clock does not count as a later one
            while s.changed.is_some_and(|c| Instant::now() <= c) {}
            s.begin();
            s.end();
        };
        let current = |s: &Source| s.needs(Instant::now(), false).is_none_or(|t| s.has(t));
        read(&mut s);
        assert!(current(&s));
        for c in ["show", "close", "close"] {
            s.open.push(c.into());
        }
        // the first is over and read, and the others have not written yet
        for c in ["show", "close"] {
            s.ran(c);
            read(&mut s);
            assert!(!current(&s), "after {c}");
        }
        // one that nobody knows of ends none
        s.ran("other");
        read(&mut s);
        assert!(!current(&s));
        s.ran("close");
        assert!(!current(&s), "over, and not read yet");
        read(&mut s);
        assert!(current(&s));
    }

    #[test]
    fn a_command_line_names_the_project_whose_tasks_it_may_change() {
        // folders: web and shop have a task database, notes has none
        let root = std::env::temp_dir().join(format!("mu-touched-{}", std::process::id()));
        let dir = |name: &str| root.join(name).display().to_string().replace('\\', "/");
        let db = if crate::adapters::default_task_system().program() == "bd" { ".beads" } else { ".tasks" };
        for d in [format!("{}/{db}", dir("web")), format!("{}/{db}", dir("shop")), dir("notes")] {
            std::fs::create_dir_all(d).unwrap();
        }
        let cfg = json!({"projects": [{"id": "web", "workspace": dir("web")}, {"id": "shop", "workspace": dir("shop")}, {"id": "notes", "workspace": dir("notes")}]});
        let at = |c: &str| touched(&cfg, c);
        let bd = TaskDb::of(&cfg, &cfg["projects"][0]).unwrap().system.program();
        assert_eq!(at(&format!("{bd} -C {} close s-1", dir("shop"))), ["shop"]);
        assert_eq!(at(&format!("cd '{}' && {bd}.exe update w-1", dir("web").to_uppercase().replace('/', "\\"))), ["web"]);
        assert_eq!(at(&format!("{bd} close w-1")), ["web", "shop"], "it does not say where: every one that uses it");
        assert!(at("git status").is_empty() && at(&format!("echo a{bd}")).is_empty());
        std::fs::remove_dir_all(&root).ok();
    }
}
