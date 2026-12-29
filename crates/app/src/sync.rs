//! The latest view of the core, the messages that the actions send back, and applying both to the app state.
use crate::client;
use crate::review::Load;
use crate::{board, due, queue, work, App, Local};
use mu_core::done::DoneItem;
use std::sync::Arc;
use std::time::Instant;

pub enum Msg {
    Acted {
        reference: String,
        /// The version of the item the user responded to.
        revision: String,
        result: Result<(), String>,
    },
    /// The Backlog's full view loaded a task, keyed `<project>/<id>`.
    Task {
        key: String,
        result: Result<mu_core::desktop::TaskDetail, String>,
    },
    /// The requests that are over.
    History(Result<Vec<mu_core::ledger::Request>, String>),
    Triaged {
        key: String,
        result: Result<(), String>,
    },
    /// Result of a dismissal: the Done keys it hid right away (shown again if the write failed).
    Dismissed {
        keys: Vec<String>,
        result: Result<String, String>,
    },
    /// A PR review finished loading, keyed by `<owner/repo>#<n>`.
    Review {
        spec: String,
        result: Result<Arc<mu_core::review::Review>, String>,
    },
    /// The host said what a loaded review's PR is now, for the review that showed `head`.
    Glance {
        spec: String,
        head: String,
        result: Result<mu_core::review::Review, String>,
    },
    /// Result of "Send back" on a To verify row.
    SentBack {
        item: DoneItem,
        text: String,
        result: Result<(String, Option<String>), String>,
    },
    /// A Due operation (start / skip) finished; `key` is the row.
    DueAct {
        key: String,
        op: due::DueOp,
        title: String,
        result: Result<String, String>,
    },
    /// A queue operation finished; `key` is the row (empty for add).
    Queue {
        key: String,
        op: queue::Op,
        result: Result<(), String>,
    },
    /// The providers, as read or after a change.
    Integrations(Box<crate::integrations::Answer>),
    /// A file for the preview was read (or why not), for the reader with this id.
    File {
        id: u64,
        result: Result<crate::reader::Shown, String>,
    },
    /// Result of opening a deliverable, a folder or a worker session, keyed like `deliv:<project>/<id>`.
    Opened {
        key: String,
        result: Result<(), String>,
    },
}

/// Error text without the marker byte core puts in front of the lines it wants shown as they are.
pub fn clean(e: &str) -> String {
    e.trim_start_matches('\u{2}').to_string()
}

impl App {
    /// Take the core's latest view, if there is a new one. Those in between are of no interest.
    fn take_view(&mut self) {
        let Some((version, view, error)) = client::observe().and_then(|o| o.newer(self.seen)) else { return };
        (self.seen, self.error) = (version, error);
        let Some(v) = view else { return };
        let s = &v.snapshot;
        self.queue_seen(v.at);
        self.due = mu_core::desktop::duties(s);
        board::prune(&mut self.local, &s.inbox.items, v.at);
        self.errors.retain(|k, _| s.inbox.items.iter().any(|it| board::card_key(it) == *k));
        self.answers.retain(|k, _| self.local.contains_key(k));
        work::prune_triage(&mut self.triage, &s.inbox.other, |project, at| v.read_since(project, at));
        work::prune_dismissed(&mut self.dismissed, &s.inbox.done);
        self.permit_sent.retain(|_, sent| *sent > v.at);
        (self.snap, self.extras) = (Some(v.snapshot.clone()), v.activity.clone());
        self.retained_answers = v.retained_answers.clone();
        if self.history.is_some() {
            self.load_history();
        }
    }

    pub(crate) fn drain(&mut self) {
        self.take_view();
        while let Ok(m) = self.rx.try_recv() {
            match m {
                Msg::Acted { reference, revision, result } => {
                    match result {
                        Ok(()) => {
                            self.errors.remove(&reference);
                            self.drafts.remove(&reference);
                            self.local.insert(reference, Local::Answered(Instant::now()));
                        }
                        Err(e) => {
                            self.local.remove(&reference);
                            self.errors.insert(reference, board::Refused { revision, error: clean(&e) });
                            // refused, perhaps because the PR is no longer what was shown: look at once
                            self.check_reviews_now();
                        }
                    }
                }
                Msg::Task { key, result } => {
                    if let Some(view) = self.backlog_view.as_mut().filter(|v| v.key == key) {
                        view.load = match result {
                            Ok(t) => work::TaskLoad::Ready(Box::new(t)),
                            Err(e) => work::TaskLoad::Failed(clean(&e)),
                        };
                    }
                }
                Msg::History(result) => {
                    // hidden again meanwhile: the late answer does not bring it back
                    if self.history.is_some() {
                        self.history = Some(Some(result.map_err(|e| clean(&e))));
                    }
                }
                Msg::Triaged { key, result } => match result {
                    Ok(()) => {
                        self.triage_errors.remove(&key);
                        self.triage.insert(key, Local::Answered(Instant::now()));
                    }
                    Err(e) => {
                        self.triage.remove(&key);
                        self.triage_errors.insert(key, clean(&e));
                    }
                },
                Msg::Dismissed { keys, result } => match result {
                    Ok(_) => {}
                    Err(e) => {
                        // the write failed: show the items again, with the reason
                        for k in &keys {
                            self.dismissed.remove(k);
                        }
                        self.dismiss_error = Some(clean(&e));
                    }
                },
                Msg::Queue { key, op, result } => self.queue_done(key, op, result),
                Msg::Integrations(a) => self.integrations_answered(*a),
                Msg::DueAct { key, op, title, result } => self.due_done(key, op, title, result),
                Msg::SentBack { item, text, result } => match result {
                    Ok(_) => {
                        self.queue_busy.remove(&item.key);
                    }
                    Err(e) => {
                        // show the row again with the reason and the text, so nothing typed is lost
                        self.queue_busy.remove(&item.key);
                        self.open_errors.insert(format!("verify:{}", item.id), clean(&e));
                        self.sendback.insert(item.id, text);
                    }
                },
                Msg::Glance { spec, head, result } => self.glanced(spec, head, result),
                Msg::Review { spec, result } => {
                    self.watch.insert(spec.clone(), crate::fresh::Watch::loaded());
                    self.reviews.insert(
                        spec,
                        match result {
                            Ok(r) => Load::Ready(r),
                            Err(e) => Load::Failed(clean(&e)),
                        },
                    );
                }
                Msg::File { id, result } => self.file_loaded(id, result),
                Msg::Opened { key, result } => {
                    self.queue_busy.remove(&key);
                    match result {
                        Ok(()) => {
                            self.open_errors.remove(&key);
                            if key.starts_with("permit:") {
                                // its row changes with the next view
                                self.permit_sent.insert(key.clone(), Instant::now());
                            }
                        }
                        Err(e) => {
                            self.open_errors.insert(key, clean(&e));
                        }
                    }
                }
            }
        }
    }
}
