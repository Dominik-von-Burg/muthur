//! What the window asks of the core (`service::Service::instruct`): one typed request, one JSON result.
//! These requests are the user's own, so they are not part of `cmd`: no program can send one over the local connection.
//! No shell, command strings or arbitrary programs in a request, and a secret of a provider only in `SetSecret`, never in an answer. One answer names a program:
//! that of `StartMu`, the MUTHUR session for the app's terminal. One request reaches a worker without a turn of MUTHUR:
//! `AllowOnce`.
use crate::credentials::{self, Secret};
use crate::task_system::Task;
use crate::{
    action, agents, channel, coordinator, done, inbox, provider, queue, rec, snapshot, status, task,
    tasks::{MuTask, OtherTask},
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;

/// As JSON only for the test host.
#[derive(Serialize, Deserialize)]
pub enum Instruction {
    Notified(Vec<String>),
    ApproveReviewed(Target, String),
    FeedbackReviewed(Target, String, inbox::Action),
    Respond(Target, inbox::Action),
    Dismiss(Vec<Target>),
    Rework(Target, String),
    Triage(Target, inbox::Triage),
    /// The queue: (project, task id).
    Hold(String, String),
    MakeReady(String, String),
    /// (project, task id, the Ready task it goes before; None: last).
    Move(String, String, Option<String>),
    /// Pause (true) or resume every start that would happen by itself.
    PauseQueue(bool),
    Start(Target),
    Remove(Target),
    StartDue(Target),
    SkipDue(Target),
    /// Take a reported approval off the list: (action id, the revision the user saw).
    Clear(String, u64),
    /// Read one task in full: (project, task id). Answers `TaskDetail`.
    TaskDetail(String, String),
    /// The app saw that this pull request (`<owner/repo>#<n>`) was merged (true) or closed: a request for it that the user
    /// has not answered is withdrawn. Answers whether there was one.
    PullRequestOver(String, bool),
    /// The app read this pull request (`<owner/repo>#<n>`): what a request channel shows of it.
    PullRequestSeen(String, channel::Seen),
    /// Every request to the user that is over, newest first. Answers `Vec<Request>`.
    History,
    /// Let one call of a worker through, once: (request id, the digest the user saw). Only this allows it: no command of
    /// `mu` does. Answers `Allowed`.
    AllowOnce(String, String),
    /// The user's no to such a call: (request id). A worker at a prompt is told; an unused "Allow once" ends. Answers `Allowed`.
    Deny(String),
    /// Start the MUTHUR session in the window of process `host`; `renew`: the session it hosts, whose context is full.
    /// Answers `coordinator::Launch`. Refused while another MUTHUR runs, or may run.
    StartMu {
        host: u32,
        renew: Option<String>,
    },
    /// Has the user confirmed what the last `coordinator::Launch` asked for (`confirm`)? Answers `bool`.
    MuConfirmed,
    /// The session runs in this window's terminal: (session id, process id). Err: end it again.
    MuRuns(String, u32),
    /// The session's terminal ended or its window closes. Err: its end could not be confirmed.
    CloseMu(String),
    /// The app wants to close, or MUTHUR finished a shutdown (`mu shutdown done`): no worker starts from now on. Answers the
    /// workers that run, `Vec<agents::closing::Running>`. `StopWorkers` or `KeepOpen` follows.
    Closing,
    /// Stop every worker, at most for a set time. Answers `agents::closing::Stopped`, which names those that did not end.
    StopWorkers,
    /// The user keeps the app open after `Closing`.
    KeepOpen,
    /// Every provider with its settings, for all projects or as they are for one. Answers `Vec<provider::View>`.
    Providers(Option<String>),
    /// Switch a provider (its id) on or off. Answers as `Providers(None)`. Err names what needs it.
    SwitchProvider(String, bool),
    /// Store a setting of a provider, or go back to what counts without it. Answers as `Providers(project)`.
    SetForProvider {
        provider: String,
        setting: String,
        value: Option<String>,
        project: Option<String>,
    },
    /// Use this agent provider for MUTHUR and every worker. Answers `agents::Change`: what the user must confirm first, or that it is
    /// done. Err names the workers that still work.
    UseAgentProvider {
        provider: String,
        confirmed: bool,
    },
    /// Keep a secret of a provider in the operating system's credential store, or remove it (None). Only the user can: no
    /// command of `mu` does. Answers as `Providers(None)`. Err: it was not saved, and why.
    SetSecret {
        provider: String,
        setting: String,
        value: Option<Secret>,
    },
}

/// What a request means for closing the app.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    /// Nothing is lost when it is cut off.
    Reads,
    /// Finished before the app closes, and not begun any more once it does.
    Changes,
    /// Finished as well, and still taken while the app closes: how the MUTHUR session began and ended.
    Ends,
}

