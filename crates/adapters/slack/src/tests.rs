//! The adapter against a Slack on this computer (`fake.rs`): the contract of every channel, the connection, and a running service
//! whose requests are answered there. Nothing here reaches the real Slack.
pub mod fake;

use super::*;
use fake::{buttons, reads, until, Fake, Posted, APP, BOT, PLACE};
use mu_core::adapters::{install, Adapters};
use mu_core::channel::{standings, Answer, Connection, Offer, Response, Seen, Verdict};
use mu_core::desktop::{Instruction, Target};
use mu_core::inbox::{self, Action};
use mu_core::ledger::Request;
use mu_core::provider::values;
use mu_core::service::Service;
use mu_mock_adapters::contract::{request_channel, OtherEnd};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{MutexGuard, OnceLock};

const HEAD: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa1";
const NEXT: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb2";
const HUSH: &str = "hush";

/// The Slack of the installed adapter; the services in these tests share it, one at a time.
fn installed() -> &'static (Fake, Slack) {
    static ONE: OnceLock<(Fake, Slack)> = OnceLock::new();
    let one = ONE.get_or_init(|| {
        let f = Fake::start();
        std::env::set_var("MU_CHANNEL_PAUSE_MS", "20");
        std::env::set_var("MU_HEAD_WAIT_SECS", "0");
        std::env::set_var("MU_PERMIT_TOLD_SECS", "0");
        let api = f.api;
        (f, Slack { api })
    });
    static SET: OnceLock<()> = OnceLock::new();
    SET.get_or_init(|| {
        install(Adapters {
            agents: &[&mu_mock_adapters::MockAgent],
            hosts: &[&mu_github::GitHub],
            tasks: &[&mu_mock_adapters::MockTasks],
            default_tasks: &mu_mock_adapters::MockTasks,
            channels: Box::leak(Box::new([&one.1 as &dyn RequestChannel])),
        })
    });
    one
}

fn folder(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("mu-slack-{tag}-{}", std::process::id()));
    std::fs::remove_dir_all(&d).ok();
    std::fs::create_dir_all(d.join("state")).unwrap();
    d
}

/// The two tokens in the computer's credential store; removed again at the end.
struct Entered(PathBuf);

/// None: a computer without a keyring.
fn enter(home: &Path) -> Option<Entered> {
    installed();
    for (field, value) in [("app_token", APP), ("bot_token", BOT)] {
        match credentials::put(home, "slack", field, Some(&Secret::new(value.into()))) {
            Err(e) if cfg!(not(windows)) => {
                assert!(e.contains("Secret Service"), "{e}");
                return None;
            }
            r => r.unwrap(),
        }
    }
    Some(Entered(home.into()))
}

impl Drop for Entered {
    fn drop(&mut self) {
        for f in ["app_token", "bot_token"] {
            credentials::put(&self.0, "slack", f, None).ok();
        }
    }
}

fn setting(users: &[&str]) -> Value {
    json!({"enabled": true, "workspace": "T1", "channel": PLACE, "users": users})
}

fn setup(slack: &Slack, home: &Path) -> Setup {
    Setup { home: home.into(), set: values(slack, &json!({"providers": {"slack": setting(&["U1", "U2"])}}), None) }
}

/// The people in a channel of their own Slack.
struct People(Fake);

impl OtherEnd for People {
    fn sees(&self) -> String {
        self.0.state().messages.iter().map(|m| reads(&m.body)).collect()
    }
    fn answers(&self, who: &str, n: &Notice, a: &Answer) {
        let who = format!("T1/{who}");
        let m = self.0.message(&n.request).unwrap();
        match a {
            Answer::Approve => drop(self.0.press(&who, &m, "Approve")),
            Answer::Reject => drop(self.0.press(&who, &m, "Reject")),
            Answer::Option(k) => drop(self.0.press(&who, &m, k)),
            Answer::Text(t) => self.0.write(&who, &m, t),
        }
    }
    fn told(&self, who: &str) -> Option<String> {
        self.0.state().told.iter().rfind(|t| t.0 == who).map(|t| t.1.clone())
    }
}

