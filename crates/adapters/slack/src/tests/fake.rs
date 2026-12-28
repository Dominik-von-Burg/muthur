//! A Slack for the tests, on this computer: the methods the adapter calls, Socket Mode, and the people in the channel. It is as
//! strict as Slack's documentation says: a message, a dialog or a token that Slack would refuse is refused here too.
use super::super::web::Shared;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tungstenite::Message;

pub const APP: &str = "xapp-hush-1";
pub const BOT: &str = "xoxb-hush-2";
pub const PLACE: &str = "C1";
const TICKET: &str = "ticket-hush-3";

#[derive(Clone, Debug)]
pub struct Posted {
    pub channel: String,
    pub ts: String,
    pub body: Value,
    pub updates: usize,
}

/// What a connection is to do.
enum Order {
    Send(Value),
    Cut,
}

#[derive(Default)]
pub struct State {
    port: u16,
    pub messages: Vec<Posted>,
    /// (user, text): what only they see.
    pub told: Vec<(String, String)>,
    /// The dialogs that were opened, for whom.
    views: Vec<(String, Value)>,
    /// Clicks that may still open a dialog: trigger, user.
    triggers: BTreeMap<String, String>,
    lines: Vec<Sender<Order>>,
    /// How many connections were opened.
    pub opened: usize,
    pub acknowledged: Vec<String>,
    /// What a method answers instead of doing it: Slack's code, or "429", "500", "garbage".
    pub trouble: BTreeMap<String, String>,
    /// Why a request was no good. Always empty at the end of a test.
    pub wrong: Vec<String>,
    count: usize,
    /// What a person did last.
    last: Value,
}

#[derive(Clone)]
pub struct Fake {
    pub api: &'static str,
    state: Arc<Mutex<State>>,
}

