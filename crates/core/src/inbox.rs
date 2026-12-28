//! The inbox: everything that waits for the user, and the one code path that answers it
//! (`mu respond`, and the buttons of mu-app).
//!
//! `build` turns `mu status` data into items, `respond` answers them, `render` prints them and `cli` is the
//! `mu inbox` / `mu respond` command line. This file holds the types they share.
mod build;
mod cli;
mod render;
mod respond;
#[cfg(test)]
mod testkit;

pub(crate) use build::pr_item_in;
pub use build::{build, drop_dismissed, parse_options, question_item};
pub use cli::{answer, resolve_cli, show};
pub use render::render_text;
pub use respond::{feedback_reviewed, find, respond, rework, rework_ref, triage};

use crate::ask::files::AskFile;
use crate::ledger::{Observed, Request};
use crate::status::Ctx;
use crate::task_system::{NewTask, Task, TaskDb, Write};
use crate::tasks::{MuTask, OtherTask};
use serde_json::{json, Map, Value};

/// How answers reach the task system and MUTHUR's own files. The real one passes them on; tests inject a fake.
pub trait Runner {
    fn persistent(&self) -> bool {
        false
    }
    fn show(&self, db: &TaskDb, id: &str) -> Result<Option<Task>, String> {
        db.show(id)
    }
    fn write(&self, db: &TaskDb, id: &str, w: &Write) -> Result<(), String> {
        db.write(id, w)
    }
    fn create(&self, db: &TaskDb, t: &NewTask) -> Result<String, String> {
        db.create(t)
    }
    /// `create`'s refusal, before anything is written.
    fn may_create(&self, _: &TaskDb, _: &NewTask) -> Result<(), String> {
        Ok(())
    }
    /// Append a request to the ledger (state/actions.json). Tests override this so they never touch the real state dir.
    fn record(&self, ctx: &Ctx, kind: &str, reference: &str, project: &str, task: Option<&str>, response: &str, sha: Option<&str>) -> Result<Request, String> {
        crate::ledger::record(&ctx.home, kind, reference, project, task, response, sha)
    }
}

pub struct Real;

impl Runner for Real {
    fn may_create(&self, db: &TaskDb, t: &NewTask) -> Result<(), String> {
        db.may_create(t)
    }
    fn persistent(&self) -> bool {
        true
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, serde::Serialize, serde::Deserialize)]
pub enum Kind {
    Question,
    Approval,
    PrReview,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Question => "question",
            Kind::Approval => "approval",
            Kind::PrReview => "pr-review",
        }
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Item {
    /// Questions: their request ID; PRs: their task's ID (or `<owner/repo>#<n>` when no task).
    pub reference: String,
    pub kind: Kind,
    pub project: String,
    pub title: String,
    pub context: String,
    /// (key, label)
    pub options: Vec<(String, String)>,
    pub recommended: Option<String>,
    /// `<owner/repo>#<n>`, PR items only.
    pub pr: Option<String>,
    /// The task it is about; None for a PR without one.
    pub task: Option<String>,
    pub head_sha: String,
    pub url: String,
    /// The task this item belongs to: (hidden key, plain-English title); the PR itself when it has none.
    pub group: Option<(String, String)>,
    /// PR items only: the approval this review replaces, as (action ID, head it approved), when the code host refused or a new
    /// head voided it (#91). The app shows these as "Re-approve merge at <new head>".
    pub replaces: Option<(String, String)>,
    /// Questions only: the files and web pages it is about.
    pub files: Vec<AskFile>,
}

/// One task heading in the inbox, the items under it, and what the user already answered there that is still being followed up.
pub struct Group<'a> {
    pub project: String,
    /// The task's title; "Other" without one.
    pub title: String,
    pub items: Vec<&'a Item>,
}

/// Inbox items grouped under the task they serve, in first-seen order; "Other" (no task) comes last.
pub fn groups(items: &[Item]) -> Vec<Group<'_>> {
    let mut out: Vec<(Option<(String, String)>, Group)> = vec![];
    let mut slot = |project: &str, group: &Option<(String, String)>| -> usize {
        let key = group.as_ref().map(|(k, _)| (project.to_string(), k.clone()));
        if let Some(i) = out.iter().position(|(k, _)| *k == key) {
            return i;
        }
        let title = group.as_ref().map_or("Other".to_string(), |(_, t)| t.clone());
        let project = if key.is_some() { project.to_string() } else { String::new() };
        out.push((key, Group { project, title, items: vec![] }));
        out.len() - 1
    };
    let placed: Vec<_> = items.iter().map(|it| (slot(&it.project, &it.group), it)).collect();
    for (i, it) in placed {
        out[i].1.items.push(it);
    }
    let (mut named, other): (Vec<_>, Vec<_>) = out.into_iter().partition(|(k, _)| k.is_some());
    named.extend(other);
    named.into_iter().map(|(_, g)| g).collect()
}