impl Instruction {
    pub fn effect(&self) -> Effect {
        use Instruction::*;
        match self {
            TaskDetail(..) | History | PullRequestSeen(..) | Providers(_) | MuConfirmed => Effect::Reads,
            MuRuns(..) | CloseMu(..) => Effect::Ends,
            _ => Effect::Changes,
        }
    }
}

/// One task as the app's full view shows it, read when asked and never cached.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TaskDetail {
    pub id: String,
    pub title: String,
    pub status: String,
    pub priority: Option<i64>,
    pub issue_type: String,
    pub description: String,
    pub acceptance: String,
    pub design: String,
    pub notes: String,
    pub comments: Vec<Comment>,
    /// Why the comments are missing, when only they could not be read.
    pub comments_error: Option<String>,
}

pub use crate::task_system::Comment;

/// Identity and semantic revision of the subject reviewed in the frontend.
/// No caller-supplied title, options, status, parent, workspace or authority.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Target {
    pub project: String,
    pub reference: String,
    pub revision: String,
}

impl Target {
    fn new(project: &str, reference: &str, semantic: Value) -> Self {
        let revision = format!("{:x}", Sha256::digest(semantic.to_string().as_bytes()));
        Self { project: project.into(), reference: reference.into(), revision }
    }

    pub fn item(it: &inbox::Item) -> Self {
        Self::new(&it.project, it.pr.as_deref().unwrap_or(&it.reference), json!([it.to_json(), it.group]))
    }

    pub fn done(it: &done::DoneItem) -> Self {
        Self::new(&it.project, &it.id, it.to_json())
    }

    pub fn other(it: &OtherTask) -> Self {
        Self::new(&it.project, &it.id, it.to_json())
    }

    pub fn task(it: &MuTask) -> Self {
        Self::new(&it.project, &it.id, json!([it.title, it.state, it.waits.as_ref().filter(|w| w.is_users()), it.pr]))
    }

    pub fn due(it: &rec::DueItem) -> Self {
        Self::new(&it.project, &format!("{}@{}", it.duty_id, it.due), json!([it.title, it.due, it.missed, it.issue_id, it.running]))
    }
}

fn select<'a, T: 'a>(items: impl IntoIterator<Item = &'a T>, wanted: &Target, key: impl Fn(&T) -> Target) -> Result<&'a T, String> {
    let mut hits = items.into_iter().filter(|it| key(it) == *wanted);
    match (hits.next(), hits.next()) {
        (Some(it), None) => Ok(it),
        _ => {
            crate::observe::look_at(&wanted.project);
            Err(crate::refuse("This was changed or is no longer open, so nothing was recorded. The current version shows in a moment: read it, then respond again."))
        }
    }
}

/// The current subjects of these projects, never the view that the window shows.
/// The mutation handlers retain their own precondition and approval checks.
fn fresh_view(ctx: &status::Ctx, projects: &[&str]) -> Result<snapshot::Snapshot, String> {
    let mut view = snapshot::Snapshot::of_projects(ctx, projects)?;
    identity_only(&mut view.inbox);
    Ok(view)
}

/// Presentation of PRs is owned by the app. Keep task context and reference, not cached provider data.
pub(crate) fn identity_only(inbox: &mut inbox::Inbox) {
    for it in &mut inbox.items {
        if let Some(spec) = &it.pr {
            it.title = it.group.as_ref().filter(|_| it.task.is_some()).map(|g| g.1.clone()).unwrap_or_else(|| spec.clone());
            if it.task.is_none() {
                it.group = Some((spec.clone(), spec.clone()));
            }
            it.context.clear();
            it.head_sha.clear();
            it.url = crate::pr::split_spec(spec).map(|(r, n)| crate::pr::url(&r, &n)).unwrap_or_default();
        }
    }
}

/// What became of an "Allow once".
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Allowed {
    pub expires_at: String,
    /// The worker was told to run the command again.
    pub told: bool,
    /// Why it could not be told, when that failed.
    pub error: Option<String>,
}

/// A call of a worker that needs the user's permission.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Permission {
    /// What the user calls the worker's agent CLI.
    pub cli: String,
    pub permit: crate::permit::Permit,
}