#[test]
fn slack_keeps_the_channel_contract() {
    let home = folder("contract");
    std::fs::create_dir_all(home.join("other")).unwrap();
    let Some(_entered) = enter(&home) else { return };
    let f = Fake::start();
    let slack = Slack { api: f.api };
    request_channel(&slack, &setup(&slack, &home), &People(f.clone()), ["U1", "U2"], &[HUSH]);
    assert_eq!(f.state().wrong, Vec::<String>::new());
}

#[test]
fn settings_that_cannot_work_are_named() {
    for (field, good, bad) in [
        ("app_token", "xapp-1", "xoxb-1"),
        ("bot_token", "xoxb-1", "xapp-1"),
        ("workspace", "T0123", "my-team"),
        ("channel", "C0123", "#general"),
        ("channel", "G0123", "D0123"),
        ("users", "U0123", "@me"),
        ("users", "T9/W0123", "U0123/T9"),
    ] {
        let f = mu_core::provider::field(&SLACK, field).unwrap();
        assert!(f.parse(good).is_ok(), "{good}");
        assert!(!f.parse(bad).unwrap_err().contains(bad), "{bad}");
    }
    let set = values(&SLACK, &json!({"providers": {"slack": setting(&["U1", "T9/U1"])}}), None);
    assert_eq!(SLACK.answerers(&set), ["T1/U1", "T9/U1"], "the same number in another workspace is somebody else");
}

/// What Slack refuses for good waits for other settings; everything else is tried again. No error says what was sent.
#[test]
fn trouble_is_told_apart_and_gives_nothing_away() {
    let home = folder("trouble");
    let Some(_entered) = enter(&home) else { return };
    let f = Fake::start();
    let slack = Slack { api: f.api };
    let (set, other) = (setup(&slack, &home), json!({"providers": {"slack": {"workspace": "T2", "channel": PLACE, "users": ["U1"]}}}));
    let with = |method: &str, trouble: &str| {
        f.state().trouble = [(method.to_string(), trouble.to_string())].into();
        slack.connect(&set).err().unwrap_or_else(|| panic!("{method} {trouble}"))
    };
    let mut met = vec![];
    for (method, trouble) in [("auth.test", "invalid_auth"), ("auth.test", "token_revoked"), ("apps.connections.open", "not_allowed_token_type")] {
        let e = with(method, trouble);
        assert!(matches!(&e, Failure::Gone(w) if w.contains(trouble) && w.contains("token")), "{e:?}");
        met.push(e);
    }
    for (method, trouble) in [("auth.test", "500"), ("auth.test", "garbage"), ("apps.connections.open", "internal_error"), ("apps.connections.open", "missing_scope")] {
        let e = with(method, trouble);
        assert!(matches!(e, Failure::Again(_)), "{e:?}");
        met.push(e);
    }
    f.state().trouble.clear();
    let e = slack.connect(&Setup { set: values(&slack, &other, None), ..set.clone() }).err().unwrap();
    assert!(matches!(&e, Failure::Gone(w) if w.contains("another workspace")), "{e:?}");
    met.push(e);
    let nobody = Slack { api: "http://127.0.0.1:9/api" };
    let e = nobody.connect(&set).err().unwrap();
    assert!(matches!(e, Failure::Again(_)), "{e:?}");
    met.push(e);
    let met = format!("{met:?}");
    assert!(!met.contains(HUSH) && !met.contains("127.0.0.1") && !met.contains("xox"), "{met}");

    // asked for patience: Slack is left alone until then
    let e = with("auth.test", "429");
    assert!(matches!(&e, Failure::Again(w) if w.contains("fewer")), "{e:?}");
    f.state().trouble.clear();
    let web = Web::new(f.api).unwrap();
    let bot = Secret::new(BOT.into());
    f.state().trouble = [("auth.test".to_string(), "429".to_string())].into();
    web.call("auth.test", &bot, &json!({})).unwrap_err();
    f.state().trouble.clear();
    assert!(web.call("auth.test", &bot, &json!({})).is_err(), "too early");
    std::thread::sleep(Duration::from_millis(1100));
    web.call("auth.test", &bot, &json!({})).unwrap();
}

