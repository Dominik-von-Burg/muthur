//! `mu project add|import`: register a project in projects.yaml. `add` creates a new folder (optionally a git repo)
//! with a task database; `import` takes an existing folder or repo, detects its remote and its task database, and creates
//! one only when it has none. How is the task system's business (`TaskSystem::existing`, `setup`). The file is written back as `mu config` writes it (config.rs).
use crate::adapters;
use crate::cmd;
use crate::config;
use crate::refuse;
use crate::status;
use crate::task_system::{Setup, TaskSystem};
use serde_json::{json, Map, Value};
use std::path::Path;

pub const METHODS: [&str; 3] = ["squash", "merge", "rebase"];
/// Concurrent workers of a project without a `max_parallel`, and what a new one gets without --max-parallel: low, each worker
/// may build and test on this computer.
pub const DEFAULT_MAX_PARALLEL: u64 = 2;

/// Runs git and sets up the task database (tests fake it).
pub trait Runner {
    fn raw(&self, name: &str, args: &[&str]) -> Result<String, String>;
    /// `TaskSystem::existing`
    fn existing(&self, sys: &dyn TaskSystem, ws: &str) -> Result<Option<String>, String> {
        sys.existing(ws)
    }
    fn setup(&self, sys: &dyn TaskSystem, ws: &str, s: &Setup) -> Result<(), String> {
        sys.setup(ws, s)
    }
}

pub struct Real;

impl Runner for Real {
    fn raw(&self, name: &str, args: &[&str]) -> Result<String, String> {
        crate::run_raw(name, args)
    }
}

/// What `add` / `import` was asked for, before anything is checked.
pub struct Req<'a> {
    pub id: &'a str,
    pub workspace: &'a str,
    pub name: Option<&'a str>,
    pub prefix: Option<&'a str>,
    pub pr: Option<&'a str>,
    pub merge_method: Option<&'a str>,
    pub max_parallel: Option<&'a str>,
    /// add: `git init` the new folder.
    pub git: bool,
    /// Keep the task database out of git.
    pub stealth: bool,
    pub dry_run: bool,
    /// Set up no task database.
    pub no_database: bool,
}

pub fn valid_key(s: &str) -> bool {
    !s.is_empty() && s.len() <= 64 && s.chars().next().is_some_and(|c| c.is_ascii_alphanumeric()) && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Forward slashes, no trailing slash (the form projects.yaml uses).
pub fn norm_path(p: &str) -> String {
    let s = crate::paths::slashes(p.trim());
    let t = s.trim_end_matches('/');
    if t.ends_with(':') || t.is_empty() {
        s
    } else {
        t.to_string()
    }
}

fn same_path(a: &str, b: &str) -> bool {
    crate::agents::norm_path(&norm_path(a)) == crate::agents::norm_path(&norm_path(b))
}

pub fn check_pr(pr: &str) -> Result<String, String> {
    let w: Vec<&str> = pr.split_whitespace().collect();
    match w.as_slice() {
        ["none"] => Ok("none".into()),
        [host, repo, _branch] if adapters::host(host).is_some_and(|h| h.valid_repo(repo)) => Ok(w.join(" ")),
        _ => Err(refuse(format!("--pr must be 'none' or {}, got '{pr}'", crate::pr::setting_forms("default-branch")))),
    }
}

/// Add `entry` at the end of the projects list (`cfg` is `config::editable`).
fn append(cfg: &mut Value, entry: Value) {
    match cfg["projects"].as_array_mut() {
        Some(a) => a.push(entry),
        None => cfg["projects"] = json!([entry]),
    }
}

/// The projects already registered: refuse a duplicate id or workspace.
fn check_unique(cfg: &Value, id: &str, ws: &str) -> Result<(), String> {
    for p in cfg["projects"].as_array().into_iter().flatten() {
        if p["id"] == id {
            return Err(refuse(format!("project {id} is already in projects.yaml - pick another id")));
        }
        if p["workspace"].as_str().is_some_and(|w| same_path(w, ws)) {
            return Err(refuse(format!("{ws} is already the workspace of project {} in projects.yaml", p["id"].as_str().unwrap_or("?"))));
        }
    }
    Ok(())
}

fn dir_is_empty(p: &Path) -> bool {
    std::fs::read_dir(p).map(|mut d| d.next().is_none()).unwrap_or(false)
}

/// Default branch of an existing repo: origin/HEAD, else the current branch, else main.
fn default_branch(r: &dyn Runner, ws: &str) -> String {
    let head = r.raw("git", &["-C", ws, "symbolic-ref", "--short", "refs/remotes/origin/HEAD"]).ok().map(|s| s.trim().trim_start_matches("origin/").to_string());
    head.filter(|s| !s.is_empty()).or_else(|| r.raw("git", &["-C", ws, "branch", "--show-current"]).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())).unwrap_or_else(|| "main".into())
}

