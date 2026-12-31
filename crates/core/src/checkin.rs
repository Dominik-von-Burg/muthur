//! The check-in data (`mu status` extras), the briefing (`mu briefing`) and the session start (`mu startup`). Both print
//! what is recorded; what to do with it is MUTHUR's to decide.
use crate::agent_cli::SessionRef;
use crate::agents::{self, Agents};
use crate::cmd;
use crate::ledger::{self, Request};
use crate::status::{self, state_dir, Ctx};
use crate::tasks::Waits;
use crate::text;
use serde_json::{json, Value};
use std::path::Path;

/// Weekly maintenance is due from Friday on when the last summary is older than this.
const MAINTENANCE_SECS: u64 = 6 * 86400;

/// The repo of MUTHUR's own source: `mu_repo` in projects.yaml, else the repo the release was built from (its build sets
/// MU_REPO), else none.
pub fn mu_repo(cfg: &Value) -> Option<String> {
    cfg["mu_repo"].as_str().map(str::trim).filter(|s| !s.is_empty()).map(String::from).or_else(|| option_env!("MU_REPO").filter(|s| s.contains('/')).map(String::from))
}

fn short(text: &str, n: usize) -> String {
    let one: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() > n {
        format!("{}...", one.chars().take(n.saturating_sub(3)).collect::<String>())
    } else {
        one
    }
}

fn req_json(r: &Request) -> Value {
    json!({"id": r.id, "kind": r.kind, "ref": r.reference, "project": r.project, "task": r.task, "phase": r.phase.key(), "status": r.status(), "response": short(&r.response, 120)})
}

/// It failed and the user did not dismiss it.
fn failed(r: &Request) -> bool {
    r.phase == ledger::Phase::Failed && !r.cleared()
}

/// The requests MUTHUR or a worker still has (recorded, notified), those that failed and the starts that wait for a slot.
pub fn responses(all: &[Request]) -> Value {
    let of = |f: fn(&Request) -> bool| all.iter().filter(|r| f(r)).map(req_json).collect::<Vec<_>>();
    json!({"pending": of(Request::to_handle), "failed": of(failed), "waiting_for_slot": of(|r| r.waits_for_slot() && !r.cleared())})
}

/// state/maintenance-summary.md: its first line, its age and whether the weekly pass is due (Friday or later, and the
/// summary is missing or older than six days).
pub fn maintenance(home: &Path, ctx: &Ctx) -> Value {
    let p = state_dir(home).join("maintenance-summary.md");
    let age = std::fs::metadata(&p).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).map(|d| d.as_secs());
    let first = std::fs::read_to_string(&p).ok().and_then(|t| t.lines().map(str::trim).find(|l| !l.is_empty()).map(|l| short(l, 200)));
    let weekday = ctx.now.to_zoned(ctx.local.clone()).weekday().to_monday_zero_offset();
    json!({"last_summary": first, "age_days": age.map(|a| a / 86400), "due": weekday >= 4 && age.is_none_or(|a| a > MAINTENANCE_SECS)})
}

/// MUTHUR's own repo: its open PRs as the MUTHUR session last reported them (the core never reads the code host;
/// workflow issues are what the MUTHUR session lists itself).
fn mu_repo_info(home: &Path, repo: &str) -> Value {
    let prs = match ledger::load(home) {
        Ok(actions) => Value::Array(
            actions
                .iter()
                .filter(|r| r.is_merge_request() && r.phase == ledger::Phase::Awaiting)
                .filter_map(|r| {
                    let (name, n) = crate::pr::split_spec(&r.reference).ok()?;
                    name.eq_ignore_ascii_case(repo).then(|| json!({"number":n.parse::<u64>().unwrap_or(0),"spec":r.reference}))
                })
                .collect(),
        ),
        Err(e) => json!({"error": short(&e,300)}),
    };
    json!({"repo": repo, "prs": prs})
}

/// Everything a check-in needs beyond the tasks of each project: workers and their problems (`mu agent list`),
/// The user's responses still to relay, MUTHUR's repo, learnings, maintenance and a pending handoff. `only`: the workers of
/// this project, when `readings` hold no other.
pub fn extras(ctx: &Ctx, cli: &Agents, readings: &status::Readings, only: Option<&str>) -> Value {
    json!({
        "workers": agents::list_from(cli, ctx, readings, only).unwrap_or_else(|e| json!({"error": e})),
        "responses": ledger::load(&ctx.home).map_or_else(|e| json!({"error": e}), |all| responses(&all)),
        "mu_repo": mu_repo(&ctx.cfg).map(|r| mu_repo_info(&ctx.home, &r)),
        "learnings": crate::learn::counts(&ctx.home).unwrap_or_else(|e| json!({"error": e})),
        "maintenance": maintenance(&ctx.home, ctx),
        "handoff": state_dir(&ctx.home).join("handoff.md").is_file(),
    })
}