/// Lets the threads of a test end, also when a check fails.
struct Ends<'a>(&'a AtomicBool, &'a AtomicBool);

impl Drop for Ends<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
        self.1.store(false, Ordering::SeqCst);
    }
}

/// While Slack says nothing, a look for the next message ends by itself: only so MUTHUR notices a dead line and can close one.
#[test]
fn a_silent_connection_holds_nothing_up() {
    let home = folder("silent");
    let Some(_entered) = enter(&home) else { return };
    let f = Fake::start();
    let slack = Slack { api: f.api };
    let link = slack.connect(&setup(&slack, &home)).unwrap();
    let over = AtomicBool::new(false);
    let take = |_: &Response| Verdict { recorded: false, text: "nobody answers".into() };
    std::thread::scope(|s| {
        let listener = s.spawn(|| link.listen(&Ear::new(&over, &take)));
        std::thread::sleep(Duration::from_millis(600));
        assert!(!listener.is_finished(), "silence is no reason to end");
        over.store(true, Ordering::SeqCst);
        let t = Instant::now();
        // before the check, which would wait for ever for a listener that hangs
        while !listener.is_finished() && t.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(5));
        }
        let ended = listener.is_finished();
        f.cut();
        assert!(ended, "it still waits for Slack");
    });
}

/// Slack ends connections by itself: the next one is open before the old one goes. Each thing that arrives is acknowledged at
/// once, also while an earlier answer is still being recorded.
#[test]
fn the_connection_is_renewed_and_every_answer_acknowledged() {
    let home = folder("line");
    let Some(_entered) = enter(&home) else { return };
    let f = Fake::start();
    let slack = Slack { api: f.api };
    let link = slack.connect(&setup(&slack, &home)).unwrap();
    let n = Notice {
        request: "r7".into(),
        token: "r7-1".into(),
        asks: "approval",
        project: "shop".into(),
        task: None,
        title: "Post it?".into(),
        text: "x".into(),
        details: vec![],
        links: vec![],
        offers: vec![Offer::Approve { confirm: false }, Offer::Text(200)],
        elsewhere: None,
        over: None,
    };
    link.deliver(&n).unwrap();
    let m = f.message("r7").unwrap();
    let (over, slow) = (AtomicBool::new(false), AtomicBool::new(true));
    let heard: Mutex<Vec<Response>> = Mutex::default();
    let take = |a: &Response| {
        while slow.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(2));
        }
        heard.lock().unwrap().push(a.clone());
        Verdict { recorded: true, text: "Recorded.".into() }
    };
    std::thread::scope(|s| {
        let _ends = Ends(&over, &slow);
        let listener = s.spawn(|| link.listen(&Ear::new(&over, &take)));
        let (a, b) = (f.press("T1/U1", &m, "Approve"), f.press("T1/U1", &m, "Approve"));
        until("both are acknowledged", || f.state().acknowledged == [a.clone(), b.clone()]);
        assert!(heard.lock().unwrap().is_empty());
        slow.store(false, Ordering::SeqCst);
        until("both are heard", || heard.lock().unwrap().len() == 2);

        f.says(json!({"type": "disconnect", "reason": "warning"}));
        until("the next connection", || f.state().opened == 2);
        f.press("T1/U1", &m, "Approve");
        until("the answer over the next one", || heard.lock().unwrap().len() == 3);
        until("all three were told", || f.state().told.len() == 3);
        let told = f.told("U1", || {
            let mut elsewhere = m.clone();
            elsewhere.channel = "C9".into();
            f.press("T1/U1", &elsewhere, "Approve");
        });
        assert!(told.contains("not in the channel"), "{told}");
        // a click that came too late to open its form
        f.state().trouble = [("views.open".to_string(), "expired_trigger_id".to_string())].into();
        let told = f.told("U1", || drop(f.press("T1/U1", &m, "Answer in your own words")));
        assert!(told.contains("could not be opened"), "{told}");
        f.state().trouble.clear();
        let told = f.told("U5", || drop(f.press("T8/U5", &m, "Approve")));
        assert!(told.contains("T8/U5"), "who is not on the list learns their own name: {told}");
        assert_eq!(heard.lock().unwrap().len(), 4);

        f.cut();
        until("the end", || listener.is_finished());
        assert!(listener.join().unwrap().is_err());
    });

    over.store(false, Ordering::SeqCst);
    let link = slack.connect(&setup(&slack, &home)).unwrap();
    std::thread::scope(|s| {
        let _ends = Ends(&over, &slow);
        let listener = s.spawn(|| link.listen(&Ear::new(&over, &take)));
        f.says(json!({"type": "disconnect", "reason": "link_disabled"}));
        until("the end", || listener.is_finished());
        assert!(listener.join().unwrap().unwrap_err().contains("switched off"));
    });
    assert_eq!(f.state().wrong, Vec::<String>::new());
}

