//! The four interfaces mu-core owns (agent CLI, code host, task system, request channel): every implementation passes the same contract, and the
//! dependencies point inward. The end-to-end side of it is in `e2e.rs` (`two_*`).
use mu_beads::Beads;
use mu_claude::{ClaudeCode, Cli};
use mu_codex::Codex;
use mu_copilot::Copilot;
use mu_core::adapters::{install, provider, providers, Adapters};
use mu_core::agent_cli::{program_file, AgentCli};
use mu_core::channel::{Answer, Notice, Setup};
use mu_core::credentials::{self, Secret};
use mu_core::provider::{field, values, Category};
use mu_core::task_system::NewTask;
use mu_github::GitHub;
use mu_mock_adapters::contract::{agent_cli, code_host, identity, request_channel, task_system, task_system_at, OtherEnd, Payloads};
use mu_mock_adapters::{MockAgent, MockChannel, MockHost, MockTasks};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa1";

/// A throwaway folder that is also the user's profile and the mock's state.
fn dir() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let d = std::env::temp_dir().join(format!("mu-contract-{}", std::process::id()));
        // one of an earlier run that had the same process number
        std::fs::remove_dir_all(&d).ok();
        std::fs::create_dir_all(&d).unwrap();
        for k in ["USERPROFILE", "HOME", "CLAUDE_CONFIG_DIR", "MU_MOCK_DIR"] {
            std::env::set_var(k, &d);
        }
        std::env::set_var("MU_HOME", d.join("served"));
        d
    })
}

/// The `claude` program, in memory.
#[derive(Default)]
struct Sessions(Mutex<Vec<Value>>);

impl Cli for Sessions {
    fn agents(&self) -> Result<Vec<Value>, String> {
        Ok(self.0.lock().unwrap().clone())
    }
    fn launch(&self, cwd: &Path, args: &[String]) -> Result<String, String> {
        let mut l = self.0.lock().unwrap();
        if let Some(i) = args.iter().position(|a| a == "--resume") {
            let s = l.iter_mut().find(|s| s["sessionId"] == args[i + 1].as_str()).ok_or("no such session")?;
            (s["pid"], s["status"]) = (json!(1), json!("busy"));
            return Ok(format!("backgrounded \u{b7} {}", s["id"].as_str().unwrap()));
        }
        l.push(json!({"id": "1a2b3c4d", "sessionId": "1a2b3c4d-0000-4000-8000-000000000000", "kind": "background", "name": args[2], "cwd": cwd.to_string_lossy(), "pid": 1, "state": "working", "status": "busy"}));
        Ok("backgrounded \u{b7} 1a2b3c4d \u{b7} x".into())
    }
    fn stop(&self, short: &str) -> Result<(), String> {
        let mut l = self.0.lock().unwrap();
        let s = l.iter_mut().find(|s| s["id"] == short).ok_or("no such session")?;
        (s["pid"], s["state"]) = (json!(0), json!("stopped"));
        Ok(())
    }
}

#[test]
fn claude_code_keeps_the_agent_contract() {
    let d = dir().join("claude");
    std::fs::create_dir_all(&d).unwrap();
    let cli = ClaudeCode(Sessions::default());
    let p = Payloads {
        guarded: false,
        registers: false,
        shell: |who, line| json!({"session_id": who, "tool_name": "Bash", "tool_input": {"command": line}}),
        write: |who, file| json!({"session_id": who, "tool_name": "Write", "tool_input": {"file_path": file}}),
        unknown_tool: |who, line| json!({"session_id": who, "tool_name": "FutureShell", "tool_input": {"command": line}}),
        turn_ended: |who, text| json!({"session_id": who, "last_assistant_message": text}),
        usage: |id| json!({"type": "assistant", "message": {"id": id, "model": "claude-sonnet-5-5", "usage": {"input_tokens": 10, "output_tokens": 5}}}).to_string(),
    };
    agent_cli(&cli, &p, &d, &|_| cli.0 .0.lock().unwrap()[0]["pid"] = json!(0));
}

