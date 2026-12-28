//! Beads as MUTHUR's task system, through its command line tool `bd`. Everything MUTHUR knows about Beads is here: the `bd`
//! command lines, the JSON it prints, and where its database lives.
use mu_core::provider::{Icon, Provider};
use mu_core::task_system::{Assignee, Comment, Found, Here, NewTask, Setup, Task, TaskSystem, Update, Write};
use serde_json::{json, Value};
use std::path::Path;

/// How `bd` is run (tests use a fake). `cwd`: the working folder; `bd init` sets up the current folder, everything else
/// names its database with `-C`.
pub trait Cli {
    fn run(&self, cwd: Option<&Path>, args: &[&str]) -> Result<String, String>;
    /// The user's name in Beads.
    fn user(&self, ws: &str) -> Result<String, String>;
}

/// The installed `bd`.
pub struct Program;

impl Cli for Program {
    fn run(&self, cwd: Option<&Path>, args: &[&str]) -> Result<String, String> {
        match cwd {
            Some(d) => mu_core::run_in("bd", args, d),
            None => mu_core::run_raw("bd", args),
        }
        // bd waits for its database server, which is what usually hangs
        .map_err(|e| e.replace("check for a stuck bd process", "check for a stuck bd/dolt process"))
    }
    /// Whom `bd` itself takes for its user (`bd --help`, `--actor`). Beads cannot be asked for it.
    fn user(&self, ws: &str) -> Result<String, String> {
        let named = |s: String| Some(s.trim().to_string()).filter(|s| !s.is_empty());
        let env = |k: &str| std::env::var(k).ok().and_then(named);
        let git = || mu_core::run_raw("git", &["-C", ws, "config", "user.name"]).ok().and_then(named);
        env("BEADS_ACTOR")
            .or_else(git)
            .or_else(|| env("USER"))
            .ok_or_else(|| "Beads does not know who you are, so no task can be assigned to you: set your name with git config --global user.name \"<name>\"".into())
    }
}

pub struct Beads<C>(pub C);

pub const BEADS: Beads<Program> = Beads(Program);

/// The blockers of an issue: `bd list` prints its links (`type`, `depends_on_id`), `bd show` the linked issues
/// (`dependency_type`, `id`). Other links (parent-child, related, ...) hold nothing up.
fn blocked_by(v: &Value) -> Vec<String> {
    let links = v["dependencies"].as_array().into_iter().flatten();
    links.filter(|d| d["type"] == "blocks" || d["dependency_type"] == "blocks").filter_map(|d| d["depends_on_id"].as_str().or(d["id"].as_str()).map(String::from)).collect()
}

/// One issue as `bd list --json` and `bd show --json` print it. `user`: the user's name in Beads.
fn task(v: &Value, user: &str) -> Task {
    let text = |k: &str| v[k].as_str().unwrap_or("").to_string();
    let some = |k: &str| v[k].as_str().filter(|s| !s.is_empty()).map(String::from);
    Task {
        id: text("id"),
        title: text("title"),
        description: text("description"),
        acceptance: text("acceptance_criteria"),
        design: text("design"),
        notes: text("notes"),
        kind: text("issue_type"),
        status: text("status"),
        priority: v["priority"].as_i64(),
        labels: v["labels"].as_array().into_iter().flatten().filter_map(|l| l.as_str().map(String::from)).collect(),
        metadata: v["metadata"].clone(),
        assignee: Assignee::of(&[text("assignee")], user),
        parent: some("parent"),
        due: some("due_at").or_else(|| some("due")),
        blocked_by: blocked_by(v),
        created_at: some("created_at"),
        updated_at: some("updated_at"),
        closed_at: some("closed_at"),
        close_reason: v["close_reason"].as_str().map(String::from),
        source: None,
        record: v.clone(),
    }
}

/// The words of `bd create`. `metadata`: its JSON, or `@<file>`.
fn create_args(ws: &str, t: &NewTask) -> Vec<String> {
    let mut a: Vec<String> = ["-C", ws, "create", t.title, "-t", "task"].map(String::from).into();
    let mut add = |flag: &str, v: Option<&str>| a.extend(v.into_iter().flat_map(|v| [flag.to_string(), v.to_string()]));
    let labels = t.labels.join(",");
    add("-l", Some(labels.as_str()).filter(|l| !l.is_empty()));
    add("-d", t.description);
    add("--acceptance", t.acceptance);
    add("--parent", t.parent);
    add("--due", t.due);
    if t.parent.is_some() && !t.inherit_labels {
        a.push("--no-inherit-labels".into());
    }
    a.extend(["--metadata".into(), t.metadata.to_string(), "--silent".into()]);
    a
}