// ---- briefing ----

/// A briefing: what concerns the user, and what is with MUTHUR.
#[derive(Debug, Default)]
pub struct Briefing {
    pub text: String,
    pub for_mu: Vec<String>,
}

fn arr(v: &Value) -> impl Iterator<Item = &Value> {
    v.as_array().into_iter().flatten()
}

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or("")
}

/// Build the briefing from `mu status` output. A pull request is named only: the user reviews it in the app.
pub fn build(st: &Value) -> Briefing {
    let mut b = Briefing::default();
    let (mut questions, mut reviews, mut blockers, mut attention, mut due) = (vec![], vec![], vec![], vec![], vec![]);
    let (mut done, mut new, mut queued) = (0, 0, 0);
    let projects: Vec<(&String, &Value)> = st["projects"].as_object().into_iter().flatten().collect();
    let pending: Vec<&Value> = arr(&st["responses"]["pending"]).collect();
    let mut seen_prs: Vec<String> = vec![];
    // projects of which something could not be read: never "nothing" while there is one
    let mut unread: Vec<&str> = arr(&st["workers"]["unread"]).filter_map(Value::as_str).collect();
    let mut pr_line = |reference: &str, task: Option<&str>| -> Option<String> {
        if seen_prs.iter().any(|p| p == reference) {
            return None;
        }
        seen_prs.push(reference.to_string());
        let who = task.map(|t| format!(" · {t}")).unwrap_or_default();
        Some(format!("- **{reference}**{who}"))
    };
    for q in arr(&st["questions"]) {
        let options = crate::inbox::parse_options(&q["options"]);
        let mut l = format!("- **{}** · {}: {}", s(q, "ref"), s(q, "project"), s(q, "title"));
        if let Some(ctx) = s(q, "context").lines().map(str::trim).find(|l| !l.is_empty()) {
            l += &format!("\n  {}", short(ctx, 240));
        }
        let files: Vec<String> = crate::ask::files::parse(q).into_iter().map(|f| f.name).collect();
        if !files.is_empty() {
            l += &format!("\n  To look at (in the app): {}.", files.join("; "));
        }
        if !options.is_empty() {
            let opts: Vec<String> = options.iter().map(|(k, lbl)| format!("{k}) {lbl}")).collect();
            l += &format!("\n  Options: {}.", opts.join("; "));
        }
        if let Some((k, lbl)) = options.iter().find(|(k, _)| q["recommended"] == k.as_str()) {
            l += &format!(" Recommend: {k} ({lbl}).");
        }
        if let Some(t) = q["task_title"].as_str() {
            l += &format!(" Waiting on it: {} ({t}).", s(q, "task"));
        }
        questions.push(l);
    }
    for (pid, p) in &projects {
        if let Some(e) = p["error"].as_str() {
            b.for_mu.push(format!("{pid}: its tasks could not be read: {}", short(e, 200)));
            unread.push(pid);
            continue;
        }
        if p["issues_missing"] == true && p["issues_error"].is_string() {
            b.for_mu.push(format!("{pid}: its issues could not be read: {}", short(s(p, "issues_error"), 200)));
            unread.push(pid);
        }
        for t in arr(&p["review_ready"]) {
            let id = s(t, "id");
            match t["pr"].as_str() {
                Some(r) => {
                    if let Some(l) = pr_line(r, Some(id)) {
                        reviews.push(l);
                    }
                }
                None => b.for_mu.push(format!("{id} ({pid}) is review-ready but names no PR.")),
            }
        }
        // what is recorded is no blocker of the user's: a question and a review have their own section, the rest is not theirs
        for t in arr(&p["blocked"]).filter(|t| t["mu"] == true && t["waits"].is_null()) {
            blockers.push(format!("- **{}** · {pid}: {}: {}", s(t, "id"), s(t, "title"), short(t["last_note"].as_str().unwrap_or("waiting, no note"), 200)));
        }
        for t in arr(&p["stalled"]).filter(|t| t["mu"] == true && t["waits"].is_null()) {
            blockers.push(format!("- **{}** · {pid}: {}: stalled, no update for 3 days or more", s(t, "id"), s(t, "title")));
        }
        for t in arr(&p["attention"]).filter(|t| t["waits"]["on"] != "day") {
            attention.push(format!("- **{}** · {pid}: {}", s(t, "id"), s(t, "title")));
        }
        for d in arr(&p["due"]) {
            let (day, time) = (s(d, "due").get(..10).unwrap_or(""), s(d, "due").get(11..16).unwrap_or(""));
            let state = if d["running"] == true {
                format!("running ({})", s(d, "issue_id"))
            } else if d["overdue"] == true {
                "overdue, not started".into()
            } else {
                "not started".into()
            };
            let missed: Vec<&str> = arr(&d["missed"]).filter_map(Value::as_str).collect();
            let missed = if missed.is_empty() { String::new() } else { format!("; missed {}", missed.join(", ")) };
            due.push(format!("- {pid}: {} due {day} {time}: {state}{missed}", s(d, "title")));
        }
        done += arr(&p["closed_since"]).filter(|t| t["mu"] == true).count();
        new += arr(&p["created_since"]).count();
        queued += arr(&p["mu_tasks"]).filter(|t| t["queued"] == true || t["waits"]["on"] == "slot").count();
    }
    let repo = &st["mu_repo"];
    if let Some(r) = repo["repo"].as_str() {
        for pr in arr(&repo["prs"]) {
            let reference = format!("{r}#{}", pr["number"]);
            if let Some(l) = pr_line(&reference, None) {
                reviews.push(l);
            }
        }
        if let Some(e) = repo["prs"]["error"].as_str() {
            b.for_mu.push(format!("Could not read MUTHUR's PR view: {}", short(e, 200)));
        }
    }
    let workers = &st["workers"];
    for e in arr(&workers["errors"]) {
        let pid = s(e, "project");
        // only what the project's own entry above does not already say
        if arr(&workers["unread"]).any(|p| p == pid) && st["projects"][pid]["error"].is_null() {
            b.for_mu.push(format!("{pid}: {}. Its workers were not checked and keep running.", short(s(e, "error"), 200)));
        }
    }
    for pb in arr(&workers["problems"]) {
        let (kind, task, pid) = (s(pb, "kind"), s(pb, "task"), s(pb, "project"));
        match kind {
            "waiting_permission" | "refused" => blockers.push(format!("- **{task}** · {pid}: {}", s(pb, "detail"))),
            "dead" if arr(&st["projects"][pid]["mu_tasks"]).any(|t| t["id"] == task && !t["waits"].is_null()) => {}
            "dead" => blockers.push(format!("- **{task}** · {pid}: in progress but no worker is running")),
            // the project's read error is already in this list
            "unchecked" => {}
            _ => b.for_mu.push(problem_line(pb)),
        }
    }
    for a in arr(&workers["agents"]).filter(|a| a["live"] == "idle" && a["task_status"] == "in_progress") {
        b.for_mu.push(format!("{} ({}) has an idle worker and is still in progress.", s(a, "task"), s(a, "project")));
    }
    if let Some(e) = workers["error"].as_str() {
        b.for_mu.push(format!("Workers could not be read: {}", short(e, 200)));
    }
    for r in arr(&st["reminders"]) {
        let over = if r["overdue"] == true { ", overdue" } else { "" };
        let proj = r["project"].as_str().map(|p| format!("{p}: ")).unwrap_or_default();
        due.push(format!("- {proj}Reminder: {} (due {}{over})", s(r, "what"), s(r, "next_due")));
    }
    if !pending.is_empty() {
        let ids: Vec<String> = pending.iter().map(|r| format!("{} ({} {})", s(r, "id"), s(r, "kind"), r["task"].as_str().unwrap_or(s(r, "ref")))).collect();
        b.for_mu.insert(0, format!("Answered, not resolved: {}.", ids.join(", ")));
    }
    if st["maintenance"]["due"] == true {
        b.for_mu.push("Weekly maintenance is due.".into());
    }
    let since = st["since"].as_str().unwrap_or("");

    let mut t = format!("# Briefing {}\nSince last briefing ({since}): {done} done, {new} new, {} PRs ready\n", s(st, "generated_at"), reviews.len());
    let sections = [("Questions", &questions), ("PR reviews", &reviews), ("Waiting", &blockers), ("Attention", &attention)];
    unread.sort();
    unread.dedup();
    if !unread.is_empty() {
        t += &format!("\nCould not read the tasks of {}: what waits for you there is unknown.\n", unread.join(", "));
    }
    if sections.iter().all(|(_, v)| v.is_empty()) {
        if unread.is_empty() {
            t += "\nNothing needs you right now.\n";
        }
    } else {
        t += "\n## Needs you\n";
        for (h, v) in sections.iter().filter(|(_, v)| !v.is_empty()) {
            t += &format!("### {h}\n{}\n", v.join("\n"));
        }
    }
    if !due.is_empty() {
        t += &format!("\n## Due soon\n{}\n", due.join("\n"));
    }
    if queued > 0 {
        t += &format!("\nQueued: {queued}\n");
    }
    b.text = t;
    b
}

