//! What MUTHUR relies on, whichever adapter it talks to. Every agent CLI, code host, task system and request channel runs through these checks
//! (`crates/mu/tests/adapters.rs`); a new adapter adds one call there.
use mu_core::agent_cli::*;
use mu_core::channel::{self, Ear, Failure, Notice, Offer, RequestChannel, Response, Verdict};
use mu_core::code_host::*;
use mu_core::provider::{self, Kind, Provider};
use mu_core::task_system::*;
use serde_json::{json, Value};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Payloads as the CLI under test sends them, all from the session `who`.
pub struct Payloads {
    /// Whether worker settings install a pretool hook.
    pub guarded: bool,
    /// It knows the ID of a new session before its first turn, and registers it then.
    pub registers: bool,
    pub shell: fn(who: &str, line: &str) -> Value,
    pub write: fn(who: &str, file: &str) -> Value,
    /// A tool the adapter has never heard of, with a command line.
    pub unknown_tool: fn(who: &str, line: &str) -> Value,
    pub turn_ended: fn(who: &str, text: &str) -> Value,
    /// A log line of the answer `id` by the default model: 10 tokens in, 5 out.
    pub usage: fn(id: &str) -> String,
}

/// What every provider declares about itself, whatever it is for.
pub fn identity(p: &(impl Provider + ?Sized)) {
    let who = p.name();
    assert!(!who.is_empty() && !p.id().is_empty(), "{who}");
    let png = p.icon().png;
    assert!(png.starts_with(b"\x89PNG\r\n\x1a\n") && &png[12..16] == b"IHDR", "{who}: the icon is a PNG");
    let side = |at: usize| u32::from_be_bytes(png[at..at + 4].try_into().unwrap());
    assert!(side(16) == side(20) && side(16) >= 64, "{who}: the icon is square and large enough");
    let plain = |s: &str, also: char| !s.is_empty() && s.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == also);
    assert!(plain(p.id(), '-'), "{who}: the id is lowercase letters, digits and -");
    for (n, f) in p.settings().iter().enumerate() {
        assert!(plain(f.id, '_') && f.id != provider::ENABLED && p.settings()[..n].iter().all(|o| o.id != f.id), "{who}: the id {} is allowed and used once", f.id);
        assert!(!f.secret() || f.default.is_none(), "{who}: the secret {} has no default", f.id);
        assert!(!f.label.is_empty() && f.description.ends_with('.'), "{who}: {} is explained to the user", f.id);
        if let Kind::Choice { options, other } | Kind::Choices { options, other } = f.kind {
            assert!(other || !options.is_empty(), "{who}: {} can be chosen", f.id);
            assert!(options.iter().all(|o| f.parse(o).is_ok()), "{who}: {} accepts every value it offers", f.id);
        }
    }
    // what is saved comes back, and a secret is never part of it
    let v = provider::values(p, &Value::Null);
    assert!(v.problems.is_empty() && p.settings().iter().all(|f| v.get(f.id).is_some() == f.default.is_some()), "{who}: {v:?}");
}

