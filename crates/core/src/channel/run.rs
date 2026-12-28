//! Keeps the channels that are switched on connected and their messages in line with the ledger. There is no queue of events: a
//! pass compares the open requests with what was delivered, so a restart, a lost connection or a failed message needs nothing
//! of its own. It all happens on threads that nobody waits for: a channel in trouble holds up no request.
//!
//! `state/channels.json` holds, per channel and open request, only what it takes to find the message again. It follows the
//! message, so a crash in between may deliver a request twice; either message can answer it, once.
use super::*;
use crate::adapters::{self, Registered};
use crate::store;
use crate::watch::env;
use serde::{Deserialize, Serialize};
use std::any::Any;
use std::collections::{BTreeSet, HashSet};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const FILE: &str = "channels.json";
/// The first pause after a failure; each further one is twice as long, up to the last.
const PAUSE_MS: u64 = 2_000;
const LONGEST: Duration = Duration::from_secs(300);
/// How long the delivery of a merge approval waits for the window to read the pull request.
const HEAD_SECS: u64 = 60;
const STOP: Duration = Duration::from_secs(5);

/// Counts what may give the channels something to do.
static CHANGES: Mutex<u64> = Mutex::new(0);
static WAKE: Condvar = Condvar::new();

fn changes() -> u64 {
    *CHANGES.lock().unwrap_or_else(|e| e.into_inner())
}

/// Look whether there is something to do.
pub(crate) fn wake() {
    *CHANGES.lock().unwrap_or_else(|e| e.into_inner()) += 1;
    WAKE.notify_all();
}

/// `path` has new content: the requests and the settings matter here.
pub(crate) fn wrote(path: &Path) {
    if path.file_name().is_some_and(|n| n == ledger::FILE || n == "projects.yaml") {
        wake();
    }
}

/// Wait until something changed after `seen`, at most this long.
fn wait(seen: u64, at_most: Duration) {
    let n = CHANGES.lock().unwrap_or_else(|e| e.into_inner());
    drop(WAKE.wait_timeout_while(n, at_most, |n| *n == seen));
}

/// How a channel stands.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Standing {
    pub connection: Connection,
    /// The IDs of the requests that wait for the user and could not be shown there, until they are delivered or over.
    pub undelivered: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Connection {
    Off,
    /// It waits for other settings: why.
    Unusable(String),
    Connecting,
    Connected,
    /// It is tried again by itself: why.
    Trouble(String),
}

static STANDINGS: Mutex<BTreeMap<(PathBuf, &'static str), Standing>> = Mutex::new(BTreeMap::new());

/// Every channel of this workspace, by provider id.
pub fn standings(home: &Path) -> Vec<(&'static str, Standing)> {
    STANDINGS.lock().unwrap_or_else(|e| e.into_inner()).iter().filter(|((h, _), _)| h == home).map(|((_, id), s)| (*id, s.clone())).collect()
}

/// `stuck`: the requests that could not be delivered; those that are over leave it here.
fn stands(home: &Path, ch: &dyn RequestChannel, connection: Connection, stuck: &mut BTreeSet<String>) {
    if connection == Connection::Off {
        stuck.clear();
    } else if let Some(all) = (!stuck.is_empty()).then(|| ledger::load(home).ok()).flatten() {
        stuck.retain(|id| all.iter().any(|r| r.id == *id && r.state() == State::Pending));
    }
    let now = Standing { connection, undelivered: stuck.iter().cloned().collect() };
    let old = STANDINGS.lock().unwrap_or_else(|e| e.into_inner()).insert((home.into(), ch.id()), now.clone());
    if old.as_ref() == Some(&now) {
        return;
    }
    let same = old.is_some_and(|o| o.connection == now.connection);
    if let (false, Connection::Unusable(why) | Connection::Trouble(why)) = (same, &now.connection) {
        hook::log(home, &format!("{}: {}", ch.id(), why.trim_start_matches('\u{2}')));
    }
    crate::observe::changed();
}

/// The delivered message of one request.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct Delivery {
    /// The channel's own words for it.
    pub reference: String,
    /// `RequestChannel::place` when it was delivered.
    pub place: String,
    pub token: String,
    /// Of everything the message shows.
    pub shown: String,
    pub head: Option<String>,
}

type Book = BTreeMap<String, BTreeMap<String, Delivery>>;

