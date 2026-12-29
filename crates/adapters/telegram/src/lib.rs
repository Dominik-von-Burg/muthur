//! Private Telegram bot chats as a request channel.
use mu_core::channel::{Abilities, Answer, Ear, Failure, Link, Notice, Offer, RequestChannel, Response, Setup};
use mu_core::credentials::{self, Secret};
use mu_core::provider::{Field, Icon, Kind, Provider, Values};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;

pub struct Telegram;
pub const TELEGRAM: Telegram = Telegram;

const SETTINGS: &[Field] = &[
    Field::new("bot_token", "Bot token", "The token from BotFather.", Kind::Secret).required().check(token),
    Field::new("user", "Telegram user ID", "Your numeric user ID. Start a private chat with the bot first.", Kind::Text).required().check(user),
];
const WORDS: usize = 2000;
const REPLY: &str = "Reply to answer · ";

fn token(s: &str) -> Result<(), String> {
    let ok = s
        .split_once(':')
        .is_some_and(|(id, key)| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()) && !key.is_empty() && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'));
    ok.then_some(()).ok_or_else(|| "enter the token from BotFather".into())
}

fn user(s: &str) -> Result<(), String> {
    s.parse::<i64>().ok().filter(|id| *id > 0 && id.to_string() == s).map(|_| ()).ok_or_else(|| "enter a positive numeric Telegram user ID".into())
}

impl Provider for Telegram {
    fn id(&self) -> &'static str {
        "telegram"
    }
    fn name(&self) -> &'static str {
        "Telegram"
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

impl RequestChannel for Telegram {
    fn abilities(&self) -> Abilities {
        Abilities { decides: true, confirms: true, edits: true, shows: 1500, writes: WORDS }
    }
    fn answerers(&self, set: &Values) -> Vec<String> {
        set.text("user").into_iter().map(String::from).collect()
    }
    fn place(&self, set: &Values) -> String {
        set.text("user").unwrap_or_default().into()
    }
    fn connect(&self, setup: &Setup) -> Result<Box<dyn Link>, Failure> {
        let chat = self.place(&setup.set).parse::<i64>().ok().filter(|id| *id > 0).ok_or_else(|| Failure::Gone("enter your Telegram user ID".into()))?;
        let secret = credentials::secret(&setup.home, self, "bot_token").map_err(Failure::Again)?.ok_or_else(|| Failure::Gone("enter a Telegram bot token".into()))?;
        token(secret.expose()).map_err(Failure::Gone)?;
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let tls = ureq::tls::TlsConfig::builder().root_certs(ureq::tls::RootCerts::PlatformVerifier).unversioned_rustls_crypto_provider(provider).build();
        let agent = ureq::Agent::config_builder().tls_config(tls).max_redirects(0).timeout_global(Some(Duration::from_secs(5))).http_status_as_error(false).build().into();
        let mut line = Line { chat, bot: 0, secret, agent };
        line.bot = line.call("getMe", json!({}))?["id"].as_i64().ok_or_else(|| Failure::Again("Telegram did not identify the bot".into()))?;
        Ok(Box::new(line))
    }
}

struct Line {
    chat: i64,
    bot: i64,
    secret: Secret,
    agent: ureq::Agent,
}

fn why(f: Failure) -> String {
    match f {
        Failure::Again(s) | Failure::Gone(s) => s,
    }
}

impl Line {
    fn call(&self, method: &str, data: Value) -> Result<Value, Failure> {
        // The Bot API puts its credential in the URL. Never include transport errors or response text.
        let mut response =
            self.agent.post(format!("https://api.telegram.org/bot{}/{method}", self.secret.expose())).send_json(&data).map_err(|_| Failure::Again("Telegram connection failed".into()))?;
        let status = response.status().as_u16();
        if status == 401 || status == 403 || status == 404 {
            return Err(Failure::Gone(format!("Telegram refused {method} ({status}). Check the token and private chat.")));
        }
        let mut body: Value = response.body_mut().read_json().map_err(|_| Failure::Again("Telegram returned an unreadable response".into()))?;
        if method == "editMessageText" && body["description"].as_str().is_some_and(|s| s.starts_with("Bad Request: message is not modified")) {
            return Ok(Value::Null);
        }
        if body["ok"] == true {
            Ok(body["result"].take())
        } else if status == 400 {
            Err(Failure::Gone(format!("Telegram refused {method} (400). Check the private chat.")))
        } else {
            Err(Failure::Again(format!("Telegram could not complete {method} ({status})")))
        }
    }

    fn private(&self, message: &Value) -> bool {
        message["chat"]["id"] == self.chat && message["chat"]["type"] == "private"
    }