/// The words after `bd -C <ws>`.
fn write_args<'a>(id: &'a str, w: &'a Write) -> Vec<String> {
    let words = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    match w {
        Write::Update(u) => {
            let Update { status, metadata, add_labels, remove_labels, note, assign: _ } = u;
            let mut a = words(&["update", id]);
            a.extend(status.iter().flat_map(|s| words(&["-s", s])));
            a.extend(metadata.iter().flat_map(|(k, v)| ["--set-metadata".to_string(), format!("{k}={v}")]));
            a.extend(remove_labels.iter().flat_map(|l| words(&["--remove-label", l])));
            a.extend(add_labels.iter().flat_map(|l| words(&["--add-label", l])));
            a.extend(note.iter().flat_map(|n| words(&["--append-notes", n])));
            a
        }
        Write::Comment(text) => words(&["comments", "add", id, text]),
        Write::WaitFor(other) => words(&["dep", "add", id, other]),
        Write::Reopen => words(&["reopen", id]),
        Write::Close(reason) => words(&["close", id, "-r", reason]),
    }
}

/// The options of `bd` that take a text of any length.
const TEXT_FLAGS: [&str; 8] = ["--append-notes", "--notes", "--description", "-d", "--design", "--acceptance", "--reason", "-r"];
const CUT: &str = "Nothing was run: here `bd` can go through bd.cmd, which cuts a text at its first line break, drops the options after it and still reports success. Run the same command with `command bd` instead of `bd`: it keeps the whole text.";
const MAY_CUT: &str = "Nothing was run: the shell fills in this text, so it may have line breaks, and here `bd` can go through bd.cmd, which cuts a text at its first one and still reports success. Run the same command with `command bd` instead of `bd`: it keeps the whole text.";

fn init_args<'a>(s: &Setup<'a>) -> Vec<&'a str> {
    let mut a = vec!["init", "--prefix", s.prefix, "--non-interactive", "--quiet"];
    if s.import {
        // an existing project keeps its own AGENTS.md and git hooks
        a.extend(["--skip-agents", "--skip-hooks"]);
    }
    if s.stealth {
        a.push("--stealth");
    }
    a
}

impl<C: Cli> Beads<C> {
    fn json(&self, args: &[&str]) -> Result<Value, String> {
        // bd prints `[]` for none: printing nothing is a failure, never an empty list
        mu_core::json_answer("bd", &self.0.run(None, args)?)
    }
    /// The user's name is only looked up when somebody has one of the issues. Unknown: what is assigned is somebody else's.
    fn tasks(&self, ws: &str, issues: &[Value]) -> Vec<Task> {
        let assigned = issues.iter().any(|v| v["assignee"].as_str().is_some_and(|a| !a.is_empty()));
        let user = if assigned { self.0.user(ws).unwrap_or_default() } else { String::new() };
        issues.iter().map(|v| task(v, &user)).collect()
    }
}

impl<C> Provider for Beads<C> {
    fn id(&self) -> &'static str {
        "beads"
    }
    fn name(&self) -> &'static str {
        "Beads"
    }
    fn icon(&self) -> Icon {
        Icon { png: include_bytes!("../icon.png"), tint: true }
    }
}

