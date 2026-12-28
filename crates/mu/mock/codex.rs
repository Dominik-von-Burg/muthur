//! `codex app-server`: the server of OpenAI Codex CLI as version 0.175.0 behaves, seen offline with a made-up model. JSON-RPC without the
//! version field, one message a line, until stdin ends; its sessions end with it, their conversations stay.
//!
//! State in `$MU_MOCK_DIR/codex.json`: {threads: [{id, name, originator, cwd, model, path, opened: [what start and resume said], turns: [what
//! each turn/start said], heard: [messages], ran: [commands and changed files], refused: [what the model was told]}]}. The test may add:
//! `projects`: the folders the user trusts, as config.toml has them; `ruled`: commands that the rules of a trusted folder allow;
//! `wide`: an answer that says more than asked, merged into that of every start (`{"start": {..}}`) or of a session that runs
//! (`{"run": {..}}`); `signed_out`. A file `codex-version` there is the version it says it has. A session logs to
//! `<home>/.codex/sessions/2026/12/27/rollout-x-<id>.jsonl`.
//!
//! MUTHUR's own session is in `codex_terminal`, and what the test says about switches, trust and hooks.
//!
//! The model: `RUN<command>` in a message calls the shell with it, `WRITE<file>` changes a file, `ASK<x>` sends the request of type x
//! (`user`: a question; else a permission for more than one call), `FAIL<why>` fails the turn. Every other message just ends it.
use super::codex_terminal::{self, Flags};
use super::{now_iso, R};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Server {
    dir: PathBuf,
    /// Those of its command line. With some it is the server that opens MUTHUR's own session.
    flags: Flags,
    /// The client may use what Codex calls experimental.
    experimental: std::sync::atomic::AtomicBool,
    state: Mutex<Value>,
    /// The sessions it runs, with their turn.
    running: Mutex<HashMap<String, Option<String>>>,
    /// The open requests: session and who waits.
    asked: Mutex<HashMap<u64, (String, Sender<Value>)>>,
    next: AtomicU64,
}

fn send(v: &Value) {
    let mut out = std::io::stdout().lock();
    writeln!(out, "{v}").and_then(|()| out.flush()).ok();
}

fn notify(method: &str, params: Value) {
    send(&json!({"method": method, "params": params}));
}

pub fn home() -> PathBuf {
    let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    var("CODEX_HOME").unwrap_or_else(|| var("USERPROFILE").or_else(|| var("HOME")).unwrap().join(".codex"))
}

