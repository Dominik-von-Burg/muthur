//! Slack as a request channel: one message per request in one channel, with buttons and a form for words. The connection is Socket
//! Mode: MUTHUR opens it, so nothing on this computer can be reached from outside. The setup is in scripts/INSTALL.md, "Answer MUTHUR's requests in Slack" (the notes of every release).
//!
//! - `web`: the calls to Slack and the open connection.
//! - `blocks`: a request as a Slack message, and what a click or a form in it says.
//!
//! Slack signs nothing extra here: what arrives comes over a connection that was opened with the app's own token. Who answered is
//! what Slack says, workspace and person together. Whether that counts, and everything else, the core decides.
mod blocks;
mod web;

use blocks::Heard;
use mu_core::channel::{Abilities, Ear, Failure, Link, Notice, RequestChannel, Setup};
use mu_core::credentials::{self, Secret};
use mu_core::provider::{Field, Icon, Kind, Provider, Values};
use serde_json::{json, Value};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use web::{Socket, Trouble, Web};

/// `api`: where Slack's methods are; the tests have a Slack of their own.
pub struct Slack {
    pub api: &'static str,
}

pub const SLACK: Slack = Slack { api: "https://slack.com/api" };

const SETTINGS: &[Field] = &[
    Field::new("app_token", "App-level token", "Opens the connection. Starts with xapp-, from Basic Information of your Slack app.", Kind::Secret).required().check(app_token),
    Field::new("bot_token", "Bot token", "Writes the messages. Starts with xoxb-, from OAuth & Permissions of your Slack app.", Kind::Secret).required().check(bot_token),
    Field::new("workspace", "Workspace ID", "The part of the channel's web address that starts with T.", Kind::Text).required().check(workspace),
    Field::new("channel", "Channel ID", "Where requests are shown: a private channel with only you and the app. The last part of its web address, it starts with C.", Kind::Text)
        .required()
        .check(channel),
    Field::new("users", "Who may answer", "Your member ID, from your Slack profile. It starts with U or W. Commas between several.", Kind::Choices { options: &[], other: true })
        .required()
        .check(user),
];

/// Calls that wait longer than this find the connection silent: Slack answers each of our pings.
const PING: Duration = Duration::from_secs(30);
const SILENT: Duration = Duration::from_secs(90);

fn starts(s: &str, with: &str) -> Result<(), String> {
    s.starts_with(with).then_some(()).ok_or_else(|| format!("must start with {with}"))
}

fn app_token(s: &str) -> Result<(), String> {
    starts(s, "xapp-")
}

fn bot_token(s: &str) -> Result<(), String> {
    starts(s, "xoxb-")
}

fn is_id(s: &str, first: &str) -> bool {
    s.len() >= 2 && s.starts_with(|c| first.contains(c)) && s.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
}

fn workspace(s: &str) -> Result<(), String> {
    is_id(s, "T").then_some(()).ok_or("must be an ID like T0123ABCD".into())
}

fn channel(s: &str) -> Result<(), String> {
    is_id(s, "CG").then_some(()).ok_or("must be an ID like C0123ABCD, not the channel's name".into())
}

/// A member ID, or `T.../U...` for somebody whose Slack account belongs to another workspace of the same company.
fn user(s: &str) -> Result<(), String> {
    let ok = match s.split_once('/') {
        Some((team, id)) => is_id(team, "TE") && is_id(id, "UW"),
        None => is_id(s, "UW"),
    };
    ok.then_some(()).ok_or("must be an ID like U0123ABCD, not a name".into())
}

impl Provider for Slack {
    fn id(&self) -> &'static str {
        "slack"
    }
    fn name(&self) -> &'static str {
        "Slack"
    }
    fn icon(&self) -> Icon {
        Icon { png: include_bytes!("../icon.png"), tint: true }
    }
    fn settings(&self) -> &'static [Field] {
        SETTINGS
    }
    fn on_at_first(&self) -> bool {
        false
    }
}

impl RequestChannel for Slack {
    fn abilities(&self) -> Abilities {
        Abilities { decides: true, confirms: true, edits: true, shows: 2500, writes: blocks::WORDS }
    }
    fn answerers(&self, set: &Values) -> Vec<String> {
        let home = set.text("workspace").unwrap_or_default();
        set.list("users").into_iter().map(|u| if u.contains('/') { u.into() } else { format!("{home}/{u}") }).collect()
    }
    fn place(&self, set: &Values) -> String {
        set.text("channel").unwrap_or_default().into()
    }
    fn connect(&self, setup: &Setup) -> Result<Box<dyn Link>, Failure> {
        let secret = |field: &str| match credentials::secret(&setup.home, self, field) {
            Ok(Some(s)) => Ok(s),
            Ok(None) => Err(Failure::Gone(format!("{field} is not entered"))),
            Err(e) => Err(Failure::Again(e)),
        };
        let (app, bot) = (secret("app_token")?, secret("bot_token")?);
        let web = Web::new(self.api).map_err(Failure::Again)?;
        let me = web.call("auth.test", &bot, &json!({})).map_err(|t| entry("bot token", t))?;
        if me["team_id"].as_str() != setup.set.text("workspace") {
            return Err(Failure::Gone("the bot token belongs to another workspace than the workspace ID".into()));
        }
        let first = web.open(&app).map_err(|t| entry("app-level token", t))?;
        Ok(Box::new(Line { place: self.place(&setup.set), people: self.answerers(&setup.set), web, app, bot, first: Mutex::new(Some(first)) }))
    }
}