/// The real connection, to mu-mock acting as Copilot's server.
#[test]
fn copilot_keeps_the_agent_contract() {
    fn server() -> &'static mu_copilot::Server {
        static SERVER: mu_copilot::Server = mu_copilot::Server::none();
        &SERVER
    }
    let copilot = Copilot { program: || Ok((env!("CARGO_BIN_EXE_mu-mock").into(), vec!["copilot".into()])), server };
    let d = dir().join("copilot");
    std::fs::create_dir_all(&d).unwrap();
    let p = Payloads {
        guarded: true,
        registers: true,
        shell: |who, line| json!({"sessionId": who, "toolName": "bash", "toolArgs": {"command": line}}),
        write: |who, file| json!({"sessionId": who, "toolName": "create", "toolArgs": {"path": file}}),
        unknown_tool: |who, line| json!({"sessionId": who, "toolName": "future_shell", "toolArgs": {"command": line}}),
        turn_ended: |who, _| json!({"sessionId": who, "stopReason": "end_turn"}),
        usage: |id| json!({"type": "session.usage_record", "data": {"usage": {"accounting": {"usageId": id}, "model": "gpt-6-luna", "inputTokens": 10, "outputTokens": 5}}}).to_string(),
    };
    // its server lets a session go
    agent_cli(&copilot, &p, &d, &|id| copilot.retire(id));
}

/// The real connection, to mu-mock acting as Codex's server.
#[test]
fn codex_keeps_the_agent_contract() {
    fn server() -> &'static mu_codex::Server {
        static SERVER: mu_codex::Server = mu_codex::Server::none();
        &SERVER
    }
    let codex = Codex { program: || Ok((env!("CARGO_BIN_EXE_mu-mock").into(), vec!["codex".into()])), server };
    let d = dir().join("codex");
    std::fs::create_dir_all(&d).unwrap();
    let p = Payloads {
        guarded: false,
        registers: true,
        shell: |who, line| json!({"session_id": who, "tool_name": "Bash", "tool_input": {"command": line}}),
        write: |who, file| json!({"session_id": who, "tool_name": "apply_patch", "tool_input": {"command": format!("*** Begin Patch\n*** Add File: {file}\n+x\n*** End Patch")}}),
        unknown_tool: |who, line| json!({"session_id": who, "tool_name": "future_shell", "tool_input": {"command": line}}),
        turn_ended: |who, _| json!({"session_id": who}),
        usage: |id| json!({"type": "token_usage_record", "payload": {"response_id": id, "model": "gpt-6-luna", "usage": {"input_tokens": 10, "output_tokens": 5}}}).to_string(),
    };
    // its server lets a session go
    agent_cli(&codex, &p, &d, &|id| codex.retire(id));
}

#[test]
fn the_mock_agent_keeps_the_agent_contract() {
    let d = dir().join("mock");
    std::fs::create_dir_all(&d).unwrap();
    let p = Payloads {
        guarded: true,
        registers: false,
        shell: |who, line| json!({"run": who, "do": "shell", "line": line}),
        write: |who, file| json!({"run": who, "do": "write", "file": file}),
        unknown_tool: |who, line| json!({"run": who, "do": "teleport", "line": line}),
        turn_ended: |who, text| json!({"run": who, "text": text}),
        usage: |id| format!("2026-12-16T10:00:00Z {id} tiny-1 10 5"),
    };
    let edit = |f: &dyn Fn(&mut Value)| {
        let file = dir().join("mock-agent.json");
        let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        f(&mut v);
        std::fs::write(&file, v.to_string()).unwrap();
    };
    let park = |id: &str| edit(&|v| v["runs"].as_array_mut().unwrap().iter_mut().filter(|r| r["id"] == id).for_each(|r| r["state"] = json!("parked")));
    agent_cli(&MockAgent, &p, &d, &park);
    // and once more without the abilities a CLI may lack
    edit(&|v| v["lacks"] = json!(["resume", "messages", "usage"]));
    assert_eq!(MockAgent.abilities(), Default::default());
    agent_cli(&MockAgent, &p, &d, &park);
}

#[test]
fn both_hosts_keep_the_code_host_contract() {
    code_host(&GitHub, "acme/alpha", SHA);
    code_host(&MockHost, "alpha", SHA);
}

/// The people who have a pager.
struct Pagers;

impl Pagers {
    fn sent(&self) -> Vec<Value> {
        std::fs::read_to_string(dir().join("pager-out.jsonl")).unwrap_or_default().lines().map(|l| serde_json::from_str(l).unwrap()).collect()
    }
}

impl OtherEnd for Pagers {
    fn sees(&self) -> String {
        self.sent().iter().filter(|m| m["to"] == "C1").map(|m| m["text"].as_str().unwrap().to_string()).collect()
    }
    fn answers(&self, who: &str, n: &Notice, a: &Answer) {
        let Answer::Text(words) = a else { panic!("a pager only sends words") };
        let line = json!({"from": who, "text": format!("{} {words}", n.token)});
        let mut f = std::fs::File::options().create(true).append(true).open(dir().join("pager-in.jsonl")).unwrap();
        std::io::Write::write_all(&mut f, format!("{line}\n").as_bytes()).unwrap();
    }
    fn told(&self, who: &str) -> Option<String> {
        self.sent().iter().rfind(|m| m["to"] == who).map(|m| m["text"].as_str().unwrap().into())
    }
}

