//! The rules for every channel, against two that differ in everything a channel may lack: one with controls that can be
//! changed, and one that only passes words on.
use super::run::{delivered, Channels};
use super::*;
use crate::ledger::Phase;
use crate::provider::{Field, Icon, Kind};
use serde_json::Value;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, MutexGuard};
use std::time::{Duration, Instant};

const HEAD: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa1";
const NEXT: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb2";
const PR: &str = "acme/web#7";
const FULL: Abilities = Abilities { decides: true, confirms: true, edits: true, shows: 1000, writes: 200 };
const WORDS: Abilities = Abilities { decides: false, confirms: false, edits: false, shows: 1000, writes: 200 };

#[derive(Default)]
struct Outside {
    /// Every message, as it shows now. None: somebody deleted it.
    messages: Vec<Option<Notice>>,
    updates: usize,
    /// What the next attempts to deliver or update meet.
    failing: Vec<Failure>,
    answers: Vec<Response>,
    verdicts: Vec<Verdict>,
    broken: bool,
}

struct Fake {
    can: Abilities,
    out: Arc<Mutex<Outside>>,
    connects: AtomicUsize,
}

impl Fake {
    fn new(can: Abilities) -> &'static Fake {
        Box::leak(Box::new(Fake { can, out: Arc::default(), connects: AtomicUsize::new(0) }))
    }
    fn out(&self) -> MutexGuard<'_, Outside> {
        self.out.lock().unwrap()
    }
    fn shown(&self) -> Vec<Notice> {
        self.out().messages.iter().flatten().cloned().collect()
    }
    /// Answer over the connection and wait for the verdict.
    fn says(&self, who: &str, token: &str, answer: Answer) -> Verdict {
        let n = self.out().verdicts.len();
        self.out().answers.push(Response { token: token.into(), who: who.into(), answer });
        until(|| self.out().verdicts.len() > n);
        let v = self.out().verdicts[n].clone();
        v
    }
}

impl Provider for Fake {
    fn id(&self) -> &'static str {
        "fake"
    }
    fn name(&self) -> &'static str {
        "Fake"
    }
    fn icon(&self) -> Icon {
        Icon { png: &[], tint: false }
    }
    fn settings(&self) -> &'static [Field] {
        const F: &[Field] = &[Field::new("people", "People", "", Kind::Choices { options: &[], other: true }), Field::new("place", "Place", "", Kind::Text).required()];
        F
    }
    fn on_at_first(&self) -> bool {
        false
    }
}

impl RequestChannel for Fake {
    fn abilities(&self) -> Abilities {
        self.can
    }
    fn answerers(&self, set: &Values) -> Vec<String> {
        set.list("people").into_iter().map(String::from).collect()
    }
    fn place(&self, set: &Values) -> String {
        set.text("place").unwrap_or_default().into()
    }
    fn connect(&self, setup: &Setup) -> Result<Box<dyn Link>, Failure> {
        self.connects.fetch_add(1, Ordering::SeqCst);
        match setup.set.text("place") {
            Some("nowhere") => Err(Failure::Gone("there is no such place".into())),
            _ => Ok(Box::new(Line(self.can, self.out.clone()))),
        }
    }
}

struct Line(Abilities, Arc<Mutex<Outside>>);