/// state/last-briefing.md: `Briefing-at:` (read by mu status for "since last briefing") and the briefing.
pub fn saved_text(generated_at: &str, b: &Briefing) -> String {
    format!("Briefing-at: {generated_at}\n\n{}", b.text)
}

/// state/last-briefing.md as it is saved; "" before the first one.
pub(crate) fn last_briefing(home: &Path) -> Result<std::sync::Arc<String>, String> {
    crate::store::read(&state_dir(home).join("last-briefing.md"), |t| Ok(t.unwrap_or_default().to_string()))
}

/// `mu briefing`.
pub fn briefing(c: &cmd::Briefing) -> Result<Value, String> {
    let st = status::run(&cmd::Status { since: c.since.clone(), fresh: c.fresh, ..Default::default() })?;
    let mut b = build(&st);
    if let Some(e) = st["responses"]["error"].as_str() {
        b.for_mu.push(format!("The user's responses and approvals could not be read: {}", short(e, 200)));
    }
    b.for_mu.extend(arr(&st["read"]["old"]).filter_map(Value::as_str).map(String::from));
    // the next window starts where this one could see: a task that closed after its project was read is in the next briefing
    let from = Some(s(&st["read"], "tasks_at")).filter(|t| !t.is_empty()).unwrap_or(s(&st, "generated_at"));
    let saved = if c.dry_run {
        None
    } else {
        let p = state_dir(&status::find_home()).join("last-briefing.md");
        let text = saved_text(from, &b);
        crate::store::save(&p, text.clone(), text.as_bytes())?;
        Some(p.display().to_string())
    };
    if c.json {
        return Ok(json!({"briefing": b.text, "for_mu": b.for_mu, "saved": saved, "read": st["read"]}));
    }
    let mut out = b.text.clone();
    if !b.for_mu.is_empty() {
        out += "\n## With MUTHUR\n";
    }
    for l in &b.for_mu {
        out += &format!("- {l}\n");
    }
    out += &match saved {
        Some(p) => format!("Saved {p}.\n"),
        None => "Not saved (--dry-run).\n".into(),
    };
    Ok(Value::String(status::with_age(&out, &st["read"])))
}