/// `park`: end the session's process as the CLI does with one that sat idle.
pub fn agent_cli(cli: &dyn AgentCli, p: &Payloads, dir: &Path, park: &dyn Fn(&str)) {
    let who = cli.name();
    assert!(!cli.id().is_empty() && !cli.id().contains([':', ' ']), "{who}: the id is part of `<id>:<session>`");
    identity(cli);
    let values = provider::values(cli, &Value::Null);
    let model = cli.default_worker_model();
    assert!(check_model(cli, "no such model; rm").is_err(), "{who}");

    let w = cli.wording();
    assert!([w.models, w.message, w.send, w.idle_notice, w.attach].iter().all(|t| !t.is_empty()), "{who}: MUTHUR's instructions need every wording");
    for removed in ["model", "effort"] {
        assert!(provider::field(cli, removed).is_none(), "{who}: {removed} is a launch option");
    }
    // A dynamic provider describes the argument rather than inventing example model IDs.
    assert!(w.models == "<model-id>" && !w.model_help.is_empty() || w.models.split('|').all(|m| check_model(cli, m).is_ok()), "{who}: {}", w.models);

    // settings say how to call MUTHUR back, and which files they are
    let spec = HookSpec { dir, exe: "C:/x/mu.exe", hook_args: " --agent x", agent_commands: vec!["bd".into()], coordinator_commands: vec!["gh pr view"] };
    let settings = cli.write_settings(&spec).unwrap();
    for f in [&settings.worker, &settings.coordinator] {
        let t = std::fs::read_to_string(f).unwrap();
        assert!(t.contains("C:/x/mu.exe") && t.contains("--agent x"), "{who}: {t}");
        let guards = p.guarded || *f == settings.coordinator && cli.abilities().coordinator;
        assert!(t.contains(if guards { "hook pretool" } else { "hook permission" }), "{who}: {t}");
    }
    if cli.abilities().coordinator {
        assert!(std::fs::read_to_string(&settings.coordinator).unwrap().contains("--mu"), "{who}: the coordinator's guard denies unregistered sessions");
    }

    // one session from start to stop
    let registered = std::cell::RefCell::new(vec![]);
    let register = |id: &str| {
        let busy = cli.list().unwrap().iter().any(|l| l.session_id == id && l.state == "busy");
        assert!(!busy, "{who}: registered before its first turn, whose hooks would else count for nothing");
        registered.borrow_mut().push(id.to_string());
        Ok(())
    };
    let start =
        StartSpec { register: &register, name: "p-1", prompt: "Do it.", cwd: dir, workspace: &dir.to_string_lossy(), model, effort: None, values: &values, settings: &settings.worker, shared: dir };
    let s = cli.start(&start).unwrap();
    assert_eq!(registered.take(), if p.registers { vec![s.session_id.clone()] } else { vec![] }, "{who}");
    if p.registers {
        assert!(cli.start(&StartSpec { register: &|_| Err("not now".into()), name: "p-2", ..start }).is_err(), "{who}");
        assert!(!cli.list().unwrap().iter().any(|l| l.name == "p-2" && l.alive), "{who}: one that cannot be registered does not run");
    }
    let live = || cli.list().unwrap().into_iter().find(|l| l.session_id == s.session_id).unwrap_or_else(|| panic!("{who}: a started session is listed under the id start returned"));
    let l = live();
    assert_eq!((l.agent, l.name.as_str(), l.alive), (cli.id(), "p-1", true), "{who}");
    assert!(["busy", "idle", "waiting"].contains(&l.state.as_str()), "{who}: {l:?}");
    let session = SessionRef { session_id: &s.session_id, short_id: &s.short_id };
    // a message through MUTHUR, or it is said that there is none
    let sent = cli.send(&session, "The name is Ada.");
    assert!(matches!(sent, Ok(()) | Err(AgentError::Unsupported(_))) && (sent.is_err() || cli.abilities().messages), "{who}: {sent:?}");
    assert!(sent.is_err() || w.send.contains("mu agent tell"), "{who}: MUTHUR's instructions say how its sessions are messaged");
    park(&s.session_id);
    assert_eq!((live().state.as_str(), live().alive), ("parked", false), "{who}");
    let resumed = cli.resume(&ResumeSpec { workspace: start.workspace, session: SessionRef { ..session }, cwd: dir, prompt: "Go on.", values: &values, settings: &settings.worker, shared: dir });
    if cli.abilities().resume {
        assert_eq!(resumed, Ok(()), "{who}");
        assert!(live().alive, "{who}: resumed under the same id");
        assert_eq!(cli.stop(&session), Ok(()), "{who}");
        assert!(!live().alive, "{who}");
        // closing MUTHUR stops a session, and the next start goes on with it
        let again = cli.resume(&ResumeSpec { workspace: start.workspace, session: SessionRef { ..session }, cwd: dir, prompt: "Go on.", values: &values, settings: &settings.worker, shared: dir });
        assert_eq!((again, live().alive), (Ok(()), true), "{who}: a stopped session can be resumed");
        assert_eq!(cli.stop(&session), Ok(()), "{who}");
    } else {
        assert!(matches!(resumed, Err(AgentError::Unsupported(_))), "{who}: {resumed:?}");
    }

    // the coordinator runs in a terminal, or the CLI says that it cannot
    let c = cli.coordinator(&CoordinatorSpec { session_id: "s1", name: "muthur", cwd: dir, settings: &settings.coordinator, prompt: "", values: &values });
    assert_eq!(!matches!(c, Err(AgentError::Unsupported(_))), cli.abilities().coordinator, "{who}");

    assert!(!cli.abilities().coordinator || cli.hook_wakes() || cli.abilities().messages, "{who}: something wakes its coordinator");

    // usage: read from the log lines, and never made up
    let log = dir.join("s1.log");
    assert_eq!(cli.usage_logs(&log).first(), Some(&log), "{who}: the session's own log comes first");
    if cli.abilities().usage {
        let u = cli.usage_in_line(&(p.usage)("m1")).and_then(|l| l.usage).unwrap_or_else(|| panic!("{who}: usage"));
        assert_eq!((u.id.as_deref(), u.tokens.input, u.tokens.output, u.tokens.processed()), (Some("m1"), 10, 5, 15), "{who}");
    }
    assert_eq!(cli.usage_in_line("{half a li"), None, "{who}: an unreadable line is said to be one");

    // what it does not know, it does not make up
    assert_eq!(cli.read_status(&Value::Null), StatusLine::default(), "{who}");
    assert_eq!(cli.status_in_log(&dir.join("no.log")), StatusLine::default(), "{who}");

    // hooks: who calls, what it wants to do, and answers that cannot be confused
    let event = |name: &str, v: Value| {
        let i = cli.read_event(name, &v);
        assert_eq!(i.session_id, "s1", "{who}: {name}");
        i.event
    };
    // a CLI that does not say which shell runs it says that
    let shell = |c: &ToolCall| matches!(c, ToolCall::Shell(Some(l)) | ToolCall::AnyShell { command: Some(l), .. } if l == "git status");
    assert!(matches!(event("pretool", (p.shell)("s1", "git status")), Event::Tool(c) if shell(&c)), "{who}");
    assert!(matches!(event("ran", (p.shell)("s1", "git status")), Event::Ran(c) if shell(&c)), "{who}");
    assert_eq!(event("pretool", (p.write)("s1", "a.txt")), Event::Tool(ToolCall::Write("a.txt".into())), "{who}");
    assert_eq!(event("pretool", (p.unknown_tool)("s1", "rm -r x")), Event::Tool(ToolCall::OtherShell(Some("rm -r x".into()))), "{who}: what it does not know is the stricter kind");
    assert!(matches!(cli.read_event("pretool", &Value::Null).event, Event::Tool(_)), "{who}: an unreadable tool call still reaches the guard");
    assert!(matches!(event("stop", (p.turn_ended)("s1", "All done")), Event::TurnEnded { .. }), "{who}");
    assert_eq!(cli.read_event("something-new", &Value::Null).event, Event::Other, "{who}: nothing is made up");
    // one that takes no yes before the prompt gets nothing there, and the yes at the prompt
    let yes = [Answer::Allow("why".into()), Answer::AllowPrompt].map(|a| cli.answer(&a)).into_iter().find(|a| !a.is_empty()).unwrap_or_default();
    let [no, on] = [Answer::Deny("why".into()), Answer::KeepWorking("why".into())].map(|a| cli.answer(&a));
    assert!(no.contains("why") && on.contains("why") && !yes.is_empty() && no != yes && yes != on && no != on, "{who}: {no} {yes} {on}");
}