impl Item {
    pub fn to_json(&self) -> Value {
        let opts: Vec<Value> = self.options.iter().map(|(k, l)| json!({"key": k, "label": l})).collect();
        let mut m = Map::new();
        m.insert("phase".into(), json!("Awaiting user"));
        m.insert("ref".into(), json!(self.reference));
        m.insert("kind".into(), json!(self.kind.name()));
        m.insert("project".into(), json!(self.project));
        m.insert("title".into(), json!(self.title));
        m.insert("context".into(), json!(self.context));
        m.insert("task".into(), json!(self.task));
        m.insert("task_title".into(), json!(self.group.as_ref().map(|(_, t)| t)));
        if self.kind == Kind::PrReview {
            m.insert("pr".into(), json!(self.pr));
            m.insert("head_sha".into(), json!(self.head_sha));
            m.insert("url".into(), json!(self.url));
        } else {
            m.insert("options".into(), json!(opts));
            m.insert("recommended".into(), json!(self.recommended));
            if !self.files.is_empty() {
                m.insert("files".into(), self.files.iter().map(AskFile::to_json).collect());
            }
        }
        Value::Object(m)
    }
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Inbox {
    pub actions: Vec<Request>,
    pub order: Vec<(String, String)>,
    pub items: Vec<Item>,
    pub warnings: Vec<String>,
    /// The projects whose tasks could not be read, each with the reason. What waits there is unknown: while there is one,
    /// no list here is complete and an empty one does not mean "nothing".
    pub unread: Vec<(String, String)>,
    /// The projects whose tasks are being read for the first time: what waits there is not known yet.
    pub reading: Vec<String>,
    /// Projects whose task system does not answer now: (project, the time their shown tasks are of).
    pub old: Vec<(String, String)>,
    /// What a project says about its task systems, calmly (`TaskDb::notes`). Nothing to act on.
    pub notes: Vec<(String, crate::task_system::Note)>,
    /// Tasks closed recently and not yet dismissed (see `done`): MUTHUR's tasks only.
    pub done: Vec<crate::done::DoneItem>,
    /// Open MUTHUR tasks, most pressing first (see `tasks`).
    pub tasks: Vec<MuTask>,
    /// The Backlog, by project: the user can Adopt or Drop each.
    pub other: Vec<(String, Vec<OtherTask>)>,
    /// The closed tasks this refresh saw: `sync_actions` ends their requests.
    pub observed: Observed,
}

impl Inbox {
    /// Compare the files of the open questions with what was asked about.
    pub fn check_files(&mut self, home: &std::path::Path) {
        for f in self.items.iter_mut().flat_map(|it| &mut it.files) {
            f.state = f.check(home);
        }
    }
}

impl Inbox {
    /// One sentence for the user when some project could not be read, or was not read yet, else None.
    pub fn unknown(&self) -> Option<String> {
        let names: Vec<&str> = self.unread.iter().map(|(p, _)| p.as_str()).collect();
        let failed = (!names.is_empty()).then(|| format!("Could not read the tasks of {}. What waits there is unknown.", names.join(", ")));
        let reading = (!self.reading.is_empty()).then(|| format!("Still reading the tasks of {}.", self.reading.join(", ")));
        let old = self.old.iter().map(|(p, at)| format!("The tasks of {p} are as of {at}: its task system does not answer now."));
        failed.into_iter().chain(reading).chain(old).reduce(|a, b| format!("{a} {b}"))
    }
}

pub enum Card<'a> {
    Awaiting(&'a Item),
    Submitted(&'a Request),
}
impl Inbox {
    pub fn cards(&self) -> Vec<Card<'_>> {
        let mut cards: Vec<_> = self.items.iter().map(Card::Awaiting).chain(self.actions.iter().map(Card::Submitted)).collect();
        cards.sort_by_key(|card| {
            let (project, reference) = match card {
                Card::Awaiting(it) => (&it.project, it.pr.as_deref().unwrap_or(&it.reference)),
                Card::Submitted(r) => (&r.project, r.row()),
            };
            self.order.iter().position(|(p, r)| p == project && r == reference).unwrap_or(usize::MAX)
        });
        cards
    }
}
impl Inbox {
    /// Correlate durable instructions with existing rows. If an upstream row
    /// disappears before resolution, clients retain the standalone action.
    pub fn task_actions<'a>(&'a self, task: &MuTask) -> impl Iterator<Item = &'a Request> {
        let project = task.project.clone();
        let id = task.id.clone();
        self.actions.iter().filter(move |r| matches!(r.kind.as_str(), "start" | "remove" | "rework" | "adopt" | "drop") && r.project == project && r.reference == id)
    }
    pub fn other_actions<'a>(&'a self, task: &OtherTask) -> impl Iterator<Item = &'a Request> {
        let project = task.project.clone();
        let id = task.id.clone();
        self.actions.iter().filter(move |r| matches!(r.kind.as_str(), "adopt" | "drop") && r.project == project && r.reference == id)
    }
    pub fn done_actions<'a>(&'a self, task: &crate::done::DoneItem) -> impl Iterator<Item = &'a Request> {
        let project = task.project.clone();
        let id = task.id.clone();
        let closed_at = task.closed_at.clone();
        self.actions.iter().filter(move |r| r.kind == "rework" && r.project == project && r.reference == id && r.subject["closed_at"] == closed_at)
    }
    pub fn counts(&self) -> [usize; 3] {
        let n = |k: Kind| self.items.iter().filter(|i| i.kind == k).count();
        [n(Kind::Question), n(Kind::Approval), n(Kind::PrReview)]
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Action {
    /// `choice` is an option key, `text` free text (both may be given).
    Answer {
        choice: Option<String>,
        text: Option<String>,
    },
    Approve {
        sha: Option<String>,
    },
    Reject(Option<String>),
    /// The user's own words. They answer a question; on an approval they are an answer that approves nothing.
    Comment(String),
}

/// The user's call on a task from the Backlog.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Triage {
    /// MUTHUR takes it over at once.
    Adopt,
    /// Not wanted: closed at once, with the optional reason.
    Drop(Option<String>),
}