// ---- startup ----

/// One worker problem as `mu agent list` reports it.
fn problem_line(pb: &Value) -> String {
    let (kind, task, pid) = (s(pb, "kind"), s(pb, "task"), s(pb, "project"));
    let who = if task.is_empty() { String::new() } else { format!(" {task} ({pid})") };
    format!("Worker problem {kind}{who}: {}.", s(pb, "detail").trim_end_matches('.'))
}

/// One unfinished task of MUTHUR's, from `mu status` (`mu_tasks`).
fn task_line(pid: &str, t: &Value) -> String {
    let mut l = format!("{} ({pid}) {}: {}", s(t, "id"), s(t, "title"), s(t, "state"));
    if let Some(w) = t["worker"].as_str() {
        l += &format!(", worker {w}");
    }
    let q = &t["queue"];
    if q["ready"] == true {
        l += &format!(", queued #{}", q["pos"]);
    } else if let Some(why) = q["reason"].as_str() {
        l += &format!(", on hold: {}", short(why, 160));
    } else if q.is_object() {
        l += ", on hold";
    }
    let waits = crate::tasks::waits_of(t);
    if let Some(what) = waits.as_ref().and_then(Waits::elsewhere) {
        l += &format!(", waits {}", short(&what, 160));
    }
    if waits == Some(Waits::Question) {
        l += ", asks the user";
    }
    if let Some(pr) = t["pr"].as_str() {
        l += &format!(", PR {pr}{}", if waits == Some(Waits::Review) { " ready for review" } else { "" });
    }
    l
}

/// What `mu startup` did and what failed. `dry`: only what it would do.
#[derive(Default)]
struct Cleanup {
    dry: bool,
    done: Vec<String>,
    failed: Vec<String>,
}
impl Cleanup {
    /// Stop `what`, a session that may not go on; `why`: the reason in the report.
    fn stop(&mut self, what: &str, why: &str, stop: impl FnOnce() -> Result<(), String>) {
        if self.dry {
            return self.done.push(format!("would stop {what}: {why}"));
        }
        match stop() {
            Ok(()) => self.done.push(format!("stopped {what}: {why}")),
            Err(e) => self.failed.push(format!("Stopping {what} failed: {}", e.trim().trim_start_matches('\u{2}'))),
        }
    }
}