/// A running MUTHUR with requests that wait, connected to the Slack of `installed`.
struct Served {
    home: PathBuf,
    f: &'static Fake,
    service: Option<Service>,
    _entered: Entered,
    _one: MutexGuard<'static, ()>,
}

fn request(id: &str, kind: &str, more: Value) -> Value {
    let mut r = json!({"id": id, "kind": kind, "ref": "", "project": "shop", "phase": "awaiting", "revision": 1, "asked_at": "2026-12-26T10:00:00Z", "binding": null});
    more.as_object().unwrap().iter().for_each(|(k, v)| r[k] = v.clone());
    r
}

fn question(id: &str) -> Value {
    request(
        id,
        "decision",
        json!({"subject": {"kind": "question", "title": format!("Colour of {id}?"), "context": "Both *fit*.", "options": [{"key": "A", "label": "Blue"}, {"key": "B", "label": "Red"}], "recommended": "B"}}),
    )
}

fn approval(id: &str) -> Value {
    request(id, "approval", json!({"binding": {"approved": false, "scope": "post: X-1"}, "subject": {"kind": "approval", "title": "Post it?", "context": "The text."}}))
}

fn merge(id: &str) -> Value {
    request(id, "approval", json!({"ref": "acme/shop#7", "binding": {"operation": "merge", "approved": false, "requested": true}, "subject": {"kind": "pr-review", "title": "acme/shop#7"}}))
}

fn call(id: &str, command: &str) -> Value {
    request(id, "permission", json!({"ref": "s1", "digest": "d1", "subject": {"kind": "permission", "prompt": false, "tool": "Bash", "text": command, "reason": "Not on the list", "allowable": true}}))
}