fn book(home: &Path) -> Arc<Book> {
    // a damaged file: the open requests are delivered once more
    store::read(&status::state_dir(home).join(FILE), |t| Ok(t.and_then(|t| serde_json::from_str::<Book>(t).ok()).unwrap_or_default())).unwrap_or_default()
}

pub(super) fn delivered(home: &Path, ch: &dyn RequestChannel) -> BTreeMap<String, Delivery> {
    book(home).get(ch.id()).cloned().unwrap_or_default()
}

fn keep(home: &Path, ch: &dyn RequestChannel, request: &str, d: Option<Delivery>) {
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let mut all = Book::clone(&book(home));
    let mine = all.entry(ch.id().into()).or_default();
    match d {
        Some(d) => drop(mine.insert(request.into(), d)),
        None => drop(mine.remove(request)),
    }
    let bytes = serde_json::to_vec_pretty(&all).unwrap_or_default();
    store::later(&status::state_dir(home).join(FILE), all, bytes);
}

/// Lets an answer count as a running change of the service, until it is dropped. None: the service closes.
type Begin = dyn Fn() -> Option<Box<dyn Any>> + Send + Sync;

struct Hub {
    home: PathBuf,
    over: AtomicBool,
    begin: Box<Begin>,
}

/// The channels of a running service.
pub(crate) struct Channels {
    hub: Arc<Hub>,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

impl Channels {
    pub fn start(home: &Path, begin: Box<Begin>) -> Channels {
        let all = adapters::providers().filter_map(|p| if let Registered::Channel(c) = p { Some(c) } else { None });
        Channels::of(home, all.collect(), begin)
    }

    pub(super) fn of(home: &Path, all: Vec<&'static dyn RequestChannel>, begin: Box<Begin>) -> Channels {
        let hub = Arc::new(Hub { home: home.into(), over: AtomicBool::new(false), begin });
        let threads = all.into_iter().map(|ch| {
            let hub = hub.clone();
            std::thread::spawn(move || supervise(&hub, ch))
        });
        Channels { threads: Mutex::new(threads.collect()), hub }
    }

    /// A message that is just being sent may take longer than this: then nobody waits for it.
    pub fn stop(&self) {
        self.hub.over.store(true, Ordering::SeqCst);
        wake();
        let until = Instant::now() + STOP;
        for t in self.threads.lock().unwrap_or_else(|e| e.into_inner()).drain(..) {
            while !t.is_finished() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }
}

/// The settings `ch` is to run with. Err: how it stands without.
fn wanted(home: &Path, ch: &dyn RequestChannel) -> Result<Setup, Connection> {
    let held = config::held(home).map_err(Connection::Unusable)?;
    if !provider::enabled(ch, &held.cfg) {
        return Err(Connection::Off);
    }
    let set = provider::values(ch, &held.cfg, None);
    set.usable(ch, &[]).map_err(Connection::Unusable)?;
    Ok(Setup { home: home.into(), set })
}

fn first_pause() -> Duration {
    Duration::from_millis(env("MU_CHANNEL_PAUSE_MS", PAUSE_MS))
}

fn supervise(hub: &Hub, ch: &'static dyn RequestChannel) {
    let mut pause = first_pause();
    let mut stuck = BTreeSet::new();
    loop {
        let before = changes();
        if hub.over.load(Ordering::SeqCst) {
            return;
        }
        let setup = match wanted(&hub.home, ch) {
            Ok(s) => s,
            Err(s) => {
                stands(&hub.home, ch, s, &mut stuck);
                wait(before, LONGEST);
                continue;
            }
        };
        let secrets = crate::credentials::changes(&hub.home, ch.id());
        let began = Instant::now();
        stands(&hub.home, ch, Connection::Connecting, &mut stuck);
        // an error of the program ends this connection, not MUTHUR
        let ended = catch_unwind(AssertUnwindSafe(|| {
            ch.connect(&setup).and_then(|link| {
                stands(&hub.home, ch, Connection::Connected, &mut stuck);
                connected(hub, ch, &*link, &setup, secrets, &mut stuck)
            })
        }))
        .unwrap_or_else(|_| Err(Failure::Again("an error in the program ended the connection".into())));
        let same = || !hub.over.load(Ordering::SeqCst) && crate::credentials::changes(&hub.home, ch.id()) == secrets && wanted(&hub.home, ch).as_ref() == Ok(&setup);
        let (now, until) = match ended {
            Ok(()) => continue,
            Err(Failure::Gone(why)) => (Connection::Unusable(why), None),
            Err(Failure::Again(why)) => {
                // it worked for a while: this is a new failure
                pause = if began.elapsed() > pause { first_pause() } else { (pause * 2).min(LONGEST) };
                (Connection::Trouble(why), Some(Instant::now() + pause))
            }
        };
        while same() && until.is_none_or(|t| Instant::now() < t) {
            let before = changes();
            stands(&hub.home, ch, now.clone(), &mut stuck);
            if same() {
                wait(before, until.map_or(LONGEST, |t| t.saturating_duration_since(Instant::now())));
            }
        }
    }
}

/// What a link reports to.
pub struct Ear<'a> {
    over: &'a AtomicBool,
    take: &'a (dyn Fn(&Response) -> Verdict + Sync),
}

impl<'a> Ear<'a> {
    pub fn new(over: &'a AtomicBool, take: &'a (dyn Fn(&Response) -> Verdict + Sync)) -> Ear<'a> {
        Ear { over, take }
    }
    /// The connection is to be closed.
    pub fn over(&self) -> bool {
        self.over.load(Ordering::SeqCst)
    }
    /// An answer arrived. It may take some seconds.
    pub fn hear(&self, a: &Response) -> Verdict {
        (self.take)(a)
    }
}