/// The permission requests of workers that still run or are parked. `workers`: what each does now.
pub(crate) fn permissions(home: &std::path::Path, agents: &agents::Agents, workers: &HashMap<(String, String), String>) -> Vec<Permission> {
    crate::permit::settle(home, |project, task| workers.get(&(project.into(), task.into())).is_some_and(|w| ["busy", "idle", "parked"].contains(&w.as_str())));
    let reg = crate::sessions::load(home).unwrap_or_default();
    crate::permit::open(home)
        .into_iter()
        .filter_map(|p| {
            let s = reg.iter().find(|s| s.session_id == p.session_id && s.role == "worker" && !s.ended())?;
            Some(Permission { cli: agents.of(s).map_or("The agent CLI", |a| a.name()).to_string(), permit: p })
        })
        .collect()
}

fn encode(value: impl Serialize) -> Result<Value, String> {
    serde_json::to_value(value).map_err(|e| e.to_string())
}

pub fn carry_out(request: Instruction) -> Result<Value, String> {
    use Instruction::*;
    // MUTHUR's own session needs no projects: it must start when projects.yaml is damaged, to repair it
    let home = status::find_home();
    match &request {
        StartMu { host, renew } => return encode(coordinator::start(&home, *host, renew.as_deref())?),
        MuConfirmed => return encode(coordinator::confirmed(&home)?),
        MuRuns(id, pid) => return encode(coordinator::runs(&home, id, *pid)?),
        CloseMu(id) => return encode(coordinator::close(&home, id)?),
        Closing | StopWorkers | KeepOpen => {
            // the app must close when projects.yaml is damaged too: the sessions say which CLIs are in use
            let agents = agents::Agents::in_use(&home, &crate::config::load(&home).unwrap_or(Value::Null));
            return match request {
                Closing => encode(agents::closing::begin(&agents, &home)?),
                StopWorkers => encode(agents::closing::stop_all(&agents, &home)?),
                _ => {
                    agents::closing::stay(&agents, &home)?;
                    crate::starts::kick(&home, false);
                    Ok(Value::Null)
                }
            };
        }
        Providers(project) => return encode(provider::views(&home, project.as_deref())?),
        SwitchProvider(id, on) => {
            provider::switch(&home, id, *on, false)?;
            return encode(provider::views(&home, None)?);
        }
        SetForProvider { provider: id, setting, value, project } => {
            provider::put(&home, id, setting, value.as_deref(), project.as_deref(), false)?;
            return encode(provider::views(&home, project.as_deref())?);
        }
        SetSecret { provider, setting, value } => {
            credentials::put(&home, provider, setting, value.as_ref())?;
            return encode(provider::views(&home, None)?);
        }
        _ => {}
    }
    let ctx = status::Ctx { by: crate::ledger::By::App, ..status::load()? };
    match request {
        Notified(ids) => encode(crate::ledger::mark_mu_notified(&ctx.home, &ids, "terminal")?),
        ApproveReviewed(target, head) => {
            let asked = asked_about(&ctx.home, &target.reference);
            let view = fresh_view(&ctx, &[&target.project])?;
            let item = select(&view.inbox.items, &target, Target::item)?;
            crate::exec::approve_reviewed(&ctx, item, &head, asked.as_deref())
        }
        FeedbackReviewed(target, head, response) => {
            let asked = asked_about(&ctx.home, &target.reference);
            let view = fresh_view(&ctx, &[&target.project])?;
            let item = select(&view.inbox.items, &target, Target::item)?;
            inbox::feedback_reviewed(&ctx, item, &head, &response, asked.as_deref())
        }
        Respond(target, response) => {
            let view = fresh_view(&ctx, &[&target.project])?;
            let item = select(&view.inbox.items, &target, Target::item)?;
            let items = std::slice::from_ref(item);
            if item.kind == inbox::Kind::PrReview {
                return Err(crate::refuse("Open the PR and submit a response against its reviewed revision."));
            }
            let a = inbox::resolve_cli(items, &item.reference, response);
            inbox::respond(&inbox::Real, &ctx, items, &item.reference, &a)
        }
        Dismiss(targets) => {
            let view = fresh_view(&ctx, &targets.iter().map(|t| t.project.as_str()).collect::<Vec<_>>())?;
            let items = targets.iter().map(|target| select(&view.inbox.done, target, Target::done).cloned()).collect::<Result<Vec<_>, _>>()?;
            done::dismiss(&ctx.home, ctx.by, &items, None)
        }
        Rework(target, text) => {
            let view = fresh_view(&ctx, &[&target.project])?;
            let item = select(&view.inbox.done, &target, Target::done)?;
            inbox::rework(&inbox::Real, &ctx, item, &text)
        }
        Triage(target, choice) => {
            let view = fresh_view(&ctx, &[&target.project])?;
            let item = select(view.inbox.other.iter().flat_map(|(_, list)| list), &target, Target::other)?;
            let key = format!("{}/{}", item.project, item.id);
            inbox::triage(&inbox::Real, &ctx, &view.inbox.other, &key, &choice)
        }
        Hold(project, id) => queue::hold(&ctx, &project, &id),
        MakeReady(project, id) => queue::make_ready(&ctx, &project, &id),
        Move(project, id, before) => queue::move_to(&ctx.home, &project, &id, before.as_deref()),
        PauseQueue(on) => queue::pause(&ctx.home, on),
        Start(target) => {
            let view = fresh_view(&ctx, &[&target.project])?;
            let item = select(&view.inbox.tasks, &target, Target::task)?;
            task::start_worker(&ctx, &item.project, &item.id, None)
        }
        Remove(target) => {
            let view = fresh_view(&ctx, &[&target.project])?;
            let item = select(&view.inbox.tasks, &target, Target::task)?;
            task::task_remove(&ctx, &item.project, &item.id)
        }
        StartDue(target) => apply_due_target(&ctx, &target, true),
        SkipDue(target) => apply_due_target(&ctx, &target, false),
        Clear(id, revision) => encode(action::clear(&ctx.home, &id, revision)?),
        PullRequestSeen(spec, seen) => encode(channel::pull_request(&ctx.home, &spec, Some(seen))?),
        PullRequestOver(spec, merged) => encode(action::pull_request_over(&ctx.home, &spec, merged)?),
        History => encode(crate::ledger::ended(&ctx.home, usize::MAX)?),
        TaskDetail(project, id) => encode(task_detail(&ctx, &project, &id)?),
        UseAgentProvider { provider, confirmed } => encode(agents::change_provider(&ctx, &provider, confirmed)?),
        AllowOnce(id, digest) => encode(allow_once(&ctx, &id, &digest)?),
        Deny(id) => encode(deny(&ctx, &id)?),
        StartMu { .. } | MuConfirmed | MuRuns(..) | CloseMu(..) | Closing | StopWorkers | KeepOpen | Providers(_) | SwitchProvider(..) | SetForProvider { .. } | SetSecret { .. } => {
            unreachable!("answered above")
        }
    }
}