/// `mu startup`: cleans up after the previous session, then says what is recorded.
fn startup_with(cli: &Agents<'static>, ctx: &Ctx, dry: bool) -> Result<Value, String> {
    let home = &ctx.home;
    let mut out = Cleanup { dry, ..Default::default() };
    let mut problems_left: Vec<String> = vec![];
    out.failed.extend(crate::config::unknown_keys(&ctx.cfg).into_iter().chain(crate::provider::problems(&ctx.cfg)).map(|(says, fix)| format!("{says}. Tell the user; {fix}")));
    let shutdown = ledger::mu_state(home)["shutdown"].clone();
    let closing = shutdown == agents::closing::CLOSING;
    if closing {
        out.failed.push("The user is closing the app: no worker starts.".into());
    } else if shutdown == "requested" {
        out.failed.push("A shutdown is in progress, begun before this session: no worker starts.".into());
    } else if !dry {
        ledger::set_mu_state(home, |m| drop(m.insert("shutdown".into(), json!(""))))?;
        out.done.push("shutdown flag cleared: workers may be started again".into());
    }
    if !dry && !closing {
        // one that did not end when MUTHUR closed runs like any other
        agents::closing::unmark_running(cli, home)?;
    }
    let mut readings = status::read(ctx, &status::projects(ctx), Some(cli));
    let list = agents::list_from(cli, ctx, &readings, None)?;
    let mut touched: Vec<&str> = vec![];
    let started = |id: &str| arr(&list["agents"]).find(|a| a["session_id"] == id).and_then(|a| a["started_at"].as_str()).unwrap_or("").to_string();
    let mut stopped_tasks: Vec<String> = vec![];
    let mut unchecked: Vec<String> = vec![];
    // stop orphans and duplicates before restarting: a restart counts the live workers against max_parallel
    let mut problems: Vec<&Value> = arr(&list["problems"]).collect();
    problems.sort_by_key(|pb| s(pb, "kind") == "not_started");
    for pb in problems {
        let (kind, pid, task, sid) = (s(pb, "kind"), s(pb, "project"), s(pb, "task"), s(pb, "session_id"));
        // a project whose tasks could not be read: no worker of it is stopped or restarted, whatever else looks wrong
        if ["orphan", "duplicate", "not_started"].contains(&kind) && arr(&list["unread"]).any(|p| p == pid) {
            unchecked.push(format!("{task} ({pid})"));
            continue;
        }
        if ["orphan", "duplicate", "not_started", "duplicate_mu"].contains(&kind) {
            touched.push(pid);
        }
        match kind {
            "orphan" if !stopped_tasks.contains(&format!("{pid}:{task}")) => {
                stopped_tasks.push(format!("{pid}:{task}"));
                out.stop(&format!("orphan worker {task} ({pid})"), "its task is closed or does not exist", || agents::stop_task(cli, ctx, pid, task, "orphan at mu startup"));
            }
            "duplicate" => {
                let mut ids: Vec<&str> = sid.split(',').filter(|x| !x.is_empty()).collect();
                ids.sort_by_key(|id| std::cmp::Reverse(started(id)));
                for old in ids.iter().skip(1) {
                    out.stop(&format!("duplicate worker {old} of {task} ({pid})"), "only the newest goes on", || agents::stop_session(cli, ctx, old, "duplicate at mu startup"));
                }
            }
            "not_started" => {
                if dry {
                    out.done.push(format!("would restart {task} ({pid}): its worker never began its prompt"));
                } else {
                    let a = agents::StartArgs { project: pid, task, note: None, model: None, effort: None, replace: true, restart: true };
                    match agents::start_with(cli, ctx, &a) {
                        Ok(v) if v["waiting"] == true => out.done.push(format!("{task} ({pid}): its worker never began its prompt; the new start is {}", s(&v, "reason"))),
                        Ok(_) => out.done.push(format!("restarted {task} ({pid}): its worker never began its prompt")),
                        Err(e) => out.failed.push(format!("Restarting {task} ({pid}) failed: {}", e.trim_start_matches('\u{2}'))),
                    }
                }
            }
            "unchecked" => unchecked.push(format!("{task} ({pid})")),
            "duplicate_mu" => {
                let current = crate::sessions::mu(home).ok().flatten().map(|c| c.session_id).unwrap_or_default();
                let live = agents::live_map(cli).unwrap_or_default();
                for id in sid.split(',').filter(|x| !x.is_empty() && *x != current) {
                    match live.get(id) {
                        Some(l) if l.kind == "background" && !l.short_id.is_empty() && !current.is_empty() => {
                            out.stop(&format!("the second MUTHUR session {} (background)", l.short_id), "only one session may be named muthur", || {
                                let agent = cli.get(l.agent).ok_or("unknown agent CLI")?;
                                agent.stop(&SessionRef { session_id: &l.session_id, short_id: &l.short_id }).map_err(String::from)
                            });
                        }
                        _ => problems_left
                            .push(format!("Another session is named muthur (session {}): workers' messages may reach it until the user closes that terminal.", id.chars().take(8).collect::<String>())),
                    }
                }
            }
            "orphan" => {}
            _ => problems_left.push(problem_line(pb)),
        }
    }
    if !unchecked.is_empty() {
        unchecked.sort();
        unchecked.dedup();
        out.failed.push(format!("Not checked and left running, their project's tasks could not be read: the workers of {}.", unchecked.join(", ")));
    }
    if !dry {
        crate::action::recover(home)?;
    }
    // what the cleanup stopped and restarted shows as it is now
    if !dry && !touched.is_empty() {
        let changed: Vec<&Value> = status::projects(ctx).into_iter().filter(|p| p["id"].as_str().is_some_and(|id| touched.contains(&id))).collect();
        let again = status::read(ctx, &changed, Some(cli));
        readings.projects.extend(again.projects);
        readings.sessions = again.sessions;
    }
    let st = status::put_together(ctx, &cmd::Status::default(), &readings)?;
    let (mut tasks, mut errors) = (vec![], arr(&list["errors"]).cloned().collect::<Vec<_>>());
    for (pid, p) in st["projects"].as_object().into_iter().flatten() {
        if let Some(e) = p["error"].as_str().or(p["issues_error"].as_str()) {
            if !arr(&list["errors"]).any(|x| x["project"] == pid.as_str()) {
                errors.push(json!({"project": pid, "error": short(e, 200)}));
            }
        }
        tasks.extend(arr(&p["mu_tasks"]).map(|t| task_line(pid, t)));
    }
    let all = ledger::load(home)?;
    let what = |r: &Request| format!("{} ({} {})", r.id, r.kind, r.task.as_deref().unwrap_or(&r.reference));
    let asked = |r: &Request| if r.on_decision() { format!("{}: {}", what(r), text(&r.subject["title"])) } else { what(r) };
    let questions: Vec<String> = all.iter().filter(|r| r.phase == ledger::Phase::Awaiting).map(asked).collect();
    let answered: Vec<String> = all.iter().filter(|r| r.to_handle()).map(|r| format!("{}: {}", what(r), short(&r.response, 120))).collect();
    let broken: Vec<String> = all.iter().filter(|r| failed(r)).map(|r| format!("{}: {}", what(r), short(&r.result_note, 160))).collect();
    let handoff_path = state_dir(home).join("handoff.md");
    let handoff = std::fs::read_to_string(&handoff_path).ok().filter(|t| !t.trim().is_empty());
    if handoff.is_some() && !dry {
        // consumed once: a later start must not act on it again
        std::fs::rename(&handoff_path, state_dir(home).join("handoff.last.md")).map_err(|e| format!("cannot move {}: {e}", handoff_path.display()))?;
        out.done.push("read state/handoff.md (moved to state/handoff.last.md)".into());
    }
    let running = arr(&list["agents"]).filter(|a| a["alive"] == true).count();
    Ok(json!({"done": out.done, "failed": out.failed, "tasks": tasks, "questions": questions, "answered": answered, "failed_requests": broken,
        "stopped_by_closing": agents::closing::lines(home, list["agents"].as_array().map_or(&[], Vec::as_slice)), "workers_running": running, "problems": problems_left, "handoff": handoff, "errors": errors}))
}

