//! mu-testbed, never packaged: the core service without a window, for the tests. `mu.exe` talks to it as it talks to the app.
//!
//!     mu-testbed serve [both] until stdin ends. Each line on stdin is a request of the app, or one of these: "start-waiting"
//!                                   (what the service does by itself, now); "look" (the view the window shows, after every
//!                                   source was asked again); "view" (the latest view, as it is); "flush" (everything that waits to be saved, now). Its answer is the line {"n": <which one, from 0>, "out", "err", "code"}.
//!                                   both: with a second agent CLI, code host and task system next to the real ones, and a second request channel
//!                                   (`tests/adapters.rs`; the list below is all it takes to add one)
//!     mu-testbed burst <callers> <times> <command>
//!                                   a command of mu from many callers at once, each so many times in a row; {n} in the command is
//!                                   the number of the request, from 0. One answer per line
use mu_core::adapters::{install, Adapters};
use mu_core::cmd::client;
use mu_core::desktop::Instruction;
use mu_core::observe::View;
use mu_core::process::Process;
use mu_core::service::{NotStarted, Service};
use mu_core::sessions::{self, Session};
use serde_json::{json, Value};
use std::io::BufRead;
use std::time::Duration;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["serve"] => install(Adapters {
            agents: &[&mu_claude::CLAUDE_CODE, &mu_copilot::COPILOT, &mu_codex::CODEX],
            hosts: &[&mu_github::GitHub],
            tasks: &[&mu_beads::BEADS, &mu_github::ISSUES],
            default_tasks: &mu_beads::BEADS,
            channels: &[&mu_slack::SLACK, &mu_telegram::TELEGRAM],
        }),
        ["serve", "both"] => install(Adapters {
            agents: &[&mu_claude::CLAUDE_CODE, &mu_copilot::COPILOT, &mu_codex::CODEX, &mu_mock_adapters::MockAgent],
            hosts: &[&mu_github::GitHub, &mu_mock_adapters::MockHost],
            tasks: &[&mu_beads::BEADS, &mu_github::ISSUES, &mu_mock_adapters::MockTasks],
            default_tasks: &mu_beads::BEADS,
            channels: &[&mu_slack::SLACK, &mu_telegram::TELEGRAM, &mu_mock_adapters::MockChannel],
        }),
        ["burst", callers, times, ..] => return burst(callers.parse().unwrap(), times.parse().unwrap(), &args[3..]),
        _ => panic!("usage: mu-testbed serve [both] | burst <callers> <times> <command>"),
    }
    serve();
}

fn burst(callers: usize, times: usize, args: &[String]) {
    let together = std::sync::Barrier::new(callers);
    std::thread::scope(|s| {
        for c in 0..callers {
            let together = &together;
            s.spawn(move || {
                together.wait();
                for t in 0..times {
                    let words: Vec<String> = args.iter().map(|a| a.replace("{n}", &(c * times + t).to_string())).collect();
                    let a = client::run(&words.iter().map(String::as_str).collect::<Vec<_>>());
                    assert_eq!(a.code, 0, "{words:?}: {}", a.err);
                    println!("{}", a.out.replace(['\n', '\r'], " "));
                }
            });
        }
    });
}

/// `{"program": 123, "on": true}`: what the process 123 starts counts as started by MUTHUR's session, until `on` is false.
fn as_coordinator(program: u32, on: bool) -> Result<(), String> {
    const MADE_UP: &str = "made-up-for-one-call";
    let me = Process::of(program);
    let cfg = mu_core::status::load().map(|c| c.cfg).unwrap_or_default();
    sessions::update(&mu_core::status::find_home(), |list| {
        if !on {
            list.retain(|s| s.session_id != MADE_UP);
            list.iter_mut().filter(|s| s.process == me).for_each(|s| s.process = None);
            return Ok(());
        }
        match list.iter_mut().find(|s| s.role == sessions::COORDINATOR && !s.ended()) {
            Some(s) if s.process.is_none() => s.process = me,
            Some(_) => {}
            None => list.push(Session {
                session_id: MADE_UP.into(),
                role: sessions::COORDINATOR.into(),
                agent: mu_core::provider::agent_in_use(&cfg).id().into(),
                started_at: "2026-01-01T00:00:00Z".into(),
                process: me,
                ..Default::default()
            }),
        }
        Ok(())
    })
}

/// `{"forget_log": "<session>"}`: the session's log is unknown until its next hook arrives, so a test sees when one did.
fn answer(service: &Service, line: &str) -> Result<Value, String> {
    if line == "\"start-waiting\"" {
        return mu_core::agents::start_waiting();
    }
    if line == "\"flush\"" {
        return Ok(json!(mu_core::store::flush(Duration::from_secs(60))));
    }
    let v: Value = serde_json::from_str(line).unwrap_or_default();
    if let Some(program) = v["program"].as_u64() {
        return as_coordinator(program as u32, v["on"] == true).map(|()| Value::Null);
    }
    // whether a secret is this one, without telling it
    if let Some(is) = v["secret"].as_array() {
        let text = |n: usize| is.get(n).and_then(Value::as_str).unwrap_or_default();
        let kept = mu_core::credentials::secret(&mu_core::status::find_home(), mu_core::provider::find(text(0))?, text(1))?;
        return Ok(kept.map_or(Value::Null, |s| json!(s.expose() == text(2))));
    }
    if let Some(id) = v["forget_log"].as_str() {
        return sessions::update(&mu_core::status::find_home(), |list| {
            list.iter_mut().find(|s| s.session_id == id).ok_or("no such session")?.transcript.clear();
            Ok(Value::Null)
        });
    }
    let shown = |v: &View| {
        let mut out = serde_json::to_value(&*v.snapshot).map_err(|e| e.to_string())?;
        out["permissions"] = json!(v.activity.permissions);
        out["workers"] = json!(v.activity.workers.iter().flatten().map(|((p, t), w)| (format!("{p}:{t}"), w)).collect::<std::collections::BTreeMap<_, _>>());
        let row = |i: &mu_core::observe::DItem| json!({"name": i.d.name, "url": i.d.url, "path": i.d.best_path(), "exists": i.exists});
        out["deliverables"] = json!(v.activity.deliverables.iter().map(|((p, t), l)| (format!("{p}:{t}"), l.iter().map(row).collect())).collect::<std::collections::BTreeMap<String, Vec<Value>>>());
        Ok(out)
    };
    if line == "\"look\"" {
        return shown(&*service.observe().look(Duration::from_secs(90))?);
    }
    if line == "\"view\"" {
        return service.observe().newer(0).and_then(|(_, v, _)| v).map_or(Err("no view yet".into()), |v| shown(&v));
    }
    let what: Instruction = serde_json::from_str(line).map_err(|e| mu_core::refuse(format!("Invalid request of the app: {e}")))?;
    service.instruct(what)
}

fn serve() {
    let service = match Service::start(&mu_core::status::find_home()) {
        Ok(s) => s,
        Err(NotStarted::Running) => panic!("already running"),
        Err(NotStarted::Failed(why)) => panic!("{why}"),
    };
    println!("ready");
    std::thread::scope(|s| {
        for (n, line) in std::io::stdin().lock().lines().map_while(Result::ok).enumerate() {
            let service = &service;
            s.spawn(move || {
                let a = mu_core::call::answer_of(answer(service, &line), &[]);
                println!("{}", json!({"n": n, "out": a.out, "err": a.err, "code": a.code}));
            });
        }
    });
    println!("{}", if service.stop(Duration::from_secs(60)) { "stopped" } else { "stopped too early" });
}