/// The request about pull request `spec` that waits now, before anything slow is read: only that one can be answered.
fn asked_about(home: &std::path::Path, spec: &str) -> Option<String> {
    crate::ledger::merge_asked(&crate::ledger::peek(home), spec)
}

/// The user's yes, for one time, to the call of a worker they saw.
pub(crate) fn allow_once(ctx: &status::Ctx, id: &str, digest: &str) -> Result<Allowed, String> {
    let p = crate::permit::allow(&ctx.home, ctx.by, id, digest)?;
    crate::hook::log(&ctx.home, &format!("the user allowed a call once ({}, {})", p.id, ctx.by.key()));
    // the allowance stands whatever becomes of telling the worker
    let told = agents::tell_allowed(&agents::Agents::in_use(&ctx.home, &ctx.cfg), ctx, &p);
    if let Err(e) = &told {
        crate::permit::set_told(&ctx.home, &p.id, Some(e.trim_start_matches('\u{2}'))).ok();
    }
    Ok(Allowed { expires_at: p.expires_at, told: told == Ok(true), error: told.err().map(|e| e.trim_start_matches('\u{2}').to_string()) })
}

/// The user's no.
pub(crate) fn deny(ctx: &status::Ctx, id: &str) -> Result<Allowed, String> {
    let p = crate::permit::deny(&ctx.home, ctx.by, id)?;
    // only a prompt waits for the answer
    let told = if p.prompt { agents::tell_allowed(&agents::Agents::in_use(&ctx.home, &ctx.cfg), ctx, &p) } else { Ok(true) };
    Ok(Allowed { expires_at: String::new(), told: told == Ok(true), error: told.err().map(|e| e.trim_start_matches('\u{2}').to_string()) })
}