/// `repo`: a valid repo of this host.
pub fn code_host(host: &dyn CodeHost, repo: &str, sha: &str) {
    let who = host.name();
    identity(host);
    let words = |c: &str| c.split_whitespace().map(String::from).collect::<Vec<_>>();
    assert!(!host.id().is_empty() && !host.id().contains([':', ' ', '/', '#']), "{who}: the id is a prefix of repo names");
    assert!(host.valid_repo(repo) && !host.valid_repo("") && !host.valid_repo("a b") && !host.valid_repo("a#1") && !host.valid_repo("x:y"), "{who}");
    assert_eq!(host.pr_in_url(&host.pr_url(repo, "7")), Some((repo.to_string(), "7".to_string())), "{who}");
    assert_eq!((host.pr_in_url("https://example.com/a/b/pull/7"), host.repo_of_remote("https://example.com/a/b.git")), (None, None), "{who}: only its own addresses");

    // the pinned merge command names the reviewed head without granting native permission
    let order = MergeOrder { repo: repo.into(), number: "7".into(), sha: sha.into() };
    let line = words(&host.merge_at_head(&order));
    assert_eq!(line[0], host.program(), "{who}");
    assert_eq!(host.command(&line[1..]), HostCommand::Merge, "{who}");
    assert!(line.iter().any(|w| w == sha), "{who}: it pins the head");
    assert!(!host.coordinator_commands().iter().any(|prefix| host.command(&words(prefix)[1..]) == HostCommand::Merge), "{who}: merge permission is native");
    assert_eq!(host.command(&words("frobnicate --all")), HostCommand::Other, "{who}");
    assert_eq!(host.command(&[]), HostCommand::Other, "{who}");
    assert!(host.coordinator_commands().iter().all(|c| c.starts_with(&format!("{} ", host.program()))), "{who}: never a blanket permission");
}

