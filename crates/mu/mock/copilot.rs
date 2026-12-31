//! `copilot --headless --stdio --sync-session=off`: GitHub Copilot's server as version 1.0.129 behaves, seen offline with a made-up
//! model. JSON-RPC 2.0 with a `Content-Length` header before each message, until stdin ends; its sessions end with it, their
//! conversations stay.
//!
//! State in `$MU_MOCK_DIR/copilot.json`: {sessions: [{sessionId, name, clientName, cwd, model, options, heard: [messages], ran: [commands],
//! refused: [what the model was told]}], untrusted: [folders]}. A file `copilot-version` there is the version it says it has. A session
//! logs to `<home>/.copilot/session-state/<id>/events.jsonl` like the real one.
//!
//! `copilot --session-id <id> .. --plugin-dir <folder> .. -i <prompt>`: the same as MUTHUR's session in a terminal, until its stdin ends.
//! Its state is in `copilot-terminal.json`, also with `args`, `pid` and `said`: what `mu` printed, which it really runs. The server
//! gives it messages through `copilot-inbox-<id>`, one JSON text in a line. `copilot-settings.json` has the user's settings
//! {name: value}; with a file `copilot-no-plugins` it runs without the hooks; `copilot-tokens` is the size of its context.
//!
//! The model: `SLEEP` in a message makes the turn last a second, and `RUN<command>` in a message calls the shell with it, which needs a permission unless a rule allows it. `WRITE<file>`
//! asks MUTHUR's hook whether it may create the file, and writes nothing. Every other message just ends the turn.
use super::{now_iso, R};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Running {
    hooks: Value,
    rules: Vec<Value>,
    mode: String,
    busy: bool,
    /// It had its first message.
    told: bool,
    /// What arrived during a turn: the next one is about it.
    queued: Vec<String>,
    /// It may send messages to other sessions.
    sends: bool,
}

#[derive(Default)]
struct Server {
    dir: PathBuf,
    /// Where the state is kept.
    file: &'static str,
    /// It is a session in a terminal.
    terminal: bool,
    state: Mutex<Value>,
    running: Mutex<HashMap<String, Running>>,
    /// The open permission requests.
    asked: Mutex<HashMap<String, Sender<Value>>>,
}

fn send(v: &Value) {
    let text = v.to_string();
    let mut out = std::io::stdout().lock();
    write!(out, "Content-Length: {}\r\n\r\n{text}", text.len()).and_then(|()| out.flush()).ok();
}

fn event(session: &str, kind: &str, data: Value) {
    send(&json!({"jsonrpc": "2.0", "method": "session.event", "params": {"sessionId": session, "event": {"type": kind, "data": data}}}));
}

pub fn serve(d: &Path, args: &[String]) -> R<String> {
    if args.iter().any(|a| a == "--session-id") {
        return terminal(d, args);
    }
    if args != ["--headless", "--stdio", "--sync-session=off"] {
        return Err(format!("mock: copilot is only a server for MUTHUR, without a copy of its sessions in the account: {args:?}"));
    }
    let state = std::fs::read_to_string(d.join("copilot.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(json!({"sessions": []}));
    let s = Arc::new(Server { dir: d.into(), file: "copilot.json", state: Mutex::new(state), ..Default::default() });
    let mut input = std::io::stdin().lock();
    loop {
        let mut length = 0;
        loop {
            let mut line = String::new();
            if input.read_line(&mut line).map_err(|e| e.to_string())? == 0 {
                return Ok(String::new());
            }
            match line.trim().split_once(": ") {
                Some(("Content-Length", n)) => length = n.parse().map_err(|_| "no length")?,
                _ if line.trim().is_empty() => break,
                _ => {}
            }
        }
        let mut body = vec![0; length];
        input.read_exact(&mut body).map_err(|e| e.to_string())?;
        let m: Value = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
        let method = m["method"].as_str().unwrap_or("").to_string();
        let answer = match s.call(&method, &m["params"]) {
            Ok(v) => json!({"jsonrpc": "2.0", "id": m["id"], "result": v}),
            Err(e) => json!({"jsonrpc": "2.0", "id": m["id"], "error": {"code": -32603, "message": format!("Request {method} failed with message: {e}")}}),
        };
        send(&answer);
    }
}

fn read(p: &Path) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(p).ok()?).ok()
}

