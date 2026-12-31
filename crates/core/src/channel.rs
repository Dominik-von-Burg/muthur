//! Request channels: other ways than the window to put MUTHUR's requests before the user and to take their answer. The requests
//! stay in the ledger; a channel only shows them and proves who answered.
//!
//! Everything a channel is not trusted with is decided here, once for all of them: what is delivered (requests to the user and
//! nothing else), what may be answered there (`notice`), and whether an answer counts (`receive`). An answer that counts goes
//! through the same functions as a click in the window. `run` keeps the connections and the delivered messages up to date.
mod run;

pub use run::{standings, Connection, Ear, Standing};
pub(crate) use run::{wake, wrote, Channels};

use crate::inbox::{self, Action};
use crate::ledger::{self, By, Request, State};
use crate::provider::{self, Provider, Values};
use crate::status::{self, Ctx};
use crate::{config, desktop, exec, hook, permit, refuse, text};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// A way to answer requests besides the window. It is off until the user switches it on (`Provider::on_at_first` is false).
pub trait RequestChannel: Provider + Sync {
    fn abilities(&self) -> Abilities;
    /// Whose answers count by these settings, each as `Response::who` names them. None: nobody's.
    fn answerers(&self, set: &Values) -> Vec<String>;
    /// Where these settings put the messages. With another place, every open request is delivered again there.
    fn place(&self, set: &Values) -> String;
    /// Connect with the settings as they are now. It reads its secrets itself (`credentials::secret`).
    fn connect(&self, setup: &Setup) -> Result<Box<dyn Link>, Failure>;
}

/// What a channel may lack.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Abilities {
    /// A yes or no arrives as such, on exactly one message. It is never read out of somebody's words.
    pub decides: bool,
    /// It can have a yes confirmed before it counts.
    pub confirms: bool,
    /// It can change a message it delivered.
    pub edits: bool,
    /// The most characters a notice may have, all its texts together (`Notice::texts`). What an adapter adds is its own to count.
    pub shows: usize,
    /// The longest answer in the user's own words, in characters. 0: it takes none.
    pub writes: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Setup {
    pub home: PathBuf,
    pub set: Values,
}

/// Why something did not work, for the user and the log: never with a secret, a token or the text of a request or an answer.
#[derive(Clone, Debug, PartialEq)]
pub enum Failure {
    /// It may work later.
    Again(String),
    /// Trying the same again cannot help: the settings are wrong, or the message or its place is gone.
    Gone(String),
}

/// An open connection. Two threads use it: one delivers, one listens.
pub trait Link: Sync {
    /// Show a request. Ok: what the channel needs to find the message again; MUTHUR only keeps it.
    fn deliver(&self, n: &Notice) -> Result<String, Failure>;
    /// Show `n` in the delivered message `reference` instead. Only called when the channel `edits`.
    fn update(&self, _reference: &str, _n: &Notice) -> Result<(), Failure> {
        Err(Failure::Gone("its messages cannot be changed".into()))
    }
    /// Hand every answer to `to` until the connection breaks (Err: why) or `to.over()`, which it asks at least once a second.
    fn listen(&self, to: &Ear) -> Result<(), String>;
}

/// A request as a channel shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct Notice {
    pub request: String,
    /// Stands for this request with this content. An answer has to bring it back.
    pub token: String,
    /// question | approval | merge | permission
    pub asks: &'static str,
    pub project: String,
    /// (id, title)
    pub task: Option<(String, String)>,
    pub title: String,
    /// Shown exactly as it is, never as markup.
    pub text: String,
    /// What else belongs to it: (label, text).
    pub details: Vec<(&'static str, String)>,
    /// (name, address)
    pub links: Vec<(String, String)>,
    /// How it can be answered here. Empty once it is over.
    pub offers: Vec<Offer>,
    /// What cannot be done here, and why.
    pub elsewhere: Option<String>,
    /// How it ended.
    pub over: Option<String>,
}