impl Served {
    fn new(tag: &str, requests: &[Value]) -> Option<Served> {
        static ONE: Mutex<()> = Mutex::new(());
        let one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let f = &installed().0;
        let home = folder(tag);
        std::env::set_var("MU_HOME", &home);
        std::env::set_var("MU_MOCK_DIR", &home);
        {
            let mut st = f.state();
            (st.messages, st.told, st.trouble) = Default::default();
            st.wrong.clear();
        }
        std::fs::write(home.join("state/actions.json"), json!({"counter": 90, "actions": requests}).to_string()).unwrap();
        let entered = enter(&home)?;
        let s = Served { home, f, service: None, _entered: entered, _one: one };
        s.settings(setting(&["U1"]));
        Some(s)
    }
    /// Only while the service does not run.
    fn settings(&self, slack: Value) {
        assert!(self.service.is_none());
        // the next start reads it from the disk, as a new process does
        mu_core::store::forget(&self.home);
        std::fs::write(self.home.join("projects.yaml"), json!({"timezone": "UTC", "projects": [], "merge_methods": {"acme/shop": "squash"}, "providers": {"slack": slack}}).to_string()).unwrap();
    }
    fn start(&mut self) {
        self.service = Some(Service::start(&self.home).unwrap_or_else(|_| panic!("the service starts")));
    }
    fn stop(&mut self) {
        assert!(self.service.take().unwrap().stop(Duration::from_secs(20)));
    }
    fn does(&self, what: Instruction) {
        self.service.as_ref().unwrap().instruct(what).unwrap();
    }
    fn saved(&self, id: &str) -> Value {
        // the service writes a little later
        let v: Value = serde_json::from_str(&std::fs::read_to_string(self.home.join("state/actions.json")).unwrap()).unwrap();
        v["actions"].as_array().unwrap().iter().find(|r| r["id"] == id).unwrap_or(&Value::Null).clone()
    }
    fn answers_in_the_app(&self, id: &str, words: &str) {
        self.does(Instruction::Respond(Target::item(&inbox::question_item(&Request::from_json(&self.saved(id)))), Action::Comment(words.into())));
    }
    fn delivered(&self, id: &str) -> Posted {
        until(&format!("{id} is delivered"), || self.f.message(id).is_some());
        self.f.message(id).unwrap()
    }
    /// The message of `id` says that it is over and can no longer be answered.
    fn ends(&self, id: &str, how: &str) {
        until(&format!("the message of {id} ends"), || self.f.message(id).is_some_and(|m| buttons(&m.body).is_empty()));
        let m = self.f.message(id).unwrap();
        assert!(reads(&m.body).contains(how), "{}", reads(&m.body));
        assert_eq!(self.f.about(id).len(), 1, "{id} has one message");
    }
    fn stands(&self) -> Connection {
        standings(&self.home).into_iter().find(|(id, _)| *id == "slack").map_or(Connection::Connecting, |(_, s)| s.connection)
    }
    /// Close, and look through everything that was written.
    fn close(mut self, private: &[&str]) {
        if self.service.is_some() {
            self.stop();
        }
        for f in std::fs::read_dir(self.home.join("state")).unwrap().flatten().map(|f| f.path()).filter(|f| f.is_file()) {
            let text = String::from_utf8_lossy(&std::fs::read(&f).unwrap()).into_owned();
            assert!(!text.contains(HUSH), "{}", f.display());
            if f.extension().is_some_and(|x| x == "log") {
                assert!(private.iter().all(|p| !text.contains(p)), "{}: {text}", f.display());
            }
        }
        assert_eq!(self.f.state().wrong, Vec::<String>::new());
    }
}

/// The service that ran last still holds the file when a check fails: do not leave it running for the next test.
impl Drop for Served {
    fn drop(&mut self) {
        if let Some(s) = self.service.take() {
            s.stop(Duration::from_secs(5));
        }
    }
}

