//! One call of `mu`, from the request to the answer. What belongs to the caller (its folder, its input) comes with the call,
//! and what goes back (texts, exit code) is its answer, so that several calls can run in one process at the same time.
use crate::cmd::help;
use crate::cmd::ipc::Answer;
use crate::cmd::Request;
use crate::{action, agents, ask, attach, checkin, config, deliverable, guide, hook, inbox, issue, learn, ledger, process, project, provider, rec, sessions, status, task, usage};
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::path::PathBuf;

/// The process that waits for the answer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Presence {
    There,
    /// It ended or was ended: nobody hears the answer.
    Gone,
    /// MUTHUR closes. A hook that waits for the user connects again to the next one.
    Closing,
}

pub struct Caller {
    /// Its own name for itself: a hook that connects again has the same one (`ipc::Message::caller`). Empty: none.
    pub id: String,
    /// Its process, as the operating system says.
    pub pid: Option<u32>,
    /// What its environment says about the session it runs in (`ipc::Message::sessions`).
    pub sessions: BTreeMap<String, String>,
    /// The ordered PATH entries reported by the hook process on this call.
    pub hook_path: Vec<PathBuf>,
    look: Box<dyn Fn() -> Presence + Send>,
    sent_away: Cell<bool>,
}

impl Default for Caller {
    fn default() -> Caller {
        Caller::new(String::new(), None, || Presence::There)
    }
}

impl Caller {
    pub fn new(id: String, pid: Option<u32>, look: impl Fn() -> Presence + Send + 'static) -> Caller {
        Caller { id, pid, sessions: BTreeMap::new(), hook_path: Vec::new(), look: Box::new(look), sent_away: Cell::new(false) }
    }
    /// For a wait: is anybody still there to hear how it ends?
    pub(crate) fn presence(&self) -> Presence {
        let p = (self.look)();
        self.sent_away.set(p == Presence::Closing);
        p
    }
    /// Its wait ended because MUTHUR closes: it has no answer.
    pub(crate) fn sent_away(&self) -> bool {
        self.sent_away.get()
    }
}

/// Who calls, as far as a command needs it, and what it says besides its result.
#[derive(Default)]
pub struct Call {
    /// The caller's folder: relative paths start there.
    pub cwd: PathBuf,
    /// The caller's stdin, for the hooks.
    pub input: String,
    pub caller: Caller,
    code: Cell<i32>,
    err: RefCell<String>,
}

impl Call {
    pub fn new(cwd: PathBuf, input: String, caller: Caller) -> Call {
        Call { cwd, input, caller, ..Default::default() }
    }
    /// The exit code of a command that succeeded with partial errors (its result is still printed).
    pub(crate) fn exit(&self, code: i32) {
        self.code.set(code);
    }
    /// What goes to stderr although the command succeeded.
    pub(crate) fn say(&self, text: &str) {
        self.err.borrow_mut().push_str(text);
    }
}

/// A result as the caller prints it. `words`: the command, for the help that follows a mistake in typing.
pub fn answer_of(result: Result<Value, String>, words: &[&str]) -> Answer {
    match result {
        Ok(Value::String(out)) => Answer { out, ..Default::default() },
        Ok(v) => Answer { out: serde_json::to_string_pretty(&v).unwrap_or_default() + "\n", ..Default::default() },
        Err(e) => help::refusal(&e, words),
    }
}

/// Only the MUTHUR session writes down what the user said in the chat, and only it messages workers: the call must come from the process that the app registered
/// for it, or from one that this process started. When that cannot be told, it is refused. So is a caller that says it runs in
/// another session, such as a worker that MUTHUR's process started; one that says nothing is judged by its process alone. This
/// prevents mistakes, it is no protection against a program that means harm.
fn only_mu(call: &Call, what: &str) -> Result<(), String> {
    let mu = sessions::mu(&status::find_home())?;
    let says = crate::coordinator::cli(&status::find_home()).session_var().and_then(|v| call.caller.sessions.get(v)).filter(|id| !id.is_empty());
    let elsewhere = says.is_some_and(|id| mu.as_ref().is_none_or(|s| s.session_id != *id));
    match mu.and_then(|s| s.process).zip(call.caller.pid) {
        Some((mu, pid)) if !elsewhere && process::comes_from(pid, &mu) => Ok(()),
        _ => Err(crate::refuse(format!("Only the MUTHUR session {what}"))),
    }
}

fn worker_caller(home: &std::path::Path, caller: &Caller) -> Result<bool, String> {
    if caller.sessions.contains_key(crate::cmd::ipc::WORKER_MARKER) {
        return Ok(true);
    }
    let reported = crate::adapters::agents()
        .iter()
        .filter_map(|agent| {
            let id = caller.sessions.get(agent.session_var()?)?;
            (!id.is_empty()).then_some((agent.id(), id.as_str()))
        })
        .collect::<Vec<_>>();
    if reported.is_empty() {
        return Ok(false);
    }
    Ok(sessions::load(home)?.iter().any(|session| {
        session.role == "worker"
            && reported.iter().any(|(agent, id)| *agent == session.agent_id()
                && (*id == session.session_id || !session.short_id.is_empty() && id.starts_with(&session.short_id)))
    }))
}

const RECORDS: &str = "records the user's answers here. The user can click it in the app.";

/// Carry out one request.
pub fn answer(request: &Request, call: &Call) -> Answer {
    let a = answer_of(run(request, call), request.words());
    if a.code != 0 {
        return a;
    }
    Answer { err: call.err.take(), code: call.code.get(), ..a }
}

