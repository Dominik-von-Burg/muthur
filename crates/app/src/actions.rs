//! What the user's clicks start: each runs on a background thread and answers with a `Msg`.
use crate::board::card_key;
use crate::client;
use crate::extras::DAct;
use crate::review::Load;
use crate::sync::Msg;
use crate::{App, Local};
use mu_core::desktop::Target;
use mu_core::done::DoneItem;
use mu_core::inbox::{self, Action, Item};
use mu_core::tasks::OtherTask;
use std::sync::Arc;

/// Send a finished task back (core `inbox::rework`). Ok: what happened and, when a later step failed after the task was
/// reopened (ledger request), a warning.
fn rework_call(item: &DoneItem, text: &str) -> Result<(String, Option<String>), String> {
    let v = client::submit(client::Rework(Target::done(item), text.into()))?;
    let warn: Vec<String> = ["request_error"].iter().filter_map(|k| v[*k].as_str().map(|e| format!("{k}: {e}"))).collect();
    let said = match v["request"]["id"].as_str() {
        Some(id) => format!("Sent back (recorded as {id}). MUTHUR picks it up next."),
        None => "Sent back.".to_string(),
    };
    Ok((said, (!warn.is_empty()).then(|| format!("Reopened, but {}", warn.join("; ")))))
}

impl App {
    /// Run `job` on a background thread, send its message and wake the UI.
    pub(crate) fn spawn(&self, job: impl FnOnce() -> Msg + Send + 'static) {
        let (tx, ctx) = (self.msg_tx.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(job());
            ctx.request_repaint();
        });
    }

    pub(crate) fn send(&mut self, it: &Item, action: Action) {
        let reference = card_key(it);
        if self.local.contains_key(&reference) {
            return; // never send twice
        }
        self.local.insert(reference.clone(), Local::Sending);
        self.errors.remove(&reference);
        let item = Target::item(it);
        let revision = item.revision.clone();
        let reviewed = it.pr.as_ref().and_then(|spec| match self.reviews.get(spec) {
            Some(Load::Ready(rv)) => Some((spec.clone(), rv.head_sha.clone(), rv.base.clone(), rv.base_sha.clone())),
            _ => None,
        });
        self.spawn(move || {
            let result = match reviewed {
                Some((spec, head, base, base_sha)) => mu_core::code_host::confirm(&spec, &head, &base, &base_sha).and_then(|_| client::submit(client::FeedbackReviewed(item, head, action))),
                None => client::submit(client::Respond(item, action)),
            }
            .map(|_| ());
            Msg::Acted { reference, revision, result }
        });
    }

    pub(crate) fn approve_reviewed(&mut self, it: &Item, head: String, base: String, base_sha: String) {
        let Some(spec) = it.pr.clone() else { return };
        let reference = card_key(it);
        if self.local.contains_key(&reference) {
            return;
        }
        self.local.insert(reference.clone(), Local::Sending);
        self.errors.remove(&reference);
        let target = Target::item(it);
        let revision = target.revision.clone();
        self.spawn(move || {
            let result = mu_core::code_host::confirm(&spec, &head, &base, &base_sha).and_then(|_| client::submit(client::ApproveReviewed(target, head)).map(|_| ()));
            Msg::Acted { reference, revision, result }
        });
    }

    /// Hide the item(s) at once, then write the dismissal in the background (#25: a refresh takes seconds).
    pub(crate) fn dismiss(&mut self, items: Vec<DoneItem>, id: Option<String>) {
        let chosen: Vec<&DoneItem> = items.iter().filter(|d| !self.dismissed.contains(&d.key) && id.as_deref().is_none_or(|i| format!("{}/{}", d.project, d.id) == i)).collect();
        if chosen.is_empty() {
            return;
        }
        let keys: Vec<String> = chosen.iter().map(|d| d.key.clone()).collect();
        let targets = chosen.iter().map(|d| Target::done(d)).collect();
        let text = match chosen.as_slice() {
            [one] => format!("Dismissed: {}", one.title),
            many => format!("Dismissed {} items", many.len()),
        };
        self.dismissed.extend(keys.iter().cloned());
        self.dismiss_error = None;
        self.spawn(move || {
            let result = client::submit(client::Dismiss(targets)).map(|_| text);
            Msg::Dismissed { keys, result }
        });
    }

    /// Adopt or Drop a task from the Backlog: the same code as mu respond --adopt / --drop.
    pub(crate) fn triage(&mut self, t: &OtherTask, action: inbox::Triage) {
        let key = format!("{}/{}", t.project, t.id);
        if self.triage.contains_key(&key) {
            return; // never send twice
        }
        self.triage.insert(key.clone(), Local::Sending);
        self.triage_errors.remove(&key);
        let task = Target::other(t);
        self.spawn(move || {
            let result = client::submit(client::Triage(task, action)).map(|_| ());
            Msg::Triaged { key, result }
        });
    }

    /// Read one task for the Backlog's full view, off the UI thread.
    pub(crate) fn load_task(&self, project: String, id: String) {
        self.spawn(move || {
            let key = format!("{project}/{id}");
            let result = client::read(client::TaskDetail(project, id));
            Msg::Task { key, result }
        });
    }

    /// Read the requests that are over, off the UI thread.
    pub(crate) fn load_history(&self) {
        self.spawn(|| Msg::History(client::read(client::History)));
    }

    /// Load a PR's review on a background thread (no-op while loading or loaded).
    pub(crate) fn load_review(&mut self, spec: &str) {
        if self.reviews.contains_key(spec) {
            return;
        }
        self.reviews.insert(spec.to_string(), Load::Loading);
        let spec = spec.to_string();
        self.spawn(move || {
            let result = mu_core::code_host::review(&spec).map(Arc::new);
            Msg::Review { spec, result }
        });
    }

    /// Run a deliverable / folder / session action off the UI thread; an error shows inline under the row `key`.
    pub(crate) fn run_open(&mut self, key: String, job: impl FnOnce() -> Result<(), String> + Send + 'static) {
        self.open_errors.remove(&key);
        self.spawn(move || Msg::Opened { key, result: job() });
    }

    pub(crate) fn deliverable_act(&mut self, key: String, act: DAct) {
        self.run_open(key, move || {
            let home = mu_core::status::find_home();
            match act {
                // what is read in the window (`open_reader`) does not come here
                DAct::Open(s) | DAct::Read(s) => s.open(&home),
                DAct::Reveal(s) => s.reveal(&home),
                DAct::Project(dir) => mu_core::deliverable::open_folder(&dir),
            }
        });
    }

    /// Keep the original row disabled while its submission is being recorded.
    pub(crate) fn send_back(&mut self, d: DoneItem, text: String) {
        self.sendback.remove(&d.id);
        self.open_errors.remove(&format!("verify:{}", d.id));
        if !self.queue_busy.insert(d.key.clone()) {
            return;
        }
        self.spawn(move || {
            let result = rework_call(&d, &text);
            Msg::SentBack { item: d, text, result }
        });
    }
}