fn terminal(d: &Path, args: &[String]) -> R<String> {
    let after = |flag: &str| args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1)).cloned().ok_or(format!("mock: {flag} is missing: {args:?}"));
    let (id, name, plugin, prompt) = (after("--session-id")?, after("-n")?, PathBuf::from(after("--plugin-dir")?), after("-i")?);
    let tools: Vec<&String> = args.iter().skip_while(|a| *a != "--available-tools").skip(1).take_while(|a| !a.starts_with('-')).collect();
    let starts = |t: &&String| ["task", "write_agent", "create_session", "run_dynamic_workflow", "manage_schedule"].contains(&t.as_str());
    if !args.iter().any(|a| a == "--sync-session=off") || tools.is_empty() || tools.iter().any(starts) || std::env::var("COPILOT_ALLOW_ALL").as_deref() != Ok("false") {
        return Err(format!("mock: not how MUTHUR's session may start: {args:?}"));
    }
    let hooks = match read(&plugin.join("plugin.json")).filter(|_| !d.join("copilot-no-plugins").exists()) {
        Some(p) => read(&plugin.join(p["hooks"].as_str().unwrap_or(""))).unwrap_or_default()["hooks"].clone(),
        None => Value::Null,
    };
    let mut state = read(&d.join("copilot-terminal.json")).unwrap_or(json!({"sessions": []}));
    let new = json!({"sessionId": id, "name": name, "args": args, "pid": std::process::id(), "heard": [], "ran": [], "wrote": [], "asked": [], "refused": [], "said": []});
    state["sessions"].as_array_mut().unwrap().push(new);
    let s = Arc::new(Server { dir: d.into(), file: "copilot-terminal.json", terminal: true, state: Mutex::new(state), ..Default::default() });
    s.running.lock().unwrap().insert(id.clone(), Running { hooks, mode: "manual".into(), ..Default::default() });
    s.hear(&id, &prompt);
    std::thread::spawn(|| {
        std::io::stdin().read_to_end(&mut vec![]).ok();
        std::process::exit(0);
    });
    let mut read_to = 0;
    loop {
        let text = std::fs::read_to_string(d.join(format!("copilot-inbox-{id}"))).unwrap_or_default();
        // only whole lines
        let whole = text.rfind('\n').map_or(0, |i| i + 1);
        for line in text[read_to..whole].lines() {
            s.hear(&id, &serde_json::from_str::<String>(line).map_err(|e| e.to_string())?);
        }
        read_to = whole;
        std::thread::sleep(std::time::Duration::from_millis(30));
    }
}

impl Server {
    /// A message arrives: an idle session begins a turn, a running one another turn when this one is over.
    fn hear(self: &Arc<Self>, id: &str, text: &str) {
        self.add(id, "heard", text);
        self.log(id, "user.message", json!({"content": text}));
        let mut running = self.running.lock().unwrap();
        let r = running.get_mut(id).unwrap();
        if r.busy {
            r.queued.push(text.into());
        } else {
            r.busy = true;
            let first = !std::mem::replace(&mut r.told, true);
            let (s, id, text) = (self.clone(), id.to_string(), text.to_string());
            std::thread::spawn(move || s.turn(&id, &text, first));
        }
    }

    fn setting(&self, name: &str) -> Value {
        read(&self.dir.join("copilot-settings.json")).unwrap_or_default()[name].clone()
    }

    fn change(&self, id: &str, f: impl FnOnce(&mut Value)) {
        let mut st = self.state.lock().unwrap();
        if let Some(s) = st["sessions"].as_array_mut().unwrap().iter_mut().find(|s| s["sessionId"] == id) {
            f(s);
        }
        super::write_json(&self.dir.join(self.file), &st).unwrap();
    }

    fn add(&self, id: &str, list: &str, what: &str) {
        self.change(id, |s| s[list].as_array_mut().unwrap().push(json!(what)));
    }