fn run(request: &Request, call: &Call) -> Result<Value, String> {
    use Request::*;
    // Lifecycle hooks are internal plumbing. Ordinary commands must never run from a worker.
    if !matches!(request, Hook(_) | StatusLine(_)) && worker_caller(&status::find_home(), &call.caller)? {
        return Err(crate::refuse("Only the MUTHUR session can run coordination commands."));
    }
    match request {
        Status(c) => status::run(c),
        Briefing(c) => checkin::briefing(c),
        Startup(c) => checkin::startup(c),
        Inbox(c) => inbox::show(c, call),
        Help(c) => guide::run(c),
        Respond(c) => only_mu(call, RECORDS).and_then(|()| inbox::answer(c)),
        Ask(c) => ask::run(c, call),
        ShutdownBegin(_) => ledger::shutdown_begin(&status::find_home()),
        ShutdownDone(_) => ledger::shutdown_done(&status::find_home()),
        ShutdownClear(_) => ledger::shutdown_clear(&status::find_home()),
        ActionList(c) => action::list(c),
        ActionShow(c) => action::show(c),
        ActionHistory(c) => action::history(c),
        ActionRequest(c) => action::request(c),
        ActionDone(c) => action::done(c),
        ActionClear(c) => only_mu(call, RECORDS).and_then(|()| action::clear_entry(c)),
        AgentStart(c) => agents::start_worker(c),
        AgentModels(_) => agents::models(),
        AgentList(c) => agents::show(c),
        AgentStop(c) => agents::stop(c, call),
        AgentTell(c) => only_mu(call, "messages workers.").and_then(|()| agents::tell_worker(c)),
        Doctor(_) => agents::check_up(call),
        TaskAdd(c) => task::add(c, call),
        TaskRemove(c) => task::remove(c),
        TaskHold(c) => task::hold(c),
        TaskReady(c) => task::ready(c),
        TaskMove(c) => task::place(c),
        TaskWait(c) => task::wait(c),
        TaskList(c) => task::list(c.fresh),
        TaskPause(_) => task::pause(true),
        TaskResume(_) => task::pause(false),
        IssueShow(c) => issue::show(c),
        IssueList(c) => issue::list(c),
        IssueUpdate(c) => issue::update(c),
        IssueComment(c) => issue::comment(c),
        IssueWait(c) => issue::wait(c),
        IssueAdd(c) => issue::add(c),
        IssueClose(c) => issue::close(c),
        IssueReopen(c) => issue::reopen(c),
        ProjectAdd(c) => project::add(c),
        ProjectImport(c) => project::import(c),
        ProjectSetupTasks(c) => project::setup_tasks(c),
        ProjectRecheck(c) => project::recheck(c),
        ProjectRemove(c) => config::project_remove(c),
        ConfigGet(c) => config::show(c),
        ConfigSet(c) => config::write("set", c.project.as_deref(), c.key.as_deref(), c.value.as_deref(), c.dry_run),
        ConfigAdd(c) => config::write("add", c.project.as_deref(), c.key.as_deref(), c.value.as_deref(), c.dry_run),
        ConfigRemove(c) => config::write("remove", c.project.as_deref(), c.key.as_deref(), c.value.as_deref(), c.dry_run),
        ConfigUnset(c) => config::write("unset", c.project.as_deref(), c.key.as_deref(), None, c.dry_run),
        ConfigRestore(c) => config::put_back(c),
        ProviderList(c) => provider::list(c),
        ProviderShow(c) => provider::show(c),
        ProviderEnable(c) => provider::turn(c.id.as_deref(), true, c.dry_run),
        ProviderDisable(c) => provider::turn(c.id.as_deref(), false, c.dry_run),
        ProviderSet(c) => provider::set(c),
        ProviderUnset(c) => provider::unset(c),
        RecurringAdd(c) => rec::run_add(c),
        RecurringList(c) => rec::run_list(c),
        RecurringDue(c) => rec::run_due(c),
        RecurringStart(c) => rec::run_start(c),
        RecurringSkip(c) => rec::run_skip(c),
        RecurringComplete(c) => rec::run_complete(c),
        Usage(c) => usage::run(c),
        DeliverableAdd(c) => deliverable::run_add(c, call),
        DeliverableList(c) => deliverable::run_list(c),
        Attach(c) => attach::run(c, call),
        LearnAdd(c) => learn::run_add(c),
        LearnList(c) => learn::run_list(c),
        LearnSet(c) => learn::run_set(c),
        Hook(c) => hook::run(c, call),
        StatusLine(_) => hook::status_line(call),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_answer_says_what_to_print_and_how_to_exit() {
        assert_eq!(answer_of(Ok(Value::String("text\n".into())), &[]), Answer { out: "text\n".into(), ..Default::default() });
        assert_eq!(answer_of(Ok(json!([])), &[]).out, "[]\n");
        assert_eq!(answer_of(Err("gh failed".into()), &[]), Answer { err: "mu: gh failed\n".into(), code: 1, ..Default::default() });
        assert_eq!(answer_of(Err(crate::refuse("head moved")), &[]), Answer { err: "mu: head moved\n".into(), code: 2, ..Default::default() });
        let typed = answer_of(Err(crate::refuse("missing <ref> - see mu respond --help")), &["respond"]);
        assert!(typed.code == 2 && typed.out.is_empty() && typed.err.contains("usage: mu respond <ref>"), "{}", typed.err);
    }
}