pub fn run(d: &Path, args: &[String]) -> R<String> {
    let (flags, rest) = Flags::read(d, args)?;
    if rest != ["app-server"] {
        return codex_terminal::run(d, &flags, &rest, args);
    }
    let mut state: Value = std::fs::read_to_string(d.join("codex.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(json!({}));
    if state["threads"].is_null() {
        state["threads"] = json!([]);
    }
    // `codex-server`: the process id of the server that started last
    std::fs::write(d.join("codex-server"), std::process::id().to_string()).unwrap();
    let s = Arc::new(Server { dir: d.into(), flags, state: Mutex::new(state), next: AtomicU64::new(1), ..Default::default() });
    for line in std::io::stdin().lock().lines().map_while(Result::ok) {
        let m: Value = serde_json::from_str(&line).map_err(|e| e.to_string())?;
        match m["method"].as_str() {
            Some("initialized") => {}
            Some(method) => match s.call(method, &m["params"]) {
                Ok((v, then)) => {
                    send(&json!({"id": m["id"], "result": v}));
                    then();
                }
                Err(e) => send(&json!({"id": m["id"], "error": {"code": -32600, "message": e}})),
            },
            None => {
                let id = m["id"].as_u64().unwrap_or(0);
                if let Some((session, tx)) = s.asked.lock().unwrap().remove(&id) {
                    notify("serverRequest/resolved", json!({"threadId": session, "requestId": id}));
                    tx.send(m).ok();
                }
            }
        }
    }
    Ok(String::new())
}

type Then = Box<dyn FnOnce()>;

impl Server {
    fn id(&self) -> u64 {
        self.next.fetch_add(1, Ordering::SeqCst)
    }

    fn change(&self, id: &str, f: impl FnOnce(&mut Value)) {
        let mut st = self.state.lock().unwrap();
        if let Some(t) = st["threads"].as_array_mut().unwrap().iter_mut().find(|t| t["id"] == id) {
            f(t);
        }
        std::fs::write(self.dir.join("codex.json"), st.to_string()).unwrap();
    }

    fn add(&self, id: &str, list: &str, what: Value) {
        self.change(id, |t| t[list].as_array_mut().unwrap().push(what));
    }

    fn thread(&self, id: &str) -> Option<Value> {
        self.state.lock().unwrap()["threads"].as_array().unwrap().iter().find(|t| t["id"] == id).cloned()
    }

    /// What a session says about itself: what its last turn said counts.
    fn says(&self, id: &str, wide: &str) -> Value {
        let t = self.thread(id).unwrap();
        let last = |l: &str, k: &str| t[l].as_array().unwrap().last().map(|x| x[k].clone()).unwrap_or_default();
        let sandbox = match (wide, last("turns", "sandboxPolicy")) {
            ("run", s) if !s.is_null() => s,
            _ if last("opened", "sandbox") == "read-only" => json!({"type": "readOnly", "networkAccess": false}),
            _ => json!({"type": "workspaceWrite", "writableRoots": [], "networkAccess": false}),
        };
        let mut v = json!({"thread": {"id": id, "name": t["name"], "path": t["path"]}, "model": t["model"], "sandbox": sandbox,
            "approvalPolicy": last("opened", "approvalPolicy"), "approvalsReviewer": last("opened", "approvalsReviewer")});
        for (k, more) in self.state.lock().unwrap()["wide"][wide].as_object().into_iter().flatten() {
            v[k] = more.clone();
        }
        v
    }

    fn call(self: &Arc<Self>, method: &str, p: &Value) -> R<(Value, Then)> {
        let id = p["threadId"].as_str().unwrap_or("").to_string();
        let runs = self.running.lock().unwrap().contains_key(&id);
        let answer = match method {
            "initialize" => {
                self.experimental.store(p["capabilities"]["experimentalApi"] == true, Ordering::SeqCst);
                let version = std::fs::read_to_string(self.dir.join("codex-version")).unwrap_or("0.175.0".into());
                json!({"userAgent": format!("{}/{} (Windows 10; x86_64) mock", p["clientInfo"]["name"].as_str().unwrap_or(""), version.trim()), "codexHome": home(), "platformOs": "windows"})
            }
            "account/read" => json!({"account": null, "requiresOpenaiAuth": self.state.lock().unwrap()["signed_out"] == true}),
            "windowsSandbox/readiness" => json!({"status": "notConfigured"}),
            "experimentalFeature/list" => {
                let own = self.thread(&id).map(|t| t["opened"].as_array().unwrap().last().unwrap()["config"]["features"].clone()).unwrap_or_default();
                page(&self.flags.features(&self.dir, &own), p, 2)
            }
            m if m.starts_with("thread/queue/") && !self.experimental.load(Ordering::SeqCst) => return Err(format!("{m} requires experimentalApi capability")),
            "thread/queue/add" => codex_terminal::queue(&self.dir, &id, p)?,
            "thread/queue/list" => page(&codex_terminal::queued(&self.dir, &id), p, 2),
            "hooks/list" => self.flags.hooks(&self.dir),
            "config/read" if self.flags.any() => json!({"config": self.flags.config(&self.dir)}),
            "thread/start" if self.flags.any() => {
                let id = codex_terminal::open(&self.dir);
                self.running.lock().unwrap().insert(id.clone(), None);
                json!({"thread": {"id": id, "name": null}, "sandbox": {"type": "readOnly", "networkAccess": false}, "approvalPolicy": "on-request", "approvalsReviewer": "user"})
            }
            "thread/name/set" if self.flags.any() => {
                codex_terminal::name(&self.dir, &id, &p["name"]);
                json!({})
            }
            "thread/unsubscribe" if self.flags.any() => {
                return Ok((json!({"status": "unsubscribed"}), Box::new(move || notify("thread/closed", json!({"threadId": id})))));
            }
            "config/read" => json!({"config": {"projects": self.state.lock().unwrap()["projects"]}}),
            "model/list" => {
                let levels = |l: &[&str]| l.iter().map(|e| json!({"reasoningEffort": e})).collect::<Vec<_>>();
                let all = [
                    json!({"id": "gpt-6.2-sol", "hidden": false, "supportedReasoningEfforts": levels(&["low", "ultra"])}),
                    json!({"id": "gpt-6-luna", "hidden": false, "supportedReasoningEfforts": levels(&["low", "high"])}),
                    json!({"id": "gpt-old", "hidden": true, "supportedReasoningEfforts": []}),
                ];
                page(&all, p, 2)
            }
            // one without a message is not listed yet
            "thread/list" => {
                let st = self.state.lock().unwrap();
                let some: Vec<Value> = st["threads"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|t| t["turns"] != json!([]))
                    .map(|t| json!({"id": t["id"], "name": t["name"], "originator": t["originator"], "cwd": t["cwd"], "createdAt": 1798382635}))
                    .collect();
                page(&some, p, 1)
            }
            "thread/start" => {
                let id = format!("01a2b7f5-0000-7000-8000-{:012}", self.state.lock().unwrap()["threads"].as_array().unwrap().len() + 1);
                let path = home().join("sessions/2026/12/27").join(format!("rollout-x-{id}.jsonl"));
                let new =
                    json!({"id": id, "name": null, "originator": "muthur", "cwd": p["cwd"], "model": p["model"], "path": path, "opened": [p], "turns": [], "heard": [], "ran": [], "refused": []});
                self.state.lock().unwrap()["threads"].as_array_mut().unwrap().push(new);
                self.running.lock().unwrap().insert(id.clone(), None);
                self.change(&id, |_| {});
                self.says(&id, "start")
            }
            "thread/resume" if runs => self.says(&id, "run"),
            "thread/resume" => {
                if self.thread(&id).is_none() {
                    return Err(format!("no rollout found for thread id {id}"));
                }
                self.add(&id, "opened", p.clone());
                self.running.lock().unwrap().insert(id.clone(), None);
                self.says(&id, "start")
            }
            _ if !runs => return Err(format!("thread not found: {id}")),
            "thread/name/set" => {
                self.change(&id, |t| t["name"] = p["name"].clone());
                json!({})
            }
            "turn/start" => {
                let text = p["input"][0]["text"].as_str().unwrap_or("").to_string();
                self.add(&id, "turns", p.clone());
                self.add(&id, "heard", json!(text));
                let mut running = self.running.lock().unwrap();
                let turn = running.get_mut(&id).unwrap();
                // a running turn hears it at its next step
                if let Some(t) = turn {
                    return Ok((json!({"turn": {"id": t, "status": "inProgress"}}), Box::new(|| {})));
                }
                let t = format!("t{}", self.id());
                *turn = Some(t.clone());
                let s = self.clone();
                return Ok((json!({"turn": {"id": t, "status": "inProgress"}}), Box::new(move || drop(std::thread::spawn(move || s.turn(&id, &t, &text))))));
            }
            "turn/interrupt" => {
                self.over(&id);
                self.end(&id, p["turnId"].as_str().unwrap_or(""), "interrupted", Value::Null);
                json!({})
            }
            "thread/unsubscribe" if self.dir.join("stop-fails").exists() => return Err("the thread is stuck".into()),
            "thread/unsubscribe" => {
                let at_once = self.thread(&id).unwrap()["opened"].as_array().unwrap().last().unwrap()["config"]["thread_unload_delay_secs"] == 0;
                return Ok((
                    json!({"status": "unsubscribed"}),
                    if at_once {
                        self.running.lock().unwrap().remove(&id);
                        Box::new(move || {
                            notify("thread/status/changed", json!({"threadId": id, "status": {"type": "notLoaded"}}));
                            notify("thread/closed", json!({"threadId": id}));
                        })
                    } else {
                        Box::new(|| {})
                    },
                ));
            }
            _ => return Err(format!("unknown method {method}")),
        };
        Ok((answer, Box::new(|| {})))
    }

    /// Its open requests get no answer any more.
    fn over(&self, id: &str) {
        self.asked.lock().unwrap().retain(|n, (s, _)| {
            if s == id {
                notify("serverRequest/resolved", json!({"threadId": id, "requestId": n}));
            }
            s != id
        });
    }

    fn end(&self, id: &str, turn: &str, status: &str, error: Value) {
        if let Some(t) = self.running.lock().unwrap().get_mut(id).filter(|t| t.as_deref() == Some(turn)) {
            *t = None;
            notify("turn/completed", json!({"threadId": id, "turn": {"id": turn, "status": status, "error": error}}));
        }
    }

    fn log(&self, id: &str, line: Value) {
        let file = PathBuf::from(self.thread(id).unwrap()["path"].as_str().unwrap());
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(file).unwrap();
        writeln!(f, "{line}").unwrap();
    }

    fn turn(self: &Arc<Self>, id: &str, turn: &str, text: &str) {
        notify("turn/started", json!({"threadId": id, "turn": {"id": turn, "status": "inProgress"}}));
        self.log(id, json!({"timestamp": now_iso(), "type": "event_msg", "payload": {"type": "task_started"}}));
        let part = |what: &str| text.split_once(&format!("{what}<")).and_then(|(_, r)| r.split_once('>')).map(|(l, _)| l.to_string());
        if let Some(line) = part("RUN") {
            self.shell(id, turn, &line);
        }
        if let Some(file) = part("WRITE") {
            self.write(id, turn, &file);
        }
        if let Some(what) = part("ASK") {
            let (method, p) = match what.as_str() {
                "user" => ("item/tool/requestUserInput", json!({"questions": [{"id": "q", "question": "Which?"}]})),
                "network" => ("item/permissions/requestApproval", json!({"permissions": {"network": {"enabled": true}}})),
                _ => ("item/fileChange/requestApproval", json!({"grantRoot": "C:/"})),
            };
            let a = self.ask(id, turn, method, p).recv().unwrap_or_default();
            self.add(id, "refused", if a["error"].is_object() { a["error"]["message"].clone() } else { json!(format!("GOT {}", a["result"])) });
        }
        let model = self.thread(id).unwrap()["model"].clone();
        self.log(
            id,
            json!({"timestamp": now_iso(), "type": "token_usage_record", "payload": {"response_id": format!("r-{}-{turn}", std::process::id()), "model": model,
            "usage": {"input_tokens": 100, "cached_input_tokens": 40, "cache_write_input_tokens": 0, "output_tokens": 7}}}),
        );
        let failed = part("FAIL");
        self.end(id, turn, if failed.is_some() { "failed" } else { "completed" }, failed.map_or(Value::Null, |f| json!({"message": f})));
    }

    fn ask(&self, id: &str, turn: &str, method: &str, mut p: Value) -> Receiver<Value> {
        let (n, (tx, rx)) = (self.id(), channel());
        (p["threadId"], p["turnId"]) = (json!(id), json!(turn));
        if p["itemId"].is_null() {
            p["itemId"] = json!(format!("exec-{n}"));
        }
        self.asked.lock().unwrap().insert(n, (id.into(), tx));
        send(&json!({"method": method, "id": n, "params": p}));
        rx
    }

    /// The answer to a request, for `what`.
    fn settle(&self, id: &str, what: &str, a: &Value) {
        if a["result"] == json!({"decision": "accept"}) {
            return self.add(id, "ran", json!(what));
        }
        let told = match a["result"]["decision"].as_str() {
            Some("decline") => "rejected by user".to_string(),
            Some(d) => format!("GOT {d}"),
            None if a.is_null() => "aborted".into(),
            None => format!("approval request failed: {}", a["error"]["message"].as_str().unwrap_or("")),
        };
        self.add(id, "refused", json!(told));
    }

    fn shell(&self, id: &str, turn: &str, line: &str) {
        let trusts = |t: &Value| t["trust_level"] == "trusted";
        let opened = self.thread(id).unwrap()["opened"].as_array().unwrap().last().unwrap()["config"].clone();
        let ruled = {
            let st = self.state.lock().unwrap();
            let folders = st["projects"].as_object().cloned().unwrap_or_default();
            folders.iter().any(|(k, t)| if opened["projects"][k].is_null() { trusts(t) } else { trusts(&opened["projects"][k]) }) && st["ruled"].as_array().into_iter().flatten().any(|r| r == line)
        };
        if ruled {
            return self.add(id, "ran", json!(line));
        }
        let shown = format!("\"C:\\WINDOWS\\System32\\WindowsPowerShell\\v1.0\\powershell.exe\" -Command '{line}'");
        // the rule it proposes names only the first command
        let p = json!({"kind": "command", "reason": "The mock wants it", "command": shown, "proposedExecpolicyAmendment": line.split(';').next().unwrap().split(' ').collect::<Vec<_>>()});
        let a = self.ask(id, turn, "item/commandExecution/requestApproval", p).recv().unwrap_or_default();
        self.settle(id, line, &a);
    }

    fn write(&self, id: &str, turn: &str, file: &str) {
        let writes = self.thread(id).unwrap()["turns"].as_array().unwrap().last().unwrap()["sandboxPolicy"]["type"] == "workspaceWrite";
        if writes && !file.contains("..") {
            return self.add(id, "ran", json!(file));
        }
        let item = format!("exec-{}", self.id());
        notify("item/started", json!({"threadId": id, "turnId": turn, "item": {"type": "fileChange", "id": item, "changes": [{"path": file, "kind": {"type": "add"}, "diff": "hello\n"}]}}));
        let a = self.ask(id, turn, "item/fileChange/requestApproval", json!({"itemId": item, "reason": null, "grantRoot": null})).recv().unwrap_or_default();
        self.settle(id, file, &a);
    }
}

/// A page of `size` entries at most, whatever was asked: more come behind the cursor.
fn page(all: &[Value], p: &Value, size: usize) -> Value {
    let from = p["cursor"].as_str().and_then(|c| c.parse().ok()).unwrap_or(0);
    let to = (from + size).min(all.len());
    json!({"data": all[from..to], "nextCursor": if to < all.len() { json!(to.to_string()) } else { Value::Null }})
}