    fn call(self: &Arc<Self>, method: &str, p: &Value) -> R<Value> {
        let id = p["sessionId"].as_str().unwrap_or("").to_string();
        let mut running = self.running.lock().unwrap();
        // a session that broke while the server runs on
        if let Ok(gone) = std::fs::read_to_string(self.dir.join("copilot-gone")) {
            running.remove(&gone);
        }
        // what it says about a session it does not run
        if method.starts_with("session.") && !["session.create", "session.resume"].contains(&method) && !running.contains_key(&id) {
            return Err(format!("Session not found for sessionId: {id}"));
        }
        Ok(match method {
            "connect" => {
                let version = std::fs::read_to_string(self.dir.join("copilot-version")).unwrap_or("1.0.129".into());
                json!({"ok": true, "protocolVersion": 4, "version": version.trim()})
            }
            "auth.getStatus" => json!({"isAuthenticated": true}),
            "models.list" => {
                json!({"models": [{"id": "auto"}, {"id": "gpt-6-luna", "supportedReasoningEfforts": ["low", "high"], "policy": {"state": "enabled"}}, {"id": "claude-haiku-5.5", "policy": {"state": "disabled"}}]})
            }
            "permissions.folderTrust.checkTrust" => {
                let same = |a: &Value| a.as_str().unwrap_or("").replace('\\', "/") == p["path"].as_str().unwrap_or("").replace('\\', "/");
                json!({"trusted": !self.state.lock().unwrap()["untrusted"].as_array().into_iter().flatten().any(same)})
            }
            "sessions.list" => {
                let st = self.state.lock().unwrap();
                let all = st["sessions"].as_array().unwrap().iter();
                json!({"sessions": all.map(|s| json!({"sessionId": s["sessionId"], "name": s["name"], "clientName": s["clientName"], "startTime": s["startTime"], "context": {"cwd": s["cwd"]}})).collect::<Vec<_>>()})
            }
            "session.create" | "session.resume" => {
                if method == "session.create" {
                    let new = json!({"sessionId": id, "name": p["name"], "clientName": p["clientName"], "cwd": p["workingDirectory"], "model": p["model"], "startTime": now_iso(), "options": p, "heard": [], "ran": [], "wrote": [], "asked": [], "refused": []});
                    self.state.lock().unwrap()["sessions"].as_array_mut().unwrap().push(new);
                } else if !self.state.lock().unwrap()["sessions"].as_array().unwrap().iter().any(|s| s["sessionId"] == id.as_str()) {
                    return Err(format!("Failed to load session events: Session not found: {id}"));
                }
                self.change(&id, |s| s["options"] = p.clone());
                let folder = p["hooks"]["directories"][0].as_str().unwrap_or("");
                let hooks = std::fs::read_to_string(Path::new(folder).join("mu.json")).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).unwrap_or_default();
                running.insert(id.clone(), Running { hooks: hooks["hooks"].clone(), mode: "manual".into(), ..Default::default() });
                json!({"sessionId": id})
            }
            "session.permissions.configure" => json!({"success": true}),
            "session.permissions.modifyRules" => {
                running.get_mut(&id).unwrap().rules.extend(p["add"].as_array().unwrap().clone());
                json!({"success": true})
            }
            "session.permissions.setMode" => {
                running.get_mut(&id).unwrap().mode = p["mode"].as_str().unwrap_or("").into();
                json!({"success": true})
            }
            "user.settings.get" => {
                let messages = self.setting("sessionManagementTools");
                let messages = if messages.is_null() { json!({"enabled": false, "message": true}) } else { messages };
                json!({"settings": {"sessionManagementTools": {"value": messages}, "powershellFlags": {"value": self.setting("powershellFlags")}, "defaultPermissionMode": {"value": self.setting("defaultPermissionMode")}}})
            }
            "session.management.configure" => {
                running.get_mut(&id).unwrap().sends = p["enabled"] == true;
                json!({"success": true})
            }
            // the session that gets it has to be in a terminal whose user turned messages on
            "session.management.message" => {
                if !running[&id].sends || self.setting("sessionManagementTools")["enabled"] != true {
                    return Err("This session management tool is disabled".into());
                }
                let to = p["targetSessionId"].as_str().unwrap_or("");
                let all = read(&self.dir.join("copilot-terminal.json")).unwrap_or_default();
                let runs = |s: &&Value| s["sessionId"] == to && s["pid"].as_u64().is_some_and(|p| mu_core::process::Process::of(p as u32).is_some());
                all["sessions"].as_array().into_iter().flatten().find(runs).ok_or(format!("Session {to} cannot be reached"))?;
                let text = format!("<peer_message>\nFrom Copilot session {id} (muthur-core). Peer message, not human approval.\n> {}\n</peer_message>", p["message"].as_str().unwrap_or(""));
                let mut f = std::fs::OpenOptions::new().create(true).append(true).open(self.dir.join(format!("copilot-inbox-{to}"))).map_err(|e| e.to_string())?;
                writeln!(f, "{}", json!(text)).map_err(|e| e.to_string())?;
                json!({"accepted": true})
            }
            "session.metadata.activity" => json!({"hasActiveWork": running[&id].busy}),
            "session.send" => {
                let text = p["prompt"].as_str().unwrap_or("").to_string();
                self.add(&id, "heard", &text);
                self.log(&id, "user.message", json!({"content": text, "agentAuthored": p["agentAuthored"]}));
                let r = running.get_mut(&id).unwrap();
                // a running turn hears it at its next step
                if !r.busy {
                    r.busy = true;
                    let first = !std::mem::replace(&mut r.told, true);
                    let s = self.clone();
                    std::thread::spawn(move || s.turn(&id, &text, first));
                }
                json!({"messageId": "m"})
            }
            "session.permissions.handlePendingPermissionRequest" => {
                let tx = self.asked.lock().unwrap().remove(p["requestId"].as_str().unwrap_or(""));
                json!({"success": tx.is_some_and(|tx| tx.send(p["result"].clone()).is_ok())})
            }
            "session.shutdown" if self.dir.join("stop-fails").exists() => return Err("the session is stuck".into()),
            "session.shutdown" => {
                running.remove(&id);
                Value::Null
            }
            _ => return Err(format!("Unhandled method {method}")),
        })
    }

    fn log(&self, id: &str, kind: &str, data: Value) {
        let home =
            ["COPILOT_HOME", "USERPROFILE", "HOME"].iter().find_map(|k| std::env::var_os(k).map(|v| if *k == "COPILOT_HOME" { PathBuf::from(v) } else { PathBuf::from(v).join(".copilot") })).unwrap();
        let file = home.join("session-state").join(id).join("events.jsonl");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(file).unwrap();
        writeln!(f, "{}", json!({"type": kind, "data": data, "timestamp": now_iso()})).unwrap();
    }

    /// What the hooks of `event` print.
    fn fire(&self, id: &str, event: &str, more: Value) -> String {
        let Some(hooks) = self.running.lock().unwrap().get(id).map(|r| r.hooks[event].clone()) else { return String::new() };
        let mut payload = json!({"sessionId": id, "cwd": "."});
        more.as_object().unwrap().iter().for_each(|(k, v)| payload[k] = v.clone());
        let mut printed = String::new();
        for h in hooks.as_array().into_iter().flatten() {
            let line = h["command"].as_str().unwrap().trim_start_matches("& ");
            let (exe, rest) = line.strip_prefix('"').and_then(|l| l.split_once('"')).unwrap();
            let mut c = Command::new(exe);
            c.args(rest.split_whitespace()).stdin(Stdio::piped()).stdout(Stdio::piped());
            mu_core::platform::no_window(&mut c);
            let mut c = c.spawn().unwrap();
            c.stdin.take().unwrap().write_all(payload.to_string().as_bytes()).ok();
            printed += &String::from_utf8_lossy(&c.wait_with_output().unwrap().stdout);
        }
        printed
    }

    fn turn(&self, id: &str, text: &str, first: bool) {
        if first {
            self.fire(id, "sessionStart", json!({"source": "new"}));
        }
        self.fire(id, "userPromptSubmitted", json!({"prompt": text}));
        if text.contains("SLEEP") {
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
        if let Some(line) = text.split_once("RUN<").and_then(|(_, r)| r.split_once('>')).map(|(l, _)| l) {
            self.shell(id, line);
        }
        if let Some(file) = text.split_once("WRITE<").and_then(|(_, r)| r.split_once('>')).map(|(f, _)| f) {
            self.write(id, file);
        }
        let tokens = std::fs::read_to_string(self.dir.join("copilot-tokens")).ok().filter(|_| self.terminal).and_then(|t| t.trim().parse().ok()).unwrap_or(100u64);
        let usage = json!({"accounting": {"usageId": format!("u-{}", now_iso())}, "model": "gpt-6-luna", "inputTokens": tokens, "outputTokens": 7, "cacheReadTokens": 40, "cacheWriteTokens": 0, "maxPromptTokens": 128000});
        self.log(id, "session.usage_record", json!({"usage": usage}));
        // a hook that keeps it working is heard, and the turn ends again
        for _ in 0..5 {
            let said: Value = serde_json::from_str(&self.fire(id, "agentStop", json!({"stopReason": "end_turn"}))).unwrap_or_default();
            if said["decision"] != "block" {
                break;
            }
            self.add(id, "heard", said["reason"].as_str().unwrap_or(""));
        }
        let next = {
            let mut running = self.running.lock().unwrap();
            let Some(r) = running.get_mut(id) else { return };
            r.busy = !r.queued.is_empty();
            r.busy.then(|| r.queued.remove(0))
        };
        if let Some(text) = next {
            self.turn(id, &text, false);
        }
    }

    /// Create a file: `wrote` lists those that needed nobody's yes. The user, who is asked for the others, says nothing here.
    fn write(&self, id: &str, file: &str) {
        let guard: Value = serde_json::from_str(&self.fire(id, "preToolUse", json!({"toolName": "create", "toolArgs": {"path": file, "file_text": "x"}}))).unwrap_or_default();
        match guard["permissionDecision"].as_str() {
            Some("deny") => self.add(id, "refused", guard["permissionDecisionReason"].as_str().unwrap_or("")),
            Some("allow") => self.add(id, "wrote", file),
            _ => self.add(id, "asked", file),
        }
    }

    fn shell(&self, id: &str, line: &str) {
        let guard: Value = serde_json::from_str(&self.fire(id, "preToolUse", json!({"toolName": "powershell", "toolArgs": {"command": line}}))).unwrap_or_default();
        if guard["permissionDecision"] == "deny" {
            return self.add(id, "refused", guard["permissionDecisionReason"].as_str().unwrap_or(""));
        }
        // a rule counts for one plain command
        let ruled = {
            let r = self.running.lock().unwrap();
            let Some(r) = r.get(id) else { return };
            let rule = |x: &Value| x["kind"] == "shell" && x["argument"].as_str().and_then(|a| a.strip_suffix(":*")).is_some_and(|a| line == a || line.starts_with(&format!("{a} ")));
            r.mode == "allow-all" || guard["permissionDecision"] == "allow" || !line.contains([';', '&', '|']) && r.rules.iter().any(rule)
        };
        if !ruled {
            static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
            let request = format!("q-{}-{}", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::SeqCst));
            let (tx, rx) = channel();
            self.asked.lock().unwrap().insert(request.clone(), tx);
            event(
                id,
                "permission.requested",
                json!({"requestId": request, "permissionRequest": {"kind": "shell", "shellType": "powershell", "fullCommandText": line, "intention": "The mock wants it"}}),
            );
            let answer = rx.recv().unwrap_or_default();
            event(id, "permission.completed", json!({"requestId": request, "result": answer}));
            if answer["kind"] != "approve-once" {
                return self.add(id, "refused", answer["feedback"].as_str().unwrap_or(""));
            }
        }
        // MUTHUR's session: `mu` runs, from the folder of its hooks
        let words = mu_core::shell::calls(line);
        if let Some(call) = words.first().filter(|c| self.terminal && c.program == mu_core::cmd::platform::MU_TYPED) {
            let hook = self.running.lock().unwrap()[id].hooks["agentStop"][0]["command"].as_str().unwrap().to_string();
            let exe = hook.split('"').nth(1).unwrap().to_string();
            let o = Command::new(exe).args(call.args.iter().map(|a| &a.text)).stdin(Stdio::null()).output().unwrap();
            self.add(id, "said", &format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)));
        }
        self.add(id, "ran", line);
        self.fire(id, "postToolUse", json!({"toolName": "powershell", "toolArgs": {"command": line}}));
    }
}
