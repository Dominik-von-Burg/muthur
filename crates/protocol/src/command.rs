//! Every command of `mu`, once: its words, its fields and the flags they stand for. The parser and the messages are made
//! from this table.
//!
//! What only the user may do has no command here, so `mu` cannot even say it: allowing or refusing a worker's permission
//! prompt, starting or closing the MUTHUR session. No command returns a secret.
use crate::parse::{Entry, Field, Given, Shape};
use serde::{Deserialize, Serialize};

/// A file or web page of `mu ask`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AskedFile {
    /// The path or address as given.
    pub place: String,
    /// `--content`: exactly what will be sent, not something to look at.
    pub content: bool,
    pub name: Option<String>,
}

macro_rules! commands {
    ($( $(#[$doc:meta])* $name:ident($($word:literal)+) { $( $field:ident: $ty:ty = [$($flag:literal),*] ),* $(,)? } )+) => {
        $(
            $(#[$doc])*
            #[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
            #[serde(deny_unknown_fields)]
            pub struct $name { $( pub $field: $ty ),* }

            impl TryFrom<Request> for $name {
                type Error = &'static str;
                fn try_from(r: Request) -> Result<Self, Self::Error> {
                    match r {
                        Request::$name(c) => Ok(c),
                        _ => Err("another command"),
                    }
                }
            }
        )+

        /// One call of `mu`.
        #[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
        pub enum Request { $( $name($name) ),+ }

        impl Request {
            /// The words that name the command.
            pub fn words(&self) -> &'static [&'static str] {
                match self { $( Request::$name(_) => &[$($word),+] ),+ }
            }
        }

        pub(crate) const TABLE: &[Entry] = &[ $( Entry {
            words: &[$($word),+],
            shape: |_s: &mut Shape| { $( <$ty as Field>::shape(&[$($flag),*], _s); )* },
            read: |_g: &mut Given| Ok(Request::$name($name { $( $field: <$ty as Field>::read(&[$($flag),*], _g)? ),* })),
        } ),+ ];
    };
}

commands! {
    Status("status") { fresh: bool = ["--fresh"], since: Option<String> = ["--since"], days: Option<String> = ["--days"], project: Option<String> = ["--project"] }
    Briefing("briefing") { fresh: bool = ["--fresh"], since: Option<String> = ["--since"], dry_run: bool = ["--dry-run"], json: bool = ["--json"] }
    Startup("startup") { dry_run: bool = ["--dry-run"], json: bool = ["--json"] }
    Inbox("inbox") { fresh: bool = ["--fresh"], json: bool = ["--json"] }
    /// The user's own answer, on their word in the chat. It says nothing about who recorded it: that is for the core to know.
    Respond("respond") {
        sha: Option<String> = ["--sha"],
        comment: Option<String> = ["--comment"],
        rework: Option<String> = ["--rework"],
        approve: bool = ["--approve"],
        reject: bool = ["--reject"],
        accept: bool = ["--accept"],
        all: bool = ["--all"],
        adopt: bool = ["--adopt"],
        drop: bool = ["--drop"],
        reference: Option<String> = [],
        text: Option<String> = [],
    }
    Ask("ask") {
        question: Option<String> = ["--question"],
        context: Option<String> = ["--context"],
        options: Option<String> = ["--options"],
        recommend: Option<String> = ["--recommend"],
        action: Option<String> = ["--action"],
        files: Vec<AskedFile> = ["--content", "--file", "--name"],
        replaces: Option<String> = ["--replaces"],
        approval: bool = ["--approval"],
        project: Option<String> = [],
        task: Option<String> = [],
    }
    ShutdownBegin("shutdown" "begin") {}
    ShutdownDone("shutdown" "done") {}
    ShutdownClear("shutdown" "clear") {}
    ActionList("action" "list") { task: Option<String> = ["--task"], pending: bool = ["--pending"], json: bool = ["--json"] }
    ActionShow("action" "show") { id: Option<String> = [] }
    ActionHistory("action" "history") { since: Option<String> = ["--since"], id: Option<String> = [] }
    ActionRequest("action" "request") { task: Option<String> = ["--task"], operation: Option<String> = [], target: Option<String> = [] }
    ActionDone("action" "done") { note: Option<String> = ["--note"], id: Option<String> = [] }
    ActionClear("action" "clear") { revision: Option<String> = ["--revision"], id: Option<String> = [] }
    AgentStart("agent" "start") {
        note: Option<String> = ["--note"],
        model: Option<String> = ["--model"],
        effort: Option<String> = ["--effort"],
        replace: bool = ["--replace"],
        restart: bool = ["--restart"],
        project: Option<String> = [],
        task: Option<String> = [],
    }
    AgentModels("agent" "models") {}
    AgentList("agent" "list") { fresh: bool = ["--fresh"], json: bool = ["--json"] }
    AgentStop("agent" "stop") { reason: Option<String> = ["--reason"], all: bool = ["--all"], project: Option<String> = [], task: Option<String> = [] }
    AgentTell("agent" "tell") { project: Option<String> = [], task: Option<String> = [], text: Option<String> = [] }
    Doctor("doctor") {}
    TaskAdd("task" "add") {
        title: Option<String> = ["--title"],
        description: Option<String> = ["--description"],
        acceptance: Option<String> = ["--acceptance"],
        parent: Option<String> = ["--parent"],
        model: Option<String> = ["--model"],
        effort: Option<String> = ["--effort"],
        start: bool = ["--start"],
        hold: bool = ["--hold"],
        project: Option<String> = [],
    }
    TaskRemove("task" "remove") { project: Option<String> = [], task: Option<String> = [] }
    TaskHold("task" "hold") { project: Option<String> = [], task: Option<String> = [] }
    TaskReady("task" "ready") { project: Option<String> = [], task: Option<String> = [] }
    TaskMove("task" "move") {
        before: Option<String> = ["--before"],
        top: bool = ["--top"],
        bottom: bool = ["--bottom"],
        project: Option<String> = [],
        task: Option<String> = [],
    }
    TaskWait("task" "wait") { until: Option<String> = ["--until"], what: Option<String> = ["--for"], project: Option<String> = [], task: Option<String> = [] }
    TaskList("task" "list") { fresh: bool = ["--fresh"] }
    TaskPause("task" "pause") {}
    TaskResume("task" "resume") {}
    IssueShow("issue" "show") { id: Option<String> = [] }
    IssueList("issue" "list") { project: Option<String> = ["--project"], search: Option<String> = ["--search"], parent: Option<String> = ["--parent"] }
    IssueUpdate("issue" "update") {
        status: Option<String> = ["--status"],
        append_notes: Option<String> = ["--append-notes"],
        add_label: Option<String> = ["--add-label"],
        remove_label: Option<String> = ["--remove-label"],
        metadata: Option<String> = ["--metadata"],
        id: Option<String> = [],
    }
    IssueComment("issue" "comment") { id: Option<String> = [], text: Option<String> = [] }
    IssueWait("issue" "wait") { other: Option<String> = ["--for"], id: Option<String> = [] }
    IssueAdd("issue" "add") { title: Option<String> = ["--title"], description: Option<String> = ["--description"], acceptance: Option<String> = ["--acceptance"], parent: Option<String> = [] }
    IssueClose("issue" "close") { reason: Option<String> = ["--reason"], id: Option<String> = [] }
    IssueReopen("issue" "reopen") { id: Option<String> = [] }
    ProjectAdd("project" "add") {
        workspace: Option<String> = ["--workspace"],
        name: Option<String> = ["--name"],
        prefix: Option<String> = ["--prefix"],
        pr: Option<String> = ["--pr"],
        merge_method: Option<String> = ["--merge-method"],
        max_parallel: Option<String> = ["--max-parallel"],
        no_database: bool = ["--no-database"],
        git: bool = ["--git"],
        stealth: bool = ["--stealth"],
        dry_run: bool = ["--dry-run"],
        id: Option<String> = [],
    }
    ProjectImport("project" "import") {
        workspace: Option<String> = ["--workspace"],
        name: Option<String> = ["--name"],
        prefix: Option<String> = ["--prefix"],
        pr: Option<String> = ["--pr"],
        merge_method: Option<String> = ["--merge-method"],
        max_parallel: Option<String> = ["--max-parallel"],
        no_database: bool = ["--no-database"],
        stealth: bool = ["--stealth"],
        dry_run: bool = ["--dry-run"],
        id: Option<String> = [],
    }
    ProjectSetupTasks("project" "setup-tasks") { prefix: Option<String> = ["--prefix"], stealth: bool = ["--stealth"], dry_run: bool = ["--dry-run"], id: Option<String> = [] }
    ProjectRecheck("project" "recheck") { id: Option<String> = [] }
    ProjectRemove("project" "remove") { dry_run: bool = ["--dry-run"], id: Option<String> = [] }
    ConfigGet("config" "get") { project: Option<String> = ["--project"], key: Option<String> = [] }
    ConfigSet("config" "set") { project: Option<String> = ["--project"], dry_run: bool = ["--dry-run"], key: Option<String> = [], value: Option<String> = [] }
    ConfigAdd("config" "add") { project: Option<String> = ["--project"], dry_run: bool = ["--dry-run"], key: Option<String> = [], value: Option<String> = [] }
    ConfigRemove("config" "remove") { project: Option<String> = ["--project"], dry_run: bool = ["--dry-run"], key: Option<String> = [], value: Option<String> = [] }
    ConfigUnset("config" "unset") { project: Option<String> = ["--project"], dry_run: bool = ["--dry-run"], key: Option<String> = [] }
    ConfigRestore("config" "restore") { empty: bool = ["--empty"], dry_run: bool = ["--dry-run"] }
    ProviderList("provider" "list") { json: bool = ["--json"] }
    ProviderShow("provider" "show") { project: Option<String> = ["--project"], id: Option<String> = [] }
    ProviderEnable("provider" "enable") { dry_run: bool = ["--dry-run"], id: Option<String> = [] }
    ProviderDisable("provider" "disable") { dry_run: bool = ["--dry-run"], id: Option<String> = [] }
    ProviderSet("provider" "set") {
        project: Option<String> = ["--project"],
        dry_run: bool = ["--dry-run"],
        id: Option<String> = [],
        setting: Option<String> = [],
        value: Option<String> = [],
    }
    ProviderUnset("provider" "unset") { project: Option<String> = ["--project"], dry_run: bool = ["--dry-run"], id: Option<String> = [], setting: Option<String> = [] }
    RecurringAdd("recurring" "add") {
        title: Option<String> = ["--title"],
        schedule: Option<String> = ["--schedule"],
        what: Option<String> = ["--what"],
        prepare_from: Option<String> = ["--prepare-from"],
        method: Option<String> = ["--method"],
        model: Option<String> = ["--model"],
        project: Option<String> = [],
        task: Option<String> = [],
    }
    RecurringList("recurring" "list") { project: Option<String> = ["--project"] }
    RecurringDue("recurring" "due") { json: bool = ["--json"] }
    RecurringStart("recurring" "start") { date: Option<String> = ["--date"], project: Option<String> = [], duty: Option<String> = [] }
    RecurringSkip("recurring" "skip") { date: Option<String> = ["--date"], reason: Option<String> = ["--reason"], project: Option<String> = [], duty: Option<String> = [] }
    RecurringComplete("recurring" "complete") { project: Option<String> = [], task: Option<String> = [], run: Option<String> = [ "--run" ], outcome: Option<String> = ["--outcome"], message: Option<String> = ["--message"] }
    Usage("usage") { task: Option<String> = ["--task"], mu: bool = ["--mu"], json: bool = ["--json"], limits: bool = ["--limits"] }
    DeliverableAdd("deliverable" "add") {
        run: Option<String> = ["--run"],
        name: Option<String> = ["--name"],
        cwd: Option<String> = ["--cwd"],
        project: Option<String> = [],
        task: Option<String> = [],
        place: Option<String> = [],
    }
    DeliverableList("deliverable" "list") { task: Option<String> = ["--task"] }
    Attach("attach") { task: Option<String> = ["--task"], files: Vec<String> = [] }
    RemindAdd("remind" "add") { when: Option<String> = ["--when"], what: Option<String> = ["--what"], project: Option<String> = ["--project"] }
    RemindDone("remind" "done") { which: Option<String> = [] }
    LearnAdd("learn" "add") {
        project: Option<String> = ["--project"],
        source: Option<String> = ["--source"],
        kind: Option<String> = ["--kind"],
        said: Option<String> = ["--said"],
        rule: Option<String> = ["--rule"],
        scope: Option<String> = ["--scope"],
    }
    LearnList("learn" "list") { status: Option<String> = ["--status"], project: Option<String> = ["--project"], since: Option<String> = ["--since"] }
    LearnSet("learn" "set") {
        status: Option<String> = ["--status"],
        rule: Option<String> = ["--rule"],
        reference: Option<String> = ["--ref"],
        force: bool = ["--force"],
        id: Option<String> = [],
    }
    /// A topic of `help`, in the words of the providers in use.
    Help("help") { topic: Option<String> = [], project: Option<String> = [] }
    /// An event of an agent CLI's hooks. What the CLI says about it comes on stdin.
    Hook("hook") { agent: Option<String> = ["--agent"], mu: bool = ["--mu"], event: Option<String> = [] }
    /// The status line of the MUTHUR session. The agent CLI's data comes on stdin.
    StatusLine("statusline") {}
}
