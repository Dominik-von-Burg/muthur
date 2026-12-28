//! Keeping a loaded PR review current. A review is loaded once (`App::load_review`); from then on the app asks the host
//! for the pull request without its changed files (`CodeHost::glance`, one request): every `OPEN_EVERY` for the PR in
//! the open preview, every `LISTED_EVERY` for the other PRs in Needs you. A new title, description, state or check
//! shows in place. A new head or destination is another version: a PR nobody is reading is loaded again at once, the
//! one being read keeps its text, says so and offers the new version with one click, and cannot be approved meanwhile.
use crate::board::{sha7, Board, What};
use crate::client;
use crate::review::Load;
use crate::sync::Msg;
use crate::App;
use mu_core::channel::Seen;
use mu_core::review::{Fresh, Review};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How often the PR in the open preview is checked: at most 240 requests an hour.
pub const OPEN_EVERY: Duration = Duration::from_secs(15);
/// How often every other PR in Needs you is checked: 60 requests an hour each.
pub const LISTED_EVERY: Duration = Duration::from_secs(60);

/// The checks of one loaded review.
#[derive(Default)]
pub struct Watch {
    /// When the last check ended; None: check at the next frame.
    checked: Option<Instant>,
    checking: bool,
    /// The host has another version than the one on screen: what to tell the user.
    pub newer: Option<String>,
}

impl Watch {
    /// Of a review loaded just now.
    pub fn loaded() -> Self {
        Watch { checked: Some(Instant::now()), ..Default::default() }
    }
}

/// Whether a review last checked `since` ago is checked again now.
pub fn due(since: Option<Duration>, open: bool) -> bool {
    since.is_none_or(|d| d >= if open { OPEN_EVERY } else { LISTED_EVERY })
}

/// What one look at the host does to the review `shown`.
#[derive(Debug, PartialEq)]
pub enum Step {
    Keep,
    /// The same version with what changed around it: show it in place.
    Show(Review),
    /// Another version while the user reads this one: say so, and leave the text alone.
    Announce(String),
    /// Another version and nobody reads this one: load it.
    Reload,
}

pub fn step(shown: &Review, now: &Review, open: bool) -> Step {
    match shown.freshen(now) {
        Fresh::Same => Step::Keep,
        Fresh::Updated(next) => Step::Show(next),
        Fresh::Newer if !open => Step::Reload,
        Fresh::Newer if now.head_sha != shown.head_sha => {
            Step::Announce(format!("This pull request has a new head, {}. You are reading the old one, {}, which can no longer be approved.", sha7(&now.head_sha), sha7(&shown.head_sha)))
        }
        Fresh::Newer => Step::Announce(format!("The destination of this pull request changed (now {} at {}). What you are reading can no longer be approved.", now.base, sha7(&now.base_sha))),
    }
}

/// The core reads no pull request itself: it hears what the host said, whenever that is something new, and a request channel
/// shows it.
pub(crate) fn tell(told: &mut HashMap<String, Seen>, spec: &str, now: &Review) {
    if let Some(seen) = news(told, spec, now) {
        client::send(client::PullRequestSeen(spec.into(), seen));
    }
}

fn news(told: &mut HashMap<String, Seen>, spec: &str, now: &Review) -> Option<Seen> {
    let seen = Seen { title: now.title.clone(), head: now.not_approvable().map_or(Ok(now.head_sha.clone()), |why| Err(why.into())) };
    (told.insert(spec.into(), seen.clone()).as_ref() != Some(&seen)).then_some(seen)
}

impl App {
    /// Once a frame: check the loaded reviews of Needs you that are due.
    pub(crate) fn watch_reviews(&mut self, b: &Board) {
        let pr_of = |what: &What| match what {
            What::Item(it) => it.pr.clone(),
            _ => None,
        };
        self.open_pr = self.sel.as_ref().and_then(|(g, k)| b.find(*g, k)).and_then(|(_, e)| pr_of(&e.what));
        let specs: Vec<String> = b.need.iter().filter_map(|e| pr_of(&e.what)).collect();
        for spec in specs {
            let Some(Load::Ready(rv)) = self.reviews.get(&spec) else { continue };
            let head = rv.head_sha.clone();
            let open = self.open_pr.as_deref() == Some(spec.as_str());
            let w = self.watch.entry(spec.clone()).or_insert_with(Watch::loaded);
            if w.newer.is_some() && !open {
                // announced, and the user went elsewhere without loading it
                self.reload_review(&spec);
            } else if !w.checking && due(w.checked.map(|t| t.elapsed()), open) {
                w.checking = true;
                self.spawn(move || {
                    let result = mu_core::code_host::glance(&spec);
                    Msg::Glance { spec, head, result }
                });
            }
        }
        if self.open_pr.is_some() {
            // the next check comes without waiting for another reason to draw
            self.ctx.request_repaint_after(Duration::from_secs(1));
        }
    }