impl Notice {
    /// Every text of the request that is shown.
    fn texts(&self) -> Vec<&str> {
        let mut all: Vec<&str> = vec![&self.project, &self.title, &self.text];
        all.extend(self.task.iter().flat_map(|(id, title)| [id.as_str(), title]));
        all.extend(self.details.iter().flat_map(|(label, t)| [label, t.as_str()]));
        all.extend(self.links.iter().flat_map(|(name, address)| [name.as_str(), address]));
        all.extend(self.offers.iter().flat_map(|o| if let Offer::Option { key, label, .. } = o { vec![key.as_str(), label] } else { vec![] }));
        all.extend(self.elsewhere.iter().chain(&self.over).map(String::as_str));
        all
    }
    fn size(&self) -> usize {
        self.texts().into_iter().map(|t| t.chars().count()).sum()
    }
    /// Shorten it to `max` characters. Options and links stay whole or go: half of one says something else.
    fn fit(&mut self, max: usize) {
        if self.size() <= max {
            return;
        }
        let mut left = max;
        let mut cut = |s: &mut String, most: usize| {
            *s = first(s, most.min(left));
            left -= s.chars().count();
        };
        self.elsewhere.iter_mut().chain(&mut self.over).for_each(|s| cut(s, max / 2));
        cut(&mut self.project, max / 8);
        cut(&mut self.title, max / 4);
        let options: usize = self.offers.iter().map(|o| if let Offer::Option { key, label, .. } = o { key.chars().count() + label.chars().count() } else { 0 }).sum();
        if options > left / 2 {
            self.offers.retain(|o| !matches!(o, Offer::Option { .. }));
        } else {
            left -= options;
        }
        // a quarter is kept for the text, and in the end it gets all that the others leave
        let kept = self.text.chars().count().min(max / 4).min(left);
        left -= kept;
        let mut cut = |s: &mut String, most: usize| {
            *s = first(s, most.min(left));
            left -= s.chars().count();
        };
        self.task.iter_mut().for_each(|(id, title)| [id, title].into_iter().for_each(|s| cut(s, max / 8)));
        self.details.retain_mut(|(label, t)| {
            let (name, room) = (label.chars().count(), left);
            if name >= room {
                return false;
            }
            *t = first(t, room - name);
            left -= name + t.chars().count();
            true
        });
        self.links.retain(|(name, address)| {
            let size = name.chars().count() + address.chars().count();
            let fits = size <= left;
            left -= if fits { size } else { 0 };
            fits
        });
        self.text = first(&self.text, left + kept);
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Offer {
    /// `confirm`: the channel asks once more before it sends the yes.
    Approve {
        confirm: bool,
    },
    Reject,
    Option {
        key: String,
        label: String,
        recommended: bool,
    },
    /// The user's own words, at most this many characters.
    Text(usize),
}

/// An answer that arrived.
#[derive(Clone, Debug)]
pub struct Response {
    pub token: String,
    /// The one person who answered, as the service itself names them, complete: two people never have the same.
    pub who: String,
    pub answer: Answer,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Answer {
    Approve,
    Reject,
    Option(String),
    Text(String),
}

/// What became of an answer, for the person who gave it.
#[derive(Clone, Debug, PartialEq)]
pub struct Verdict {
    pub recorded: bool,
    pub text: String,
}

/// A pull request as the window read it last. `head`: the version that can be approved, or why none can. It is what the
/// user is shown, no proof of what the pull request is now: the merge itself refuses any other head.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Seen {
    pub title: String,
    pub head: Result<String, String>,
}

static SEEN: Mutex<BTreeMap<(PathBuf, String), Seen>> = Mutex::new(BTreeMap::new());

/// The window read pull request `spec` (None: it is over).
pub(crate) fn pull_request(home: &Path, spec: &str, seen: Option<Seen>) -> Result<(), String> {
    if seen.as_ref().and_then(|s| s.head.as_ref().ok()).is_some_and(|h| !exec::is_sha40(h)) {
        return Err(refuse("the head must be the full 40-character commit"));
    }
    let mut all = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    let key = (home.to_path_buf(), spec.to_lowercase());
    match seen {
        Some(s) => drop(all.insert(key, s)),
        None => drop(all.remove(&key)),
    }
    drop(all);
    wake();
    Ok(())
}

fn seen(home: &Path, r: &Request) -> Option<Seen> {
    SEEN.lock().unwrap_or_else(|e| e.into_inner()).get(&(home.to_path_buf(), r.reference.to_lowercase())).cloned()
}

/// Of what is asked and of the head shown for it: a request that says something else has another one.
fn token(r: &Request, head: &str) -> String {
    let asked = json!([r.id, r.asked_at, r.kind, r.project, r.reference, r.digest, r.subject, r.binding["scope"], head]);
    format!("{}-{}", r.id, &format!("{:x}", Sha256::digest(asked.to_string().as_bytes()))[..12])
}

/// What is shown is what is there: nothing invisible, nothing that changes the order of the letters.
fn plain(s: &str) -> bool {
    s.chars().all(|c| !(c.is_control() && !"\n\r\t".contains(c) || matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}')))
}

fn first(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.into()
    } else if max == 0 {
        String::new()
    } else {
        format!("{}\u{2026}", s.chars().take(max.saturating_sub(1)).collect::<String>())
    }
}

/// How `r` ended, in a sentence.
fn ending(r: &Request) -> String {
    if r.unanswered() {
        return format!("No longer open. {}", r.result_note).trim_end().into();
    }
    let place = r.recorded_by.map_or(String::new(), By::place);
    format!("Answered {place}: {}", first(ledger::answer_of(&r.response).unwrap_or(&r.response), 300))
}

/// `r` for a channel with these abilities. `pr`: what is known of its pull request.
fn notice(r: &Request, pr: Option<&Seen>, can: Abilities) -> Notice {
    let q = &r.subject;
    let asks = r.asks();
    let part = |label, s: &str| (!s.is_empty()).then(|| (label, s.to_string()));
    let files = crate::ask::files::parse(q);
    let mut links: Vec<(String, String)> = files.iter().filter_map(|f| Some((f.name.clone(), f.url.clone()?))).collect();
    let names: Vec<&str> = files.iter().filter(|f| f.url.is_none()).map(|f| f.name.as_str()).collect();
    let attached = part("Files, to be read in the app", &names.join(", "));
    let (title, body, mut details) = match asks {
        "merge" => {
            let url = crate::pr::split_spec(&r.reference).map(|(repo, n)| crate::pr::url(&repo, &n)).unwrap_or_default();
            links.push((r.reference.clone(), url));
            (pr.map_or(r.reference.as_str(), |s| &s.title), "", vec![part("Pull request", &r.reference), part("Version", pr.and_then(|s| s.head.as_deref().ok()).unwrap_or(""))])
        }
        permit::KIND => ("A worker needs permission", text(&q["text"]), vec![part("Tool", text(&q["tool"])), part("Reason", text(&q["reason"])), part("Folder", text(&q["cwd"]))]),
        _ => (text(&q["title"]), text(&q["context"]), vec![part("A yes covers exactly", text(&r.binding["scope"]).trim()), attached]),
    };
    let mut n = Notice {
        request: r.id.clone(),
        token: token(r, pr.and_then(|s| s.head.as_deref().ok()).unwrap_or("")),
        asks,
        project: r.project.clone(),
        task: r.task.as_ref().map(|t| (t.clone(), text(&q["task_title"]).to_string())),
        title: title.into(),
        text: body.into(),
        details: details.drain(..).flatten().collect(),
        links,
        offers: vec![],
        elsewhere: None,
        over: if r.kind == permit::KIND && !permit::is_prompt(r) && r.state() == State::Pending {
            Some("Retry permissions have been retired".into())
        } else {
            (r.state() != State::Pending).then(|| ending(r))
        },
    };
    if n.over.is_some() {
        n.fit(can.shows);
        return n;
    }
    if asks == "question" {
        let best = text(&q["recommended"]);
        n.offers = inbox::parse_options(&q["options"]).into_iter().map(|(key, label)| Offer::Option { recommended: key == best, key, label }).collect();
    }
    let whole = n.size() <= can.shows;
    // nobody approves what they cannot see here
    let hidden = if !whole {
        Some("It is too long to be shown here as a whole".to_string())
    } else if !n.texts().into_iter().all(plain) {
        Some("It contains characters that cannot be shown here".into())
    } else {
        None
    };
    let mut unsure = (!can.decides).then(|| "A yes or no cannot be given here".to_string()).or(hidden);
    match asks {
        "question" => unsure = (!whole).then(|| "It is longer than what is shown here".into()),
        "approval" if files.iter().any(|f| f.content) || r.digest.is_some() => unsure = Some("The content to approve can only be read in the app".into()),
        "approval" => {}
        "merge" => match pr.map(|s| &s.head) {
            None => unsure = Some("The app has not read this pull request yet".into()),
            Some(Err(why)) => unsure = Some(why.clone()),
            Some(Ok(_)) if !can.confirms => unsure = unsure.or(Some("A merge cannot be confirmed here".into())),
            Some(Ok(_)) => {}
        },
        _ => {}
    }
    if unsure.is_none() && asks != "question" {
        n.offers.push(Offer::Approve { confirm: asks == "merge" });
    }
    // feedback on a pull request is a note on its task about the version that was read
    let feedback = asks != "merge" || r.task.is_some() && pr.is_some_and(|s| s.head.is_ok());
    if can.decides && asks != "question" && feedback {
        n.offers.push(Offer::Reject);
    }
    if can.writes > 0 && asks != permit::KIND && feedback {
        n.offers.push(Offer::Text(can.writes));
    }
    n.elsewhere = unsure.map(|why| format!("{why}: {} in MUTHUR's app.", if asks == "question" { "read all of it" } else { "approve it" }));
    n.fit(can.shows);
    n
}

/// An answer came in over `ch`. `head`: the one its message shows, when the window has not read the pull request since the start.
fn receive(home: &Path, ch: &'static dyn RequestChannel, head: impl Fn(&str) -> Option<String>, a: &Response) -> Verdict {
    match accept(home, ch, head, a) {
        Ok(note) => Verdict { recorded: true, text: format!("Recorded. {note}").trim_end().into() },
        Err(e) => Verdict { recorded: false, text: e.trim_start_matches('\u{2}').into() },
    }
}

fn accept(home: &Path, ch: &'static dyn RequestChannel, head: impl Fn(&str) -> Option<String>, a: &Response) -> Result<String, String> {
    // by the settings of this moment: who was taken off the list a second ago has no say any more
    let ctx = Ctx { by: By::Channel(ch.id()), ..status::load_in(home)? };
    if !provider::enabled(ch, &ctx.cfg) {
        return Err(refuse(format!("{} is switched off in MUTHUR. Nothing was recorded.", ch.name())));
    }
    // an answer without a name is nobody's, whatever the list says
    if a.who.trim().is_empty() || !ch.answerers(&provider::values(ch, &ctx.cfg, None)).contains(&a.who) {
        hook::log(home, &format!("{}: refused an answer from somebody who may not answer", ch.id()));
        return Err(refuse("You are not among those whose answers count. Nothing was recorded."));
    }
    let id = a.token.split('-').next().unwrap_or("");
    let r = ledger::get(home, id).map_err(|_| refuse("This is no longer open. Nothing was recorded."))?;
    match r.state() {
        State::Pending => {}
        State::Withdrawn => return Err(refuse(format!("{id} is no longer open: it is not needed any more, or was asked again. Nothing was recorded."))),
        _ => return Err(refuse(format!("{id} was answered already. Nothing was changed."))),
    }
    let pr = seen(home, &r).or_else(|| head(id).map(|h| Seen { title: r.reference.clone(), head: Ok(h) }));
    let n = notice(&r, pr.as_ref(), ch.abilities());
    if !n.token.eq_ignore_ascii_case(&a.token) {
        return Err(refuse(format!("{id} has changed since this message. Nothing was recorded: answer the latest one.")));
    }
    let offered = n.offers.iter().any(|o| match (o, &a.answer) {
        (Offer::Approve { .. }, Answer::Approve) | (Offer::Reject, Answer::Reject) => true,
        (Offer::Option { key, .. }, Answer::Option(k)) => key == k,
        (Offer::Text(max), Answer::Text(t)) => t.chars().count() <= *max,
        _ => false,
    });
    if !offered {
        return Err(refuse(format!("{id} cannot be answered like this here. Nothing was recorded: answer it in MUTHUR's app.")));
    }
    carry_out(&ctx, &r, pr.and_then(|s| s.head.ok()).as_deref().unwrap_or(""), &a.answer)
}

/// The same as the click in the window. Each of these checks once more, in the write itself, that the request still waits.
fn carry_out(ctx: &Ctx, r: &Request, head: &str, a: &Answer) -> Result<String, String> {
    if r.kind == permit::KIND {
        let told = match a {
            Answer::Approve => desktop::allow_once(ctx, &r.id, r.digest.as_deref().unwrap_or(""))?,
            _ => desktop::deny(ctx, &r.id)?,
        };
        return Ok(told.error.map_or(String::new(), |_| "The worker could not be told: see MUTHUR's app.".into()));
    }
    let action = match a {
        Answer::Approve => Action::Approve { sha: None },
        Answer::Reject => Action::Reject(None),
        Answer::Option(k) => Action::Answer { choice: Some(k.clone()), text: None },
        Answer::Text(t) if r.kind == "approval" => Action::Comment(t.clone()),
        Answer::Text(t) => Action::Answer { choice: None, text: Some(t.clone()) },
    };
    if r.is_merge_request() {
        let mut item = inbox::pr_item_in(&r.project, r.task.as_deref(), r.subject["task_title"].as_str(), &r.reference, text(&r.subject["title"]), text(&r.subject["url"]), head, "");
        item.context = text(&r.subject["context"]).into();
        match a {
            Answer::Approve => exec::approve_reviewed(ctx, &item, head, Some(&r.id))?,
            _ => inbox::feedback_reviewed(ctx, &item, head, &action, Some(&r.id))?,
        };
        return Ok(String::new());
    }
    let items = [inbox::question_item(r)];
    let action = inbox::resolve_cli(&items, &r.id, action);
    let out = inbox::respond(&inbox::Real, ctx, &items, &r.id, &action)?;
    Ok(out["warning"].as_str().map_or(String::new(), |_| "The note on its task failed: see MUTHUR's app.".into()))
}

#[cfg(test)]
mod tests;