#[test]
fn every_kind_of_request_is_answered_in_slack() {
    let Some(mut s) = Served::new("kinds", &[question("r1"), question("r2"), approval("r3"), approval("r4"), approval("r5"), merge("r6"), call("r7", "npm i"), call("r8", "npm t")]) else { return };
    s.start();
    s.does(Instruction::PullRequestSeen("acme/shop#7".into(), Seen { title: "The page".into(), head: Ok(HEAD.into()) }));
    let all: Vec<Posted> = (1..=8).map(|n| s.delivered(&format!("r{n}"))).collect();
    let shows = |n: usize, parts: &[&str], labels: &[&str]| {
        let m = s.f.message(&format!("r{n}")).unwrap();
        parts.iter().for_each(|p| assert!(reads(&m.body).contains(p), "'{p}' is missing in {}", reads(&m.body)));
        assert_eq!(buttons(&m.body).iter().map(|b| b["text"]["text"].as_str().unwrap().to_string()).collect::<Vec<_>>(), labels);
    };
    const WORDS: &str = "Answer in your own words";
    shows(1, &["Question r1", "shop", "Colour of r1?", "Both *fit*.", "A) Blue", "B) Red (recommended)"], &["A", "B", WORDS]);
    shows(3, &["Approval r3", "Post it?", "The text.", "post: X-1"], &["Approve", "Reject", WORDS]);
    until("the head", || reads(&s.f.message("r6").unwrap().body).contains(HEAD));
    shows(6, &["Approve a merge r6", "The page", "https://github.com/acme/shop/pull/7"], &["Approve"]);
    shows(7, &["Permission r7", "npm i", "Bash", "Not on the list"], &["Approve", "Reject"]);

    let recorded = |id: &str, act: &dyn Fn(&Posted)| {
        let m = s.f.message(id).unwrap();
        let told = s.f.told("U1", || act(&m));
        assert!(told.starts_with("Recorded."), "{id}: {told}");
    };
    let press = |id: &str, label: &str| recorded(id, &|m| drop(s.f.press("T1/U1", m, label)));
    let write = |id: &str, words: &str| recorded(id, &|m| s.f.write("T1/U1", m, words));
    press("r1", "A");
    write("r2", "dark <green> & *bold*,\nplease");
    press("r3", "Approve");
    press("r4", "Reject");
    write("r5", "Not \"yet\"");
    press("r6", "Approve");
    press("r7", "Approve");
    press("r8", "Reject");
    for (n, how) in [(1, "Slack"), (2, "dark <green> & *bold*"), (3, "Slack"), (4, "Slack"), (5, "Not \"yet\""), (6, "Slack"), (7, "allow once"), (8, "Slack")] {
        s.ends(&format!("r{n}"), how);
    }
    // the same click once more, on the message as it was
    let told = s.f.told("U1", || drop(s.f.press("T1/U1", &all[0], "B")));
    assert!(told.contains("answered already"), "{told}");
    s.stop();

    let response = |id: &str| s.saved(id)["response"].as_str().unwrap_or_default().to_string();
    assert_eq!(response("r2"), "User: dark <green> & *bold*,\nplease");
    assert!(response("r1").contains("Blue") && response("r5").contains("Not \"yet\""), "{} {}", response("r1"), response("r5"));
    assert_eq!((s.saved("r3")["binding"]["approved"] == true, s.saved("r4")["binding"]["approved"] == true, s.saved("r5")["binding"]["approved"] == true), (true, false, false));
    assert_eq!((s.saved("r6")["sha"].as_str(), s.saved("r6")["binding"]["approved"] == true), (Some(HEAD), true));
    assert_eq!((response("r7"), response("r8")), ("User: allow once".into(), "User: no".into()));
    for n in 1..=8 {
        assert_eq!(s.saved(&format!("r{n}"))["recorded_by"], "slack", "r{n}");
    }
    s.close(&["green", "npm", "Colour"]);
}

