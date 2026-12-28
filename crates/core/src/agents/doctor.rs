//! `mu doctor`: can this machine run MUTHUR workers (agent CLIs, trust, tools).
use super::*;

pub(super) fn check(name: &str, ok: bool, detail: impl Into<String>, fix: &str) -> Value {
    json!({"name": name, "ok": ok, "detail": detail.into(), "fix": if ok { "" } else { fix }})
}

pub fn doctor(agents: &Agents, ctx: &Ctx) -> Value {
    let mut c = vec![];
    let (health, live) = std::thread::scope(|s| {
        let live = s.spawn(|| live_map(agents));
        let health: Vec<_> = agents.iter().map(|a| s.spawn(move || a.health())).collect();
        (health.into_iter().filter_map(|h| h.join().ok()).flatten().collect::<Vec<_>>(), live.join())
    });
    c.extend(health.into_iter().map(|h| check(&h.name, h.ok, h.detail, &h.fix)));
    if let Ok(Ok(live)) = live {
        // chief#66: workers' messages to MUTHUR need exactly one live session named muthur
        let named: Vec<String> = live_mu(&live).iter().map(|l| format!("{} ({})", if l.short_id.is_empty() { &l.session_id } else { &l.short_id }, l.kind)).collect();
        c.push(check(
            "one MUTHUR",
            named.len() <= 1,
            if named.is_empty() { "no live session named muthur".to_string() } else { named.join(", ") },
            "more than one live session is named muthur: close the extra one, or restart MUTHUR from mu-app, which stops the others",
        ));
    }
    let tasks = crate::sources::in_use();
    for t in tasks.iter().map(|t| t.program()).filter(|t| *t != crate::issue::PROGRAM).chain(crate::adapters::hosts_in_use(&ctx.cfg).iter().map(|h| h.program())).chain(["git"]) {
        match crate::resolve(t) {
            Ok((p, _)) => c.push(check(t, true, p.display().to_string(), "")),
            Err(e) => c.push(check(t, false, e, &format!("install {t} and put it on PATH"))),
        }
    }
    let dir = state_dir(&ctx.home);
    let probe = dir.join(".doctor-write-test");
    let writable = std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(&probe, b"x")).is_ok();
    std::fs::remove_file(&probe).ok();
    let lost = crate::status::projects_lost(&ctx.home);
    c.push(check(
        "projects.yaml",
        lost.is_none(),
        lost.unwrap_or_else(|| ctx.home.join("projects.yaml").display().to_string()),
        "ask the user, then: mu config restore (mu config restore --dry-run shows what comes back)",
    ));
    c.push(check("state folder", writable, dir.display().to_string(), "make the folder writable or set MU_STATE_DIR"));
    let workers = match agents.chosen(ctx) {
        Ok(a) => a,
        Err(e) => {
            c.push(check("agent provider", false, e.trim_start_matches('\u{2}'), "mu config set mu.agent_provider <id>"));
            crate::provider::agent_in_use(&ctx.cfg)
        }
    };
    for p in ctx.cfg["projects"].as_array().into_iter().flatten() {
        let (id, ws) = (p["id"].as_str().unwrap_or(""), p["workspace"].as_str().unwrap_or(""));
        let name = format!("trust {id}");
        if !Path::new(ws).is_dir() {
            c.push(check(&name, false, format!("{ws} does not exist"), &format!("fix the workspace path of {id} in projects.yaml")));
            continue;
        }
        match workers.trusted_by(ws) {
            Some(why) => c.push(check(&name, true, why, "")),
            None => c.push(check(&name, false, format!("{ws} is not trusted by {}", workers.name()), &workers.trust_help(ws))),
        }
    }
    c.extend(crate::config::unknown_keys(&ctx.cfg).into_iter().map(|(says, fix)| check("unknown setting", false, says, &fix)));
    c.extend(crate::provider::problems(&ctx.cfg).into_iter().map(|(says, fix)| check("provider settings", false, says, &fix)));
    c.extend(pr_repo_checks(ctx));
    let attach = state_dir(&ctx.home).join("attachments");
    let home = ctx.home.to_string_lossy().into_owned();
    match workers.trusted_by(&attach.to_string_lossy()) {
        Some(why) => c.push(check("trust attachments", true, why, "")),
        None => c.push(check("trust attachments", false, format!("{} is not trusted, so workers start without access to the user's attachments", attach.display()), &workers.trust_help(&home))),
    }
    let ok = c.iter().all(|x| x["ok"] == true);
    json!({"ok": ok, "checks": c})
}

/// One check per project with pull requests: its host still calls the repo that. A renamed or transferred repo redirects,
/// so the host's tool keeps working while approvals and merge methods no longer find the project.
fn pr_repo_checks(ctx: &Ctx) -> Vec<Value> {
    let repos: Vec<(&str, crate::pr::ProjectRepo)> = ctx.cfg["projects"].as_array().into_iter().flatten().filter_map(|p| Some((p["id"].as_str().unwrap_or(""), crate::pr::project_repo(p)?))).collect();
    std::thread::scope(|s| {
        let handles: Vec<_> = repos
            .iter()
            .map(|(id, r)| {
                s.spawn(move || {
                    let (name, host) = (format!("pr repo {id}"), r.host);
                    let (repo, branch) = (crate::pr::host_of(&r.repo).map_or(r.repo.as_str(), |(_, bare)| bare), r.branch.as_deref().unwrap_or("<branch>"));
                    match host.current_repo(repo) {
                        Err(e) => check(&name, false, format!("{repo}: {e}"), &format!("check `{} auth status` and the pr setting of this project", host.program())),
                        Ok(now) if !now.eq_ignore_ascii_case(repo) => {
                            check(&name, false, format!("{repo} is now {now} on {}", host.name()), &format!("mu config set --project {id} pr \"{} {now} {branch}\"", host.id()))
                        }
                        Ok(_) => check(&name, true, repo, ""),
                    }
                })
            })
            .collect();
        handles.into_iter().filter_map(|h| h.join().ok()).collect()
    })
}
