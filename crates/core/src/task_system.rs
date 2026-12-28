//! The task system port: what MUTHUR needs from the program that holds a project's tasks. MUTHUR owns this
//! interface, and this crate names no implementation (they are in `crates/adapters/`). A new system is
//! a new crate that implements `TaskSystem`, plus one line where the exes list their adapters.
//!
//! The conventions stay in MUTHUR: which labels, metadata and note lines mean what (`status::tasks`), who may close a task,
//! what counts as delivered. A task system only stores and returns them.
use crate::provider::Provider;
use serde_json::Value;

/// What a task system can look at to say whether a project has tasks in it.
#[derive(Clone, Debug, Default)]
pub struct Here {
    /// The project's workspace folder.
    pub ws: String,
    /// Its repository, by the `pr` setting or the folder's origin: the host's id and `<owner>/<repo>`.
    pub repo: Option<(String, String)>,
}

/// A task system's answer to `find`.
#[derive(Clone, Debug, PartialEq)]
pub enum Found {
    /// The project's tasks are there, at this place: it is the `ws` of every other call.
    Yes(String),
    No,
    /// It cannot be told now, with the reason. Never taken for no.
    Unknown(String),
}

/// `ws` says which task database is meant: what `find` answered, or the project's folder for `existing` and `setup`.
pub trait TaskSystem: Provider {
    /// The command line program agents use for it, without `.exe`. `issue::PROGRAM`: it has none, `mu issue` is used.
    fn program(&self) -> &'static str;

    // ---- which projects have tasks in it (`sources`) ----

    /// Does the project have tasks here? Asked of every system for every project: nobody chooses one.
    fn find(&self, here: &Here) -> Found;
    /// `find` asks a server, about `Here::repo`: the answer is kept and asked for seldom, and one repository belongs to one
    /// project.
    fn remote(&self) -> bool {
        false
    }
    /// Ask the server for the tasks of `ws` when the copy `read` shows is old. Whether it asked.
    fn refresh(&self, _ws: &str) -> bool {
        false
    }
    /// Has `read` nothing from the server yet, not even a failure? Its tasks are then missing.
    fn unread(&self, _ws: &str) -> bool {
        false
    }
    /// Can others than the user and MUTHUR write the tasks that are there, and read a new one? MUTHUR then takes none as
    /// its own unasked, and creates none there on its own.
    fn publishes(&self) -> bool {
        false
    }
    /// May MUTHUR put a new task there without asking the user?
    fn takes_new_tasks(&self) -> bool {
        !self.publishes()
    }
    /// What `setup` writes into the project's folder, and who else sees it: said before the user agrees to it.
    fn setup_writes(&self, _s: &Setup) -> String {
        String::new()
    }
    /// Is `id` one of `ws`'s, judged by its form? Asked of the systems next to the one new tasks go to.
    fn owns(&self, _ws: &str, _id: &str) -> bool {
        false
    }
    /// Would closing `id` show to others than the user and MUTHUR? Then the app asks first.
    fn closes_publicly(&self, _ws: &str, _id: &str) -> bool {
        false
    }
    /// The IDs of its tasks that `text` (of a task somewhere else) says it closes.
    fn closes(&self, _ws: &str, _text: &str) -> Vec<String> {
        vec![]
    }
    /// `list` for an overview: also the last known tasks when they cannot be read now, then with the reason.
    fn read(&self, ws: &str) -> Result<(Vec<Task>, Option<String>), String> {
        self.list(ws).map(|t| (t, None))
    }

    // ---- a project's task database ----

    /// The ID prefix of the database in `ws`. None: there is none yet. Err: there is one, but it cannot be read.
    fn existing(&self, ws: &str) -> Result<Option<String>, String>;
    /// Create the database in `ws` (the folder exists, `existing` is None).
    fn setup(&self, ws: &str, s: &Setup) -> Result<(), String>;
    /// `setup` in words, for the plan the user sees before it runs.
    fn setup_step(&self, ws: &str, s: &Setup) -> String;

    // ---- tasks ----

