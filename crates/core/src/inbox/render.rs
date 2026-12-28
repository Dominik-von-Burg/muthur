//! The text and JSON views of the inbox (`mu inbox`, `mu inbox --json`).
use super::{groups, Inbox, Item, Kind};
use crate::tasks::{MuTask, OtherTask};
use serde_json::{json, Value};

/// Human-readable inbox (what `mu inbox` prints without --json).
pub fn render_text(ib: &Inbox) -> String {
    let [q, a, p] = ib.counts();
    // first, so that nothing below is taken for the whole picture
    let mut out = unknown_text(ib);
    if ib.items.is_empty() {
        out += match (ib.unread.is_empty(), ib.actions.is_empty()) {
            (false, _) => "Inbox: nothing from the projects that could be read.\n",
            (true, true) => "Inbox is empty: nothing is waiting for the user.\n",
            (true, false) => "Actions in progress\n",
        };
        out += &action_text(ib);
        out += &tasks_text(ib);
        out += &done_text(ib);
        return out + &warnings_text(ib);
    }
    out += &format!("Inbox: {} items ({q} question, {a} approval, {p} pr-review)\n", ib.items.len());
    for g in groups(&ib.items) {
        out += &if g.project.is_empty() { format!("\n== {} ==\n", g.title) } else { format!("\n== {} ({}) ==\n", g.title, g.project) };
        for it in g.items {
            out += &item_text(it);
        }
    }
    out + &action_text(ib) + &tasks_text(ib) + &done_text(ib) + &warnings_text(ib)
}

/// MUTHUR tasks one line each, then the Backlog as counts per project (the full list is in --json, other_open).
fn tasks_text(ib: &Inbox) -> String {
    let mut out = String::new();
    if !ib.tasks.is_empty() {
        out += &format!("\nMUTHUR tasks ({}):\n", ib.tasks.len());
        for t in &ib.tasks {
            out += &format!("  {} ({}): {} - {}{}\n", t.id, t.project, t.title, t.label(), if t.pr.is_empty() { String::new() } else { format!(" ({})", t.pr) });
        }
    }
    let n: usize = ib.other.iter().map(|(_, l)| l.len()).sum();
    if n > 0 {
        let per: Vec<String> = ib.other.iter().map(|(p, l)| format!("{p} {}", l.len())).collect();
        out += &format!(
            "\nBacklog (open in the projects, not MUTHUR's): {n} tasks ({}). List: mu inbox --json (other_open). Adopt: mu respond <ref> --adopt; drop: mu respond <ref> --drop [reason]\n",
            per.join(", ")
        );
    }
    out
}

fn item_text(it: &Item) -> String {
    let mut out = String::new();
    {
        out += &format!("\n[{}] {} ({}): {}\n", it.kind.name(), it.reference, it.project, it.title);
        for l in it.context.lines().filter(|l| !l.trim().is_empty()) {
            out += &format!("    {}\n", l.trim_end());
        }
        for f in &it.files {
            out += &match &f.url {
                Some(u) => format!("    link: {} - {u}\n", f.name),
                None => format!("    file: {} - {}\n", f.name, f.path),
            };
            if let Some(n) = f.notice(f.state) {
                out += &format!("      {}: {n}\n", serde_json::to_value(f.state).unwrap_or_default().as_str().unwrap_or("").to_uppercase());
            }
        }
        match it.kind {
            Kind::PrReview => {
                out += &format!("    PR {}  {}\n", it.pr.as_deref().unwrap_or(""), it.url);
                if !it.head_sha.is_empty() {
                    out += &format!("    head {}\n", it.head_sha);
                }
                // the core does not read the code host: the head and base come from the review the user approved
                out += &format!("    approve (the reviewed head and base): mu respond {} --approve --sha <sha40> --base <branch>\n", it.pr.as_deref().unwrap_or(&it.reference));
                if it.task.is_some() {
                    out += &format!("    reject / the user's own words: mu respond {} --reject [text] | --comment <text>\n", it.reference);
                }
            }
            Kind::Approval => {
                out += &format!("    mu respond {0} --approve | --reject [text] | --comment <text>\n", it.reference);
            }
            Kind::Question => {
                for (k, l) in &it.options {
                    out += &format!("    {k}) {l}{}\n", if it.recommended.as_deref() == Some(k) { "  (recommended)" } else { "" });
                }
                let how = if it.options.is_empty() { "<answer>".to_string() } else { format!("<{}|answer>", it.options.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>().join("|")) };
                out += &format!("    mu respond {} {how}\n", it.reference);
                if it.recommended.is_some() {
                    out += &format!("    approve recommended: mu respond {} --approve\n", it.reference);
                }
            }
        }
    }
    out
}