fn startup_text(v: &Value) -> String {
    let mut out = String::from("MUTHUR startup\n");
    let list = |out: &mut String, head: &str, k: &str| {
        let items: Vec<&str> = arr(&v[k]).filter_map(Value::as_str).collect();
        if !items.is_empty() {
            *out += &format!("{head}:\n");
            for i in items {
                *out += &format!("- {i}\n");
            }
        }
    };
    list(&mut out, "Done", "done");
    list(&mut out, "Recovery", "failed");
    for e in arr(&v["errors"]) {
        out += &format!("Error reading {}: {}\n", s(e, "project"), s(e, "error"));
    }
    list(&mut out, "Unfinished tasks", "tasks");
    list(&mut out, "Waiting for the user", "questions");
    list(&mut out, "Answered, not resolved", "answered");
    list(&mut out, "Failed requests", "failed_requests");
    if let Some(n) = v["workers_running"].as_u64() {
        out += &format!("Workers running: {n}\n");
    }
    list(&mut out, "Workers stopped when MUTHUR was closed", "stopped_by_closing");
    list(&mut out, "Worker problems", "problems");
    if let Some(h) = v["handoff"].as_str() {
        out += &format!("\nHandoff from the previous MUTHUR session:\n{}\n", h.trim_end());
    }
    out
}

/// Startup without a registry changes nothing: with no projects known, every running worker would count as an orphan.
fn startup_lost(lost: &str) -> Value {
    json!({
        "done": [],
        "failed": [
            lost,
            "Nothing was cleaned up, and pending requests and a handoff wait for the next mu startup. Restoring is the user's decision: mu config restore --dry-run shows the copy, mu config restore takes it, mu config restore --empty starts without projects.",
        ],
        "projects_lost": true,
        "errors": [],
    })
}

