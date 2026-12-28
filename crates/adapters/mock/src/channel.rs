//! A way to answer requests that needs an account: two secrets, a place and who may answer. It passes on plain words: no buttons,
//! and a message that was sent stays as it is. In `$MU_MOCK_DIR`: `pager-out.jsonl` is what it sent ({to, text}), and each line
//! of `pager-in.jsonl` is what somebody wrote back ({from, text: "<token> <words>"}). While `pager-down` exists, nothing works.
use crate::state_file;
use mu_core::channel::{Abilities, Answer, Ear, Failure, Link, Notice, Offer, RequestChannel, Response, Setup};
use mu_core::credentials;
use mu_core::provider::{Field, Icon, Kind, Provider, Values};
use serde_json::{json, Value};
use std::io::Write;
use std::time::Duration;

pub struct MockChannel;

const SETTINGS: &[Field] = &[
    Field::new("app_token", "App token", "Opens the connection. Starts with app-.", Kind::Secret).required().check(app_token),
    Field::new("bot_token", "Bot token", "Writes the messages.", Kind::Secret).required(),
    Field::new("channel", "Channel ID", "Where requests are delivered.", Kind::Text).required(),
    Field::new("users", "Authorized users", "The IDs of those whose answers count, with commas between them.", Kind::Choices { options: &[], other: true }).required(),
];

fn app_token(t: &str) -> Result<(), String> {
    t.starts_with("app-").then_some(()).ok_or("must start with app-".into())
}

impl Provider for MockChannel {
    fn id(&self) -> &'static str {
        "pager"
    }
    fn name(&self) -> &'static str {
        "Pager"
    }
    fn icon(&self) -> Icon {
        crate::ICON
    }
    fn settings(&self) -> &'static [Field] {
        SETTINGS
    }
    fn on_at_first(&self) -> bool {
        false
    }
}

impl RequestChannel for MockChannel {
    fn abilities(&self) -> Abilities {
        Abilities { decides: false, confirms: false, edits: false, shows: 500, writes: 160 }
    }
    fn answerers(&self, set: &Values) -> Vec<String> {
        set.list("users").into_iter().map(String::from).collect()
    }
    fn place(&self, set: &Values) -> String {
        set.text("channel").unwrap_or_default().into()
    }
    fn connect(&self, setup: &Setup) -> Result<Box<dyn Link>, Failure> {
        for f in ["app_token", "bot_token"] {
            if credentials::secret(&setup.home, self, f).map_err(Failure::Again)?.is_none() {
                return Err(Failure::Gone(format!("{f} is not entered")));
            }
        }
        works().map_err(Failure::Again)?;
        // what was written while nobody listened is lost
        let heard = lines()?.len();
        Ok(Box::new(Line { to: setup.set.text("channel").unwrap_or_default().into(), heard }))
    }
}

struct Line {
    to: String,
    heard: usize,
}

fn works() -> Result<(), String> {
    if state_file("pager-down")?.exists() {
        Err("the pager service does not answer".into())
    } else {
        Ok(())
    }
}

fn lines() -> Result<Vec<Value>, Failure> {
    let file = state_file("pager-in.jsonl").map_err(Failure::Again)?;
    // the last line may still be on its way
    Ok(std::fs::read_to_string(file).unwrap_or_default().split_inclusive('\n').filter(|l| l.ends_with('\n')).filter_map(|l| serde_json::from_str(l).ok()).collect())
}

fn send(to: &str, text: &str) -> Result<(), String> {
    works()?;
    let file = state_file("pager-out.jsonl")?;
    let line = format!("{}\n", json!({"to": to, "text": text}));
    std::fs::File::options().create(true).append(true).open(file).and_then(|mut f| f.write_all(line.as_bytes())).map_err(|e| format!("the message was not sent: {:?}", e.kind()))
}

impl Link for Line {
    fn deliver(&self, n: &Notice) -> Result<String, Failure> {
        let mut t = format!("{} asks for {} ({}): {}\n{}", n.request, n.asks, n.project, n.title, n.text);
        if let Some((id, title)) = &n.task {
            t += &format!("\nTask {id}: {title}");
        }
        n.details.iter().for_each(|(label, text)| t += &format!("\n{label}: {text}"));
        n.links.iter().for_each(|(name, address)| t += &format!("\n{name}: {address}"));
        for o in &n.offers {
            t += &match o {
                Offer::Option { key, label, recommended } => format!("\n{key}) {label}{}", if *recommended { " (recommended)" } else { "" }),
                Offer::Text(max) => format!("\nAnswer in at most {max} characters: {} <your words>", n.token),
                // never offered to a channel that decides nothing
                Offer::Approve { .. } | Offer::Reject => return Err(Failure::Gone("a yes or no cannot be given here".into())),
            };
        }
        n.elsewhere.iter().for_each(|why| t += &format!("\n{why}"));
        send(&self.to, &t).map_err(Failure::Again)?;
        Ok(n.token.clone())
    }
    fn listen(&self, to: &Ear) -> Result<(), String> {
        let mut heard = self.heard;
        while !to.over() {
            works()?;
            let all = lines().map_err(|_| "the pager service does not answer".to_string())?;
            for m in all.iter().skip(heard) {
                let (from, text) = (m["from"].as_str().unwrap_or_default(), m["text"].as_str().unwrap_or_default());
                let (token, words) = text.split_once(' ').unwrap_or((text, ""));
                let v = to.hear(&Response { token: token.into(), who: from.into(), answer: Answer::Text(words.into()) });
                send(from, &v.text).ok();
            }
            heard = all.len();
            std::thread::sleep(Duration::from_millis(20));
        }
        Ok(())
    }
}