/// `ws`: an empty folder. `prefix`: a valid ID prefix there.
pub fn task_system(sys: &dyn TaskSystem, ws: &Path, prefix: &str) {
    task_system_at(sys, &ws.to_string_lossy().replace('\\', "/"), prefix, None)
}

/// `task_system` for a system whose tasks are not in a folder: they are at `place`.
/// `seed`: for a system MUTHUR creates no task in by itself, how somebody else makes one there; it returns its ID.
pub fn task_system_at(sys: &dyn TaskSystem, ws: &str, prefix: &str, seed: Option<&dyn Fn(&NewTask) -> String>) {
    let who = sys.name();
    identity(sys);
    let show = |id: &str| sys.show(ws, id).unwrap().unwrap_or_else(|| panic!("{who}: {id} is there"));
    // mu.exe is named with its folder
    let words =
        |c: &str| c.split_whitespace().enumerate().map(|(i, w)| if i == 0 { w.rsplit('/').next().unwrap().trim_end_matches(".exe").to_string() } else { w.to_string() }).collect::<Vec<String>>();
    let update = |id: &str, u: Update| sys.write(ws, id, &Write::Update(u)).unwrap();

    // a new database, then the same one found again
    assert!(!sys.id().is_empty() && !sys.program().is_empty() && sys.program() == sys.program().to_lowercase(), "{who}");
    assert_eq!(sys.existing(ws), Ok(None), "{who}");
    let setup = Setup { prefix, import: true, stealth: true };
    assert!(sys.setup_step(ws, &setup).contains(prefix), "{who}");
    sys.setup(ws, &setup).unwrap();
    assert_eq!(sys.existing(ws), Ok(Some(prefix.to_string())), "{who}");
    assert_eq!(sys.list(ws), Ok(vec![]), "{who}");

    // what goes in comes out, also text a command line could break
    let odd = "a \"b\" 'c' = 50% & more\nsecond line";
    let new = NewTask { title: "Do \"it\"", description: Some(odd), acceptance: Some("done when"), labels: &["old", "x"], metadata: json!({"model": "m"}), ..Default::default() };
    let top = |new: &NewTask| match seed {
        None => sys.create(ws, new).unwrap(),
        Some(seed) => {
            assert!(!sys.takes_new_tasks() && sys.create(ws, new).is_err(), "{who}: it takes no task unasked");
            let id = seed(new);
            let metadata = new.metadata.as_object().into_iter().flatten().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string()))).collect();
            let add_labels = new.labels.iter().map(|l| l.to_string()).collect();
            sys.write(ws, &id, &Write::Update(Update { metadata, add_labels, ..Default::default() })).unwrap();
            id
        }
    };
    let id = top(&new);
    let t = show(&id);
    assert_eq!((t.id.as_str(), t.title.as_str(), t.description.as_str(), t.acceptance.as_str()), (id.as_str(), "Do \"it\"", odd, "done when"), "{who}");
    assert_eq!((t.status.as_str(), t.kind.as_str(), t.parent.as_deref(), t.notes.as_str()), ("open", "task", None, ""), "{who}");
    assert!(t.has("old") && t.has("x") && t.labels.len() == 2 && t.meta("model") == Some("m"), "{who}: {t:?}");
    assert_eq!(t.assignee, Assignee::User, "{who}: what MUTHUR creates is the user's, though nobody works on it yet");
    assert!(t.created_at.is_some() && t.updated_at.is_some() && t.closed_at.is_none() && !t.record.is_null(), "{who}: {t:?}");
    assert_eq!(sys.create_record(ws, &new), sys.create_record(ws, &new), "{who}: a repeat is recognised by it");
    assert_ne!(sys.create_record(ws, &new), sys.create_record(ws, &NewTask { title: "Other", ..new.clone() }), "{who}");

    // a child is found by its parent, keeps structured metadata and only its own labels
    let options = json!([{"key": "A", "label": "one \"1\""}, {"key": "B", "label": "two"}]);
    let ask = NewTask { title: "Which?", labels: &["part"], parent: Some(&id), metadata: json!({"options": options}), ..Default::default() };
    let child = show(&sys.create(ws, &ask).unwrap());
    let mut children = vec![child.id.clone()];
    assert_eq!((child.kind.as_str(), child.parent.as_deref(), &child.labels, &child.metadata["options"]), ("task", Some(id.as_str()), &vec!["part".to_string()], &options), "{who}");
    let due = NewTask { title: "Duty 2026-12-24", parent: Some(&id), due: Some("2026-12-24"), metadata: json!({}), ..Default::default() };
    children.push(sys.create(ws, &due).unwrap());
    assert_eq!(show(&children[1]).parent.as_deref(), Some(id.as_str()), "{who}");

    // one update changes what it names and nothing else; notes grow at the end
    let all = Update {
        status: Some("in_progress"),
        metadata: vec![("exec_thread".into(), "x:1 2=3".into())],
        add_labels: vec!["new".into()],
        remove_labels: vec!["old".into()],
        note: Some("first".into()),
        assign: false,
    };
    update(&id, all.clone());
    update(&id, Update { note: Some("second \"quoted\"".into()), ..Default::default() });
    let t = show(&id);
    assert_eq!((t.status.as_str(), t.meta("exec_thread"), t.meta("model"), t.notes.as_str()), ("in_progress", Some("x:1 2=3"), Some("m"), "first\nsecond \"quoted\""), "{who}");
    assert!(t.has("new") && t.has("x") && !t.has("old") && t.assignee == Assignee::User && t.title == "Do \"it\"", "{who}: {t:?}");
    update(&id, Update { status: Some("blocked"), ..Default::default() });
    assert_eq!(show(&id).status, "blocked", "{who}");
    sys.write(ws, &id, &Write::Comment("User: yes, \"B\"".into())).unwrap();
    assert_eq!(sys.comments(ws, &id).unwrap().iter().map(|c| c.text.as_str()).collect::<Vec<_>>(), ["User: yes, \"B\""], "{who}");

    // it waits for another task, once that is said (not for its own subtask: a task system may refuse that)
    let other = top(&NewTask { title: "First this", metadata: json!({}), ..Default::default() });
    assert!(show(&id).blocked_by.is_empty(), "{who}");
    sys.write(ws, &id, &Write::WaitFor(other.clone())).unwrap();
    assert_eq!(sys.list(ws).unwrap().iter().find(|t| t.id == id).unwrap().blocked_by, [other.clone()], "{who}");
    // next to another system, the IDs of a public one say whose they are
    assert!(!sys.publishes() || sys.owns(ws, &id), "{who}");

    // closed tasks stay listed, with when and why; reopening makes them open again
    for c in children.iter().chain([&other, &id]) {
        sys.write(ws, c, &Write::Close("Delivered.".into())).unwrap();
    }
    let t = sys.list(ws).unwrap().into_iter().find(|t| t.id == id).unwrap_or_else(|| panic!("{who}: closed tasks are listed"));
    assert!(t.closed() && t.closed_at.is_some() && t.close_reason.as_deref() == Some("Delivered."), "{who}: {t:?}");
    assert!(t.has("new") && t.notes.starts_with("first") && t.meta("model") == Some("m") && t.assignee == Assignee::User, "{who}: a listed task is complete");
    assert_eq!(sys.list(ws).unwrap().len(), 4, "{who}");
    sys.write(ws, &id, &Write::Reopen).unwrap();
    let t = show(&id);
    assert!(t.status == "open" && t.closed_at.is_none(), "{who}: {t:?}");

    // an unknown task is never made up, read or written
    let none = format!("{id}999");
    assert!(!matches!(sys.show(ws, &none), Ok(Some(_))), "{who}");
    for w in [Write::Update(all), Write::Comment("x".into()), Write::Reopen, Write::Close("x".into())] {
        assert!(sys.write(ws, &none, &w).is_err(), "{who}: {w:?}");
        assert!(words(&sys.write_command(ws, &id, &w))[0] == sys.program() && sys.write_command(ws, &id, &w).contains(&id), "{who}");
    }

    // what MUTHUR tells the coordinator to run, its guard lets through
    let mut told = vec![sys.show_command(ws, &id), sys.depends_command(ws, &id, "x-1")];
    assert!(told.iter().all(|c| c.contains(&id)), "{who}: {told:?}");
    told.extend(sys.search_commands(ws, "a word"));
    assert!(told.len() > 2, "{who}: MUTHUR must be able to look for an existing task");
    for c in told {
        let words = words(&c);
        assert!(words[0] == sys.program() && sys.coordinator_may(&words[1..]), "{who}: {c}");
    }
    assert!(sys.agent_commands().iter().all(|c| c.strip_prefix("command ").unwrap_or(c).split(' ').next() == Some(sys.program())), "{who}: only its own program");
}