/// `mu startup`.
pub fn startup(c: &cmd::Startup) -> Result<Value, String> {
    if let Some(lost) = status::projects_lost(&status::find_home()) {
        let v = startup_lost(&lost);
        return Ok(if c.json { v } else { Value::String(startup_text(&v)) });
    }
    let ctx = status::load()?;
    let v = startup_with(&Agents::in_use(&ctx.home, &ctx.cfg), &ctx, c.dry_run)?;
    Ok(if c.json { v } else { Value::String(startup_text(&v)) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::Timestamp;

    fn req(id: &str, phase: ledger::Phase) -> Request {
        Request {
            id: id.into(),
            kind: "decision".into(),
            reference: "p-1".into(),
            project: "p".into(),
            task: Some("p-1".into()),
            response: "User: B".into(),
            recorded_at: "2026-12-17T08:00:00Z".into(),
            phase,
            ..Default::default()
        }
    }

    #[test]
    fn responses_split_open_and_failed() {
        use ledger::Phase::*;
        let dismissed = Request { binding: json!({crate::action::CLEARED: "2026-12-17T09:00:00Z"}), ..req("r5", Failed) };
        let v = responses(&[req("r1", Open), req("r2", Failed), req("r3", Done), req("r4", Awaiting), dismissed]);
        let ids = |k: &str| arr(&v[k]).map(|r| s(r, "id").to_string()).collect::<Vec<_>>();
        assert_eq!((ids("pending"), ids("failed")), (vec!["r1".to_string()], vec!["r2".to_string()]));
    }

    fn sample() -> Value {
        json!({
            "generated_at": "2026-12-17T09:00:00-06:00", "since": "2026-12-16T09:00:00-06:00",
            "projects": {
                "p": {
                    "review_ready": [{"id": "p-2", "pr": "o/r#5", "approval": null}, {"id": "p-3", "pr": null}],
                    "blocked": [{"id": "p-4", "title": "Upload", "mu": true, "last_note": "waits for access"}, {"id": "p-9", "title": "Not ours", "mu": false}],
                    "stalled": [], "attention": [{"id": "p-5", "title": "Jira intake"}],
                    "due": [{"title": "Morning check", "due": "2026-12-17T08:00:00-06:00", "overdue": true, "missed": ["2026-12-16"], "running": false}],
                    "other_open": [{"id": "p-6"}],
                    "closed_since": [{"id": "p-7", "mu": true}, {"id": "p-8", "mu": false}],
                    "created_since": [{"id": "p-d1"}],
                    "mu_tasks": [{"id": "p-10", "state": "open", "queued": true}]
                },
                "broken": {"error": "bd failed"}
            },
            "questions": [
                {"ref": "r1", "project": "p", "task": "p-1", "task_title": "Page refresh", "title": "Keep both pages?", "context": "The refresh can keep the old page or replace it.\nMore.",
                 "options": [{"key": "A", "label": "keep both"}, {"key": "B", "label": "replace"}], "recommended": "A"},
                {"ref": "r2", "project": "p", "task": "p-1", "title": "What should happen with each item?", "context": "See notes"}
            ],
            "reminders": [{"what": "Send report", "next_due": "2026-12-18", "overdue": false, "project": null}],
            "responses": {"pending": [{"id": "r9", "kind": "decision", "ref": "p-1", "task": "p-1"}], "failed": []},
            "workers": {"agents": [], "problems": [{"kind": "waiting_permission", "project": "p", "task": "p-11", "session_id": "s", "detail": crate::permit::PROMPT_SENTENCE}]},
            "mu_repo": {"repo": "o/muthur", "issues": [{"number": 3, "title": "New problem", "createdAt": "2026-12-16T20:00:00Z"}, {"number": 1, "title": "Old", "createdAt": "2026-12-01T00:00:00Z"}],
                "prs": [{"number": 7}]},
            "maintenance": {"due": true}
        })
    }

    #[test]
    fn briefing_has_the_fixed_format() {
        let b = build(&sample());
        let t = &b.text;
        assert!(t.starts_with("# Briefing 2026-12-17T09:00:00-06:00\nSince last briefing (2026-12-16T09:00:00-06:00): 1 done, 1 new, 2 PRs ready\n"), "{t}");
        let order = ["## Needs you", "### Questions", "### PR reviews", "### Waiting", "### Attention", "## Due soon", "Queued: 1"];
        let pos: Vec<usize> = order.iter().map(|h| t.find(h).unwrap_or_else(|| panic!("{h} missing in\n{t}"))).collect();
        assert!(pos.windows(2).all(|w| w[0] < w[1]), "{t}");
        assert!(
            t.contains(
                "- **r1** · p: Keep both pages?\n  The refresh can keep the old page or replace it.\n  Options: A) keep both; B) replace. Recommend: A (keep both). Waiting on it: p-1 (Page refresh)."
            ),
            "{t}"
        );
        assert!(t.contains("- **r2** · p: What should happen with each item?"), "every open question is named: {t}");
        assert!(t.contains("- **o/r#5** · p-2\n"), "{t}");
        assert!(t.contains("- **o/muthur#7**\n"), "{t}");
        assert!(t.contains("- **p-4** · p: Upload: waits for access") && !t.contains("p-9"), "{t}");
        assert!(
            t.contains(
                "- **p-11** · p: its worker waits for your answer to a permission prompt: Allow or Deny under Needs you in the app, or answer in the worker's own terminal. MUTHUR cannot give it"
            ),
            "{t}"
        );
        assert!(t.contains("- p: Morning check due 2026-12-17 08:00: overdue, not started; missed 2026-12-16"), "{t}");
        assert!(t.contains("- Reminder: Send report (due 2026-12-18)"), "{t}");
        assert!(!t.contains("New problem"), "workflow issues are the MUTHUR session's own gh issue list");
        let fc = b.for_mu.join("\n");
        assert!(b.for_mu[0].starts_with("Answered, not resolved: r9"), "{fc}");
        assert!(fc.contains("p-3 (p) is review-ready but names no PR"), "{fc}");
        assert!(fc.contains("broken: its tasks could not be read"), "{fc}");
        assert!(fc.contains("Weekly maintenance is due"), "{fc}");
        let saved = saved_text("2026-12-17T09:00:00-06:00", &b);
        assert!(saved.starts_with("Briefing-at: 2026-12-17T09:00:00-06:00\n\n# Briefing"));
    }

    #[test]
    fn empty_briefing_says_nothing_needs_him() {
        let st = json!({"generated_at": "g", "since": "s", "projects": {"p": {}}});
        let b = build(&st);
        assert!(b.text.contains("Nothing needs you right now.") && !b.text.contains("## Needs you"), "{}", b.text);
        assert!(b.for_mu.is_empty());
    }

    #[test]
    fn mu_repo_from_config_first() {
        assert_eq!(mu_repo(&json!({"mu_repo": " o/muthur "})).as_deref(), Some("o/muthur"));
    }

    use crate::claude_adapter::{ClaudeCode, Cli};
    struct Fake(Vec<Value>);
    impl Cli for Fake {
        fn agents(&self) -> Result<Vec<Value>, String> {
            Ok(self.0.clone())
        }
        fn launch(&self, _: &Path, _: &[String]) -> Result<String, String> {
            Err("not in this test".into())
        }
        fn stop(&self, _: &str) -> Result<(), String> {
            Ok(())
        }
    }

    #[test]
    fn startup_clears_shutdown_and_consumes_the_handoff() {
        if std::env::var("MU_STATE_DIR").is_ok_and(|s| !s.is_empty()) {
            return;
        }
        let home = std::env::temp_dir().join(format!("mu-startup-{}", std::process::id()));
        std::fs::remove_dir_all(&home).ok();
        std::fs::create_dir_all(state_dir(&home)).unwrap();
        ledger::set_mu_state(&home, |m| {
            m.insert("shutdown".into(), json!("ready"));
        })
        .unwrap();
        std::fs::write(state_dir(&home).join("handoff.md"), "Promised the user the PR list.\n").unwrap();
        ledger::record(&home, "decision", "p-1", "p", Some("p-1"), "User: A", None).unwrap();
        let ctx = Ctx { home: home.clone(), cfg: json!({"projects": []}), local: jiff::tz::TimeZone::UTC, now: Timestamp::now(), by: Default::default() };

        let none = Agents::new(vec![Box::leak(Box::new(ClaudeCode(Fake(vec![]))))]);
        let dry = startup_with(&none, &ctx, true).unwrap();
        assert_eq!(ledger::mu_state(&home)["shutdown"], "ready", "dry run changes nothing");
        assert!(state_dir(&home).join("handoff.md").is_file());
        assert_eq!(dry["handoff"], "Promised the user the PR list.\n");

        let v = startup_with(&none, &ctx, false).unwrap();
        assert_eq!(ledger::mu_state(&home)["shutdown"], "");
        assert!(!state_dir(&home).join("handoff.md").exists() && state_dir(&home).join("handoff.last.md").is_file());
        let text = startup_text(&v);
        assert!(text.contains("Answered, not resolved:\n- r1 (decision p-1): User: A"), "{text}");
        assert!(text.contains("Handoff from the previous MUTHUR session:\nPromised the user the PR list."), "{text}");
        assert!(text.contains("Workers running: 0\n"), "{text}");

        let again = startup_with(&none, &ctx, false).unwrap();
        assert!(again["handoff"].is_null(), "the handoff is acted on once");
        std::fs::remove_dir_all(&home).ok();
    }
}