fn task_detail(ctx: &status::Ctx, project: &str, id: &str) -> Result<TaskDetail, String> {
    // the id is an argument to the task system's program: never let it read as an option
    if id.is_empty() || id.starts_with('-') || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)) {
        return Err(crate::refuse("Invalid task ID"));
    }
    let db = crate::exec::tasks(ctx, project)?;
    let t = db.exactly(id)?.ok_or_else(|| crate::refuse(format!("{id} not found in {project}")))?;
    let mut out = detail_of(t);
    match db.comments(id) {
        Ok(c) => out.comments = c,
        Err(e) => out.comments_error = Some(e),
    }
    Ok(out)
}

fn detail_of(t: Task) -> TaskDetail {
    TaskDetail {
        id: t.id,
        title: t.title,
        status: t.status,
        priority: t.priority,
        issue_type: t.kind,
        description: t.description,
        acceptance: t.acceptance,
        design: t.design,
        notes: t.notes,
        ..Default::default()
    }
}

fn apply_due_target(ctx: &status::Ctx, target: &Target, start: bool) -> Result<Value, String> {
    let view = fresh_view(ctx, &[&target.project])?;
    let rows = duties(&view);
    let item = select(&rows, target, Target::due)?;
    rec::apply_due(ctx, item, start)
}

/// A project that cannot be read any more: the titles of what it held when it last could, to look at only.
pub(crate) fn preserve_titles(data: &mut Value, old: &Value, id: &str) {
    let previous = &old["projects"][id];
    if previous["stale_tasks"].is_array() {
        data["stale_tasks"] = previous["stale_tasks"].clone();
        data["stale_at"] = previous["stale_at"].clone();
        return;
    }
    let rows: Vec<_> = ["mu_tasks", "other_open", "due"]
        .iter()
        .flat_map(|k| previous[*k].as_array().into_iter().flatten())
        .filter_map(|t| t["title"].as_str().map(|title| Value::String(format!("{} · {title}", t["id"].as_str().or(t["duty_id"].as_str()).unwrap_or(id)))))
        .collect();
    if !rows.is_empty() {
        data["stale_tasks"] = Value::Array(rows);
        data["stale_at"] = old["generated_at"].clone();
    }
}

/// Reuse the same reading of the tasks as the task rows. No second project scan.
pub fn duties(view: &snapshot::Snapshot) -> Vec<rec::DueItem> {
    view.data["projects"].as_object().into_iter().flatten().flat_map(|(_, p)| p["due"].as_array().into_iter().flatten()).filter_map(|v| serde_json::from_value(v.clone()).ok()).collect()
}