/// Deliver and listen until the connection breaks or is no longer wanted.
fn connected(hub: &Hub, ch: &'static dyn RequestChannel, link: &dyn Link, setup: &Setup, secrets: u64, stuck: &mut BTreeSet<String>) -> Result<(), Failure> {
    struct Ends<'a>(&'a AtomicBool);
    impl Drop for Ends<'_> {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
            wake();
        }
    }
    let over = AtomicBool::new(false);
    let take = |a: &Response| {
        let Some(_change) = (hub.begin)() else {
            return Verdict { recorded: false, text: "MUTHUR is closing. Nothing was recorded.".into() };
        };
        receive(&hub.home, ch, |id| delivered(&hub.home, ch).get(id).and_then(|d| d.head.clone()), a)
    };
    std::thread::scope(|s| {
        let listener = s.spawn(|| {
            let _ends = Ends(&over);
            link.listen(&Ear::new(&over, &take))
        });
        // also when this thread panics: the other one must not go on alone
        let ends = Ends(&over);
        let mut round = Round { place: ch.place(&setup.set), ..Default::default() };
        loop {
            let before = changes();
            let wants = || !hub.over.load(Ordering::SeqCst) && crate::credentials::changes(&hub.home, ch.id()) == secrets && wanted(&hub.home, ch).as_ref() == Ok(setup);
            if over.load(Ordering::SeqCst) || !wants() {
                break;
            }
            let next = round.pass(&hub.home, ch, link, stuck);
            stands(&hub.home, ch, round.trouble.clone().map_or(Connection::Connected, Connection::Trouble), stuck);
            wait(before, next);
        }
        let broke = over.load(Ordering::SeqCst);
        drop(ends);
        match listener.join() {
            Ok(Err(why)) if broke => Err(Failure::Again(why)),
            Ok(Ok(())) if broke => Err(Failure::Again("the connection ended".into())),
            Ok(_) => Ok(()),
            Err(p) => std::panic::resume_unwind(p),
        }
    })
}

/// What one connection remembers between its passes.
#[derive(Default)]
pub(super) struct Round {
    place: String,
    pause: Option<Duration>,
    not_before: Option<Instant>,
    pub trouble: Option<String>,
    /// The tokens of what cannot be delivered with these settings.
    refused: HashSet<String>,
}