pub fn until(what: &str, done: impl Fn() -> bool) {
    let t = Instant::now();
    while !done() {
        assert!(t.elapsed().as_secs() < 30, "it did not happen: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// What a person reads of a message: its blocks, with Slack's three signs as they were.
pub fn reads(body: &Value) -> String {
    let text = |v: &Value| {
        let t = v["text"].as_str().unwrap_or_default();
        // <https://...> is shown as the address
        let t = if v["type"] == "mrkdwn" { t.trim_start_matches('<').trim_end_matches('>') } else { t };
        t.replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")
    };
    let mut out = String::new();
    for b in body["blocks"].as_array().into_iter().flatten() {
        match b["elements"].as_array() {
            Some(all) => all.iter().for_each(|e| out += &format!("[{}] ", text(&e["text"]))),
            None => out += &text(&b["text"]),
        }
        out.push('\n');
    }
    out
}

pub fn buttons(body: &Value) -> Vec<Value> {
    body["blocks"].as_array().into_iter().flatten().flat_map(|b| b["elements"].as_array().cloned().unwrap_or_default()).collect()
}

fn long(v: &Value) -> usize {
    v["text"].as_str().map_or(0, |t| t.encode_utf16().count())
}

/// Slack's limits (docs.slack.dev, Block Kit).
fn flaw(blocks: &Value) -> Option<String> {
    let all = blocks.as_array()?;
    if all.is_empty() || all.len() > 50 {
        return Some(format!("{} blocks", all.len()));
    }
    let mut ids = std::collections::BTreeSet::new();
    for b in all {
        let bad = match b["type"].as_str() {
            Some("section") => !(1..=3000).contains(&long(&b["text"])),
            Some("actions") => {
                let row = b["elements"].as_array().cloned().unwrap_or_default();
                let limits = |e: &Value| {
                    let c = &e["confirm"];
                    let confirm = c.is_null() || long(&c["title"]) <= 100 && (1..=300).contains(&long(&c["text"])) && long(&c["confirm"]) <= 30 && long(&c["deny"]) <= 30;
                    (1..=75).contains(&long(&e["text"])) && e["value"].as_str().unwrap().encode_utf16().count() <= 2000 && confirm
                };
                row.is_empty() || row.len() > 25 || !row.iter().all(limits) || !row.iter().all(|e| ids.insert(e["action_id"].to_string()))
            }
            Some("input") => long(&b["label"]) > 2000 || !(1..=3000).contains(&b["element"]["max_length"].as_u64().unwrap()),
            _ => true,
        };
        if bad {
            return Some(b.to_string());
        }
    }
    None
}

impl Fake {
    pub fn start() -> Fake {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let state = Arc::new(Mutex::new(State { port, ..Default::default() }));
        let fake = Fake { api: Box::leak(format!("http://127.0.0.1:{port}/api").into_boxed_str()), state };
        let f = fake.clone();
        std::thread::spawn(move || {
            for s in l.incoming().flatten() {
                let f = f.clone();
                std::thread::spawn(move || f.serve(s));
            }
        });
        fake
    }

    pub fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn serve(&self, mut s: TcpStream) {
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let mut start = [0; 4];
        while !matches!(s.peek(&mut start), Ok(4) | Err(_)) {
            std::thread::sleep(Duration::from_millis(1));
        }
        if &start == b"GET " {
            return self.line(s);
        }
        let (mut got, mut b) = (vec![], [0; 4096]);
        let (head, at) = loop {
            let Ok(n @ 1..) = s.read(&mut b) else { return };
            got.extend(&b[..n]);
            if let Some(at) = got.windows(4).position(|w| w == b"\r\n\r\n") {
                break (String::from_utf8_lossy(&got[..at]).into_owned(), at + 4);
            }
        };
        let field = |name: &str| head.lines().filter_map(|l| l.split_once(": ")).find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.to_string()).unwrap_or_default();
        let size: usize = field("content-length").parse().unwrap_or(0);
        while got.len() < at + size {
            let Ok(n @ 1..) = s.read(&mut b) else { return };
            got.extend(&b[..n]);
        }
        let method = head.split(' ').nth(1).unwrap_or_default().rsplit('/').next().unwrap_or_default().to_string();
        let body: Value = serde_json::from_slice(&got[at..]).unwrap_or_default();
        let trouble = self.state().trouble.get(&method).cloned();
        let (status, more, out) = match trouble.as_deref() {
            Some("429") => ("429 Too Many Requests", "Retry-After: 1\r\n", String::new()),
            Some("500") => ("500 Internal Server Error", "", String::new()),
            Some("garbage") => ("200 OK", "", format!("<html>{TICKET}")),
            Some(code) => ("200 OK", "", json!({"ok": false, "error": code}).to_string()),
            None => {
                let mut v = self.answer(&method, field("authorization").trim_start_matches("Bearer "), &body).unwrap_or_else(|code| json!({"ok": false, "error": code}));
                if v["ok"].is_null() {
                    v["ok"] = json!(true);
                }
                ("200 OK", "", v.to_string())
            }
        };
        write!(s, "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n{more}Content-Length: {}\r\nConnection: close\r\n\r\n{out}", out.len()).ok();
    }

    fn answer(&self, method: &str, token: &str, b: &Value) -> Result<Value, String> {
        let mut st = self.state();
        if token != if method == "apps.connections.open" { APP } else { BOT } {
            return Err("invalid_auth".into());
        }
        let st = &mut *st;
        let mut check = |blocks: &Value| {
            flaw(blocks).map_or(Ok(()), |f| {
                st.wrong.push(f);
                Err("invalid_blocks".to_string())
            })
        };
        let text = |k: &str| b[k].as_str().unwrap_or_default().to_string();
        match method {
            "auth.test" => Ok(json!({"team_id": "T1", "user_id": "UBOT"})),
            "apps.connections.open" => Ok(json!({"url": format!("ws://127.0.0.1:{}/link/?ticket={TICKET}", st.port)})),
            "chat.postMessage" => {
                check(&b["blocks"])?;
                if ![PLACE, "C2"].contains(&text("channel").as_str()) {
                    return Err("channel_not_found".into());
                }
                st.count += 1;
                let ts = format!("17000000{:02}.000100", st.count);
                st.messages.push(Posted { channel: text("channel"), ts: ts.clone(), body: b.clone(), updates: 0 });
                Ok(json!({"channel": text("channel"), "ts": ts}))
            }
            "chat.update" => {
                check(&b["blocks"])?;
                let m = st.messages.iter_mut().find(|m| m.channel == b["channel"] && m.ts == b["ts"]).ok_or("message_not_found")?;
                (m.body, m.updates) = (b.clone(), m.updates + 1);
                Ok(json!({"channel": m.channel, "ts": m.ts}))
            }
            "chat.postEphemeral" => {
                st.told.push((text("user"), text("text")));
                Ok(json!({}))
            }
            "views.open" => {
                check(&b["view"]["blocks"])?;
                let v = &b["view"];
                if long(&v["title"]) > 24 || long(&v["submit"]) > 24 || v["private_metadata"].as_str().unwrap().len() > 3000 {
                    st.wrong.push(v.to_string());
                    return Err("invalid_arguments".into());
                }
                let user = st.triggers.remove(&text("trigger_id")).ok_or("expired_trigger_id")?;
                st.views.push((user, v.clone()));
                Ok(json!({"view": v}))
            }
            _ => Err("unknown_method".into()),
        }
    }

    /// One Socket Mode connection.
    fn line(&self, s: TcpStream) {
        s.set_nodelay(true).unwrap();
        let s = Arc::new(s);
        let Ok(mut ws) = tungstenite::accept(Shared(s.clone())) else { return };
        s.set_read_timeout(Some(Duration::from_millis(5))).unwrap();
        let (to, orders): (Sender<Order>, Receiver<Order>) = channel();
        // before the hello: from then on something can be said over it
        {
            let mut st = self.state();
            st.lines.push(to);
            st.opened += 1;
        }
        ws.send(Message::text(json!({"type": "hello", "num_connections": 1}).to_string())).ok();
        loop {
            match orders.try_recv() {
                Ok(Order::Send(v)) => drop(ws.send(Message::text(v.to_string()))),
                Ok(Order::Cut) => return,
                Err(_) => {}
            }
            match ws.read() {
                Ok(Message::Text(t)) => {
                    let v: Value = serde_json::from_str(&t).unwrap();
                    self.state().acknowledged.push(v["envelope_id"].as_str().unwrap().into());
                }
                Ok(_) => {}
                Err(tungstenite::Error::Io(e)) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
                Err(_) => return,
            }
        }
    }

    /// Break every connection.
    pub fn cut(&self) {
        self.state().lines.drain(..).for_each(|l| drop(l.send(Order::Cut)));
    }

    /// Say something over the newest connection. While there is none, it is lost: Slack's documentation promises nothing else.
    pub fn says(&self, v: Value) {
        if let Some(l) = self.state().lines.last() {
            l.send(Order::Send(v)).ok();
        }
    }

    /// Something a person did. Slack gives it to one connection.
    fn event(&self, payload: Value) -> String {
        let id = {
            let mut st = self.state();
            st.count += 1;
            format!("e{}", st.count)
        };
        let e = json!({"type": "interactive", "envelope_id": id, "payload": payload, "accepts_response_payload": true});
        self.says(e.clone());
        self.state().last = e;
        id
    }

    /// Slack was not sure that the last thing arrived, and sends it once more.
    pub fn repeats(&self) {
        let e = self.state().last.clone();
        self.says(e);
    }

    /// The message about `request`, as it is now.
    pub fn message(&self, request: &str) -> Option<Posted> {
        self.about(request).pop()
    }
    pub fn about(&self, request: &str) -> Vec<Posted> {
        self.state().messages.iter().filter(|m| reads(&m.body).lines().next().is_some_and(|l| l.contains(&format!(" {request} ")))).cloned().collect()
    }

    /// `team/user` presses the button named `label` on `m`, which may be older than what is shown now.
    pub fn press(&self, who: &str, m: &Posted, label: &str) -> String {
        let (team, user) = who.split_once('/').unwrap();
        let b = buttons(&m.body).into_iter().find(|b| b["text"]["text"] == label).unwrap_or_else(|| panic!("no button {label} in {}", reads(&m.body)));
        let trigger = {
            let mut st = self.state();
            st.count += 1;
            let t = format!("t{}", st.count);
            st.triggers.insert(t.clone(), user.into());
            t
        };
        let action = json!({"type": "button", "action_id": b["action_id"], "value": b["value"]});
        self.event(json!({"type": "block_actions", "team": {"id": "T1"}, "user": {"id": user, "team_id": team}, "channel": {"id": m.channel}, "trigger_id": trigger, "actions": [action]}))
    }

    /// `who` opens the dialog of `m`, writes `words` and sends them.
    pub fn write(&self, who: &str, m: &Posted, words: &str) {
        let n = self.state().views.len();
        self.press(who, m, "Answer in your own words");
        until("the dialog", || self.state().views.len() > n);
        let (user, view) = self.state().views[n].clone();
        self.submit(&user, view, words);
    }
    pub fn submit(&self, user: &str, mut view: Value, words: &str) {
        view["state"] = json!({"values": {"words": {"words": {"type": "plain_text_input", "value": words}}}});
        self.event(json!({"type": "view_submission", "team": {"id": "T1"}, "user": {"id": user}, "view": view}));
    }
    pub fn last_view(&self) -> Option<Value> {
        self.state().views.last().map(|v| v.1.clone())
    }

    /// Run `act`; what `user` was told then.
    pub fn told(&self, user: &str, act: impl FnOnce()) -> String {
        let all = || self.state().told.iter().filter(|t| t.0 == user).map(|t| t.1.clone()).collect::<Vec<_>>();
        let n = all().len();
        act();
        until("a word back", || all().len() > n);
        all().remove(n)
    }
}