/// The other end of a request channel: what a person sees there and does.
pub trait OtherEnd: Sync {
    /// Everything the place shows now, in one text.
    fn sees(&self) -> String;
    /// `who` answers the message of `n`.
    fn answers(&self, who: &str, n: &Notice, a: &channel::Answer);
    /// What `who` was told last.
    fn told(&self, who: &str) -> Option<String>;
}

/// What the core expects of the connection. Whether an answer counts is the core's business (`core/src/channel/tests.rs`).
/// `people`: two whose answers count by the settings of `setup`. `secrets`: what no error may contain.
pub fn request_channel(ch: &dyn RequestChannel, setup: &channel::Setup, end: &dyn OtherEnd, people: [&str; 2], secrets: &[&str]) {
    let who = ch.name();
    identity(ch);
    assert!(!ch.on_at_first(), "{who}: the user switches it on");
    let can = ch.abilities();
    assert!(can.shows > 0 && (can.decides || !can.confirms) && (can.decides || can.writes > 0), "{who}: {can:?}");
    let named = ch.answerers(&setup.set);
    assert!(named.len() == 2 && named[0] != named[1], "{who}: {named:?}");
    assert!(ch.answerers(&provider::values(ch, &Value::Null)).is_empty(), "{who}: nobody unless the user says so");

    assert!(!ch.place(&setup.set).is_empty() && ch.place(&setup.set) != ch.place(&provider::values(ch, &Value::Null)), "{who}: the settings say where");

    let hush = |f: Failure| {
        let (Failure::Again(t) | Failure::Gone(t)) = f;
        assert!(!t.is_empty() && secrets.iter().all(|s| !t.contains(s)), "{who}: {t}");
    };
    // no secrets in this folder
    ch.connect(&channel::Setup { home: setup.home.join("other"), set: setup.set.clone() }).err().map(hush).expect("it needs its secrets");

    let mut n = Notice {
        request: "r7".into(),
        token: "r7-0123456789ab".into(),
        asks: "question",
        project: "shop".into(),
        task: Some(("shop-1".into(), "The page".into())),
        title: "Which *colour*?".into(),
        text: "Both <fit> & `match` @here.".into(),
        details: vec![],
        links: vec![("The draft".into(), "https://example.com/draft".into())],
        offers: vec![Offer::Option { key: "A".into(), label: "Blue".into(), recommended: true }, Offer::Text(can.writes)],
        elsewhere: None,
        over: None,
    };
    if can.decides {
        n.offers.extend([Offer::Approve { confirm: can.confirms }, Offer::Reject]);
    }
    let link = ch.connect(setup).map_err(hush).expect("it connects");
    let reference = link.deliver(&n).map_err(hush).expect("it delivers");
    for part in ["r7", "shop", "shop-1", "The page", "Which *colour*?", "Both <fit> & `match` @here.", "https://example.com/draft", "Blue"] {
        assert!(end.sees().contains(part), "{who}: '{part}' is missing in {}", end.sees());
    }

    let over = AtomicBool::new(false);
    let heard: Mutex<Vec<Response>> = Mutex::default();
    let take = |a: &Response| {
        let mut all = heard.lock().unwrap();
        all.push(a.clone());
        Verdict { recorded: true, text: format!("Verdict {}", all.len()) }
    };
    std::thread::scope(|s| {
        let listener = s.spawn(|| link.listen(&Ear::new(&over, &take)));
        let mut answers = vec![channel::Answer::Text("green, but later".into())];
        if can.decides {
            answers.extend([channel::Answer::Approve, channel::Answer::Reject, channel::Answer::Option("A".into())]);
        }
        for (i, a) in answers.iter().enumerate() {
            let person = i % 2;
            end.answers(people[person], &n, a);
            wait_until(who, || end.told(people[person]).is_some_and(|t| t.contains(&format!("Verdict {}", i + 1))));
            let got = heard.lock().unwrap()[i].clone();
            assert_eq!((got.token.as_str(), got.who.as_str(), &got.answer), (n.token.as_str(), named[person].as_str(), a), "{who}");
        }
        // the end of the request
        (n.offers, n.over) = (vec![], Some("Answered in the app: Blue".into()));
        if can.edits {
            link.update(&reference, &n).map_err(hush).expect("it changes its message");
            assert!(end.sees().contains("Answered in the app: Blue"), "{who}");
        } else {
            assert!(matches!(link.update(&reference, &n), Err(Failure::Gone(_))), "{who}");
        }
        over.store(true, Ordering::SeqCst);
        wait_until(who, || listener.is_finished());
        assert_eq!(listener.join().unwrap(), Ok(()), "{who}");
    });
}

fn wait_until(who: &str, done: impl Fn() -> bool) {
    let t = Instant::now();
    while !done() {
        assert!(t.elapsed().as_secs() < 10, "{who}: it did not happen");
        std::thread::sleep(Duration::from_millis(10));
    }
}