/// A recurring duty in the app's Scheduled list.
#[derive(Clone, Debug, PartialEq)]
pub struct Scheduled {
    pub project: String,
    pub duty_id: String,
    pub title: String,
    pub schedule: String,
    /// ISO datetime of the next occurrence that is not due yet, or why the schedule cannot be read.
    pub next: Result<String, String>,
}

/// Every duty with a next occurrence, soonest first, then those whose schedule cannot be read.
pub fn scheduled(view: &snapshot::Snapshot) -> Vec<Scheduled> {
    let mut out = vec![];
    for (project, p) in view.data["projects"].as_object().into_iter().flatten() {
        for d in p["duties"].as_array().into_iter().flatten() {
            let text = |k: &str| d[k].as_str().unwrap_or("").to_string();
            let next = match (d["next"].as_str(), d["error"].as_str()) {
                (_, Some(e)) => Err(e.to_string()),
                (Some(n), None) => Ok(n.to_string()),
                (None, None) => continue,
            };
            out.push(Scheduled { project: project.clone(), duty_id: text("id"), title: text("title"), schedule: text("schedule"), next });
        }
    }
    // by the moment, not the text: each duty may have a time zone of its own
    out.sort_by_key(|d| match &d.next {
        Ok(n) => (false, n.parse::<jiff::Timestamp>().ok()),
        Err(_) => (true, None),
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn selectors_bind_semantic_revision_and_project() {
        let row = OtherTask { id: "x-1".into(), project: "p".into(), title: "Test".into(), status: "open".into(), public: None };
        let target = Target::other(&row);
        let rows = vec![row.clone()];
        assert_eq!(select(&rows, &target, Target::other).unwrap(), &row);
        let mut changed = row.clone();
        changed.status = "blocked".into();
        assert!(select(&[changed], &target, Target::other).is_err());
        let mut wrong = target.clone();
        wrong.project = "other".into();
        assert!(select(&rows, &wrong, Target::other).is_err());
        assert!(select(&[row.clone(), row.clone()], &target, Target::other).is_err());
        let forged = json!({"project":"p","reference":"x-1","revision":target.revision,"title":"forged"});
        assert!(serde_json::from_value::<Target>(forged).is_err());
    }

    #[test]
    fn scheduled_duties_come_soonest_first_and_a_broken_one_last() {
        let view = snapshot::Snapshot {
            data: json!({"projects": {
            "a": {"duties": [{"id": "a-1", "title": "Broken", "error": "bad day"}, {"id": "a-2", "title": "Chicago", "schedule": "daily 08:00", "next": "2026-12-23T08:00:00-06:00"}, {"id": "a-3", "next": null}]},
            "b": {"duties": [{"id": "b-1", "title": "Zurich", "next": "2026-12-23T09:00:00+01:00"}]},
            "c": {"error": "offline"}}}),
            inbox: Default::default(),
        };
        let l = scheduled(&view);
        assert_eq!(l.iter().map(|d| d.duty_id.as_str()).collect::<Vec<_>>(), ["b-1", "a-2", "a-1"]);
        assert_eq!((l[1].project.as_str(), l[1].schedule.as_str()), ("a", "daily 08:00"));
        assert_eq!(l[2].next, Err("bad day".into()));
    }

    #[test]
    fn outage_preserves_titles_but_never_reintroduces_live_actions() {
        let old = json!({"generated_at":"first", "projects":{"p":{
            "mu_tasks":[{"id":"p-1","title":"Mine"}], "other_open":[{"id":"p-2","title":"Other"}],
            "review_ready":[{"pr":"a/b#1"}]}}});
        let mut failed = json!({"error":"offline"});
        preserve_titles(&mut failed, &old, "p");
        assert_eq!(failed["stale_tasks"], json!(["p-1 · Mine", "p-2 · Other"]));
        assert!(failed["review_ready"].is_null() && failed["mu_tasks"].is_null());
        let mut again = json!({"error":"offline"});
        preserve_titles(&mut again, &json!({"generated_at":"later","projects":{"p":failed}}), "p");
        assert_eq!(again["stale_at"], "first");
    }
}