#[cfg(test)]
mod tests {
    use super::build::pr_item_in;
    use super::testkit::*;
    use super::*;

    #[test]
    fn action_placement_uses_only_matching_subject_rows() {
        let row = OtherTask { id: "p-1".into(), project: "p".into(), title: "Task".into(), status: "open".into(), public: None };
        let request = Request { id: "r1".into(), reference: row.id.clone(), project: row.project.clone(), kind: "adopt".into(), ..Request::default() };
        let mut other = row.clone();
        other.project = "different".into();
        let ib = Inbox { actions: vec![request.clone()], other: vec![("p".into(), vec![row.clone(), other.clone()])], ..Inbox::default() };
        assert_eq!(ib.other_actions(&row).count(), 1);
        assert_eq!(ib.other_actions(&other).count(), 0);
    }

    #[test]
    fn items_are_grouped_under_their_task() {
        let d = |id: &str, task: Option<&str>, title: Option<&str>| question_item(&Request { task: task.map(String::from), ..q_request(id, json!({"title": "Q?", "task_title": title})) });
        let items = vec![
            d("r1", None, None),
            d("r2", Some("web-2"), Some("Sample Board page refresh")),
            pr_item_in("web", Some("web-3"), Some("KPI page"), "o/r#7", "PR title", "u", SHA, ""),
            d("r3", Some("web-2"), Some("Sample Board page refresh")),
            pr_item_in("o/muthur", None, None, "o/muthur#16", "App", "u", SHA, ""),
        ];
        let g = groups(&items);
        let heads: Vec<(&str, usize)> = g.iter().map(|g| (g.title.as_str(), g.items.len())).collect();
        assert_eq!(heads, [("Sample Board page refresh", 2), ("KPI page", 1), ("App", 1), ("Other", 1)]);
        let ib = Inbox { items, ..Inbox::default() };
        let t = render_text(&ib);
        assert!(t.contains("== Sample Board page refresh (web) ==") && t.contains("== Other ==") && t.find("== Other ==") > t.find("== App (o/muthur) =="), "{t}");
        assert_eq!(ib.items[1].to_json()["task_title"], "Sample Board page refresh");
    }
}