/// Why no connection came about. A token that Slack refuses waits for another one.
fn entry(what: &str, t: Trouble) -> Failure {
    match t {
        Trouble::Says(code) if ["invalid_auth", "not_authed", "token_revoked", "token_expired", "account_inactive", "not_allowed_token_type"].contains(&code.as_str()) => {
            Failure::Gone(format!("Slack refuses the {what} ({code})"))
        }
        t => Failure::Again(t.why()),
    }
}

struct Line {
    place: String,
    people: Vec<String>,
    web: Web,
    app: Secret,
    bot: Secret,
    first: Mutex<Option<Socket>>,
}

impl Line {
    /// Tell only `who`, in the channel.
    fn tell(&self, who: &str, text: &str) {
        let user = who.rsplit('/').next().unwrap_or_default();
        let mut text = text.to_string();
        if !self.people.iter().any(|p| p == who) {
            text += &format!(" (Slack names you {who}.)");
        }
        // nobody waits for it, and the message itself shows what became of the request
        self.web.call("chat.postEphemeral", &self.bot, &json!({"channel": self.place, "user": user, "text": blocks::escaped(&text)})).ok();
    }

    fn take(&self, heard: Heard, to: &Ear) {
        match heard {
            Heard::Answer(a) => {
                let v = to.hear(&a);
                self.tell(&a.who, &v.text);
            }
            Heard::Words { trigger, who, view } => {
                if self.web.call("views.open", &self.bot, &json!({"trigger_id": trigger, "view": view})).is_err() {
                    self.tell(&who, "The form could not be opened. Try again, or answer in MUTHUR's app.");
                }
            }
            Heard::Elsewhere { who } => self.tell(&who, "That message is not in the channel MUTHUR uses now. Nothing was recorded."),
            Heard::Nothing => {}
        }
    }
}

impl Link for Line {
    fn deliver(&self, n: &Notice) -> Result<String, Failure> {
        let mut m = blocks::message(n).map_err(Failure::Gone)?;
        m["channel"] = json!(self.place);
        let sent = self.web.call("chat.postMessage", &self.bot, &m).map_err(|t| match t {
            // the content: the same again cannot help. Everything else can be put right in Slack.
            Trouble::Says(c) if c.starts_with("invalid_blocks") || c == "msg_too_long" || c == "msg_blocks_too_long" => Failure::Gone(format!("Slack does not take the message ({c})")),
            t => Failure::Again(t.why()),
        })?;
        match (sent["channel"].as_str(), sent["ts"].as_str()) {
            (Some(c), Some(ts)) => Ok(format!("{c}/{ts}")),
            _ => Err(Failure::Again("Slack did not say where the message is".into())),
        }
    }

    fn update(&self, reference: &str, n: &Notice) -> Result<(), Failure> {
        let (channel, ts) = reference.split_once('/').ok_or(Failure::Gone("its address is damaged".into()))?;
        let mut m = blocks::message(n).map_err(Failure::Gone)?;
        (m["channel"], m["ts"]) = (json!(channel), json!(ts));
        self.web.call("chat.update", &self.bot, &m).map(drop).map_err(|t| match t {
            Trouble::Says(c) if ["message_not_found", "cant_update_message", "edit_window_closed", "channel_not_found", "is_archived"].contains(&c.as_str()) => {
                Failure::Gone(format!("Slack cannot change it ({c})"))
            }
            t => Failure::Again(t.why()),
        })
    }

    fn listen(&self, to: &Ear) -> Result<(), String> {
        // each answer on a thread of its own: Slack wants to hear within three seconds that the next one arrived
        std::thread::scope(|s| self.hear(to, &|heard| drop(s.spawn(move || self.take(heard, to)))))
    }
}

impl Line {
    fn hear(&self, to: &Ear, take: &dyn Fn(Heard)) -> Result<(), String> {
        // Slack ends each connection after some hours and says so shortly before: then there are two for a moment
        let mut open: Vec<Socket> = self.first.lock().unwrap_or_else(|e| e.into_inner()).take().into_iter().collect();
        while !to.over() {
            let mut at = 0;
            while at < open.len() {
                match open[at].next() {
                    Ok(None) if open[at].heard.elapsed() < SILENT => at += 1,
                    Ok(None) => drop(open.remove(at)),
                    Ok(Some(m)) => {
                        match m["type"].as_str() {
                            Some("disconnect") if m["reason"] == "link_disabled" => return Err("Socket Mode is switched off in the Slack app".into()),
                            Some("disconnect") if open.len() == 1 => open.push(self.web.open(&self.app).map_err(|t| t.why())?),
                            Some("interactive") => take(blocks::heard(&m["payload"], &self.place)),
                            _ => {}
                        }
                        at += 1;
                    }
                    Err(_) => drop(open.remove(at)),
                }
            }
            if open.is_empty() {
                return Err("the connection to Slack broke".into());
            }
            let now = Instant::now();
            open.iter_mut().filter(|s| now.duration_since(s.pinged) > PING).for_each(Socket::ping);
        }
        Ok(())
    }
}

fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

#[cfg(test)]
mod tests;