    /// Every task, closed ones too.
    fn list(&self, ws: &str) -> Result<Vec<Task>, String>;
    /// None (or an error): there is no such task.
    fn show(&self, ws: &str, id: &str) -> Result<Option<Task>, String>;
    fn comments(&self, ws: &str, id: &str) -> Result<Vec<Comment>, String>;
    /// The new task's ID, never empty. It is assigned to the user.
    fn create(&self, ws: &str, t: &NewTask) -> Result<String, String>;
    /// `create` as the action journal stores it. MUTHUR recognises a repeated submission by it, so it must stay the same
    /// for the same task.
    fn create_record(&self, ws: &str, t: &NewTask) -> Value;
    /// One change. It happens as a whole or fails.
    fn write(&self, ws: &str, id: &str, w: &Write) -> Result<(), String>;

    // ---- command lines ----

    /// How an agent reads the task.
    // The defaults are for a system without a tool of its own: MUTHUR's `mu issue`.
    fn show_command(&self, _ws: &str, id: &str) -> String {
        format!("{} show {id}", crate::issue::command())
    }
    /// How the coordinator looks for a task that already covers `words`, open or closed.
    fn search_commands(&self, _ws: &str, words: &str) -> Vec<String> {
        vec![format!("{} list --project <project> --search \"{words}\"", crate::issue::command())]
    }
    /// How the coordinator makes `id` wait until `blocker` is closed (`Task::blocked_by`).
    fn depends_command(&self, ws: &str, id: &str, blocker: &str) -> String {
        self.write_command(ws, id, &Write::WaitFor(blocker.into()))
    }
    /// What a worker must know about where the task's text comes from. Empty: the user and MUTHUR wrote it.
    fn text_rule(&self) -> &'static str {
        ""
    }
    /// `write` as a command, for whoever has to finish it by hand.
    fn write_command(&self, _ws: &str, id: &str, w: &Write) -> String {
        crate::issue::write_command(id, w)
    }
    /// May the coordinator run this command line of `program`? `args` are the words after the program.
    fn coordinator_may(&self, args: &[String]) -> bool {
        self.program() == crate::issue::PROGRAM && args.first().is_some_and(|a| a == "issue")
    }
    /// Would this command of an agent store less text than it was given, without an error? Then why, and what to run
    /// instead: MUTHUR refuses the call before it runs.
    fn loses_text(&self, _call: &crate::shell::Call) -> Option<&'static str> {
        None
    }
    /// Command prefixes MUTHUR's sessions use without a permission prompt (the guard still checks the coordinator's calls).
    fn agent_commands(&self) -> &'static [&'static str] {
        &[]
    }
}

/// A task or duty, in MUTHUR's words.
#[derive(Clone, Debug, Default, PartialEq)]
#[cfg_attr(test, derive(serde::Deserialize), serde(default, deny_unknown_fields))]
pub struct Task {
    pub id: String,
    pub title: String,
    pub description: String,
    pub acceptance: String,
    pub design: String,
    /// The running log, oldest line first; `Update::note` appends to it.
    pub notes: String,
    /// `task` or `epic` where MUTHUR cares, and `decision` for a record that is no work; any other kind is shown as it is.
    pub kind: String,
    /// `open`, `in_progress`, `blocked` or `closed` where MUTHUR cares; any other status is an open one, shown as it is.
    pub status: String,
    pub priority: Option<i64>,
    pub labels: Vec<String>,
    /// An object with MUTHUR's own keys (exec_thread, options, ...), or null.
    pub metadata: Value,
    pub assignee: Assignee,
    pub parent: Option<String>,
    /// Structured due date, if the task system has one (legacy recurring history).
    pub due: Option<String>,
    /// IDs of the tasks that must be closed before this one can start, whatever their status. Complete in `list`.
    pub blocked_by: Vec<String>,
    /// ISO times.
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
    pub closed_at: Option<String>,
    pub close_reason: Option<String>,
    /// Where it lives, for the small mark in the lists. None: its system has nothing to add to its name.
    pub source: Option<Source>,
    /// The task as its system returned it, kept as evidence in the action journal. Nothing in MUTHUR reads it.
    pub record: Value,
}

/// Who has a task in its system. The system knows who the user of this MUTHUR is there.
#[derive(Clone, Debug, Default, PartialEq)]
#[cfg_attr(test, derive(serde::Deserialize))]
pub enum Assignee {
    #[default]
    Nobody,
    /// The user of this MUTHUR, perhaps with others.
    User,
    /// Somebody else, by the name the system shows.
    Other(String),
}

