//! MUTHUR's instructions that name a provider: the coordinator's topics (`mu help <topic> [<project>]`). What a
//! worker is told is its start prompt (`agents::start::build_prompt`). The texts are in `cmd::help`; every `{key}`
//! in them is a command or a wording that comes from the project's agent CLI, code host or task system, so another provider brings its own.
use crate::agent_cli::AgentCli;
use crate::cmd::{self, help};
use crate::code_host::CodeHost;
use crate::task_system::{TaskDb, TaskSystem, Update, Write};
use crate::{adapters, pr, refuse, status};
use serde_json::Value;

/// Who fills in the wording, and for which task.
struct Fill<'a> {
    /// Runs the worker; its wording also says how MUTHUR reaches it.
    agent: &'a dyn AgentCli,
    host: &'a dyn CodeHost,
    tasks: &'a dyn TaskSystem,
    ws: &'a str,
    id: &'a str,
    /// The coordinator's CLI does not tell it when a worker stops: MUTHUR does (`watch::worker_stopped`).
    told: bool,
}

impl Fill<'_> {
    fn apply(&self, text: &str) -> String {
        let (a, h, t, ws, id) = (self.agent.wording(), self.host, self.tasks, self.ws, self.id);
        let code = |s: String| format!("`{s}`");
        let write = |w: Write| t.write_command(ws, id, &w);
        let words = [
            ("agent", self.agent.name().to_string()),
            ("models", a.models.into()),
            ("model_help", a.model_help.into()),
            ("send", a.send.into()),
            ("idle_notice", if self.told { "nothing to do, MUTHUR tells you each time a worker's turn ends".into() } else { a.idle_notice.into() }),
            ("attach", a.attach.into()),
            ("trust", self.agent.trust_help(ws)),
            ("host", h.name().into()),
            ("task_search", t.search_commands(ws, "<keyword>").into_iter().map(code).collect::<Vec<_>>().join(" and ")),
            ("task_depends", code(t.depends_command(ws, id, "<blocker>"))),
            ("task_show", code(t.show_command(ws, id))),
            ("task_note", code(write(Write::Update(Update { note: Some("<text>".into()), ..Default::default() })))),
            ("task_close", code(write(Write::Close("<reason for the user>".into())))),
        ];
        words.iter().fold(text.replace("\r\n", "\n"), |s, (k, v)| s.replace(&format!("{{{k}}}"), v)).trim_end().to_string()
    }
}

/// `mu help <topic> [<project>]`: the topic in the words of the project's providers, or in those of the default ones.
pub fn run(c: &cmd::Help) -> Result<Value, String> {
    let name = c.topic.as_deref().unwrap_or("");
    let text = help::topic(name).ok_or_else(|| refuse(format!("unknown command '{name}' - run mu --help")))?;
    let repo = status::load().ok().and_then(|c| crate::checkin::mu_repo(&c.cfg));
    let text = cmd::platform::named(text);
    let text = repo.map_or_else(|| text.to_string(), |r| text.replace("<mu_repo>", &r));
    Ok(Value::String(render(&text, c.project.as_deref())? + "\n"))
}

fn told() -> bool {
    !crate::coordinator::cli(&status::find_home()).hook_wakes()
}

fn render(text: &str, project: Option<&str>) -> Result<String, String> {
    let Some(id) = project else {
        let cfg = status::load().map(|c| c.cfg).unwrap_or_default();
        let f = Fill { agent: crate::provider::agent_in_use(&cfg), host: adapters::default_host(), tasks: adapters::default_task_system(), ws: "<workspace>", id: "<id>", told: told() };
        let others = adapters::hosts_in_use(&cfg).len() > 1 || crate::sources::in_use().len() > 1;
        return Ok(f.apply(text) + if others { "\nNot every project uses these commands: add the project's id to this command to get its own." } else { "" });
    };
    let cfg = status::load()?.cfg;
    let p = cfg["projects"].as_array().into_iter().flatten().find(|p| p["id"] == id).ok_or_else(|| refuse(format!("no project '{id}' in projects.yaml")))?;
    let db = TaskDb::of(&cfg, p)?;
    let words = Fill { agent: crate::provider::chosen_agent(&cfg)?, host: host_of(p), tasks: db.system, ws: &db.ws, id: "<id>", told: told() }.apply(text);
    // the tasks others can write are read and changed with other commands
    let public = db.others.iter().find(|(s, _)| s.program() == crate::issue::PROGRAM);
    Ok(words
        + &public.map_or_else(String::new, |(s, place)| {
            format!("\n\nThis project also has tasks from {} ({place}). For those, use the same steps with `mu issue` (mu issue --help) instead of the task commands above.", s.name())
        }))
}

/// How MUTHUR reaches the running worker of a task, for the end of a sentence.
pub fn reach(worker: &dyn AgentCli) -> String {
    if worker.abilities().messages {
        format!("{} it", worker.wording().message)
    } else {
        format!("wait until it is parked or stops: {} cannot receive messages while it runs", worker.name())
    }
}

/// How MUTHUR passes something on to a parked worker whose CLI can resume it.
pub fn wake(project: &str, task: &str) -> String {
    format!("mu agent start {project} {task} --note \"<the message>\"")
}

fn host_of(p: &Value) -> &'static dyn CodeHost {
    pr::project_repo(p).map_or_else(adapters::default_host, |r| r.host)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `{key}` left in a text.
    fn unfilled(s: &str) -> Option<&str> {
        s.split('{').skip(1).filter_map(|r| r.split_once('}')).map(|(k, _)| k).find(|k| !k.is_empty() && k.chars().all(|c| c.is_ascii_lowercase() || c == '_'))
    }

    #[test]
    fn topics_are_short_and_complete() {
        for (n, _, text) in help::GUIDES {
            let t = render(text, None).unwrap();
            assert_eq!(unfilled(&t), None, "{n}");
            assert!(t.len() < 4500, "{n}: {}", t.len());
        }
    }
}