    fn handle(&self, update: &Value, to: &Ear) {
        let callback = &update["callback_query"];
        if let Some(id) = callback["id"].as_str() {
            if callback["from"]["id"] != self.chat || !self.private(&callback["message"]) || callback["message"]["from"]["id"] != self.bot {
                return;
            }
            // Telegram can send callback data that was never on the keyboard.
            let data = callback["data"].as_str().filter(|data| {
                callback["message"]["reply_markup"]["inline_keyboard"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .flat_map(|row| row.as_array().into_iter().flatten())
                    .any(|button| button["callback_data"].as_str() == Some(*data))
            });
            let text = match data.and_then(|data| data.split_once(':')).map(|(token, action)| (action, token)) {
                Some(("confirm", token)) => {
                    let button = button("Confirm approval", "approve", token);
                    let confirmation = json!({
                        "chat_id": self.chat,
                        "text": format!("Confirm merge approval for {token}. Check the original request above."),
                        "reply_parameters": {"message_id": callback["message"]["message_id"]},
                        "reply_markup": {"inline_keyboard": [[button]]}
                    });
                    if self.call("sendMessage", confirmation).is_ok() { "Confirm in the new message." } else { "Could not open confirmation. Try again." }.into()
                }
                Some((action, token)) => {
                    let answer = match action {
                        "approve" => Some(Answer::Approve),
                        "reject" => Some(Answer::Reject),
                        option => option.strip_prefix("option/").map(|key| Answer::Option(key.into())),
                    };
                    answer.map_or_else(|| "Unknown action".into(), |answer| to.hear(&Response { token: token.into(), who: self.chat.to_string(), answer }).text)
                }
                None => "Unknown action".into(),
            };
            let text: String = text.chars().take(100).collect();
            let _ = self.call("answerCallbackQuery", json!({"callback_query_id": id, "text": text}));
            return;
        }
        let message = &update["message"];
        let original = &message["reply_to_message"];
        if !self.private(message) || message["from"]["id"] != self.chat || original["from"]["id"] != self.bot {
            return;
        }
        let Some(token) = original["text"].as_str().and_then(|text| text.lines().next()?.strip_prefix(REPLY)) else { return };
        let Some(text) = message["text"].as_str() else { return };
        let verdict = to.hear(&Response { token: token.into(), who: self.chat.to_string(), answer: Answer::Text(text.into()) });
        let _ = self.call("sendMessage", json!({"chat_id": self.chat, "text": verdict.text}));
    }
}

fn button(label: &str, action: &str, token: &str) -> Value {
    let data = format!("{token}:{action}");
    json!({"text": label.chars().take(60).collect::<String>(), "callback_data": data})
}

fn render(chat: i64, n: &Notice) -> Value {
    let mut text = vec![format!("MUTHUR · {}", n.project), n.title.clone(), n.text.clone()];
    if let Some((id, title)) = &n.task {
        text.insert(1, format!("{id} · {title}"));
    }
    text.extend(n.details.iter().map(|(label, value)| format!("{label}: {value}")));
    text.extend(n.links.iter().map(|(label, url)| format!("{label}: {url}")));
    text.extend(n.elsewhere.iter().chain(&n.over).cloned());
    let mut keyboard = Vec::new();
    let mut omitted = false;
    for offer in &n.offers {
        let item = match offer {
            Offer::Approve { confirm: true } => button("Approve…", "confirm", &n.token),
            Offer::Approve { confirm: false } => button("Approve", "approve", &n.token),
            Offer::Reject => button("Reject", "reject", &n.token),
            Offer::Option { key, label, .. } => button(label, &format!("option/{key}"), &n.token),
            Offer::Text(_) => {
                text.insert(0, format!("{REPLY}{}", n.token));
                continue;
            }
        };
        if item["callback_data"].as_str().is_some_and(|s| s.len() <= 64) {
            keyboard.push(vec![item]);
        } else {
            omitted = true;
        }
    }
    if omitted {
        text.push("Some choices are available in MUTHUR’s app.".into());
    }
    json!({"chat_id": chat, "text": text.join("\n\n"), "link_preview_options": {"is_disabled": true}, "reply_markup": {"inline_keyboard": keyboard}})
}

impl Link for Line {
    fn deliver(&self, n: &Notice) -> Result<String, Failure> {
        self.call("sendMessage", render(self.chat, n))?["message_id"].as_i64().map(|id| id.to_string()).ok_or_else(|| Failure::Again("Telegram did not return the message ID".into()))
    }

    fn update(&self, reference: &str, n: &Notice) -> Result<(), Failure> {
        let mut body = render(self.chat, n);
        body["message_id"] = json!(reference.parse::<i64>().map_err(|_| Failure::Gone("Invalid Telegram message ID".into()))?);
        self.call("editMessageText", body).map(|_| ())
    }

    fn listen(&self, to: &Ear) -> Result<(), String> {
        let mut offset = 0;
        while !to.over() {
            let updates = self.call("getUpdates", json!({"offset": offset, "timeout": 1, "allowed_updates": ["message", "callback_query"]})).map_err(why)?;
            let updates = updates.as_array().ok_or("Telegram did not return an update list")?;
            if updates.is_empty() {
                offset = 0;
            }
            for update in updates {
                if to.over() {
                    return Ok(());
                }
                if let Some(id) = update["update_id"].as_i64() {
                    self.handle(update, to);
                    offset = id + 1;
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_and_text_offers_are_distinct() {
        let mut notice = Notice {
            request: "r1".into(),
            token: "r1-123456789abc".into(),
            asks: "merge",
            project: "project".into(),
            task: None,
            title: "Review pull request".into(),
            text: "Ready to merge.".into(),
            details: vec![],
            links: vec![],
            offers: vec![Offer::Approve { confirm: true }, Offer::Reject, Offer::Text(WORDS)],
            elsewhere: None,
            over: None,
        };
        let message = render(123, &notice);
        assert_eq!(message["chat_id"], 123);
        assert_eq!(message["reply_markup"]["inline_keyboard"][0][0]["callback_data"], "r1-123456789abc:confirm");
        assert_eq!(message["reply_markup"]["inline_keyboard"][1][0]["callback_data"], "r1-123456789abc:reject");
        assert!(message["text"].as_str().unwrap().starts_with("Reply to answer · r1-123456789abc\n"));

        notice.offers.clear();
        notice.over = Some("Approved".into());
        let message = render(123, &notice);
        assert_eq!(message["reply_markup"]["inline_keyboard"], json!([]));
        assert!(message["text"].as_str().unwrap().ends_with("Approved"));
    }
}