#[test]
fn strangers_and_stale_messages_change_nothing() {
    let Some(mut s) = Served::new("stale", &[question("r1"), merge("r2"), merge("r3")]) else { return };
    // r3 is about another pull request, which nobody read: it is shown and cannot be approved here
    let file = s.home.join("state/actions.json");
    std::fs::write(&file, std::fs::read_to_string(&file).unwrap().replacen("acme/shop#7", "acme/shop#8", 4).replacen("acme/shop#8", "acme/shop#7", 2)).unwrap();
    s.start();
    let seen = |head: &str| Instruction::PullRequestSeen("acme/shop#7".into(), Seen { title: "The page".into(), head: Ok(head.into()) });
    s.does(seen(HEAD));
    until("the first head", || s.f.message("r2").is_some_and(|m| reads(&m.body).contains(HEAD)));
    let (one, old) = (s.delivered("r1"), s.delivered("r2"));
    let blind = s.delivered("r3");
    assert!(buttons(&blind.body).is_empty() && reads(&blind.body).contains("has not read"), "{}", reads(&blind.body));

    // the same number in another workspace, and somebody else in this one
    for who in ["T2/U1", "T1/U2"] {
        let user = who.split_once('/').unwrap().1;
        let told = s.f.told(user, || drop(s.f.press(who, &one, "A")));
        assert!(told.contains("not among those") && told.contains(who), "{told}");
        let told = s.f.told(user, || s.f.write(who, &one, "pink"));
        assert!(told.contains("not among those"), "{told}");
    }
    // a form that somebody else sends
    s.f.press("T1/U1", &one, "Answer in your own words");
    until("the form", || s.f.last_view().is_some_and(|v| v["private_metadata"].as_str().unwrap().contains("T1/U1")));
    s.f.submit("U2", s.f.last_view().unwrap(), "pink");

    // a new version: the message changes, and the old button is worth nothing
    s.does(seen(NEXT));
    until("the new head", || reads(&s.f.message("r2").unwrap().body).contains(NEXT));
    let told = s.f.told("U1", || drop(s.f.press("T1/U1", &old, "Approve")));
    assert!(told.contains("has changed"), "{told}");
    assert_eq!(s.f.about("r2").len(), 1, "the same message");
    // it was closed: the request is withdrawn
    s.does(Instruction::PullRequestOver("acme/shop#7".into(), false));
    s.ends("r2", "No longer open");
    let told = s.f.told("U1", || drop(s.f.press("T1/U1", &old, "Approve")));
    assert!(told.contains("no longer open"), "{told}");
    s.stop();
    assert_eq!(s.saved("r1")["phase"], "awaiting");
    assert_eq!(s.saved("r3")["phase"], "awaiting");
    s.close(&["pink"]);
}

/// MUTHUR is closed and opened, the connection breaks, Slack is down: no request is lost, sent twice or held up.
#[test]
fn nothing_is_lost_when_muthur_or_slack_goes_away() {
    let Some(mut s) = Served::new("away", &[question("r1"), question("r2"), question("r3"), question("r4")]) else { return };
    s.f.state().trouble = [("chat.postMessage".to_string(), "500".to_string())].into();
    s.start();
    until("the trouble shows", || matches!(s.stands(), Connection::Trouble(_)));
    s.answers_in_the_app("r1", "black");
    s.f.state().trouble.clear();
    for id in ["r2", "r3", "r4"] {
        s.delivered(id);
    }
    // r1 was over before Slack was back. A pass that had begun may still show it, and corrects it at once.
    let early = s.f.message("r1").is_some();
    if early {
        s.ends("r1", "black");
    }
    let before = s.delivered("r2");

    // the connection breaks: a new one by itself, and no message twice. What is pressed in between is lost, the request
    // stays open and its button works afterwards. If Slack does repeat it, it counts once.
    let n = s.f.state().opened;
    s.f.state().trouble = [("apps.connections.open".to_string(), "500".to_string())].into();
    s.f.cut();
    until("the trouble shows", || matches!(s.stands(), Connection::Trouble(_)));
    s.f.press("T1/U1", &before, "B");
    s.f.state().trouble.clear();
    until("a new connection", || s.f.state().opened > n && s.stands() == Connection::Connected);
    assert!(!buttons(&s.f.message("r2").unwrap().body).is_empty(), "the lost answer changed nothing");
    assert!(s.f.told("U1", || drop(s.f.press("T1/U1", &before, "A"))).starts_with("Recorded."));
    assert!(s.f.told("U1", || s.f.repeats()).contains("answered already"));
    s.ends("r2", "Slack");

    // closed: what is answered meanwhile is lost, and the message still works afterwards
    s.stop();
    let n = s.f.state().opened;
    s.start();
    until("it is connected again", || s.f.state().opened > n && s.stands() == Connection::Connected);
    assert!(s.f.told("U1", || s.f.write("T1/U1", &s.f.message("r3").unwrap(), "white")).starts_with("Recorded."));
    s.ends("r3", "white");
    // an answer in the app, while Slack does not take changes at first
    s.f.state().trouble = [("chat.update".to_string(), "500".to_string())].into();
    s.answers_in_the_app("r4", "grey");
    until("the trouble shows", || matches!(s.stands(), Connection::Trouble(_)));
    assert!(s.f.told("U1", || drop(s.f.press("T1/U1", &s.f.message("r4").unwrap(), "A"))).contains("answered already"));
    s.f.state().trouble.clear();
    s.ends("r4", "grey");
    assert_eq!(s.f.state().messages.len(), 3 + usize::from(early));
    s.stop();
    assert_eq!((s.saved("r1")["recorded_by"].as_str(), s.saved("r4")["response"].as_str()), (Some("app"), Some("User: grey")));
    assert!(s.saved("r2")["response"].as_str().unwrap().contains("Blue"), "{}", s.saved("r2")["response"]);
    s.close(&["black", "white", "grey"]);
}