fn done_text(ib: &Inbox) -> String {
    let mut out = String::new();
    if !ib.done.is_empty() {
        out += &format!("\nTo verify ({}; accept: mu respond <ref> --accept, or mu respond --all --accept; not happy: mu respond <ref> --rework \"<text>\"):\n", ib.done.len());
        for d in &ib.done {
            out += &format!("  {} ({}): {} - {}\n", d.id, d.project, d.title, d.message);
        }
    }
    out
}

fn action_text(ib: &Inbox) -> String {
    let mut out = String::new();
    for r in &ib.actions {
        out += &format!("{} {} {} — {} {}\n", r.id, r.reference, r.response, r.phase.label(), r.result_note);
    }
    out
}

/// What could not be read, with the reason: never "empty".
fn unknown_text(ib: &Inbox) -> String {
    let mut out = String::new();
    for (project, e) in &ib.unread {
        out += &format!("UNKNOWN {project}: its tasks could not be read ({}). What waits for the user there is unknown, not nothing: do not report this inbox as complete or empty. Read it again; mu doctor checks the tools.\n", e.trim());
    }
    out
}

fn warnings_text(ib: &Inbox) -> String {
    ib.warnings.iter().map(|w| format!("warning: {w}\n")).collect()
}

/// The item, with what became of its files.
fn item_json(it: &Item) -> Value {
    let mut v = it.to_json();
    for (i, f) in it.files.iter().enumerate().filter(|(_, f)| f.url.is_none()) {
        v["files"][i]["state"] = json!(f.state);
    }
    v
}