/// Removes the entries it made in the computer's credential store.
struct Entered(PathBuf, &'static str, [&'static str; 2]);

impl Drop for Entered {
    fn drop(&mut self) {
        self.2.iter().for_each(|f| drop(credentials::put(&self.0, self.1, f, None)));
    }
}

#[test]
fn the_pager_keeps_the_channel_contract() {
    install_all();
    let home = dir().join("pager");
    std::fs::create_dir_all(home.join("other")).unwrap();
    let entered = Entered(home.clone(), "pager", ["app_token", "bot_token"]);
    for (field, value) in [("app_token", "app-hush"), ("bot_token", "bot-hush")] {
        match credentials::put(&home, "pager", field, Some(&Secret::new(value.into()))) {
            // a computer without a keyring
            Err(e) if cfg!(not(windows)) => return assert!(e.contains("Secret Service"), "{e}"),
            r => r.unwrap(),
        }
    }
    let cfg = json!({"providers": {"pager": {"channel": "C1", "users": ["U1", "U2"]}}});
    let setup = Setup { home, set: values(&MockChannel, &cfg, None) };
    request_channel(&MockChannel, &setup, &Pagers, ["U1", "U2"], &["hush"]);
    drop(entered);
}

/// The service as the app hosts it, with a channel next to it. A request that waits is answered over the channel, the next one
/// by the window, also after a restart; a pull request is shown as the window read it.
#[test]
fn a_running_service_takes_answers_from_the_window_and_from_a_channel() {
    use mu_core::desktop::{Instruction, Target};
    use mu_core::service::Service;
    use std::time::{Duration, Instant};
    install_all();
    let home = dir().join("served");
    assert_eq!(mu_core::status::find_home(), home);
    let state = home.join("state");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::write(home.join("projects.yaml"), "timezone: UTC\nprojects: []\nproviders:\n  pager:\n    enabled: true\n    channel: C2\n    users: [U7]\n").unwrap();
    let request = |id: &str, kind: &str, reference: &str, subject: Value, binding: Value| json!({"id": id, "kind": kind, "ref": reference, "project": "shop", "phase": "awaiting", "revision": 1, "asked_at": "2026-12-26T10:00:00Z", "subject": subject, "binding": binding});
    let question = |id: &str| request(id, "decision", "", json!({"kind": "question", "title": format!("Colour {id}?"), "context": "Both fit."}), Value::Null);
    let merge = request("r3", "approval", "acme/shop#7", json!({"kind": "pr-review", "title": "acme/shop#7"}), json!({"operation": "merge", "approved": false, "requested": true}));
    std::fs::write(state.join("actions.json"), json!({"counter": 3, "actions": [question("r1"), question("r2"), merge]}).to_string()).unwrap();
    let _entered = Entered(home.clone(), "pager", ["app_token", "bot_token"]);

    let until = |what: &str, done: &dyn Fn() -> bool| {
        let t = Instant::now();
        while !done() {
            assert!(t.elapsed().as_secs() < 60, "it did not happen: {what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    let sent = |to: &str| -> Vec<String> { Pagers.sent().iter().filter(|m| m["to"] == to).map(|m| m["text"].as_str().unwrap().to_string()).collect() };
    let about = |id: &str| sent("C2").into_iter().filter(|t| t.starts_with(&format!("{id} "))).collect::<Vec<_>>();
    let answers = |id: &str, words: &str, again: bool| -> String {
        let token = about(id)[0].split_whitespace().find(|w| w.starts_with(&format!("{id}-"))).unwrap().to_string();
        let n = sent("U7").len();
        let written = std::cell::Cell::new(None::<Instant>);
        until("the verdict", &|| {
            // what is written before the channel is connected is lost: then again, as its user would
            if written.get().is_none_or(|t| again && t.elapsed().as_secs() >= 1) {
                let mut f = std::fs::File::options().create(true).append(true).open(dir().join("pager-in.jsonl")).unwrap();
                std::io::Write::write_all(&mut f, format!("{}\n", json!({"from": "U7", "text": format!("{token} {words}")})).as_bytes()).unwrap();
                written.set(Some(Instant::now()));
            }
            sent("U7").len() > n
        });
        sent("U7").remove(n)
    };
    let saved = |id: &str| -> Value {
        let v: Value = serde_json::from_str(&std::fs::read_to_string(state.join("actions.json")).unwrap()).unwrap();
        v["actions"].as_array().unwrap().iter().find(|r| r["id"] == id).unwrap().clone()
    };

    let service = Service::start(&home).unwrap_or_else(|_| panic!("the service starts"));
    service.instruct(Instruction::PullRequestSeen("acme/shop#7".into(), mu_core::channel::Seen { title: "The page".into(), head: Ok(SHA.into()) })).unwrap();
    std::thread::sleep(Duration::from_millis(200));
    assert!(sent("C2").is_empty(), "it has no tokens yet");
    for (setting, value) in [("app_token", "app-hush"), ("bot_token", "bot-hush")] {
        match service.instruct(Instruction::SetSecret { provider: "pager".into(), setting: setting.into(), value: Some(Secret::new(value.into())) }) {
            // a computer without a keyring
            Err(e) if cfg!(not(windows)) => return assert!(e.contains("Secret Service"), "{e}"),
            r => drop(r.unwrap()),
        }
    }
    until("all three are delivered", &|| sent("C2").len() == 3);
    let shown = about("r3").remove(0);
    assert!(shown.contains("The page") && shown.contains(SHA) && shown.contains("cannot be given here"), "{shown}");
    assert_eq!(answers("r1", "dark green, please", false), "Recorded.");
    assert!(answers("r1", "no, blue", false).contains("already"));
    assert!(service.stop(Duration::from_secs(20)));
    drop(service);
    assert_eq!((saved("r1")["response"].as_str(), saved("r1")["recorded_by"].as_str()), (Some("User: dark green, please"), Some("pager")));

    let service = Service::start(&home).unwrap_or_else(|_| panic!("it starts again"));
    let target = Target::item(&mu_core::inbox::question_item(&mu_core::ledger::Request::from_json(&saved("r2"))));
    service.instruct(Instruction::Respond(target, mu_core::inbox::Action::Comment("black".into()))).unwrap();
    // it says so to whoever is late, and sends nothing twice
    assert!(answers("r2", "white", true).contains("already"));
    assert_eq!(sent("C2").len(), 3);
    assert!(service.stop(Duration::from_secs(20)));
    drop(service);
    assert_eq!((saved("r2")["response"].as_str(), saved("r2")["recorded_by"].as_str()), (Some("User: black"), Some("app")));
    for f in std::fs::read_dir(&state).unwrap().flatten().map(|f| f.path()).filter(|f| f.is_file()) {
        let text = String::from_utf8_lossy(&std::fs::read(&f).unwrap()).into_owned();
        assert!(!text.contains("hush") && (f.extension().is_none_or(|x| x != "log") || !text.contains("green")), "{}", f.display());
    }
}

/// mu-mock acting as `bd`.
struct MockBd;

impl mu_beads::Cli for MockBd {
    fn run(&self, cwd: Option<&Path>, args: &[&str]) -> Result<String, String> {
        let mut c = std::process::Command::new(env!("CARGO_BIN_EXE_mu-mock"));
        let o = c.arg("bd").args(args).env("MU_MOCK_DIR", dir()).current_dir(cwd.unwrap_or(dir())).output().unwrap();
        if o.status.success() {
            Ok(String::from_utf8(o.stdout).unwrap())
        } else {
            Err(String::from_utf8_lossy(&o.stderr).into_owned())
        }
    }
    fn user(&self, _: &str) -> Result<String, String> {
        Ok("mock-user".into())
    }
}

/// An empty folder for the task database of one test.
fn board(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("MUTHUR-{name}-{}", std::process::id()));
    std::fs::remove_dir_all(&d).ok();
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn beads_keeps_the_task_contract() {
    task_system(&Beads(MockBd), &board("contract-beads"), "bx");
}

/// mu-mock acting as `gh`, with a folder of its own for GitHub and for MUTHUR's part.
struct MockGh(PathBuf);

impl mu_github::Cli for MockGh {
    fn run(&self, args: &[&str]) -> Result<String, String> {
        let o = std::process::Command::new(env!("CARGO_BIN_EXE_mu-mock")).arg("gh").args(args).env("MU_MOCK_DIR", &self.0).output().unwrap();
        if o.status.success() {
            Ok(String::from_utf8(o.stdout).unwrap())
        } else {
            Err(String::from_utf8_lossy(&o.stderr).into_owned())
        }
    }
    fn state(&self) -> PathBuf {
        self.0.join("state")
    }
}

#[test]
fn github_issues_keep_the_task_contract() {
    let d = board("contract-issues");
    let gh = MockGh(d.join("gh"));
    std::fs::create_dir_all(&gh.0).unwrap();
    let file = gh.0.join("gh.json");
    std::fs::write(&file, json!({"repos": {"Acme/shop.web": {"issues": []}}}).to_string()).unwrap();
    // somebody opens an issue on GitHub
    let seed = |t: &NewTask| {
        let mut st: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        let issues = st["repos"]["Acme/shop.web"]["issues"].as_array_mut().unwrap();
        let n = issues.len() + 1;
        let body = match t.acceptance {
            Some(a) => format!("{}\n\n## Acceptance criteria\n\n{a}", t.description.unwrap_or("")),
            None => t.description.unwrap_or("").to_string(),
        };
        issues.push(json!({"number": n, "title": t.title, "body": body, "state": "OPEN", "url": format!("https://github.com/Acme/shop.web/issues/{n}"), "labels": [], "comments": [],
            "assignees": [{"login": "mock-user"}], "createdAt": "2026-12-01T00:00:00Z", "updatedAt": "2026-12-01T00:00:00Z"}));
        std::fs::write(&file, st.to_string()).unwrap();
        format!("acme.shop.web-{n}")
    };
    task_system_at(&mu_github::Issues(gh), "Acme/shop.web", "acme.shop.web", Some(&seed));
    // MUTHUR made no issue itself, and no word of its own reached GitHub
    let st: Value = serde_json::from_str(&std::fs::read_to_string(d.join("gh/gh.json")).unwrap()).unwrap();
    let issues = st["repos"]["Acme/shop.web"]["issues"].as_array().unwrap();
    assert_eq!(issues.len(), 2);
    assert!(issues.iter().all(|i| i["comments"].as_array().unwrap().is_empty() && i["labels"].as_array().unwrap().is_empty()), "{issues:?}");
    std::fs::remove_dir_all(&d).ok();
}

#[test]
fn the_mock_task_system_keeps_the_task_contract() {
    dir();
    task_system(&MockTasks, &board("contract-cards"), "bx");
}

fn install_all() {
    dir();
    install(Adapters {
        agents: &[&mu_claude::CLAUDE_CODE, &mu_copilot::COPILOT, &mu_codex::CODEX, &MockAgent],
        hosts: &[&GitHub, &MockHost],
        // the default is a choice of its own, not the first one
        tasks: &[&MockTasks, &mu_beads::BEADS, &mu_github::ISSUES],
        default_tasks: &mu_beads::BEADS,
        channels: &[&mu_slack::SLACK, &mu_telegram::TELEGRAM, &MockChannel],
    });
}

/// Everything the shipped exes list, with the test-only providers next to it: all it takes to add one is its entry here.
#[test]
fn all_providers_are_in_one_list() {
    install_all();
    let list: Vec<(Category, &str, &str)> = providers().map(|p| (p.category(), p.provider().id(), p.provider().name())).collect();
    assert_eq!(
        list,
        [
            (Category::Agent, "claude", "Claude Code"),
            (Category::Agent, "copilot", "GitHub Copilot"),
            (Category::Agent, "codex", "OpenAI Codex"),
            (Category::Agent, "mock", "Mock Agent"),
            (Category::Task, "cards", "Cards"),
            (Category::Task, "beads", "Beads"),
            (Category::Task, "github-issues", "GitHub Issues"),
            (Category::CodeHost, "github", "GitHub"),
            (Category::CodeHost, "forge", "Forge"),
            (Category::RequestChannel, "slack", "Slack"),
            (Category::RequestChannel, "telegram", "Telegram"),
            (Category::RequestChannel, "pager", "Pager"),
        ]
    );
    providers().for_each(|p| identity(p.provider()));
    assert!(provider("nobody").is_none());

    // what it can do comes from its interface
    let can = |id: &str| provider(id).unwrap().capabilities().into_iter().filter(|c| c.has).map(|c| c.id).collect::<Vec<_>>();
    assert_eq!(can("claude"), ["coordinator", "resume", "messages", "usage"]);
    assert_eq!(can("copilot"), ["coordinator", "resume", "messages", "usage"]);
    assert_eq!(can("codex"), ["coordinator", "resume", "messages", "usage"]);
    assert!(!can("mock").contains(&"coordinator"));
    assert_eq!((can("beads"), can("github-issues")), (vec!["private_tasks"], vec![]));
    assert_eq!(can("telegram"), can("slack"));
    assert_eq!((can("slack"), can("pager")), (vec!["approvals", "merges", "text", "edits"], vec!["text"]));

    // the settings of one nobody knew before are read like all others
    let cfg = json!({"providers": {"mock": {"retries": "4", "mood": "brisk"}, "pager": {"channel": "C1", "users": ["U1", "U2"], "bot_token": "in the wrong place"}}, "projects": [{"id": "a", "providers": {"mock": {"retries": "0", "tools": ["shell"]}}}]});
    let v = values(&MockAgent, &cfg, Some(&cfg["projects"][0]));
    assert_eq!((v.text("retries"), v.list("tools"), v.text("mood")), (Some("0"), vec!["shell"], Some("brisk")));
    let v = values(&MockChannel, &cfg, None);
    assert_eq!((v.list("users"), v.text("bot_token")), (vec!["U1", "U2"], None));
    let e = v.usable(&MockChannel, &[]).unwrap_err();
    assert!(e.contains("bot_token is a secret") && !e.contains("wrong place"), "{e}");
    assert!(!field(&MockChannel, "app_token").unwrap().parse("xyz-123").unwrap_err().contains("xyz"));
}

/// A real agent CLI costs the user money. `crates/.cargo/config.toml` keeps every one away from whatever Cargo starts.
#[test]
fn no_test_can_reach_a_real_agent() {
    let shipped: &[&dyn AgentCli] = &[&mu_claude::CLAUDE_CODE, &mu_copilot::COPILOT, &mu_codex::CODEX];
    // the list above is the one of the app
    let app = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../app/src/main.rs")).unwrap();
    let agents = app.split("agents: &[").nth(1).and_then(|s| s.split(']').next()).unwrap();
    assert_eq!(agents.split(',').count(), shipped.len(), "name the new one here too: {agents}");
    for cli in shipped {
        let var = format!("MU_{}", cli.program().to_uppercase());
        assert!(std::env::var_os(&var).is_some(), "{var} is not set: add it to crates/.cargo/config.toml, and run the tests with Cargo from crates/");
        let e = mu_core::resolve(&program_file(*cli)).expect_err("a test found a program for it");
        assert!(e.contains(&var), "{e}");
        // and it does not find one by itself either
        assert!(cli.health().iter().any(|c| !c.ok && c.detail.contains(&var)), "{var}: {:?}", cli.health());
    }
}

/// The mock is only as good as this says: run it by hand after a Beads update or a change to the adapter.
#[test]
#[ignore = "needs the real bd on PATH"]
fn the_installed_beads_keeps_the_task_contract() {
    let d = board("contract-real-beads");
    task_system(&mu_beads::BEADS, &d, "bx");
    std::fs::remove_dir_all(&d).ok();
}

/// `runtime/AGENTS.md`: MUTHUR reads it on every turn, so it stays short; it names no provider and leaves the how-to to mu.exe.
#[test]
fn the_coordinators_rules_are_short_and_name_no_provider() {
    let text = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../runtime/AGENTS.md")).unwrap();
    assert!(text.lines().count() <= 30, "{} lines: put how to use MUTHUR into mu.exe's help instead", text.lines().count());
    for w in ["SendMessage", "ListAgents", "notify_when_idle", "Claude", "claude", "PreToolUse", "Haiku", "Opus", "Beads", "`bd", "`gh", "GitHub", "Slack", "--append-notes"] {
        assert!(!text.contains(w), "'{w}' belongs in its adapter");
    }
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            rust_files(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

/// The normal dependencies in a Cargo.toml.
fn dependencies(package: &str) -> Vec<String> {
    let text = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join(package).join("Cargo.toml")).unwrap().replace("\r\n", "\n");
    // also those of one system only: [target.'cfg(windows)'.dependencies]
    let sections = text.split("\n[").filter(|s| s.lines().next().is_some_and(|l| l.ends_with("dependencies]") && !l.contains('-')));
    sections.flat_map(|s| s.lines().skip(1)).filter(|l| !l.starts_with('#')).filter_map(|l| l.split_once('=')).map(|(k, _)| k.trim().to_string()).collect()
}

/// Whoever calls `Secret::expose` has the secret itself: only the provider it belongs to, for its own service.
#[test]
fn only_a_provider_reads_its_secret() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut files = vec![];
    for d in ["protocol/src", "core/src", "app/src", "mu/src"] {
        rust_files(&root.join(d), &mut files);
    }
    let reads: Vec<_> = files.iter().filter(|f| std::fs::read_to_string(f).unwrap().contains(".expose(")).collect();
    assert!(reads.len() == 1 && reads[0].ends_with("credentials.rs"), "{reads:?}");
}

/// A core source file without its test code: the test module at its end, and every other item marked `#[cfg(test)]`.
fn product_lines(text: &str) -> Vec<(usize, &str)> {
    let mut lines = text.lines().enumerate().map(|(i, l)| (i + 1, l)).peekable();
    let mut out = vec![];
    while let Some((n, l)) = lines.next() {
        if l.trim() != "#[cfg(test)]" {
            out.push((n, l));
            continue;
        }
        while lines.next_if(|(_, l)| l.trim_start().starts_with("#[")).is_some() {}
        let indent = |l: &str| l.len() - l.trim_start().len();
        // the contents of the test module need not be indented, but nothing follows it
        let Some((_, first)) = lines.next().filter(|(_, l)| *l != "mod tests {") else { break };
        // an item in braces ends with the brace below its first line, any other one with that line
        if first.trim_end().ends_with('{') {
            for (_, l) in lines.by_ref() {
                if indent(l) == indent(first) && l.trim_start().starts_with('}') {
                    break;
                }
            }
        }
    }
    out
}

/// A provider, its program, its models or its tools.
fn names_a_provider(line: &str) -> bool {
    let l = line.to_lowercase();
    let part = [
        "claude",
        "anthropic",
        "haiku",
        "sonnet",
        "copilot",
        "codex",
        "openai",
        "github",
        "slack",
        "beads",
        "sendmessage",
        "listagents",
        "pretooluse",
        "posttooluse",
        "asyncrewake",
        "bash tool",
        "\"bash(",
    ];
    part.iter().any(|w| l.contains(w)) || l.split(|c: char| !c.is_ascii_alphanumeric()).any(|w| ["bd", "gh", "opus"].contains(&w))
}

/// The core knows no provider, in its comments neither: what is special to one is in its adapter, or declared by it.
#[test]
fn the_core_names_no_provider() {
    let sample = "use a;\n#[cfg(test)]\n#[path = \"beads.rs\"]\nmod beads;\nfn f() {\n    #[cfg(test)]\n    return bd();\n    g()\n}\n#[cfg(test)]\nfn bd() {\n    bd()\n}\n// bd\n#[cfg(test)]\nmod tests {\nfn bd() {\n}\n}\n";
    let left = product_lines(sample);
    assert_eq!(left, [(1, "use a;"), (5, "fn f() {"), (8, "    g()"), (9, "}"), (14, "// bd")]);
    assert_eq!(left.iter().filter(|(_, l)| names_a_provider(l)).count(), 1);
    for (line, want) in [
        ("run(\"bd\")", true),
        ("BEADS", true),
        ("beads_prefix", true),
        ("MU_BD", true),
        ("`bd list`", true),
        ("abd, bdx", false),
        ("Claude Code", true),
        ("gh pr view", true),
        ("high, opusx", false),
        ("a GitHub repo", true),
        ("SlackApi", true),
        ("on Opus", true),
        ("<ws>/.claude/worktrees/<id>", true),
        ("~/.claude/settings", true),
    ] {
        assert_eq!(names_a_provider(line), want, "{line}");
    }

    let core = Path::new(env!("CARGO_MANIFEST_DIR")).join("../core");
    let mut files = vec![core.join("Cargo.toml")];
    rust_files(&core.join("src"), &mut files);
    // modules that only tests have
    files.retain(|f| !f.ends_with("inbox/testkit.rs") && !f.ends_with("agents/fake.rs"));
    assert!(files.len() > 60, "{}", files.len());
    let mut found = vec![];
    for f in files {
        let text = std::fs::read_to_string(&f).unwrap();
        found.extend(product_lines(&text).into_iter().filter(|(_, l)| names_a_provider(l)).map(|(n, l)| format!("{}:{n}: {}", f.display(), l.trim())));
    }
    assert!(found.is_empty(), "the core names a provider - put it into crates/adapters:\n{}", found.join("\n"));
}

#[test]
fn dependencies_point_inward() {
    assert_eq!(
        dependencies("protocol"),
        ["serde", "serde_json", "interprocess", "widestring", "windows-sys", "rustix"],
        "the requests of mu and the local connection depend on nothing of MUTHUR and on no provider"
    );
    let own: Vec<String> = dependencies("core").into_iter().filter(|d| d.starts_with("mu")).collect();
    assert_eq!(own, ["mu-protocol"], "besides its own requests, the core depends on no other part of MUTHUR");
    for a in ["claude", "copilot", "codex", "github", "beads", "slack", "telegram", "mock"] {
        let own: Vec<String> = dependencies(&format!("adapters/{a}")).into_iter().filter(|d| d.starts_with("mu")).collect();
        assert_eq!(own, ["mu-core"], "adapters/{a} knows only the core");
    }
    // outside the lists in main.rs, the core and the app name no implementation: a program, an id or an address
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut files = vec![];
    rust_files(&root.join("protocol/src"), &mut files);
    rust_files(&root.join("core/src"), &mut files);
    rust_files(&root.join("app/src"), &mut files);
    assert!(files.len() > 40, "{}", files.len());
    let mut found = vec![];
    // a test fixture of the core, never in a normal build
    files.retain(|f| !f.ends_with("inbox/testkit.rs") && !f.ends_with("agents/fake.rs"));
    for f in files {
        let text = std::fs::read_to_string(&f).unwrap().replace("\r\n", "\n");
        let product = text.split("#[cfg(test)]\nmod tests").next().unwrap();
        let product = &product.replace("SendMessageW", "");
        // inside the call that lists the providers, over as many lines as it takes
        let mut installing = false;
        for (n, line) in product.lines().enumerate().filter(|(_, l)| !l.trim_start().starts_with("//")) {
            let names_one = [
                "\"claude\"",
                "\"copilot",
                "Copilot\"",
                "\"codex",
                "Codex\"",
                "\"gh\"",
                "\"github\"",
                "\"bd\"",
                "\"bd ",
                "\"beads\"",
                "\"Beads\"",
                "(\".beads",
                "\"claude:",
                "\"https://github.com",
                "strip_prefix(\"claude",
                "SendMessage",
                "ListAgents",
                "notify_when_idle",
                "Slack",
                "\"slack",
                "Claude Code",
                "claude agents",
                "claude stop",
                "claude --bg",
            ]
            .iter()
            .any(|w| line.contains(w));
            installing |= line.contains("adapters::install(");
            let listed = installing || line.contains("mu_claude::CLAUDE_CODE");
            installing &= !line.trim_end().ends_with("});");
            if names_one
                || ((line.contains("mu_claude::")
                    || line.contains("mu_copilot::")
                    || line.contains("mu_codex::")
                    || line.contains("mu_github::")
                    || line.contains("mu_beads::")
                    || line.contains("mu_slack::")
                    || line.contains("mu_telegram::"))
                    && !listed)
            {
                found.push(format!("{}:{}: {}", f.display(), n + 1, line.trim()));
            }
        }
    }
    // the app hosts MUTHUR's terminal and shows state; whatever changes coordination state is an instruction to the core
    let mut app = vec![];
    rust_files(&root.join("app/src"), &mut app);
    for f in app {
        let text = std::fs::read_to_string(&f).unwrap().replace("\r\n", "\n");
        let product = text.split("#[cfg(test)]\nmod tests").next().unwrap();
        for word in ["sessions::update", "sessions::upsert", "set_mu_state", "write_settings", "default_agent", "coordinator::start", "coordinator::runs", "coordinator::close"] {
            assert!(!product.contains(word), "{}: {word} belongs to the core: ask with a desktop::Instruction", f.display());
        }
        // it reads no file of MUTHUR's state and starts no mu: what it shows is the view of the core in its own process
        for word in [
            "mu.exe",
            "mu_exe",
            "state_dir",
            "sessions::load",
            "sessions::find",
            "sessions::mu(",
            "ledger::load",
            "ledger::pending",
            "ledger::mu_state",
            "limits::load",
            "deliverable::all",
            "snapshot_tokens",
            "queue::load",
            "coordinator::signal",
            "sessions.json",
            "actions.json",
            "actions.jsonl",
            "mu.json",
            "limits.json",
            "queue.json",
            "usage.jsonl",
            "deliverables.json",
            "projects.yaml",
        ] {
            assert!(!product.lines().any(|l| !l.trim_start().starts_with("//") && l.contains(word)), "{}: {word}: take it from the core's view (client::observe)", f.display());
        }
    }
    assert!(found.is_empty(), "put this behind AgentCli, CodeHost, TaskSystem or RequestChannel:\n{}", found.join("\n"));
    // mu.exe is its client in the protocol crate and nothing more: Cargo cannot link the core or a provider into it
    let mu = std::fs::read_to_string(root.join("mu/src/main.rs")).unwrap();
    let code: Vec<&str> = mu.lines().map(str::trim).filter(|l| !l.starts_with("//")).collect();
    assert_eq!(code, ["fn main() {", "mu_protocol::client::main();", "}"]);
    // the shipped exes do not contain the mocks
    assert!(!dependencies("app").iter().any(|d| d.contains("mock")));
    assert!(!std::fs::read_to_string(root.join("mu/src/main.rs")).unwrap().contains("mock"));
    for script in ["package.ps1", "package.sh"] {
        let package = std::fs::read_to_string(root.join("../scripts").join(script)).unwrap();
        assert!(!package.contains("testbed") && !package.contains("*.exe"), "{script} names the two exes it ships");
    }
}