impl Link for Line {
    fn deliver(&self, n: &Notice) -> Result<String, Failure> {
        let mut o = self.1.lock().unwrap();
        if let Some(f) = o.failing.pop() {
            return Err(f);
        }
        o.messages.push(Some(n.clone()));
        Ok(format!("m{}", o.messages.len() - 1))
    }
    fn update(&self, reference: &str, n: &Notice) -> Result<(), Failure> {
        assert!(self.0.edits, "asked to change a message although it cannot");
        let mut o = self.1.lock().unwrap();
        if let Some(f) = o.failing.pop() {
            return Err(f);
        }
        o.updates += 1;
        let at: usize = reference[1..].parse().unwrap();
        o.messages[at].as_mut().map(|m| *m = n.clone()).ok_or(Failure::Gone("no such message".into()))
    }
    fn listen(&self, to: &Ear) -> Result<(), String> {
        while !to.over() {
            if std::mem::take(&mut self.1.lock().unwrap().broken) {
                return Err("the line broke".into());
            }
            let next = self.1.lock().unwrap().answers.pop();
            if let Some(a) = next {
                let v = to.hear(&a);
                self.1.lock().unwrap().verdicts.push(v);
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        Ok(())
    }
}

fn until(done: impl Fn() -> bool) {
    let t = Instant::now();
    while !done() {
        assert!(t.elapsed().as_secs() < 30, "it did not happen");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn save(h: &Path, cfg: Value) {
    let text = cfg.to_string();
    crate::store::save(&h.join("projects.yaml"), config::Projects { text: text.clone(), cfg }, text.as_bytes()).unwrap();
}

fn settings(h: &Path, on: bool, people: &[&str], place: &str) {
    save(h, json!({"timezone": "UTC", "merge_methods": {"acme/web": "squash"}, "providers": {"fake": {"enabled": on, "people": people, "place": place}}}));
}

/// A folder where the channel is on and Ann may answer. None: the environment names another state folder.
fn home(tag: &str) -> Option<PathBuf> {
    if std::env::var("MU_STATE_DIR").is_ok_and(|s| !s.is_empty()) {
        return None;
    }
    std::env::set_var("MU_CHANNEL_PAUSE_MS", "20");
    let h = std::env::temp_dir().join(format!("mu-channel-{tag}-{}", std::process::id()));
    std::fs::remove_dir_all(&h).ok();
    std::fs::create_dir_all(status::state_dir(&h)).unwrap();
    settings(&h, true, &["ann"], "here");
    Some(h)
}

fn ask(h: &Path, r: Request) -> String {
    ledger::update(h, |st| {
        st.counter += 1;
        let id = format!("r{}", st.counter);
        st.requests.push(Request { id: id.clone(), asked_at: ledger::now(), project: "web".into(), ..r });
        Ok(id)
    })
    .unwrap()
}

fn change(h: &Path, id: &str, f: impl FnOnce(&mut Request)) {
    ledger::update(h, |st| {
        f(st.requests.iter_mut().find(|r| r.id == id).unwrap());
        Ok(())
    })
    .unwrap();
}

fn question() -> Request {
    Request {
        phase: Phase::Awaiting,
        kind: "decision".into(),
        subject: json!({"kind": "question", "title": "Which colour?", "context": "Both fit.", "options": [{"key": "A", "label": "Blue"}, {"key": "B", "label": "Red"}], "recommended": "B"}),
        ..Default::default()
    }
}

fn approval() -> Request {
    Request {
        phase: Phase::Awaiting,
        kind: "approval".into(),
        binding: json!({"approved": false, "scope": "post: X-1"}),
        subject: json!({"kind": "approval", "title": "Post it?", "context": "The text."}),
        ..Default::default()
    }
}

fn merge() -> Request {
    Request {
        phase: Phase::Awaiting,
        kind: "approval".into(),
        reference: PR.into(),
        binding: json!({"operation": "merge", "approved": false, "requested": true}),
        subject: json!({"kind": "pr-review", "title": PR}),
        ..Default::default()
    }
}

fn call(text: &str, allowable: bool) -> Request {
    Request {
        phase: Phase::Awaiting,
        kind: permit::KIND.into(),
        reference: "s1".into(),
        digest: Some("d1".into()),
        subject: json!({"kind": permit::KIND, "prompt": false, "tool": "Bash", "text": text, "allowable": allowable}),
        ..Default::default()
    }
}

fn read(head: Result<&str, &str>) -> Seen {
    Seen { title: "The page".into(), head: head.map(String::from).map_err(String::from) }
}

fn start(h: &Path, f: &'static Fake) -> Channels {
    Channels::of(h, vec![f], Box::new(|| Some(Box::new(()))))
}

fn end(h: PathBuf) {
    crate::store::forget(&h);
    std::fs::remove_dir_all(h).ok();
}

fn get(h: &Path, id: &str) -> Request {
    ledger::get(h, id).unwrap()
}

fn app(h: &Path) -> Ctx {
    Ctx { by: By::App, ..status::load_in(h).unwrap() }
}

fn in_app(h: &Path, id: &str, a: Action) -> Result<Value, String> {
    inbox::respond(&inbox::Real, &app(h), &[inbox::question_item(&get(h, id))], id, &a)
}

fn text(t: &str) -> Answer {
    Answer::Text(t.into())
}

/// The same for every channel: delivered once, answered once, by the right person, in their own words.
#[test]
fn a_request_is_delivered_once_and_takes_one_answer() {
    for (tag, can) in [("full", FULL), ("words", WORDS)] {
        let Some(h) = home(tag) else { return };
        let f = Fake::new(can);
        // what the user told MUTHUR by themselves is nothing to answer
        ledger::record(&h, "start", "web-1", "web", Some("web-1"), "User: start", None).unwrap();
        let q = ask(&h, question());
        let c = start(&h, f);
        until(|| f.shown().len() == 1);
        let ap = ask(&h, approval());
        until(|| f.shown().len() == 2);
        let all = f.shown();
        assert_eq!((all[0].request.as_str(), all[0].asks, all[0].project.as_str(), all[0].title.as_str(), all[0].text.as_str()), (q.as_str(), "question", "web", "Which colour?", "Both fit."));
        assert_eq!((all[1].asks, all[1].details.clone()), ("approval", vec![("A yes covers exactly", "post: X-1".to_string())]));

        let token = all[0].token.as_str();
        let id_only = format!("{q}-000000000000");
        let long = "x".repeat(201);
        for (who, token, answer) in [
            ("bob", token, text("mine")),
            ("Ann", token, text("mine")),
            ("", token, text("mine")),
            ("ann", &id_only, text("mine")),
            ("ann", "r99-1", text("x")),
            ("ann", "", text("x")),
            ("ann", token, text(&long)),
            ("ann", token, Answer::Option("Z".into())),
            ("ann", token, Answer::Approve),
        ] {
            let v = f.says(who, token, answer);
            assert!(!v.recorded && !v.text.contains('\u{2}'), "{v:?}");
        }
        assert_eq!(get(&h, &q).state(), State::Pending);
        assert_eq!(f.says("ann", token, text(" go with green, but later ")), Verdict { recorded: true, text: "Recorded.".into() });
        let answered = |r: &Request| (r.response.clone(), r.recorded_by, r.recorded_at.clone());
        let r = get(&h, &q);
        assert_eq!((r.response.as_str(), r.recorded_by, r.state()), ("User: go with green, but later", Some(By::Channel("fake")), State::Answered));
        for again in ["go with green, but later", "no, blue"] {
            assert!(f.says("ann", token, text(again)).text.contains("already"));
        }
        assert_eq!(answered(&get(&h, &q)), answered(&r), "once");

        // words approve nothing
        assert!(f.says("ann", &all[1].token, text("approved")).recorded);
        assert!(!get(&h, &ap).is_approval() && get(&h, &ap).response == "User (own words): approved");
        until(|| delivered(&h, f).is_empty());
        assert_eq!(f.shown().len(), 2, "no message about an end");
        let ends: Vec<Option<String>> = f.shown().into_iter().map(|n| n.over).collect();
        if can.edits {
            assert_eq!(ends[0].as_deref(), Some("Answered in fake: go with green, but later"));
            assert!(f.shown().iter().all(|n| n.offers.is_empty()));
        } else {
            assert_eq!((ends, f.out().updates), (vec![None, None], 0));
        }
        c.stop();
        end(h);
    }
}

#[test]
fn an_answer_or_a_withdrawal_elsewhere_ends_the_message() {
    let Some(h) = home("elsewhere") else { return };
    let f = Fake::new(FULL);
    let c = start(&h, f);
    let (a, b) = (ask(&h, question()), ask(&h, question()));
    until(|| f.shown().len() == 2);
    in_app(&h, &a, Action::Answer { choice: Some("B".into()), text: None }).unwrap();
    change(&h, &b, |r| r.withdraw("Asked again as r3"));
    until(|| delivered(&h, f).is_empty());
    let mut ends: Vec<_> = f.shown().into_iter().map(|n| (n.over.unwrap(), n.offers.len())).collect();
    ends.sort();
    assert_eq!(ends, [("Answered in the app: option B (Red)".to_string(), 0), ("No longer open. Asked again as r3".to_string(), 0)]);
    let old = f.shown().into_iter().find(|n| n.request == b).unwrap();
    assert!(f.says("ann", &old.token, Answer::Option("A".into())).text.contains("no longer open"));
    assert_eq!(f.out().updates, 2, "one change each");
    c.stop();
    end(h);
}

#[test]
fn what_may_be_answered_depends_on_what_can_be_seen_and_decided_there() {
    let offers = |r: &Request, pr: Option<&Seen>, can| notice(r, pr, can).offers;
    let (yes, words) = (Offer::Approve { confirm: false }, Offer::Text(200));
    let option = |key: &str, label: &str, recommended| Offer::Option { key: key.into(), label: label.into(), recommended };
    assert_eq!(offers(&question(), None, FULL), [option("A", "Blue", false), option("B", "Red", true), words.clone()]);
    let no = |r: &Request, pr: Option<&Seen>, can: Abilities, why: &str| {
        let n = notice(r, pr, can);
        assert!(!n.offers.iter().any(|o| matches!(o, Offer::Approve { .. })), "{n:?}");
        assert!(n.elsewhere.as_ref().is_some_and(|e| e.contains(why)), "{why}: {n:?}");
        n.offers
    };
    let small = Abilities { shows: 100, ..FULL };
    let with = |mut r: Request, key: &str, v: Value| {
        r.subject[key] = v;
        r
    };
    let long = json!("x".repeat(101));

    assert_eq!(offers(&approval(), None, FULL), [yes.clone(), Offer::Reject, words.clone()]);
    assert_eq!(no(&approval(), None, WORDS, "cannot be given here"), std::slice::from_ref(&words));
    let cut = with(approval(), "context", long.clone());
    assert_eq!(no(&cut, None, small, "too long"), [Offer::Reject, words.clone()]);
    assert!(notice(&cut, None, small).text.chars().count() < 100);
    no(&with(approval(), "context", json!("pay 1\u{202e}000")), None, FULL, "characters");
    no(&with(approval(), "title", json!("ok\u{200b}?")), None, FULL, "characters");
    no(&Request { digest: Some("abc".into()), ..approval() }, None, FULL, "only be read in the app");
    assert!(notice(&with(question(), "context", long.clone()), None, small).elsewhere.unwrap().contains("longer"));

    // one time, the whole command, or not at all
    assert_eq!(offers(&call("npm i", true), None, FULL), [yes, Offer::Reject]);
    assert_eq!(notice(&call("npm i", true), None, FULL).text, "npm i");
    assert_eq!(no(&call(long.as_str().unwrap(), true), None, small, "too long"), [Offer::Reject]);
    assert_eq!(no(&call("link", false), None, FULL, "cannot be allowed"), [Offer::Reject]);
    assert!(no(&call("npm i", true), None, WORDS, "cannot be given").is_empty());

    let ours = Request { task: Some("web-1".into()), ..merge() };
    let known = read(Ok(HEAD));
    assert_eq!(offers(&ours, Some(&known), FULL), [Offer::Approve { confirm: true }, Offer::Reject, words]);
    assert_eq!(offers(&merge(), Some(&known), FULL), [Offer::Approve { confirm: true }], "without a task there is no place for a remark");
    let n = notice(&ours, Some(&known), FULL);
    assert!(n.details.contains(&("Version", HEAD.into())));
    assert_eq!(n.links, [(PR.to_string(), crate::pr::url("acme/web", "7"))]);
    assert!(no(&ours, None, FULL, "not read this pull request").is_empty());
    assert!(no(&ours, Some(&read(Err("It is a draft"))), FULL, "It is a draft").is_empty());
    no(&ours, Some(&known), Abilities { confirms: false, ..FULL }, "cannot be confirmed");
}

#[test]
fn a_permission_is_given_for_one_time_only() {
    let Some(h) = home("permission") else { return };
    std::env::set_var("MU_PERMIT_TOLD_SECS", "0");
    let f = Fake::new(FULL);
    let c = start(&h, f);
    let (a, b) = (ask(&h, call("npm i", true)), ask(&h, call("npm t", true)));
    until(|| f.shown().len() == 2);
    let token = |id: &str| f.shown().into_iter().find(|n| n.request == id).unwrap().token;
    let (ta, tb) = (token(&a), token(&b));
    assert!(f.says("ann", &ta, Answer::Approve).recorded && f.says("ann", &tb, Answer::Reject).recorded);
    let (ra, rb) = (get(&h, &a), get(&h, &b));
    assert_eq!((ra.response.as_str(), ra.recorded_by, ra.state()), ("User: allow once", Some(By::Channel("fake")), State::Answered));
    assert_eq!((rb.response.as_str(), rb.state()), ("User: no", State::Resolved));
    assert!(!f.says("ann", &ta, Answer::Approve).recorded);
    let open = permit::open(&h);
    assert!(open.len() == 1 && !open[0].expires_at.is_empty(), "it runs out");
    c.stop();
    end(h);
}

#[test]
fn a_merge_is_approved_for_the_head_that_was_shown() {
    for (tag, can) in [("head", FULL), ("head-again", Abilities { edits: false, ..FULL })] {
        let Some(h) = home(tag) else { return };
        let f = Fake::new(can);
        let c = start(&h, f);
        let id = ask(&h, merge());
        std::thread::sleep(Duration::from_millis(60));
        assert!(f.shown().is_empty(), "it waits for the window to read the pull request");
        assert!(pull_request(&h, PR, Some(read(Ok("abc")))).is_err());
        pull_request(&h, PR, Some(read(Ok(HEAD)))).unwrap();
        until(|| delivered(&h, f).len() == 1);
        let old = f.shown()[0].clone();
        assert_eq!(old.title, "The page");

        // MUTHUR was closed in between: the message still stands for the head it shows
        c.stop();
        pull_request(&h, PR, None).unwrap();
        let c = start(&h, f);
        until(|| f.connects.load(Ordering::SeqCst) == 2);
        std::thread::sleep(Duration::from_millis(60));
        assert_eq!(delivered(&h, f)[&id].head.as_deref(), Some(HEAD));
        assert_eq!((f.shown().len(), f.out().updates), (1, 0));

        // a new head: the old message is worth nothing from the moment it is known
        pull_request(&h, &PR.to_uppercase(), Some(read(Ok(NEXT)))).unwrap();
        assert!(f.says("ann", &old.token, Answer::Approve).text.contains("has changed"));
        assert_eq!(get(&h, &id).state(), State::Pending);
        until(|| f.shown().last().unwrap().token != old.token);
        assert_eq!(f.shown().len(), if can.edits { 1 } else { 2 });
        let new = f.shown().last().unwrap().clone();
        let v = f.says("ann", &new.token, Answer::Approve);
        assert!(v.recorded, "{v:?}");
        let r = get(&h, &id);
        assert_eq!((r.is_merge(), r.sha.as_deref(), r.recorded_by), (true, Some(NEXT), Some(By::Channel("fake"))));
        assert!(r.merge_command().unwrap().contains(NEXT), "the merge refuses every other head");
        c.stop();
        end(h);
    }
}

/// The head a message shows is all that is known after a restart: its answer still counts, for that head.
#[test]
fn a_message_from_before_a_restart_approves_its_own_head() {
    let Some(h) = home("before") else { return };
    let id = ask(&h, merge());
    let n = notice(&get(&h, &id), Some(&read(Ok(HEAD))), FULL);
    let f = Fake::new(FULL);
    let says = |head: Option<&str>| receive(&h, f, |_| head.map(String::from), &Response { token: n.token.clone(), who: "ann".into(), answer: Answer::Approve });
    assert!(!says(None).recorded && !says(Some(NEXT)).recorded);
    assert!(says(Some(HEAD)).recorded);
    assert_eq!(get(&h, &id).sha.as_deref(), Some(HEAD));
    end(h);
}

/// By the settings of the moment the answer arrives.
#[test]
fn who_may_answer_is_looked_up_for_every_answer() {
    let Some(h) = home("who") else { return };
    let f = Fake::new(FULL);
    let id = ask(&h, question());
    let token = notice(&get(&h, &id), None, FULL).token;
    let says = |who: &str| receive(&h, f, |_| None, &Response { token: token.clone(), who: who.into(), answer: text("x") });
    for (on, people, who) in [(true, &["bob"][..], "ann"), (true, &[], "ann"), (true, &[], ""), (false, &["ann"], "ann")] {
        settings(&h, on, people, "here");
        assert!(!says(who).recorded, "{on} {people:?}");
    }
    save(&h, json!({"timezone": "UTC"}));
    assert!(says("ann").text.contains("switched off"), "off without a word about it");
    assert_eq!(get(&h, &id).state(), State::Pending);
    settings(&h, true, &["bob", "ann"], "here");
    assert!(says("ann").recorded);
    end(h);
}

#[test]
fn of_two_answers_at_the_same_time_one_counts() {
    let Some(h) = home("race") else { return };
    pull_request(&h, PR, Some(read(Ok(HEAD)))).unwrap();
    let f = Fake::new(FULL);
    for round in 0..20 {
        let about_merge = round % 2 == 1;
        let id = ask(&h, if about_merge { merge() } else { question() });
        let r = get(&h, &id);
        let token = notice(&r, seen(&h, &r).as_ref(), FULL).token;
        let together = std::sync::Barrier::new(2);
        let (here, there) = std::thread::scope(|s| {
            let there = s.spawn(|| {
                together.wait();
                let answer = if about_merge { Answer::Approve } else { Answer::Option("A".into()) };
                receive(&h, f, |_| None, &Response { token: token.clone(), who: "ann".into(), answer }).recorded
            });
            together.wait();
            let here = if about_merge {
                exec::approve_reviewed(&app(&h), &inbox::pr_item_in("web", None, None, PR, PR, "", "", ""), NEXT, Some(&id))
            } else {
                in_app(&h, &id, Action::Answer { choice: Some("B".into()), text: None })
            };
            (here.is_ok(), there.join().unwrap())
        });
        assert!(here != there, "round {round}: app {here}, channel {there}");
        assert_eq!(get(&h, &id).recorded_by, Some(if here { By::App } else { By::Channel("fake") }));
        assert_eq!(ledger::load(&h).unwrap().len(), 1, "no second request");
        change(&h, &id, |r| r.end(""));
        ledger::update(&h, |st| {
            st.requests.clear();
            Ok(())
        })
        .unwrap();
    }
    end(h);
}

#[test]
fn trouble_outside_loses_nothing_and_holds_up_nobody() {
    let Some(h) = home("trouble") else { return };
    let f = Fake::new(FULL);
    let standing = || standings(&h).into_iter().map(|(_, s)| s.connection).next();
    f.out().failing = vec![Failure::Again("busy".into()), Failure::Again("busy".into())];
    let c = start(&h, f);
    let a = ask(&h, question());
    until(|| delivered(&h, f).len() == 1);
    until(|| standing() == Some(Connection::Connected));

    // the line breaks: a new one, and nothing is sent twice
    f.out().broken = true;
    until(|| f.connects.load(Ordering::SeqCst) == 2);
    let b = ask(&h, question());
    until(|| delivered(&h, f).len() == 2);
    assert_eq!(f.shown().len(), 2);

    // a deleted message is forgotten when its request is over
    let gone = f.out().messages.iter().position(|m| m.as_ref().is_some_and(|m| m.request == a)).unwrap();
    f.out().messages[gone] = None;
    change(&h, &a, |r| r.withdraw("Not needed any more"));
    until(|| !delivered(&h, f).contains_key(&a));
    assert_eq!(f.shown().len(), 1);

    // what can never be delivered is not tried for ever
    f.out().failing = vec![Failure::Gone("not allowed".into())];
    let refused = ask(&h, question());
    until(|| f.out().failing.is_empty());
    let last = ask(&h, question());
    until(|| delivered(&h, f).contains_key(&last));
    assert!(!delivered(&h, f).contains_key(&refused) && get(&h, &refused).state() == State::Pending);

    // answered in the app while the channel does not run
    c.stop();
    in_app(&h, &b, Action::Comment("blue".into())).unwrap();
    crate::store::forget(&h);
    let c = start(&h, f);
    until(|| !delivered(&h, f).contains_key(&b));
    assert!(f.shown().iter().any(|n| n.request == b && n.over.as_deref() == Some("Answered in the app: blue")));

    // wrong settings wait for others; switched off it lets go
    let tries = f.connects.load(Ordering::SeqCst);
    settings(&h, true, &["ann"], "nowhere");
    until(|| standing() == Some(Connection::Unusable("there is no such place".into())));
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(f.connects.load(Ordering::SeqCst), tries + 1);
    settings(&h, false, &["ann"], "nowhere");
    until(|| standing() == Some(Connection::Off));
    let meanwhile = ask(&h, question());
    settings(&h, true, &["ann"], "here");
    until(|| delivered(&h, f).contains_key(&meanwhile));
    c.stop();
    let log = std::fs::read_to_string(status::state_dir(&h).join("hook.log")).unwrap();
    assert!(log.contains("busy") && log.contains("the line broke"), "{log}");
    assert!(!log.contains("colour") && !log.contains("blue") && f.shown().iter().all(|n| !log.contains(&n.token)), "{log}");
    end(h);
}

/// A deleted message of an open request, once something about it changes: it is delivered again.
#[test]
fn a_message_that_is_gone_is_replaced_while_its_request_is_open() {
    let Some(h) = home("gone") else { return };
    pull_request(&h, PR, Some(read(Ok(HEAD)))).unwrap();
    let f = Fake::new(FULL);
    let c = start(&h, f);
    let id = ask(&h, merge());
    until(|| delivered(&h, f).len() == 1);
    f.out().messages[0] = None;
    pull_request(&h, PR, Some(read(Ok(NEXT)))).unwrap();
    until(|| f.shown().len() == 1);
    until(|| delivered(&h, f).get(&id).is_some_and(|d| d.reference == "m1"));
    c.stop();
    end(h);
}

/// The message was sent, and MUTHUR died before it knew: the next one sends it again. Either can answer, once.
#[test]
fn after_a_crash_a_second_message_does_no_harm() {
    let Some(h) = home("crash") else { return };
    let f = Fake::new(FULL);
    let id = ask(&h, question());
    let c = start(&h, f);
    until(|| delivered(&h, f).len() == 1);
    c.stop();
    crate::store::forget(&h);
    std::fs::remove_file(status::state_dir(&h).join("channels.json")).unwrap();
    let c = start(&h, f);
    until(|| f.shown().len() == 2);
    let all = f.shown();
    assert!(f.says("ann", &all[0].token, Answer::Option("A".into())).recorded);
    assert!(!f.says("ann", &all[1].token, Answer::Option("B".into())).recorded);
    assert_eq!(get(&h, &id).response, "User: option A (Blue)");
    c.stop();
    end(h);
}

#[test]
fn an_answer_while_muthur_closes_is_not_recorded() {
    let Some(h) = home("closing") else { return };
    let f = Fake::new(FULL);
    let id = ask(&h, question());
    let c = Channels::of(&h, vec![f], Box::new(|| None));
    until(|| f.shown().len() == 1);
    let token = f.shown()[0].token.clone();
    assert!(f.says("ann", &token, Answer::Option("A".into())).text.contains("closing"));
    assert_eq!(get(&h, &id).state(), State::Pending);
    c.stop();
    end(h);
}

/// The user corrects the place: what is open appears there, whatever became of the old messages.
#[test]
fn open_requests_follow_to_another_place() {
    for (tag, can) in [("moved", FULL), ("moved-words", Abilities { edits: false, ..WORDS })] {
        let Some(h) = home(tag) else { return };
        let f = Fake::new(can);
        let c = start(&h, f);
        let (a, b) = (ask(&h, question()), ask(&h, question()));
        until(|| delivered(&h, f).len() == 2);
        // other people, same place: nothing is sent again
        settings(&h, true, &["ann", "bob"], "here");
        until(|| f.connects.load(Ordering::SeqCst) == 2);
        // nothing is left of the first message
        f.out().messages[0] = None;
        settings(&h, true, &["ann"], "there");
        until(|| delivered(&h, f).values().filter(|d| d.place == "there").count() == 2);
        assert_eq!(f.out().messages.len(), 4);
        let new: Vec<Notice> = f.out().messages[2..].iter().flatten().cloned().collect();
        assert!([&a, &b].iter().all(|id| new.iter().any(|n| n.request == **id && n.over.is_none() && !n.offers.is_empty())));
        let old = f.out().messages[1].clone().unwrap();
        assert_eq!(old.over.is_some_and(|o| o.contains("moved")), can.edits);
        assert!(f.says("ann", &new[0].token, text("blue")).recorded);
        c.stop();
        end(h);
    }
}

#[test]
fn a_notice_is_never_longer_than_the_channel_shows() {
    let long = |n: usize| "x".repeat(n);
    let files = json!([{"name": long(80), "url": format!("https://example.com/{}", long(300))}]);
    let options: Vec<Value> = (0..30).map(|i| json!({"key": format!("K{i}"), "label": long(90)})).collect();
    let mut all = vec![];
    for size in [0, 5, 60, 700, 5000] {
        let subject = |kind: &str| json!({"kind": kind, "title": long(size), "task_title": long(size), "context": long(size), "options": options, "files": files, "recommended": "K1"});
        let task = Some("web-1".to_string());
        all.push(Request { subject: subject("question"), task: task.clone(), project: long(size), ..question() });
        all.push(Request { subject: subject("approval"), task: task.clone(), binding: json!({"approved": false, "scope": long(size)}), ..approval() });
        all.push(Request { subject: json!({"kind": permit::KIND, "tool": "Bash", "text": long(size), "reason": long(size), "cwd": long(size), "allowable": true}), task, ..call("", true) });
        let mut over = all[all.len() - 2].clone();
        over.withdraw(&long(size));
        all.push(over);
    }
    let seen = Seen { title: long(5000), head: Err(long(5000)) };
    for shows in [1, 20, 60, 300, 1000, 3000] {
        let can = Abilities { shows, ..FULL };
        for (r, pr) in all.iter().map(|r| (r, None)).chain([(&merge(), Some(&seen))]) {
            let n = notice(r, pr, can);
            assert!(n.size() <= shows, "{} of {shows}: {n:?}", n.size());
        }
    }
    // the options go together or not at all, and the message says that there is more
    let n = notice(&all[0], None, Abilities { shows: 1000, ..FULL });
    assert_eq!(n.offers, [Offer::Text(200)]);
    assert!(n.elsewhere.unwrap().contains("read all of it"));
    // the text gets all the room the rest leaves, and keeps a quarter when the rest is long
    let of = |r: &Request| {
        let n = notice(r, None, Abilities { shows: 3000, ..FULL });
        (n.text.chars().count(), n.size())
    };
    let mut asked = question();
    asked.subject["context"] = json!(long(3500));
    let (text, all_of_it) = of(&asked);
    assert!(text > 2800 && all_of_it == 3000, "{text} of {all_of_it}");
    let crowded = Request {
        binding: json!({"approved": false, "scope": long(5000)}),
        subject: json!({"kind": "approval", "title": long(5000), "context": long(5000), "task_title": long(5000)}),
        task: Some("web-1".into()),
        ..approval()
    };
    assert!(of(&crowded).0 >= 750 && of(&crowded).1 <= 3000);
    // what belongs to an approval counts too: its task, its links, its project
    let small = Request { task: Some("web-1".into()), subject: json!({"kind": "approval", "title": "Post it?", "context": "", "task_title": long(90)}), ..approval() };
    let yes = |shows| notice(&small, None, Abilities { shows, ..FULL }).offers.contains(&Offer::Approve { confirm: false });
    assert!(yes(200) && !yes(100));
}

#[test]
fn what_could_not_be_delivered_stays_in_the_standing() {
    let Some(h) = home("undelivered") else { return };
    let f = Fake::new(FULL);
    let undelivered = || standings(&h).into_iter().next().map_or(vec![], |(_, s)| s.undelivered);
    let connected = || standings(&h).into_iter().next().is_some_and(|(_, s)| s.connection == Connection::Connected);
    f.out().failing = vec![Failure::Gone("too large".into()), Failure::Gone("too large".into())];
    let (a, b) = (ask(&h, question()), ask(&h, question()));
    let c = start(&h, f);
    until(|| undelivered() == [a.clone(), b.clone()] && connected());
    // over: nobody misses it any more
    change(&h, &a, |r| r.withdraw("Not needed"));
    until(|| undelivered() == [b.clone()]);
    // a new connection tries it again
    f.out().broken = true;
    until(|| delivered(&h, f).contains_key(&b));
    until(|| undelivered().is_empty() && connected());
    c.stop();
    end(h);
}

#[test]
fn an_answer_is_for_exactly_what_the_message_said_a_yes_covers() {
    let Some(h) = home("scope") else { return };
    let f = Fake::new(FULL);
    let id = ask(&h, approval());
    let before = notice(&get(&h, &id), None, FULL);
    change(&h, &id, |r| r.binding["scope"] = json!("post: X-1 and X-2"));
    let says = |token: &str| receive(&h, f, |_| None, &Response { token: token.into(), who: "ann".into(), answer: Answer::Approve });
    assert!(says(&before.token).text.contains("has changed"));
    let after = notice(&get(&h, &id), None, FULL);
    assert!(says(&after.token).recorded && get(&h, &id).is_approval());
    end(h);
}

/// An answer that is given while a channel connects again may be lost, so it does that only for a secret of its own.
#[test]
fn only_its_own_secrets_make_a_channel_connect_again() {
    let (Some(h), Some(other)) = (home("own-secrets"), home("others-secrets")) else { return };
    let f = Fake::new(FULL);
    let c = start(&h, f);
    let connects = || f.connects.load(Ordering::SeqCst);
    until(|| connects() == 1);
    crate::credentials::changed(&h, "another");
    crate::credentials::changed(&other, "fake");
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(connects(), 1);
    crate::credentials::changed(&h, "fake");
    until(|| connects() == 2);
    c.stop();
    end(h);
    end(other);
}

/// Also when an adapter lists one.
#[test]
fn an_answer_without_a_name_never_counts() {
    struct Careless(&'static Fake);
    impl Provider for Careless {
        fn id(&self) -> &'static str {
            self.0.id()
        }
        fn name(&self) -> &'static str {
            self.0.name()
        }
        fn icon(&self) -> Icon {
            self.0.icon()
        }
        fn settings(&self) -> &'static [Field] {
            self.0.settings()
        }
    }
    impl RequestChannel for Careless {
        fn abilities(&self) -> Abilities {
            FULL
        }
        fn answerers(&self, _: &Values) -> Vec<String> {
            vec!["".into(), " ".into(), "ann".into()]
        }
        fn place(&self, set: &Values) -> String {
            self.0.place(set)
        }
        fn connect(&self, setup: &Setup) -> Result<Box<dyn Link>, Failure> {
            self.0.connect(setup)
        }
    }
    let Some(h) = home("nameless") else { return };
    let ch: &'static Careless = Box::leak(Box::new(Careless(Fake::new(FULL))));
    let id = ask(&h, question());
    let token = notice(&get(&h, &id), None, FULL).token;
    let says = |who: &str| receive(&h, ch, |_| None, &Response { token: token.clone(), who: who.into(), answer: text("x") }).recorded;
    assert!(!says("") && !says(" ") && says("ann"));
    end(h);
}