impl Round {
    /// Bring the messages in line with the requests. Returns when to look again although nothing changed.
    pub fn pass(&mut self, home: &Path, ch: &dyn RequestChannel, link: &dyn Link, stuck: &mut BTreeSet<String>) -> Duration {
        if let Some(t) = self.not_before.filter(|t| Instant::now() < *t) {
            return t - Instant::now();
        }
        let mut look = LONGEST;
        let mut trouble = None;
        match ledger::load(home) {
            Err(e) => trouble = Some(e),
            Ok(all) => {
                for (id, d) in delivered(home, ch) {
                    let r = all.iter().find(|r| r.id == id).cloned().or_else(|| ledger::departed(home, &id));
                    let Some(r) = r else {
                        keep(home, ch, &id, None);
                        continue;
                    };
                    if let Err(e) = follow(home, ch, link, &r, d, &self.place) {
                        trouble = Some(e);
                    }
                }
                let done = delivered(home, ch);
                for r in all.iter().filter(|r| r.to_user() && r.state() == State::Pending && !done.contains_key(&r.id)) {
                    let pr = seen(home, r);
                    if let Some(left) = r.is_merge_request().then(|| head_wait(r)).flatten().filter(|_| pr.is_none()) {
                        look = look.min(left);
                        continue;
                    }
                    let n = notice(r, pr.as_ref(), ch.abilities());
                    if self.refused.contains(&n.token) {
                        continue;
                    }
                    match link.deliver(&n) {
                        Ok(reference) => {
                            stuck.remove(&r.id);
                            keep(home, ch, &r.id, Some(delivery(reference, &self.place, &n, pr.as_ref())));
                        }
                        Err(Failure::Again(why)) => trouble = Some(why),
                        Err(Failure::Gone(why)) => {
                            hook::log(home, &format!("{}: {} was not delivered: {why}", ch.id(), r.id));
                            self.refused.insert(n.token);
                            stuck.insert(r.id.clone());
                        }
                    }
                }
            }
        }
        let pause = trouble.is_some().then(|| self.pause.map_or_else(first_pause, |p| (p * 2).min(LONGEST)));
        (self.pause, self.not_before, self.trouble) = (pause, pause.map(|p| Instant::now() + p), trouble);
        pause.unwrap_or(look)
    }
}

/// How much longer to wait for the window to read the pull request of `r`.
fn head_wait(r: &Request) -> Option<Duration> {
    let asked = r.asked_at.parse::<jiff::Timestamp>().ok()?.as_second();
    let left = asked + env("MU_HEAD_WAIT_SECS", HEAD_SECS) as i64 - jiff::Timestamp::now().as_second();
    (left > 0).then(|| Duration::from_secs(left as u64))
}

fn delivery(reference: String, place: &str, n: &Notice, pr: Option<&Seen>) -> Delivery {
    let shown = format!("{:x}", Sha256::digest(format!("{n:?}").as_bytes()));
    Delivery { reference, place: place.into(), token: n.token.clone(), shown, head: pr.and_then(|s| s.head.clone().ok()) }
}

/// Bring the delivered message `d` in line with its request `r`. Err: not now, and why.
fn follow(home: &Path, ch: &dyn RequestChannel, link: &dyn Link, r: &Request, d: Delivery, place: &str) -> Result<(), String> {
    let (can, over) = (ch.abilities(), r.state() != State::Pending);
    let pr = seen(home, r);
    if !over && d.place != place {
        // the settings name another place now: it is delivered there. The old message says so if it still can.
        if can.edits {
            let mut n = notice(r, pr.as_ref(), can);
            (n.offers, n.elsewhere, n.over) = (vec![], None, Some("This request was moved to another place.".into()));
            n.fit(can.shows);
            link.update(&d.reference, &n).ok();
        }
        keep(home, ch, &r.id, None);
        return Ok(());
    }
    if !over && r.is_merge_request() && pr.is_none() {
        // not read again since the start: nothing new is known
        return Ok(());
    }
    let n = notice(r, pr.as_ref(), can);
    let new = delivery(d.reference.clone(), &d.place, &n, pr.as_ref());
    if !over && new == d {
        return Ok(());
    }
    if can.edits {
        match link.update(&d.reference, &n) {
            Ok(()) => {}
            Err(Failure::Again(why)) => return Err(why),
            Err(Failure::Gone(why)) => {
                hook::log(home, &format!("{}: the message of {} is gone: {why}", ch.id(), r.id));
                // delivered again when it is still open
                keep(home, ch, &r.id, None);
                return Ok(());
            }
        }
    } else if !over && new.token != d.token {
        // the old message can no longer answer it, and a new one takes its place
        keep(home, ch, &r.id, None);
        return Ok(());
    }
    // over: without edits nobody is told, and a late answer hears it
    keep(home, ch, &r.id, (!over).then_some(new));
    Ok(())
}
