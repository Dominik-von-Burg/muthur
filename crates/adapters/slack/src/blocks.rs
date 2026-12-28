//! A request as a Slack message (Block Kit), and what a click or a form in one says. Everything from the request is plain text, so
//! nothing in it becomes markup, a mention or a hidden link; the only links are addresses that are shown in full.
use crate::text;
use mu_core::channel::{Answer, Notice, Offer, Response};
use serde_json::{json, Value};

/// The longest answer a form of Slack takes.
pub const WORDS: usize = 3000;
/// A section takes 3000 characters, a message 50 blocks, a row 25 buttons.
const SECTION: usize = 2900;
const BLOCKS: usize = 50;
const ROW: usize = 25;
const FORM: &str = "mu-words";

/// Slack reads these three as its own signs.
pub fn escaped(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// How much of a limit a character takes: Slack counts what it is sent.
fn size(c: char) -> usize {
    escaped(c.encode_utf8(&mut [0; 4])).encode_utf16().count()
}

/// The start of `s`, with a sign that something is missing.
fn first(s: &str, max: usize) -> String {
    if s.chars().map(size).sum::<usize>() <= max {
        return s.into();
    }
    let mut left = max - 1;
    let fits = s.chars().take_while(|c| {
        let fits = size(*c) <= left;
        left = left.saturating_sub(size(*c));
        fits
    });
    fits.chain(['\u{2026}']).collect()
}

fn plain(s: &str) -> Value {
    json!({"type": "plain_text", "text": escaped(s), "emoji": false})
}

/// `s` in as many sections as it needs, broken at a line's end where there is one.
fn sections(s: &str) -> Vec<Value> {
    let (mut parts, mut part, mut used) = (vec![], String::new(), 0);
    for c in s.chars() {
        if used + size(c) > SECTION {
            let rest = part.rfind('\n').filter(|at| *at > part.len() / 2).map_or(String::new(), |at| part.split_off(at + 1));
            parts.push(std::mem::replace(&mut part, rest));
            used = part.chars().map(size).sum();
        }
        part.push(c);
        used += size(c);
    }
    parts.push(part);
    parts.iter().filter(|p| !p.trim().is_empty()).map(|p| json!({"type": "section", "text": plain(p)})).collect()
}

/// The name in plain text, and under it the address as a link that shows all of itself.
fn link(name: &str, address: &str) -> Vec<Value> {
    let safe = ["https://", "http://"].iter().any(|s| address.starts_with(s))
        && address.is_ascii()
        && address.len() < SECTION / 5
        && !address.contains(|c: char| c.is_ascii_control() || " <>|\"`".contains(c));
    if !safe {
        return sections(&format!("{name}: {address}"));
    }
    let mut all = sections(name);
    all.push(json!({"type": "section", "text": {"type": "mrkdwn", "text": format!("<{}>", escaped(address)), "verbatim": true}}));
    all
}

/// What the request asks for, in a word or two.
fn wish(asks: &str) -> &str {
    match asks {
        "merge" => "Approve a merge",
        "approval" => "Approval",
        "question" => "Question",
        _ => "Permission",
    }
}

fn button(n: &Notice, at: usize, label: &str, says: Value, style: Option<&str>) -> Value {
    let mut v = says;
    v["t"] = json!(n.token);
    let mut b = json!({"type": "button", "action_id": format!("mu-{at}"), "text": plain(&first(label, 70)), "value": v.to_string()});
    if let Some(s) = style {
        b["style"] = json!(s);
    }
    b
}

/// The message of `n`, without its place. Err: why Slack cannot show it.
pub fn message(n: &Notice) -> Result<Value, String> {
    let mut head = format!("{} {} \u{b7} {}", wish(n.asks), n.request, n.project);
    if let Some((id, title)) = &n.task {
        head += &format!(" \u{b7} {id} {title}");
    }
    let mut all = sections(&head);
    all.extend(sections(&n.title));
    all.extend(sections(&n.text));
    n.details.iter().for_each(|(label, t)| all.extend(sections(&format!("{label}: {t}"))));
    n.links.iter().for_each(|(name, address)| all.extend(link(name, address)));
    let options: Vec<String> = n
        .offers
        .iter()
        .filter_map(|o| if let Offer::Option { key, label, recommended } = o { Some(format!("{key}) {label}{}", if *recommended { " (recommended)" } else { "" })) } else { None })
        .collect();
    all.extend(sections(&options.join("\n")));
    let mut buttons = vec![];
    for (at, o) in n.offers.iter().enumerate() {
        buttons.push(match o {
            Offer::Approve { confirm } => {
                let mut b = button(n, at, "Approve", json!({"a": "yes"}), Some("primary"));
                if *confirm {
                    // never empty: Slack refuses the whole message then
                    let what = std::iter::once(format!("{} {}", wish(n.asks), n.request)).chain(n.details.iter().map(|(label, t)| format!("{label}: {t}"))).collect::<Vec<_>>().join("\n");
                    b["confirm"] = json!({"title": plain("Approve this?"), "text": plain(&first(&what, 300)), "confirm": plain("Approve"), "deny": plain("Cancel")});
                }
                b
            }
            Offer::Reject => button(n, at, "Reject", json!({"a": "no"}), Some("danger")),
            Offer::Option { key, recommended, .. } => button(n, at, key, json!({"a": "option", "k": key}), recommended.then_some("primary")),
            Offer::Text(max) => button(n, at, "Answer in your own words", json!({"a": "words", "m": max}), None),
        });
    }
    all.extend(buttons.chunks(ROW).map(|row| json!({"type": "actions", "elements": row})));
    n.elsewhere.iter().chain(&n.over).for_each(|t| all.extend(sections(t)));
    if all.len() > BLOCKS || n.offers.iter().any(|o| matches!(o, Offer::Option { key, .. } if key.len() > 1000)) {
        return Err("it has too many parts for a Slack message".into());
    }
    // what a phone announces
    let announced = format!("MUTHUR: {} {}{}", wish(n.asks), n.request, if n.over.is_some() { " (over)" } else { "" });
    Ok(json!({"text": announced, "blocks": all, "mrkdwn": false, "unfurl_links": false, "unfurl_media": false}))
}

/// What arrived from somebody in Slack.
#[derive(Debug)]
pub enum Heard {
    Answer(Response),
    /// They want to answer in words: the form to open for them.
    Words {
        trigger: String,
        who: String,
        view: Value,
    },
    /// A message in another channel than ours.
    Elsewhere {
        who: String,
    },
    Nothing,
}

/// The workspace and the person together; empty, which nobody is, when Slack left one of them out.
fn who(user: &Value) -> String {
    match (text(&user["team_id"]), text(&user["id"])) {
        ("", _) | (_, "") => String::new(),
        (team, id) => format!("{team}/{id}"),
    }
}

fn answer(token: &Value, who: String, answer: Answer) -> Heard {
    Heard::Answer(Response { token: text(token).into(), who, answer })
}

/// `place`: the channel that counts.
pub fn heard(p: &Value, place: &str) -> Heard {
    match text(&p["type"]) {
        "block_actions" => {
            let who = who(&p["user"]);
            if p["channel"]["id"] != place {
                return Heard::Elsewhere { who };
            }
            let Ok(v) = serde_json::from_str::<Value>(text(&p["actions"][0]["value"])) else { return Heard::Nothing };
            match text(&v["a"]) {
                "yes" => answer(&v["t"], who, Answer::Approve),
                "no" => answer(&v["t"], who, Answer::Reject),
                "option" => answer(&v["t"], who, Answer::Option(text(&v["k"]).into())),
                "words" => {
                    // the form comes back with what is noted here, which nobody can change in Slack
                    let note = json!({"t": v["t"], "who": who, "place": place}).to_string();
                    let input = json!({"type": "plain_text_input", "action_id": "words", "multiline": true, "max_length": v["m"].as_u64().unwrap_or(1).clamp(1, WORDS as u64)});
                    let view = json!({"type": "modal", "callback_id": FORM, "private_metadata": note, "title": plain("Answer MUTHUR"), "submit": plain("Send"), "close": plain("Cancel"),
                        "blocks": [{"type": "input", "block_id": "words", "label": plain("Your answer"), "element": input}]});
                    Heard::Words { trigger: text(&p["trigger_id"]).into(), who, view }
                }
                _ => Heard::Nothing,
            }
        }
        "view_submission" if p["view"]["callback_id"] == FORM => {
            let note: Value = serde_json::from_str(text(&p["view"]["private_metadata"])).unwrap_or_default();
            let opened = text(&note["who"]);
            if note["place"] != place {
                return Heard::Elsewhere { who: opened.into() };
            }
            // Slack does not promise the workspace here, so it is the one of the click that opened the form, for the same person
            let (id, team) = (text(&p["user"]["id"]), text(&p["user"]["team_id"]));
            let same = opened.split_once('/').is_some_and(|(t, u)| u == id && (team.is_empty() || team == t));
            answer(&note["t"], if same { opened.into() } else { String::new() }, Answer::Text(text(&p["view"]["state"]["values"]["words"]["words"]["value"]).into()))
        }
        _ => Heard::Nothing,
    }
}

#[cfg(test)]
mod tests;
