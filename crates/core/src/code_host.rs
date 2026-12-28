//! The code host port: what MUTHUR needs from the service that holds pull requests. MUTHUR owns this interface;
//! the implementations are in `crates/adapters`, and this crate names none. A new host is a new crate that implements
//! `CodeHost`, plus one line where the exes list their adapters.
//!
//! The policy stays in MUTHUR: which approval allows which merge, when an approval is void, what the coordinator may run.
//! A host only translates: its names and links, and its command lines.
use crate::provider::Provider;
use crate::review::Review;
use serde_json::{json, Value};

/// Its `Provider::id` is the first word of a project's `pr:` setting, and the prefix of this host's repos (`<id>:<repo>`, see `pr`).
pub trait CodeHost: Provider + Sync {
    /// The command line program agents use for it, without `.exe`.
    fn program(&self) -> &'static str;

    // ---- names and links (a repo is the host's own name for it, without the prefix) ----

    fn valid_repo(&self, repo: &str) -> bool;
    /// The repo of a git remote URL, None when the remote is not on this host.
    fn repo_of_remote(&self, url: &str) -> Option<String>;
    /// (repo, number) of a pull request's web address, also with trailing text; None when it is not one of this host's.
    fn pr_in_url(&self, url: &str) -> Option<(String, String)>;
    fn pr_url(&self, repo: &str, number: &str) -> String;

    // ---- reviews ----

    /// Everything the user reviews: read-only, over the network, called by the app only.
    fn review(&self, repo: &str, number: &str) -> Result<Review, String>;
    /// What `review` gives without the changed files, in one request: the app asks this while a review is open, to see
    /// whether it is still the current one (`Review::freshen`). Read-only, called by the app only.
    fn glance(&self, repo: &str, number: &str) -> Result<Review, String>;
    /// The pull request as it is now, without its changes. Read-only, called by the app only.
    fn revision(&self, repo: &str, number: &str) -> Result<Revision, String>;
    /// The name the host uses for `repo` now (a renamed repo redirects). Called by `mu doctor`.
    fn current_repo(&self, repo: &str) -> Result<String, String>;

    // ---- command lines ----

    /// What a command line of `program` does; `args` are the words after the program. Anything not recognised as safe is
    /// `Other`. A merge in any other form than the one `merge_command` gives must be `Merge(None)`, never `Other`.
    fn command(&self, args: &[String]) -> HostCommand;
    /// The one command that merges exactly `order` and fails when the head moved.
    fn merge_command(&self, order: &MergeOrder) -> String;
    /// Told to an agent whose merge command is refused: the only form that is allowed, and what it needs.
    fn merge_rule(&self) -> &'static str;
    /// How the coordinator names the repo of an issue it files, and how it looks for a duplicate first: `with -R ..; ..`.
    fn issue_rule(&self) -> &'static str;
    /// Command prefixes the coordinator uses without a permission prompt (the guard still checks each call).
    fn coordinator_commands(&self) -> &'static [&'static str];
}

/// What a host's command line does, as far as MUTHUR's guard cares.
#[derive(Clone, Debug, PartialEq)]
pub enum HostCommand {
    /// Only reads.
    Read,
    /// Merges a pull request: the exact order, or None when it is not in the one allowed form.
    Merge(Option<MergeOrder>),
    /// Files or comments an issue on this repo (None: not named).
    Issue(Option<String>),
    Other,
}

/// One merge: this pull request, at this head, with this method.
#[derive(Clone, Debug, PartialEq)]
pub struct MergeOrder {
    pub repo: String,
    pub number: String,
    /// squash | merge | rebase
    pub method: String,
    /// The full head commit, lowercase.
    pub sha: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrState {
    Open,
    Merged,
    Closed,
}

impl PrState {
    pub fn as_str(self) -> &'static str {
        match self {
            PrState::Open => "OPEN",
            PrState::Merged => "MERGED",
            PrState::Closed => "CLOSED",
        }
    }
    pub fn json(state: Option<PrState>) -> Value {
        state.map_or(Value::Null, |s| json!(s.as_str()))
    }
}

/// What the user reviewed, to see whether it is still the same.
#[derive(Clone, Debug, PartialEq)]
pub struct Revision {
    pub head: String,
    pub base: String,
    pub base_sha: String,
    pub state: Option<PrState>,
    pub draft: bool,
}

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Checks {
    pub passed: usize,
    pub failed: Vec<String>,
    pub pending: Vec<String>,
}

impl Checks {
    pub fn to_json(&self) -> Value {
        json!({"passed": self.passed, "failed": self.failed, "pending": self.pending})
    }
}

/// Load what the user reviews for `spec` from its host.
pub fn review(spec: &str) -> Result<Review, String> {
    let (repo, n) = crate::pr::split_spec(spec)?;
    let (host, repo) = crate::pr::host_of(&repo)?;
    host.review(repo, &n)
}

/// `spec` as its host shows it now, without the changed files.
pub fn glance(spec: &str) -> Result<Review, String> {
    let (repo, n) = crate::pr::split_spec(spec)?;
    let (host, repo) = crate::pr::host_of(&repo)?;
    host.glance(repo, &n)
}

/// What the user is told when an approval or a change request is refused because the pull request is no longer what they were shown.
pub const OUTDATED: &str = "Nothing was recorded: this pull request changed after the view was loaded, or it is no longer open. An approval or a change request counts only for the exact head and destination you were shown. Review the current version and answer again.";

/// Just before an approval is recorded: `spec` is still open and exactly what the user reviewed.
pub fn confirm(spec: &str, head: &str, base: &str, base_sha: &str) -> Result<(), String> {
    let (repo, n) = crate::pr::split_spec(spec)?;
    let (host, repo) = crate::pr::host_of(&repo)?;
    let now = host.revision(repo, &n)?;
    if now.state != Some(PrState::Open) || now.draft || now.head != head || now.base != base || now.base_sha != base_sha {
        return Err(OUTDATED.into());
    }
    Ok(())
}