    /// Load a review again from scratch.
    pub(crate) fn reload_review(&mut self, spec: &str) {
        self.reviews.remove(spec);
        self.watch.remove(spec);
        self.load_review(spec);
    }

    /// Check every review at the next frame: something said they may be old.
    pub(crate) fn check_reviews_now(&mut self) {
        for w in self.watch.values_mut() {
            w.checked = None;
        }
    }

    /// The host answered a check of the review of `spec` that showed `head`.
    pub(crate) fn glanced(&mut self, spec: String, head: String, result: Result<Review, String>) {
        let Some(w) = self.watch.get_mut(&spec) else { return };
        (w.checking, w.checked) = (false, Some(Instant::now()));
        let Some(Load::Ready(shown)) = self.reviews.get(&spec) else { return };
        // loaded again since the question was asked: the answer is about the old one.
        // No answer: what is on screen stays, the next check asks again, and an approval is confirmed with the host anyway.
        let (true, Ok(now)) = (shown.head_sha == head, result) else { return };
        tell(&mut self.told, &spec, &now);
        match step(shown, &now, self.open_pr.as_deref() == Some(spec.as_str())) {
            Step::Keep => {}
            Step::Show(next) => {
                self.reviews.insert(spec, Load::Ready(Arc::new(next)));
            }
            Step::Announce(text) => w.newer = Some(text),
            Step::Reload => self.reload_review(&spec),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown() -> Review {
        Review {
            title: "Old".into(),
            body: "Old text".into(),
            head_sha: "301af91516b596bad64d5cc66d60ac8734c4b164".into(),
            base: "main".into(),
            base_sha: "b".repeat(40),
            state: "OPEN".into(),
            ..Default::default()
        }
    }

    #[test]
    fn a_new_head_is_announced_to_a_reader_and_loaded_when_nobody_reads() {
        let mut now = shown();
        now.head_sha = "d332faa9c58eab41bd6b1256a679b52e253b0663".into();
        now.title = "New".into();
        // nothing of the new version replaces the text being read
        let Step::Announce(text) = step(&shown(), &now, true) else { panic!("an open review is not replaced") };
        assert!(text.contains("d332faa") && text.contains("301af91") && text.contains("no longer be approved"), "{text}");
        assert_eq!(step(&shown(), &now, false), Step::Reload);
        let mut moved = shown();
        moved.base = "release".into();
        assert!(matches!(step(&shown(), &moved, true), Step::Announce(t) if t.contains("release")));
    }

    #[test]
    fn the_core_hears_of_every_version_once() {
        let (mut told, mut rv) = (HashMap::new(), shown());
        assert_eq!(news(&mut told, "o/r#7", &rv).unwrap().head, Ok(rv.head_sha.clone()));
        assert_eq!(news(&mut told, "o/r#7", &rv), None);
        rv.head_sha = "c".repeat(40);
        assert_eq!(news(&mut told, "o/r#7", &rv).unwrap().head, Ok(rv.head_sha.clone()));
        rv.state = "CLOSED".into();
        assert!(news(&mut told, "o/r#7", &rv).unwrap().head.is_err(), "it cannot be approved");
    }

    #[test]
    fn a_new_title_or_description_shows_in_place() {
        let mut now = shown();
        (now.title, now.body) = ("New".into(), "New text".into());
        for open in [true, false] {
            let Step::Show(next) = step(&shown(), &now, open) else { panic!("the same head is updated in place") };
            assert_eq!((next.title.as_str(), next.body.as_str(), next.head_sha), ("New", "New text", shown().head_sha));
        }
        assert_eq!(step(&shown(), &shown(), true), Step::Keep);
    }

    #[test]
    fn a_pr_merged_or_closed_while_open_shows_it_and_cannot_be_approved() {
        for state in ["MERGED", "CLOSED"] {
            let mut now = shown();
            now.state = state.into();
            let Step::Show(next) = step(&shown(), &now, true) else { panic!("{state} must show") };
            assert!(next.not_approvable().is_some(), "{state}");
            assert!(crate::review::chips(&next).iter().any(|(t, tone)| *t == state.to_lowercase() && *tone == crate::review::Tone::Warn));
        }
    }

    #[test]
    fn the_open_review_is_checked_more_often_than_the_listed_ones() {
        assert!(due(None, false), "asked to check now");
        assert!(!due(Some(Duration::from_secs(14)), true) && due(Some(OPEN_EVERY), true));
        assert!(!due(Some(Duration::from_secs(59)), false) && due(Some(LISTED_EVERY), false));
        // an hour of reading one PR stays far below the host's limit of 5000 requests
        assert!(3600 / OPEN_EVERY.as_secs() <= 240);
    }
}