/// `mu project add` (import = false) or `mu project import` (import = true).
pub fn register(r: &dyn Runner, home: &Path, req: &Req, import: bool) -> Result<Value, String> {
    let id = req.id.trim();
    if !valid_key(id) {
        return Err(refuse(format!("project id '{id}' must be letters, digits, - or _ (starting with a letter or digit)")));
    }
    let ws = norm_path(req.workspace);
    if !Path::new(&ws).is_absolute() || !ws.contains('/') {
        return Err(refuse(format!("--workspace must be an absolute path, got '{}'", req.workspace)));
    }
    let max_parallel = match req.max_parallel {
        None => DEFAULT_MAX_PARALLEL,
        Some(n) => n.trim().parse::<u64>().ok().filter(|n| (1..=10).contains(n)).ok_or_else(|| refuse(format!("--max-parallel must be a whole number from 1 to 10, got '{n}'")))?,
    };
    if let Some(m) = req.merge_method.filter(|m| !METHODS.contains(m)) {
        return Err(refuse(format!("--merge-method must be squash, merge or rebase, got '{m}'")));
    }
    if let Some(p) = req.prefix.filter(|p| !valid_key(p)) {
        return Err(refuse(format!("--prefix '{p}' must be letters, digits, - or _")));
    }
    let name = req.name.map(str::trim).filter(|n| !n.is_empty()).unwrap_or(id);
    if name.contains('\n') {
        return Err(refuse("--name must be one line"));
    }
    let text = config::held(home)?.text.clone();
    // refuse a file that cannot be written back before anything is created
    let cfg = config::editable(&text)?;
    check_unique(&cfg, id, &ws)?;

    let path = Path::new(&ws);
    let mut steps: Vec<String> = vec![];
    let (git, pr) = if import {
        if !path.is_dir() {
            return Err(refuse(format!("{ws} does not exist - use mu project add to create a new project")));
        }
        if req.git {
            return Err(refuse("--git is only for mu project add; an imported folder keeps its own git setup"));
        }
        let git = path.join(".git").exists();
        let detected = if git {
            r.raw("git", &["-C", &ws, "remote", "get-url", "origin"]).ok().and_then(|u| adapters::hosts().iter().find_map(|h| h.repo_of_remote(&u).map(|repo| format!("{} {repo}", h.id()))))
        } else {
            None
        };
        let pr = match req.pr {
            Some(p) => check_pr(p)?,
            None => detected.map(|repo| format!("{repo} {}", default_branch(r, &ws))).unwrap_or_else(|| "none".into()),
        };
        (git, pr)
    } else {
        if path.exists() && !(path.is_dir() && dir_is_empty(path)) {
            return Err(refuse(format!("{ws} already exists and is not an empty folder - use mu project import for an existing project")));
        }
        let pr = match req.pr {
            Some(p) => check_pr(p)?,
            None => "none".into(),
        };
        if pr != "none" && !req.git {
            return Err(refuse("a --pr with a repo needs --git (a new project without git has no pull requests)"));
        }
        (req.git, pr)
    };
    if pr != "none" && !git {
        return Err(refuse(format!("--pr {pr} needs a git repository in {ws}")));
    }
    // the database MUTHUR sets up; which systems the project has is found, never set
    let sys = adapters::default_task_system();
    // a known prefix: the existing database's own; else --prefix, else the id
    if req.no_database && (req.prefix.is_some() || req.stealth) {
        return Err(refuse("usage: --no-database excludes --prefix and --stealth: the project gets no task database"));
    }
    let existing_prefix = if import && !req.no_database { r.existing(sys, &ws)? } else { None };
    if let (Some(have), Some(want)) = (&existing_prefix, req.prefix) {
        if have != want {
            return Err(refuse(format!("{ws} already has a {} DB with prefix {have}, not {want} - leave --prefix out", sys.name())));
        }
    }
    let exists = existing_prefix.is_some();
    let prefix = existing_prefix.unwrap_or_else(|| req.prefix.unwrap_or(id).to_string());
    let setup = Setup { prefix: &prefix, import, stealth: req.stealth };

    let own = if req.no_database { Value::Null } else { json!(prefix) };
    let mut fields: Vec<(&str, Value)> = vec![("id", json!(id)), ("name", json!(name)), ("workspace", json!(ws))];
    fields.push(("pr", json!(pr)));
    if let Some(m) = req.merge_method {
        fields.push(("merge_method", json!(m)));
    }
    // MUTHUR-made worktrees need a git repo; projects without PRs work in place
    fields.push(("worktree", json!(git && pr != "none")));
    fields.push(("max_parallel", json!(max_parallel)));
    let value = Value::Object(fields.into_iter().map(|(k, v)| (k.to_string(), v)).collect::<Map<_, _>>());

    if !import {
        steps.push(format!("create folder {ws}"));
        if req.git {
            steps.push(format!("git init {ws}"));
        }
    }
    let create_db = !exists && !req.no_database;
    if create_db {
        steps.push(sys.setup_step(&ws, &setup));
    }
    steps.push(format!("add project {id} to {}", home.join("projects.yaml").display()));
    let mut then = cfg.clone();
    append(&mut then, value.clone());
    crate::provider::check_needs(&cfg, &then)?;
    let mut out = json!({"project": id, "workspace": ws, "entry": value, "task_db": {"prefix": own, "existed": exists}, "git": git, "pr": pr});
    if req.dry_run {
        out["dry_run"] = json!(true);
        out["would"] = json!(steps);
        return Ok(out);
    }

    if !import {
        std::fs::create_dir_all(path).map_err(|e| format!("cannot create {ws}: {e}"))?;
        if req.git {
            r.raw("git", &["init", "--quiet", &ws]).map_err(|e| format!("{e} - {ws} was created; delete it or run mu project import once git works"))?;
        }
    }
    if create_db {
        r.setup(sys, &ws, &setup).map_err(|e| format!("{e} - {ws} is not registered; fix {}, then run mu project import {id} --workspace {ws}", sys.program()))?;
    }
    // re-read under the lock: the file may have changed while git and the task system ran
    let _lock = status::lock(&status::state_dir(home), "projects")?;
    let text2 = config::held(home)?.text.clone();
    let mut cfg2 = config::editable(&text2)?;
    check_unique(&cfg2, id, &ws)?;
    append(&mut cfg2, value);
    let backup = config::save(home, &text2, &cfg2)?;
    out["done"] = json!(steps);
    out["backup"] = json!(backup);
    let cli = crate::provider::agent_in_use(&cfg2);
    out["next"] = json!(format!(
        "{} must trust {ws} before a worker can start there: {} (mu doctor checks). Rules for its workers belong in its own AGENTS.md; add workflows with mu config add --project ID workflows TEXT if the project needs them.",
        cli.name(),
        cli.trust_help(&ws)
    ));
    Ok(out)
}