pub(super) fn inbox_json(ib: &Inbox) -> Value {
    let [q, a, p] = ib.counts();
    json!({"count": ib.items.len(), "by_kind": {"question": q, "approval": a, "pr-review": p},
        "items": ib.items.iter().map(item_json).collect::<Vec<_>>(),
        "actions":ib.actions.iter().map(crate::ledger::Request::to_json).collect::<Vec<_>>(),
        "done": ib.done.iter().map(crate::done::DoneItem::to_json).collect::<Vec<_>>(),
        "mu_tasks": ib.tasks.iter().map(MuTask::to_json).collect::<Vec<_>>(),
        "other_open": ib.other.iter().flat_map(|(_, l)| l.iter().map(OtherTask::to_json)).collect::<Vec<_>>(),
        "unknown": ib.unread.iter().map(|(p, e)| json!({"project": p, "error": e})).collect::<Vec<_>>(),
        "warnings": ib.warnings})
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inbox::testkit::*;

    #[test]
    fn text_rendering() {
        let ib = Inbox {
            items: vec![q_item(), pr_it(Some("web-1"))],
            actions: vec![crate::ledger::Request { reference: "web-q0".into(), ..Default::default() }],
            warnings: vec![],
            done: vec![],
            ..Inbox::default()
        };
        let t = render_text(&ib);
        assert!(t.contains("2 items (1 question, 0 approval, 1 pr-review)"));
        assert!(t.contains("B) two  (recommended)") && t.contains("mu respond r1 <A|B|answer>"));
        assert!(t.contains("approve recommended: mu respond r1 --approve"));
        assert!(t.contains(&format!("head {SHA}")) && t.contains("mu respond o/r#7 --approve --sha <sha40> --base <branch>"), "{t}");
        let unseen = Inbox { items: vec![crate::inbox::build::pr_item_in("web", Some("web-1"), None, "o/r#1", "PR", "u", "", "")], ..Inbox::default() };
        let u = render_text(&unseen);
        assert!(!u.contains("head \n") && !u.contains("--sha \n"), "no empty head or SHA in the approve hint: {u}");
        assert!(t.contains("web-q0") && render_text(&Inbox::default()).contains("empty"));
    }

    /// chief-ap6: a project that could not be read is said first, and the inbox is never called empty.
    #[test]
    fn an_unread_project_is_unknown_never_an_empty_inbox() {
        let data = json!({"projects": {"shop": {"error": "bd timed out after 120s"}, "web": {}}});
        let ib = crate::inbox::build(&data, &[], &json!({}));
        assert_eq!(ib.unread, [("shop".to_string(), "bd timed out after 120s".to_string())]);
        assert!(ib.observed.complete.iter().all(|(p, _)| p != "shop"));
        let t = render_text(&ib);
        assert!(t.starts_with("UNKNOWN shop: its tasks could not be read (bd timed out after 120s).") && !t.contains("Inbox is empty"), "{t}");
        let j = inbox_json(&ib);
        assert_eq!((&j["count"], &j["unknown"]), (&json!(0), &json!([{"project": "shop", "error": "bd timed out after 120s"}])));
        let with_items = Inbox { items: vec![q_item()], unread: ib.unread.clone(), ..Inbox::default() };
        let t = render_text(&with_items);
        assert!(t.starts_with("UNKNOWN shop") && t.contains("Inbox: 1 items"), "{t}");
    }

    #[test]
    fn files_are_listed_with_what_became_of_them() {
        let sha = "a".repeat(64);
        let mut it = approval(json!({"title": "Post it?", "digest": sha, "files": [{"name": "Summary", "path": "C:/gone/summary.md", "sha256": sha}, {"name": "Page (v2)", "url": "https://x.y/1"}]}));
        let asked = crate::desktop::Target::item(&it);
        it.files[0].state = crate::ask::files::State::Changed;
        assert_eq!(crate::desktop::Target::item(&it), asked, "a changed original is still the same question");
        let ib = Inbox { items: vec![it.clone()], ..Inbox::default() };
        let t = render_text(&ib);
        assert!(t.contains("file: Summary - C:/gone/summary.md\n      CHANGED: The file was changed") && t.contains("link: Page (v2) - https://x.y/1"), "{t}");
        let j = inbox_json(&ib);
        assert_eq!((j["items"][0]["files"][0]["state"].as_str(), j["items"][0]["files"][1]["url"].as_str()), (Some("changed"), Some("https://x.y/1")));
        it.files.pop();
        assert_ne!(crate::desktop::Target::item(&it), asked, "other files are another question");
    }

    #[test]
    fn text_shows_mu_tasks_and_other_counts() {
        let ib = Inbox {
            tasks: vec![MuTask { id: "web-1".into(), project: "web".into(), title: "Build".into(), state: crate::status::TaskState::Waiting, since: "2026-12-10".into(), ..Default::default() }],
            other: other(),
            ..Inbox::default()
        };
        let t = render_text(&ib);
        assert!(t.contains("MUTHUR tasks (1):\n  web-1 (web): Build - Waiting since 2026-12-10"), "{t}");
        assert!(t.contains("Backlog (open in the projects, not MUTHUR's): 1 tasks (web 1)"), "{t}");
        let j = inbox_json(&ib);
        assert_eq!((j["mu_tasks"][0]["label"].as_str(), j["other_open"][0]["ref"].as_str()), (Some("Waiting since 2026-12-10"), Some("web-7")));
    }

    #[test]
    fn actions_are_listed_one_per_line() {
        let req = |id: &str, reference: &str| crate::ledger::Request { id: id.into(), reference: reference.into(), response: "User: A".into(), ..Default::default() };
        let ib = Inbox { actions: vec![req("r1", "web-q1"), req("r2", "web-q2")], ..Inbox::default() };
        let t = render_text(&ib);
        assert!(t.starts_with("Actions in progress\n"), "{t}");
        assert!(!t.contains("\\n"), "no literal backslash-n: {t}");
        assert_eq!(t.lines().filter(|l| l.starts_with('r')).count(), 2, "{t}");
    }
}