#[test]
fn without_usable_settings_only_the_app_answers() {
    let Some(mut s) = Served::new("settings", &[question("r1"), question("r2")]) else { return };
    let mut off = setting(&["U1"]);
    off["enabled"] = json!(false);
    let mut wrong = setting(&["U1"]);
    wrong["channel"] = json!("#general");
    let mut foreign = setting(&["U1"]);
    foreign["workspace"] = json!("T2");
    let mut nobody = setting(&[]);
    nobody["users"] = json!([]);
    for (what, set, says) in [("off", off, ""), ("wrong", wrong, "must be an ID"), ("foreign", foreign, "another workspace"), ("nobody", nobody, "users"), ("none", json!({}), "")] {
        s.settings(set);
        s.start();
        until(what, || match s.stands() {
            Connection::Off => says.is_empty(),
            // the state of the start before may still show for a moment
            Connection::Unusable(why) => {
                assert!(!why.contains(HUSH), "{what}: {why}");
                !says.is_empty() && why.contains(says)
            }
            _ => false,
        });
        assert!(s.f.state().messages.is_empty(), "{what}");
        if what == "wrong" {
            s.answers_in_the_app("r1", "black");
        }
        s.stop();
    }
    // a token that Slack refuses: the user is told, with the reason
    s.settings(setting(&["U1"]));
    s.f.state().trouble = [("auth.test".to_string(), "invalid_auth".to_string())].into();
    s.start();
    let shown = || mu_core::provider::views(&s.home, None).unwrap().into_iter().find(|v| v.id == "slack").unwrap();
    until("the reason shows", || matches!(shown().connection, Some(Connection::Unusable(why)) if why == "Slack refuses the bot token (invalid_auth)"));
    assert!(!serde_json::to_string(&shown()).unwrap().contains(HUSH));
    s.f.state().trouble.clear();
    s.stop();
    // another place: the open request follows, and the old message says so
    s.settings(setting(&["U1"]));
    s.start();
    s.delivered("r2");
    s.stop();
    let mut moved = setting(&["U1"]);
    moved["channel"] = json!("C2");
    s.settings(moved);
    s.start();
    until("the message in the other channel", || s.f.about("r2").len() == 2);
    let all = s.f.about("r2");
    assert!(buttons(&all[0].body).is_empty() && reads(&all[0].body).contains("moved") && all[1].channel == "C2" && !buttons(&all[1].body).is_empty());
    s.stop();
    assert_eq!((s.saved("r1")["response"].as_str(), s.saved("r2")["phase"].as_str()), (Some("User: black"), Some("awaiting")));
    s.close(&["black"]);
}