fn usage(cmd: &str) -> String {
    refuse(format!("usage: mu project {cmd} <id> --workspace PATH - see mu project {cmd} --help"))
}

pub fn add(c: &cmd::ProjectAdd) -> Result<Value, String> {
    let (Some(id), Some(workspace)) = (c.id.as_deref(), c.workspace.as_deref()) else { return Err(usage("add")) };
    let req = Req {
        id,
        workspace,
        name: c.name.as_deref(),
        prefix: c.prefix.as_deref(),
        pr: c.pr.as_deref(),
        merge_method: c.merge_method.as_deref(),
        max_parallel: c.max_parallel.as_deref(),
        git: c.git,
        stealth: c.stealth,
        dry_run: c.dry_run,
        no_database: c.no_database,
    };
    register(&Real, &status::load()?.home, &req, false)
}

pub fn import(c: &cmd::ProjectImport) -> Result<Value, String> {
    let (Some(id), Some(workspace)) = (c.id.as_deref(), c.workspace.as_deref()) else { return Err(usage("import")) };
    let req = Req {
        id,
        workspace,
        name: c.name.as_deref(),
        prefix: c.prefix.as_deref(),
        pr: c.pr.as_deref(),
        merge_method: c.merge_method.as_deref(),
        max_parallel: c.max_parallel.as_deref(),
        git: false,
        stealth: c.stealth,
        dry_run: c.dry_run,
        no_database: c.no_database,
    };
    register(&Real, &status::load()?.home, &req, true)
}