impl Assignee {
    pub fn of<S: AsRef<str>>(names: &[S], user: &str) -> Assignee {
        let names: Vec<&str> = names.iter().map(AsRef::as_ref).filter(|n| !n.is_empty()).collect();
        match names.as_slice() {
            [] => Assignee::Nobody,
            _ if names.contains(&user) => Assignee::User,
            _ => Assignee::Other(names.join(", ")),
        }
    }
}

/// A task for a test, by the names of its fields here.
#[cfg(test)]
pub(crate) fn task(v: &Value) -> Task {
    serde_json::from_value(v.clone()).unwrap()
}

impl Task {
    pub fn closed(&self) -> bool {
        self.status == "closed"
    }
    pub fn has(&self, label: &str) -> bool {
        self.labels.iter().any(|l| l == label)
    }
    pub fn is_others(&self) -> bool {
        matches!(self.assignee, Assignee::Other(_))
    }
    /// Refused when somebody else has it: MUTHUR neither takes, starts nor closes such a task.
    pub fn not_others(&self) -> Result<(), String> {
        match &self.assignee {
            Assignee::Other(who) => Err(crate::refuse(format!("{} is assigned to {who}, so MUTHUR leaves it alone. If the user is to do it, it has to be assigned to them first", self.id))),
            _ => Ok(()),
        }
    }
    /// A metadata value that is text.
    pub fn meta(&self, key: &str) -> Option<&str> {
        self.metadata[key].as_str()
    }
}

/// The origin of a task as the user reads it: `<name> #117`.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Source {
    /// The task system's name.
    pub name: String,
    /// What the user calls the task there (`#117`), or empty.
    #[serde(default)]
    pub label: String,
    /// Its web page, or empty.
    #[serde(default)]
    pub url: String,
}

impl Source {
    /// `<name> #117`, or the name alone.
    pub fn mark(&self) -> String {
        format!("{} {}", self.name, self.label).trim_end().to_string()
    }
}

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Comment {
    pub author: String,
    pub created_at: String,
    pub text: String,
}

#[derive(Clone, Debug, Default)]
pub struct NewTask<'a> {
    pub title: &'a str,
    pub description: Option<&'a str>,
    pub acceptance: Option<&'a str>,
    pub labels: &'a [&'a str],
    pub parent: Option<&'a str>,
    /// Give a child its parent's labels too, where the system does that.
    pub inherit_labels: bool,
    /// YYYY-MM-DD
    pub due: Option<&'a str>,
    /// An object.
    pub metadata: Value,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Write {
    Update(Update),
    Comment(String),
    /// It cannot start before this task is closed (`Task::blocked_by`).
    WaitFor(String),
    Reopen,
    /// With the reason the user reads. A system may refuse while the task has open children.
    Close(String),
}

/// The parts of a task to change; empty ones stay.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Update {
    pub status: Option<&'static str>,
    pub metadata: Vec<(String, String)>,
    pub add_labels: Vec<String>,
    pub remove_labels: Vec<String>,
    pub note: Option<String>,
    /// Nobody has it: assign it to the user. The whole change fails when somebody took it meanwhile, where the system can tell.
    pub assign: bool,
}

/// How to create a project's task database.
#[derive(Clone, Debug)]
pub struct Setup<'a> {
    pub prefix: &'a str,
    /// An existing project keeps its own files and git hooks.
    pub import: bool,
    /// Keep the database out of git.
    pub stealth: bool,
}

type System = &'static (dyn TaskSystem + Sync);

/// A calm line a project says about its task systems, and what is behind it.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Note {
    pub line: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
}

impl Note {
    pub fn of(line: String) -> Note {
        Note { line, why: None }
    }
    /// `line: why`.
    pub fn full(&self) -> String {
        self.why.as_ref().map_or_else(|| self.line.clone(), |w| format!("{}: {w}", self.line))
    }
}

/// The tasks of one project: those of every task system it has, together. Every call about one task goes to the system that
/// holds it.
#[derive(Clone)]
pub struct TaskDb {
    /// Where MUTHUR's own tasks are: the first system found that nobody else reads, else the first found, else the default.
    pub system: System,
    pub ws: String,
    /// The other systems of the project, each with its `ws`.
    pub others: Vec<(System, String)>,
    /// What the project says about its task systems, calmly: a check that failed, one switched off, none at all.
    pub notes: Vec<Note>,
    /// A system that was there is gone, with what that means: tasks are missing.
    pub lost: Vec<String>,
    /// Why MUTHUR creates no task of its own here. None: it goes to `system`.
    pub refused: Option<String>,
    /// None was found: there is nothing to read.
    none: bool,
}