impl<C: Cli> TaskSystem for Beads<C> {
    fn program(&self) -> &'static str {
        "bd"
    }

    /// The folder alone says it: `bd` is slow, and one that cannot read its database says so when it is read.
    fn find(&self, here: &Here) -> Found {
        match std::fs::metadata(Path::new(&here.ws).join(".beads")) {
            Ok(m) if m.is_dir() => Found::Yes(here.ws.clone()),
            Ok(_) => Found::No,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Found::No,
            Err(e) => Found::Unknown(format!("{}/.beads cannot be looked at: {e}", here.ws)),
        }
    }
    fn setup_writes(&self, s: &Setup) -> String {
        let seen =
            if s.stealth { "kept out of git, so only this computer has it" } else { "parts of it are meant to be committed, so others with the repository will see it; --stealth keeps it out of git" };
        format!("writes the folder .beads into the project's folder: {seen}")
    }

    fn existing(&self, ws: &str) -> Result<Option<String>, String> {
        if !Path::new(ws).join(".beads").is_dir() {
            return Ok(None);
        }
        let prefix = self.0.run(None, &["-C", ws, "config", "get", "issue_prefix"]).ok().map(|s| s.trim().to_string()).filter(|s| mu_core::project::valid_key(s));
        prefix.map(Some).ok_or_else(|| format!("{ws}/.beads exists but bd -C {ws} config get issue_prefix gave no prefix - check that Beads works there (bd -C {ws} info)"))
    }
    fn setup(&self, ws: &str, s: &Setup) -> Result<(), String> {
        self.0.run(Some(Path::new(ws)), &init_args(s)).map(|_| ())
    }
    fn setup_step(&self, ws: &str, s: &Setup) -> String {
        format!("bd {} (in {ws})", init_args(s).join(" "))
    }

    fn list(&self, ws: &str) -> Result<Vec<Task>, String> {
        match self.json(&["-C", ws, "list", "--json", "--all", "--limit", "0"])? {
            Value::Array(a) => Ok(self.tasks(ws, &a)),
            _ => Err("unexpected bd output".into()),
        }
    }
    fn show(&self, ws: &str, id: &str) -> Result<Option<Task>, String> {
        let v = self.json(&["-C", ws, "show", id, "--json"])?;
        Ok(self.tasks(ws, v.as_array().map_or(&[], Vec::as_slice)).into_iter().next())
    }
    fn comments(&self, ws: &str, id: &str) -> Result<Vec<Comment>, String> {
        let text = |c: &Value, k: &str| c[k].as_str().unwrap_or("").to_string();
        let v = self.json(&["-C", ws, "comments", id, "--json"])?;
        Ok(v.as_array().into_iter().flatten().map(|c| Comment { author: text(c, "author"), created_at: text(c, "created_at"), text: text(c, "text") }).collect())
    }
    fn create(&self, ws: &str, t: &NewTask) -> Result<String, String> {
        let args = [create_args(ws, t), vec!["-a".into(), self.0.user(ws)?]].concat();
        let id = self.0.run(None, &args.iter().map(String::as_str).collect::<Vec<_>>())?.trim().to_string();
        if id.is_empty() {
            return Err(format!("bd create printed no id - check bd -C {ws} list"));
        }
        Ok(id)
    }
    fn create_record(&self, ws: &str, t: &NewTask) -> Value {
        json!(create_args(ws, t))
    }
    fn write(&self, ws: &str, id: &str, w: &Write) -> Result<(), String> {
        let mut args = write_args(id, w);
        if matches!(w, Write::Update(u) if u.assign) {
            // not --claim, which also sets in_progress; bd writes nothing when somebody has it by now
            args.extend(["-a".into(), self.0.user(ws)?, "--if-assignee".into(), String::new()]);
        }
        let args: Vec<&str> = ["-C", ws].into_iter().chain(args.iter().map(String::as_str)).collect();
        self.0.run(None, &args).map(|_| ())
    }

    fn show_command(&self, ws: &str, id: &str) -> String {
        format!("bd -C {ws} show {id} --json")
    }
    fn search_commands(&self, ws: &str, words: &str) -> Vec<String> {
        vec![format!("bd -C {ws} list --all --json --title-contains \"{words}\""), format!("bd -C {ws} search \"{words}\"")]
    }
    fn depends_command(&self, ws: &str, id: &str, blocker: &str) -> String {
        format!("bd -C {ws} dep add {id} {blocker}")
    }
    fn write_command(&self, ws: &str, id: &str, w: &Write) -> String {
        // a placeholder in an instruction (`<text>`) shows where the quotes go; the ID needs none
        let quote = |s: String| if s.contains(char::is_whitespace) || (s.starts_with('<') && s != id) { format!("\"{s}\"") } else { s };
        format!("bd -C {ws} {}", write_args(id, w).into_iter().map(quote).collect::<Vec<_>>().join(" "))
    }
    /// All of `bd`: the coordinator uses it directly (`mu help requests`, `new-work`, `workers`, and weekly maintenance).
    fn coordinator_may(&self, _args: &[String]) -> bool {
        true
    }
    fn agent_commands(&self) -> &'static [&'static str] {
        &["bd", "command bd"]
    }
    /// npm installs `bd` for Windows also as `bd.cmd`, and a shell profile may send `bd` there. cmd.exe ends the command
    /// at the first line break: that text is cut, the options after it are dropped, and bd reports success.
    fn loses_text(&self, call: &mu_core::shell::Call) -> Option<&'static str> {
        let program = call.program.replace('\\', "/").to_ascii_lowercase();
        // `command bd`, bd.exe or a path to `bd` never go through bd.cmd
        if !(program == "bd" && !call.direct || program.ends_with("bd.cmd")) {
            return None;
        }
        if call.args.iter().any(|a| a.line_break) {
            return Some(CUT);
        }
        let filled_in = |a: Option<&mu_core::shell::Arg>| a.is_some_and(|a| a.computed);
        let text = call.args.iter().enumerate().any(|(i, a)| match a.text.split_once('=') {
            Some((flag, _)) if TEXT_FLAGS.contains(&flag) => a.computed,
            _ => TEXT_FLAGS.contains(&a.text.as_str()) && filled_in(call.args.get(i + 1)),
        });
        // bd comment <id> <text>, bd comments add <id> <text>
        let comment = call.args.iter().position(|a| a.text == "comment" || a.text == "add").is_some_and(|i| filled_in(call.args.get(i + 2)));
        (text || comment).then_some(MAY_CUT)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_command_line() {
        let t = NewTask { title: "Do it", description: Some("why"), acceptance: Some("done when"), labels: &["x"], metadata: json!({"model": "m"}), ..Default::default() };
        let a = BEADS.create_record("C:/w/p", &t);
        // stored in the action journal: a repeat is recognised by it
        assert_eq!(a, json!(["-C", "C:/w/p", "create", "Do it", "-t", "task", "-l", "x", "-d", "why", "--acceptance", "done when", "--metadata", "{\"model\":\"m\"}", "--silent"]));
        let child = NewTask { parent: Some("p-1"), inherit_labels: true, ..t.clone() };
        assert_eq!(
            BEADS.create_record("C:/w/p", &child),
            json!(["-C", "C:/w/p", "create", "Do it", "-t", "task", "-l", "x", "-d", "why", "--acceptance", "done when", "--parent", "p-1", "--metadata", "{\"model\":\"m\"}", "--silent"])
        );
        let b = create_args("w", &NewTask { title: "T", parent: Some("p-1"), due: Some("2026-12-24"), metadata: json!({}), ..Default::default() });
        assert_eq!(b, ["-C", "w", "create", "T", "-t", "task", "--parent", "p-1", "--due", "2026-12-24", "--no-inherit-labels", "--metadata", "{}", "--silent"]);
    }

    /// Keeps each call and answers it.
    struct Kept(std::cell::RefCell<Vec<String>>, &'static str);
    impl Cli for Kept {
        fn run(&self, cwd: Option<&Path>, args: &[&str]) -> Result<String, String> {
            self.0.borrow_mut().push(format!("{}bd {}", cwd.map(|d| format!("[{}] ", d.display())).unwrap_or_default(), args.join("|")));
            Ok(self.1.into())
        }
        fn user(&self, _: &str) -> Result<String, String> {
            Ok("ann".into())
        }
    }
    fn kept(answer: &'static str) -> Beads<Kept> {
        Beads(Kept(Default::default(), answer))
    }

    #[test]
    fn what_is_run_for_each_call() {
        let b = kept("[{\"id\": \"p-1\"}]");
        assert_eq!(b.show("C:/w", "p-1").unwrap().unwrap().id, "p-1");
        assert_eq!(b.list("C:/w").unwrap().len(), 1);
        b.comments("C:/w", "p-1").unwrap();
        b.write("C:/w", "p-1", &Write::Update(Update { note: Some("a b".into()), remove_labels: vec!["review-ready".into()], ..Default::default() })).unwrap();
        b.write("C:/w", "p-1", &Write::Update(Update { note: Some("n".into()), assign: true, ..Default::default() })).unwrap();
        b.write("C:/w", "p-1", &Write::Reopen).unwrap();
        b.write("C:/w", "p-1", &Write::Comment("c d".into())).unwrap();
        b.write("C:/w", "p-1", &Write::WaitFor("p-2".into())).unwrap();
        b.write("C:/w", "p-1", &Write::Close("Done.".into())).unwrap();
        assert_eq!(
            *b.0 .0.borrow(),
            [
                "bd -C|C:/w|show|p-1|--json",
                "bd -C|C:/w|list|--json|--all|--limit|0",
                "bd -C|C:/w|comments|p-1|--json",
                "bd -C|C:/w|update|p-1|--remove-label|review-ready|--append-notes|a b",
                "bd -C|C:/w|update|p-1|--append-notes|n|-a|ann|--if-assignee|",
                "bd -C|C:/w|reopen|p-1",
                "bd -C|C:/w|comments|add|p-1|c d",
                "bd -C|C:/w|dep|add|p-1|p-2",
                "bd -C|C:/w|close|p-1|-r|Done.",
            ]
        );
        let new = kept("p-9\n");
        assert_eq!(new.create("C:/w", &NewTask { title: "T", metadata: json!({}), ..Default::default() }).unwrap(), "p-9");
        assert_eq!(*new.0 .0.borrow(), ["bd -C|C:/w|create|T|-t|task|--metadata|{}|--silent|-a|ann"]);
        assert!(kept("\n").create("C:/w", &NewTask::default()).unwrap_err().contains("printed no id"));
    }

    #[test]
    fn a_database_is_found_and_set_up_in_its_folder() {
        let d = std::env::temp_dir().join(format!("mu-beads-{}-{}", module_path!().replace("::", "-"), std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let ws = d.to_str().unwrap();
        let b = kept("old\n");
        assert_eq!(b.existing(ws), Ok(None));
        assert!(b.0 .0.borrow().is_empty(), "nothing is run for a folder without one");
        let (add, import) = (Setup { prefix: "new-proj", import: false, stealth: false }, Setup { prefix: "pl", import: true, stealth: true });
        b.setup(ws, &add).unwrap();
        b.setup(ws, &import).unwrap();
        std::fs::create_dir_all(d.join(".beads")).unwrap();
        assert_eq!(b.existing(ws), Ok(Some("old".into())));
        assert_eq!(
            *b.0 .0.borrow(),
            [
                format!("[{ws}] bd init|--prefix|new-proj|--non-interactive|--quiet"),
                format!("[{ws}] bd init|--prefix|pl|--non-interactive|--quiet|--skip-agents|--skip-hooks|--stealth"),
                format!("bd -C|{ws}|config|get|issue_prefix"),
            ]
        );
        assert_eq!(b.setup_step("C:/w", &add), "bd init --prefix new-proj --non-interactive --quiet (in C:/w)");
        assert!(kept("").existing(ws).unwrap_err().contains("gave no prefix"), "it is there, but cannot be read");
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn write_command_lines() {
        let all = Write::Update(Update {
            status: Some("in_progress"),
            metadata: vec![("a".into(), "1".into()), ("b".into(), "x y".into())],
            add_labels: vec!["new".into()],
            remove_labels: vec!["old".into()],
            note: Some("n".into()),
            ..Default::default()
        });
        assert_eq!(write_args("p-1", &all).join("|"), "update|p-1|-s|in_progress|--set-metadata|a=1|--set-metadata|b=x y|--remove-label|old|--add-label|new|--append-notes|n");
        assert_eq!(BEADS.write_command("C:/w", "p-1", &Write::Comment("User: a b".into())), "bd -C C:/w comments add p-1 \"User: a b\"");
        assert_eq!(write_args("p-1", &Write::Close("Done.".into())), ["close", "p-1", "-r", "Done."]);
        assert_eq!(write_args("p-1", &Write::Reopen), ["reopen", "p-1"]);
    }

    /// chief#109, chief#136
    #[test]
    fn a_text_bd_cmd_would_cut_is_refused() {
        let why = |line: &str| mu_core::shell::calls(line).iter().find_map(|c| BEADS.loses_text(c));
        for line in [
            "bd -C C:/w update p-1 --append-notes \"one\ntwo\" --add-label x",
            "cd /w && bd create T -d 'one\ntwo'",
            "id=$(bd create T --description=$'one\\ntwo')",
            "bd.cmd comments add p-1 \"one\ntwo\"",
            "command /c/npm/bd.cmd close p-1 -r \"one\ntwo\"",
            "bd update p-1 --append-notes \"$(cat <<'EOF'\none\ntwo\nEOF\n)\"",
        ] {
            assert_eq!(why(line), Some(CUT), "{line}");
        }
        for line in ["bd update p-1 --append-notes \"$(cat notes.txt)\"", "bd close p-1 --reason=\"$why\"", "bd comments add p-1 \"$text\""] {
            assert_eq!(why(line), Some(MAY_CUT), "{line}");
        }
        for line in [
            "bd update p-1 --append-notes \"one line\"",
            "command bd update p-1 --append-notes \"one\ntwo\"",
            "/c/npm/bd update p-1 --append-notes \"one\ntwo\"",
            "bd.exe update p-1 --append-notes \"$(cat notes.txt)\"",
            "bd -C \"$ws\" show \"$id\" --json",
            "bd dep add \"$id\" p-2",
            "bd comments $id --json",
            "bd update p-1 --body-file - <<'EOF'\none\nbd create \"two\nEOF",
            "bd show p-1\nbd show p-2",
        ] {
            assert_eq!(why(line), None, "{line}");
        }
    }

    #[test]
    fn only_blocking_links_hold_a_task_up() {
        // as bd 1.3.4 prints them
        let list = json!({"id": "p-2", "dependencies": [{"issue_id": "p-2", "depends_on_id": "p-1", "type": "blocks"}, {"issue_id": "p-2", "depends_on_id": "p-9", "type": "parent-child"}, {"issue_id": "p-2", "depends_on_id": "p-3", "type": "related"}]});
        let show = json!({"id": "p-2", "dependencies": [{"id": "p-1", "status": "open", "dependency_type": "blocks"}, {"id": "p-9", "dependency_type": "parent-child"}]});
        assert_eq!((task(&list, "").blocked_by, task(&show, "").blocked_by), (vec!["p-1".to_string()], vec!["p-1".to_string()]));
    }

    /// chief-ap6: a `bd` that prints nothing has not said "none".
    #[test]
    fn printing_nothing_is_an_error_never_an_empty_list() {
        struct Says(&'static str);
        impl Cli for Says {
            fn run(&self, _: Option<&Path>, _: &[&str]) -> Result<String, String> {
                Ok(self.0.into())
            }
            fn user(&self, _: &str) -> Result<String, String> {
                Err("nobody".into())
            }
        }
        for silent in [Beads(Says("")), Beads(Says(" \n"))] {
            for e in [silent.list("w").unwrap_err(), silent.show("w", "p-1").unwrap_err(), silent.comments("w", "p-1").unwrap_err()] {
                assert!(e.contains("bd printed nothing") && e.contains("unknown"), "{e}");
            }
        }
        let none = Beads(Says("[]\n"));
        assert_eq!((none.list("w"), none.show("w", "p-1"), none.comments("w", "p-1").map(|c| c.len())), (Ok(vec![]), Ok(None), Ok(0)));
    }

    #[test]
    fn who_has_a_task() {
        let list = "[{\"id\": \"p-1\", \"assignee\": \"ann\"}, {\"id\": \"p-2\", \"assignee\": \"bob\"}, {\"id\": \"p-3\", \"assignee\": \"\"}, {\"id\": \"p-4\"}]";
        let who = |t: Vec<Task>| t.into_iter().map(|t| t.assignee).collect::<Vec<_>>();
        let bobs = || Assignee::Other("bob".into());
        assert_eq!(who(kept(list).list("w").unwrap()), [Assignee::User, bobs(), Assignee::Nobody, Assignee::Nobody]);
        struct Unknown(&'static str);
        impl Cli for Unknown {
            fn run(&self, _: Option<&Path>, _: &[&str]) -> Result<String, String> {
                Ok(self.0.into())
            }
            fn user(&self, _: &str) -> Result<String, String> {
                Err("nobody".into())
            }
        }
        let b = Beads(Unknown(list));
        assert_eq!(who(b.list("w").unwrap()), [Assignee::Other("ann".into()), bobs(), Assignee::Nobody, Assignee::Nobody], "never taken for the user's");
        assert!(b.create("w", &NewTask::default()).is_err() && b.write("w", "p-4", &Write::Update(Update { assign: true, ..Default::default() })).is_err());
    }

    #[test]
    fn missing_fields_stay_empty() {
        let t = task(&json!({"id": "p-1", "parent": "", "labels": null}), "");
        assert_eq!((t.id.as_str(), t.parent, t.labels.len(), t.updated_at, t.metadata), ("p-1", None, 0, None, Value::Null));
    }
}