/// `mu project setup-tasks`: a task database for a project that is registered without one.
pub fn setup_tasks(c: &cmd::ProjectSetupTasks) -> Result<Value, String> {
    let Some(id) = c.id.as_deref() else { return Err(refuse("missing <id> - see mu project setup-tasks --help")) };
    if let Some(p) = c.prefix.as_deref().filter(|p| !valid_key(p)) {
        return Err(refuse(format!("--prefix '{p}' must be letters, digits, - or _")));
    }
    let ctx = status::load()?;
    let p = ctx.cfg["projects"].as_array().into_iter().flatten().find(|p| p["id"] == id).ok_or_else(|| refuse(format!("unknown project {id}")))?;
    let ws = p["workspace"].as_str().ok_or("project has no workspace")?;
    let sys = adapters::default_task_system();
    crate::provider::check_enabled(sys, &ctx.cfg)?;
    let db = crate::task_system::TaskDb::of(&ctx.cfg, p)?;
    if !db.lost.is_empty() {
        return Err(refuse(format!("{}. A new, empty database would take its place; nothing was changed", db.lost.join("; "))));
    }
    if !std::path::Path::new(ws).is_dir() {
        return Err(refuse(format!("the folder {ws} does not exist; nothing was changed")));
    }
    if let Some(prefix) = sys.existing(ws)? {
        return Err(refuse(format!("{ws} already has a {} database (prefix {prefix}); nothing was changed", sys.name())));
    }
    let setup = Setup { prefix: c.prefix.as_deref().unwrap_or(id), import: true, stealth: c.stealth };
    let step = sys.setup_step(ws, &setup);
    let mut out = json!({"project": id, "workspace": ws, "writes": sys.setup_writes(&setup)});
    if c.dry_run {
        out["would"] = json!([step]);
    } else {
        sys.setup(ws, &setup)?;
        crate::observe::tasks_changed(ws);
        out["done"] = json!([step]);
    }
    Ok(out)
}