/// What `TaskDb::read` found.
pub struct Reading {
    pub tasks: Vec<Task>,
    /// Why tasks are missing or not up to date.
    pub trouble: Option<String>,
    /// Tasks are missing from `tasks`, so one not in it may still exist.
    pub partial: bool,
    /// Open tasks in `tasks` that another open task says it closes: the work would show twice, unless MUTHUR has that one.
    pub doubles: Vec<String>,
    /// `TaskDb::notes`.
    pub notes: Vec<Note>,
}

impl TaskDb {
    /// `p`: the project's entry in `cfg`, the content of projects.yaml.
    pub fn of(cfg: &Value, p: &Value) -> Result<TaskDb, String> {
        let ws = p["workspace"].as_str().ok_or("project has no workspace")?.to_string();
        let found = crate::sources::look(cfg, p);
        let mut all = found.there;
        let none = all.is_empty();
        let default = crate::adapters::default_task_system().id();
        let first = all.iter().position(|(s, _)| s.id() == default).or_else(|| all.iter().position(|(s, _)| s.takes_new_tasks())).unwrap_or(0);
        let (system, ws) = if none { (crate::adapters::default_task_system(), ws) } else { all.remove(first) };
        Ok(TaskDb { system, ws, others: all, notes: found.notes, lost: found.lost, refused: found.refused, none })
    }
    /// Only this system.
    pub fn only(system: System, ws: String) -> TaskDb {
        TaskDb { system, ws, others: vec![], notes: vec![], lost: vec![], refused: None, none: false }
    }
    /// The one source that holds `id`.
    pub fn on(&self, id: &str) -> TaskDb {
        match self.others.iter().find(|(s, ws)| s.owns(ws, id)) {
            Some((system, ws)) => TaskDb::only(*system, ws.clone()),
            None => self.own(),
        }
    }
    /// Without the others: MUTHUR keeps its duties only here.
    pub fn own(&self) -> TaskDb {
        TaskDb { others: vec![], notes: vec![], ..self.clone() }
    }
    /// Every system of the project with its `ws`.
    pub fn all(&self) -> impl Iterator<Item = (System, &str)> {
        let first = (!self.none).then_some((self.system, self.ws.as_str()));
        first.into_iter().chain(self.others.iter().map(|(s, ws)| (*s, ws.as_str())))
    }
    /// The source whose text others can write.
    pub fn public(&self) -> Option<(System, &str)> {
        self.all().find(|(s, _)| s.publishes())
    }
    /// Every task of every source. Err: those of the first one could not be read.
    pub fn read(&self) -> Result<Reading, String> {
        let mut out = Reading { tasks: vec![], trouble: None, partial: !self.lost.is_empty(), doubles: vec![], notes: self.notes.clone() };
        let mut troubles = self.lost.clone();
        let mut from: Vec<(System, &str, Vec<Task>)> = vec![];
        for (i, (system, ws)) in self.all().enumerate() {
            if system.unread(ws) {
                out.partial = true;
                out.notes.push(Note::of(format!("{} is not read yet", system.name())));
            }
            match system.read(ws) {
                Ok((tasks, late)) => {
                    troubles.extend(late);
                    from.push((system, ws, tasks));
                }
                Err(e) if i == 0 => return Err(e),
                Err(e) => {
                    troubles.push(e);
                    out.partial = true;
                }
            }
        }
        // a task that says it closes one of another source
        for a in 0..from.len() {
            for b in (0..from.len()).filter(|b| *b != a) {
                let (closer, ws, mine) = (from[b].0, from[b].1, from[a].0.name());
                let mut marks = vec![];
                for (n, t) in from[a].2.iter().enumerate().filter(|(_, t)| !t.closed()) {
                    let text = [t.title.as_str(), &t.description, &t.acceptance].join("\n");
                    for id in closer.closes(ws, &text) {
                        let Some(other) = from[b].2.iter().find(|x| x.id == id && !x.closed()) else { continue };
                        if let Some(s) = &other.source {
                            marks.push((n, Source { name: mine.into(), label: s.label.clone(), url: s.url.clone() }));
                        }
                        out.doubles.push(id);
                    }
                }
                for (n, mark) in marks {
                    from[a].2[n].source = Some(mark);
                }
            }
        }
        out.tasks = from.into_iter().flat_map(|f| f.2).collect();
        out.trouble = (!troubles.is_empty()).then(|| troubles.join("; "));
        Ok(out)
    }
    /// All tasks, or an error when a source could not be read.
    pub fn list(&self) -> Result<Vec<Task>, String> {
        // a server is not asked here (`sources`)
        if self.others.is_empty() && self.lost.is_empty() && !self.none && !self.system.remote() {
            return self.system.list(&self.ws);
        }
        let r = self.read()?;
        if r.partial {
            Err(r.trouble.unwrap_or_else(|| r.notes.iter().map(Note::full).collect::<Vec<_>>().join("; ")))
        } else {
            Ok(r.tasks)
        }
    }
    /// All tasks, but for a decision about `id`: another source may be missing.
    pub fn list_for(&self, id: &str) -> Result<Vec<Task>, String> {
        let r = self.read()?;
        if r.partial && self.others.iter().any(|(s, ws)| s.owns(ws, id)) {
            Err(r.trouble.unwrap_or_default())
        } else {
            Ok(r.tasks)
        }
    }
    pub fn show(&self, id: &str) -> Result<Option<Task>, String> {
        let d = self.on(id);
        d.system.show(&d.ws, id)
    }
    pub fn comments(&self, id: &str) -> Result<Vec<Comment>, String> {
        let d = self.on(id);
        d.system.comments(&d.ws, id)
    }
    /// Where `t` would be created: with its parent, else where MUTHUR's own tasks are, if it may put one there (`refused`).
    fn home_of(&self, t: &NewTask) -> Result<TaskDb, String> {
        if let Some(p) = t.parent {
            return Ok(self.on(p));
        }
        match &self.refused {
            Some(why) => Err(crate::refuse(format!("{why}. Nothing was created"))),
            None => Ok(self.own()),
        }
    }
    /// `create`'s refusal, before anything is written.
    pub fn may_create(&self, t: &NewTask) -> Result<(), String> {
        self.home_of(t).map(|_| ())
    }
    pub fn create(&self, t: &NewTask) -> Result<String, String> {
        let d = self.home_of(t)?;
        let done = d.system.create(&d.ws, t);
        crate::observe::tasks_changed(&d.ws);
        done
    }
    pub fn create_record(&self, t: &NewTask) -> Value {
        let d = self.home_of(t).unwrap_or_else(|_| self.own());
        d.system.create_record(&d.ws, t)
    }
    pub fn write(&self, id: &str, w: &Write) -> Result<(), String> {
        let d = self.on(id);
        let done = d.system.write(&d.ws, id, w);
        // also when it failed: something may have been written
        crate::observe::tasks_changed(&d.ws);
        done
    }
    pub fn show_command(&self, id: &str) -> String {
        let d = self.on(id);
        d.system.show_command(&d.ws, id)
    }
    pub fn write_command(&self, id: &str, w: &Write) -> String {
        let d = self.on(id);
        d.system.write_command(&d.ws, id, w)
    }
    /// Does closing `id` show to others (`TaskSystem::closes_publicly`)?
    pub fn closes_publicly(&self, id: &str) -> bool {
        let d = self.on(id);
        d.system.closes_publicly(&d.ws, id)
    }
    /// The name of the system that holds `id`.
    pub fn name_for(&self, id: &str) -> &'static str {
        self.on(id).system.name()
    }
    pub fn note(&self, id: &str, note: &str) -> Result<(), String> {
        self.write(id, &Write::Update(Update { note: Some(note.into()), ..Default::default() }))
    }
    /// The task was read and is closed. False also when it could not be read.
    pub fn is_closed(&self, id: &str) -> bool {
        self.show(id).ok().flatten().is_some_and(|t| t.closed())
    }
    pub fn close(&self, id: &str, reason: &str) -> Result<(), String> {
        self.write(id, &Write::Close(reason.into()))
    }
    /// The task when the system returns exactly this ID (it may accept shortened ones).
    pub fn exactly(&self, id: &str) -> Result<Option<Task>, String> {
        Ok(self.show(id)?.filter(|t| t.id == id))
    }
}