/// `mu project recheck`: forget what MUTHUR remembers of a project's task systems, also that one was there.
pub fn recheck(c: &cmd::ProjectRecheck) -> Result<Value, String> {
    let Some(id) = c.id.as_deref() else { return Err(refuse("missing <id> - see mu project recheck --help")) };
    let ctx = status::load()?;
    let p = ctx.cfg["projects"].as_array().into_iter().flatten().find(|p| p["id"] == id).ok_or_else(|| refuse(format!("unknown project {id}")))?;
    crate::sources::forget(id)?;
    if let Some(ws) = p["workspace"].as_str() {
        crate::observe::tasks_changed(ws);
    }
    Ok(json!({"project": id, "result": "forgotten: MUTHUR looks again"}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    const YAML: &str = "# registry\ntimezone: UTC\n\nprojects:\n  - id: a\n    workspace: C:/w/a  # note\n    workflows:\n      - keep me\n\n  # a comment\n  - id: b\n    workspace: C:/w/b\n\n# trailing\nmerge_methods:\n  o/r: merge\n";

    /// Fake git and task system: records calls; `remote` is what `git remote get-url` prints. A folder with a `.tasks` folder
    /// has a task database, with the prefix `old`.
    struct Fake {
        calls: RefCell<Vec<String>>,
        remote: Option<String>,
    }
    impl Runner for Fake {
        fn raw(&self, name: &str, args: &[&str]) -> Result<String, String> {
            let line = format!("{name} {}", args.join(" "));
            self.calls.borrow_mut().push(line.clone());
            if line.contains("remote get-url") {
                return self.remote.clone().ok_or_else(|| "no remote".into());
            }
            Ok(if line.contains("symbolic-ref") { "origin/master\n".into() } else { String::new() })
        }
        fn existing(&self, _: &dyn TaskSystem, ws: &str) -> Result<Option<String>, String> {
            Ok(Path::new(ws).join(".tasks").is_dir().then(|| "old".into()))
        }
        fn setup(&self, sys: &dyn TaskSystem, ws: &str, s: &Setup) -> Result<(), String> {
            self.calls.borrow_mut().push(set_up(sys.id(), ws, s));
            Ok(())
        }
    }

    fn set_up(sys: &str, ws: &str, s: &Setup) -> String {
        format!("{sys} in {ws}: {s:?}")
    }

    fn fake(remote: Option<&str>) -> Fake {
        Fake { calls: RefCell::new(vec![]), remote: remote.map(String::from) }
    }

    fn scratch(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("mu-project-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("home")).unwrap();
        std::fs::write(d.join("home/projects.yaml"), YAML).unwrap();
        d
    }

    fn req<'a>(id: &'a str, ws: &'a str) -> Req<'a> {
        Req { id, workspace: ws, name: None, prefix: None, pr: None, merge_method: None, max_parallel: None, git: false, stealth: false, dry_run: false, no_database: false }
    }

    fn ws_of(d: &Path, n: &str) -> String {
        norm_path(&d.join(n).display().to_string())
    }

    #[test]
    fn pr_settings() {
        assert_eq!(check_pr("github o/r main").unwrap(), "github o/r main");
        assert!(check_pr("github o main").is_err() && check_pr("gitlab o/r main").is_err());
    }

    #[test]
    fn add_creates_folder_git_and_task_database_then_registers() {
        let d = scratch("add");
        let ws = ws_of(&d, "new-proj");
        let f = fake(None);
        let mut r = req("new-proj", &ws);
        r.git = true;
        r.name = Some("New project");
        let out = register(&f, &d.join("home"), &r, false).unwrap();
        assert!(Path::new(&ws).is_dir());
        let calls = f.calls.borrow().clone();
        assert_eq!(calls[0], format!("git init --quiet {ws}"));
        assert_eq!(calls[1], set_up(adapters::default_task_system().id(), &ws, &Setup { prefix: "new-proj", import: false, stealth: false }));
        assert_eq!(out["entry"], json!({"id": "new-proj", "name": "New project", "workspace": ws, "pr": "none", "worktree": false, "max_parallel": 2}));
        let text = std::fs::read_to_string(d.join("home/projects.yaml")).unwrap();
        let ids: Vec<Value> = config::editable(&text).unwrap()["projects"].as_array().unwrap().iter().map(|p| p["id"].clone()).collect();
        assert_eq!(ids, [json!("a"), json!("b"), json!("new-proj")], "{text}");
        assert_eq!(std::fs::read_to_string(d.join("home/state/projects.yaml.bak")).unwrap(), YAML);
        // the same again is refused: id, then workspace
        assert!(register(&f, &d.join("home"), &r, false).unwrap_err().contains("already in projects.yaml"));
        let again = req("other", &ws);
        assert!(register(&f, &d.join("home"), &again, true).unwrap_err().contains("already the workspace"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn add_refuses_a_used_folder_and_dry_run_changes_nothing() {
        let d = scratch("add-refuse");
        let ws = ws_of(&d, "used");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::write(Path::new(&ws).join("f.txt"), "x").unwrap();
        let f = fake(None);
        assert!(register(&f, &d.join("home"), &req("used", &ws), false).unwrap_err().contains("mu project import"));
        let ws2 = ws_of(&d, "dry");
        let mut r = req("dry", &ws2);
        r.dry_run = true;
        let out = register(&f, &d.join("home"), &r, false).unwrap();
        assert_eq!(out["dry_run"], true);
        assert!(!Path::new(&ws2).exists() && f.calls.borrow().is_empty());
        assert_eq!(std::fs::read_to_string(d.join("home/projects.yaml")).unwrap(), YAML);
        for bad in [req("Bad id", &ws2), req("x", "relative/path"), Req { pr: Some("github o/r main"), ..req("x", &ws2) }, Req { max_parallel: Some("0"), ..req("x", &ws2) }] {
            assert!(register(&f, &d.join("home"), &bad, false).unwrap_err().starts_with('\u{2}'));
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn import_detects_github_and_an_existing_task_database() {
        let d = scratch("import");
        let ws = ws_of(&d, "repo");
        std::fs::create_dir_all(Path::new(&ws).join(".git")).unwrap();
        std::fs::create_dir_all(Path::new(&ws).join(".tasks")).unwrap();
        let f = fake(Some("https://github.com/o/repo.git\n"));
        let mut r = req("repo", &ws);
        r.merge_method = Some("squash");
        let out = register(&f, &d.join("home"), &r, true).unwrap();
        assert_eq!(out["entry"]["pr"], "github o/repo master");
        assert_eq!((out["task_db"]["prefix"].as_str(), out["entry"]["worktree"].as_bool(), out["entry"]["merge_method"].as_str()), (Some("old"), Some(true), Some("squash")));
        assert!(!f.calls.borrow().iter().any(|c| c.contains("Setup")), "an existing task database is not set up again");
        // a mismatching --prefix is refused
        let ws2 = ws_of(&d, "repo2");
        std::fs::create_dir_all(Path::new(&ws2).join(".tasks")).unwrap();
        assert!(register(&f, &d.join("home"), &Req { prefix: Some("new"), ..req("repo2", &ws2) }, true).unwrap_err().contains("prefix old"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn import_of_a_plain_folder_sets_up_tasks_without_touching_its_files() {
        let d = scratch("import-plain");
        let ws = ws_of(&d, "plain");
        std::fs::create_dir_all(&ws).unwrap();
        let f = fake(None);
        let mut r = req("plain", &ws);
        r.stealth = true;
        r.prefix = Some("pl");
        let out = register(&f, &d.join("home"), &r, true).unwrap();
        assert_eq!(f.calls.borrow().clone(), [set_up(adapters::default_task_system().id(), &ws, &Setup { prefix: "pl", import: true, stealth: true })]);
        assert_eq!((out["entry"]["pr"].as_str(), out["entry"]["worktree"].as_bool()), (Some("none"), Some(false)));
        assert!(register(&f, &d.join("home"), &req("missing", &ws_of(&d, "nope")), true).unwrap_err().contains("mu project add"));
        let _ = std::fs::remove_dir_all(&d);
    }
}
