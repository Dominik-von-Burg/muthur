//! Deliverables: files and web pages a worker registers for the user (`mu deliverable add`), kept in state/deliverables.json.
//! A file inside a git worktree is also copied to state/deliverables/<project>/<task>/ because worktrees get removed.
use crate::call::Call;
use crate::cmd;
use crate::paths;
use crate::status::{self, Ctx};
use crate::store;
use crate::task_system::TaskDb;
use crate::{exec, platform, pr, refuse, run_raw};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// Extensions that run code or open a launcher: never registered, never opened.
const BLOCKED: [&str; 27] = [
    "exe",
    "bat",
    "cmd",
    "com",
    "ps1",
    "psm1",
    "vbs",
    "vbe",
    "js",
    "jse",
    "wsf",
    "wsh",
    "msi",
    "msp",
    "scr",
    "lnk",
    "url",
    "hta",
    "cpl",
    "reg",
    "jar",
    "pif",
    "appref-ms",
    "psd1",
    "ps1xml",
    "msc",
    "gadget",
];

#[derive(Clone, Debug, PartialEq)]
pub struct Deliverable {
    pub id: String,
    pub project: String,
    pub task: String,
    pub name: String,
    pub path: PathBuf,
    pub copy: Option<PathBuf>,
    /// A web page (a wiki page, a ticket, a PR, any http/https URL): then `path` is empty and nothing is copied.
    pub url: Option<String>,
    pub registered_at: String,
}

/// How the note about a deliverable goes on after its time.
pub const NOTE: &str = "deliverable: ";

/// `<mu.exe> deliverable add`: the one command every worker gets from MUTHUR and runs without a permission prompt.
pub fn command() -> String {
    status::mu_command("deliverable add")
}

/// The pull request of a finished task as an entry of its list, unless somebody registered it.
pub fn pull_request(project: &str, task: &str, spec: &str, listed: &[&Deliverable]) -> Option<Deliverable> {
    let (repo, n) = pr::split_spec(spec).ok()?;
    let url = Some(pr::url(&repo, &n)).filter(|u| !u.is_empty())?;
    let same = |d: &&Deliverable| d.url.as_deref().and_then(pr::in_url).is_some_and(|s| s.eq_ignore_ascii_case(spec));
    (!listed.iter().any(same)).then(|| Deliverable {
        id: String::new(),
        project: project.into(),
        task: task.into(),
        name: format!("Pull request {spec}"),
        path: PathBuf::new(),
        copy: None,
        url: Some(url),
        registered_at: String::new(),
    })
}

/// True for something `mu deliverable add` treats as a web page rather than a file path.
pub fn is_url(s: &str) -> bool {
    let l = s.trim().to_ascii_lowercase();
    l.starts_with("http://") || l.starts_with("https://")
}

/// Only http(s) URLs without whitespace or control characters can be registered or opened.
pub fn check_url(s: &str) -> Result<String, String> {
    let u = s.trim();
    let bad_host = u.split_once("://").is_none_or(|(_, rest)| rest.is_empty() || rest.starts_with('/'));
    if !is_url(u) || u.chars().any(|c| c.is_whitespace() || c.is_control()) || bad_host {
        return Err(refuse(format!("{u} is not a valid http:// or https:// URL (no spaces; quote it)")));
    }
    Ok(u.to_string())
}

impl Deliverable {
    /// A web page is always there; a file only while it or its copy exists.
    pub fn exists(&self) -> bool {
        self.url.is_some() || self.best_path().is_some()
    }
    /// The registered file if it still exists, else the snapshot copy if that exists.
    pub fn best_path(&self) -> Option<PathBuf> {
        if self.url.is_some() {
            return None;
        }
        if self.task.contains('@') {
            return self.copy.as_ref().filter(|p| p.is_file()).cloned();
        }
        std::iter::once(&self.path).chain(self.copy.as_ref()).find(|p| p.is_file()).cloned()
    }
    fn to_json(&self) -> Value {
        json!({"id": self.id, "project": self.project, "task": self.task, "name": self.name, "path": paths::display(&self.path),
               "copy": self.copy.as_ref().map(|c| paths::display(c)), "url": self.url, "registered_at": self.registered_at})
    }
    fn from_json(v: &Value) -> Option<Deliverable> {
        let s = |k: &str| v[k].as_str().map(String::from);
        Some(Deliverable {
            id: s("id")?,
            project: s("project")?,
            task: s("task")?,
            name: s("name")?,
            path: PathBuf::from(s("path").unwrap_or_default()),
            copy: s("copy").map(PathBuf::from),
            url: s("url"),
            registered_at: s("registered_at").unwrap_or_default(),
        })
    }
}

fn file() -> &'static str {
    "deliverables.json"
}

/// A missing file is an empty list. A file that is there but is not a deliverables list is an error, so that
/// nobody reads it as empty and writes over it.
fn load_in(state: &Path) -> Result<Vec<Deliverable>, String> {
    let path = state.join(file());
    let held = store::read(&path, |text| {
        let Some(text) = text else { return Ok(vec![]) };
        let v: Value = serde_json::from_str(text).unwrap_or(Value::Null);
        let items = v["items"]
            .as_array()
            .ok_or_else(|| format!("{} is damaged (not a deliverables list) - left untouched; restore it from a backup, or move it away to start with an empty list", path.display()))?;
        Ok(items.iter().filter_map(Deliverable::from_json).collect::<Vec<_>>())
    })?;
    Ok(held.to_vec())
}

fn save_in(state: &Path, items: Vec<Deliverable>, durable: bool) -> Result<(), String> {
    let v = json!({"items": items.iter().map(Deliverable::to_json).collect::<Vec<_>>()});
    let bytes = serde_json::to_vec_pretty(&v).map_err(|e| e.to_string())?;
    if durable {
        store::save(&state.join(file()), items, &bytes)
    } else {
        store::later(&state.join(file()), items, bytes);
        Ok(())
    }
}

/// For display: a damaged file shows as no deliverables. Commands read with `load_in` and fail instead.
pub fn all(home: &Path) -> Vec<Deliverable> {
    load_in(&status::state_dir(home)).unwrap_or_default()
}

/// True for an extension in the blocked list (case-insensitive; trailing dots/spaces, which Windows ignores, are dropped).
pub fn is_blocked(path: &Path) -> bool {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let name = name.trim_end_matches(['.', ' ']);
    name.rsplit_once('.').is_some_and(|(_, ext)| BLOCKED.iter().chain(platform::RUNS).any(|b| ext.eq_ignore_ascii_case(b)))
}

fn safe(s: &str) -> String {
    s.chars().map(|c| if c.is_alphanumeric() || "-_.".contains(c) { c } else { '_' }).collect()
}

fn unique(dir: &Path, name: &str) -> PathBuf {
    let first = dir.join(name);
    if !first.exists() {
        return first;
    }
    let (stem, ext) = match name.rsplit_once('.').filter(|(s, _)| !s.is_empty()) {
        Some((s, e)) => (s.to_string(), format!(".{e}")),
        None => (name.to_string(), String::new()),
    };
    (2..).map(|i| dir.join(format!("{stem}-{i}{ext}"))).find(|p| !p.exists()).unwrap_or(first)
}

/// Where a deliverable may live: the main workspace, its git worktrees and extra allowed folders.
#[derive(Clone, Debug, Default)]
pub struct Roots {
    pub main: PathBuf,
    pub worktrees: Vec<PathBuf>,
    pub extra: Vec<PathBuf>,
}

/// Validate and record one deliverable. Touches neither tasks nor git, so it can be tested; `run` adds those.
pub fn register_in(state: &Path, project: &str, task: &str, name: &str, path: &Path, r: &Roots, now: &str) -> Result<Deliverable, String> {
    if name.trim().is_empty() {
        return Err(refuse("--name must not be empty"));
    }
    if path.is_dir() {
        return Err(refuse(format!("{} is a folder - register a file (zip it, or register the file inside)", paths::display(path))));
    }
    if !path.is_file() {
        return Err(refuse(format!("{} does not exist or is not a file - check the path and --cwd", paths::display(path))));
    }
    if is_blocked(path) {
        return Err(refuse(format!("{} has an executable/script/shortcut extension and cannot be a deliverable", paths::display(path))));
    }
    let real = paths::canonical(path)?;
    let canon = |p: &PathBuf| paths::canonical(p).unwrap_or_else(|_| p.clone());
    let main = canon(&r.main);
    let mut roots: Vec<(PathBuf, bool)> = vec![(main.clone(), false)]; // (root, is non-main worktree)
    roots.extend(r.worktrees.iter().map(|w| (canon(w), true)).filter(|(w, _)| *w != main));
    roots.extend(r.extra.iter().map(|e| (canon(e), false)));
    // most specific root wins: the main workspace also contains the worktrees
    let best = roots.iter().filter(|(r, _)| paths::is_within(&real, r)).max_by_key(|(r, _)| paths::display(r).len());
    let Some((_, in_worktree)) = best else {
        return Err(refuse(format!("{} is outside the project workspace, its git worktrees and MUTHUR's attachments folder", paths::display(&real))));
    };
    let _lock = status::lock(state, "deliverables")?;
    let mut items = load_in(state)?;
    let same = items.iter().position(|d| d.project == project && d.task == task && d.path == real);
    let copy = if *in_worktree || task.contains('@') {
        let dir = state.join("deliverables").join(safe(project)).join(safe(task));
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let fname = real.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "file".into());
        let target = same.and_then(|i| items[i].copy.clone()).unwrap_or_else(|| unique(&dir, &fname));
        std::fs::copy(&real, &target).map_err(|e| format!("cannot copy {} to {}: {e}", real.display(), target.display()))?;
        Some(target)
    } else {
        None
    };
    let id = match same {
        Some(i) => items[i].id.clone(),
        None => format!("d{}", items.iter().filter_map(|d| d.id.strip_prefix('d')?.parse::<u64>().ok()).max().unwrap_or(0) + 1),
    };
    let d = Deliverable { id, project: project.into(), task: task.into(), name: name.trim().into(), path: real, copy, url: None, registered_at: now.into() };
    match same {
        Some(i) => items[i] = d.clone(),
        None => items.push(d.clone()),
    }
    save_in(state, items, task.contains('@'))?;
    Ok(d)
}

/// Record a web page as a deliverable. Same task + same URL updates the name in place.
pub fn register_url_in(state: &Path, project: &str, task: &str, name: &str, url: &str, now: &str) -> Result<Deliverable, String> {
    if name.trim().is_empty() {
        return Err(refuse("--name must not be empty (give the page title, and the version if it has one)"));
    }
    let url = check_url(url)?;
    let _lock = status::lock(state, "deliverables")?;
    let mut items = load_in(state)?;
    let same = items.iter().position(|d| d.project == project && d.task == task && d.url.as_deref() == Some(url.as_str()));
    let id = match same {
        Some(i) => items[i].id.clone(),
        None => format!("d{}", items.iter().filter_map(|d| d.id.strip_prefix('d')?.parse::<u64>().ok()).max().unwrap_or(0) + 1),
    };
    let d = Deliverable { id, project: project.into(), task: task.into(), name: name.trim().into(), path: PathBuf::new(), copy: None, url: Some(url), registered_at: now.into() };
    match same {
        Some(i) => items[i] = d.clone(),
        None => items.push(d.clone()),
    }
    save_in(state, items, task.contains('@'))?;
    Ok(d)
}

/// Main workspace first, then every worktree listed by `git worktree list --porcelain` (best effort).
fn git_worktrees(ws: &str) -> Vec<PathBuf> {
    let out = run_raw("git", &["-C", ws, "worktree", "list", "--porcelain"]).unwrap_or_default();
    out.lines().filter_map(|l| l.strip_prefix("worktree ")).map(|p| paths::normalize(p, Path::new(ws))).collect()
}

fn allowed_roots(ctx: &Ctx, project: &str) -> Result<Roots, String> {
    let ws = exec::workspace(ctx, project)?;
    let main = paths::normalize(&ws, Path::new(""));
    let state = status::state_dir(&ctx.home);
    Ok(Roots { worktrees: git_worktrees(&paths::display(&main)), main, extra: vec![state.join("attachments"), state.join("deliverables")] })
}

fn blocked_msg(p: &Path) -> String {
    refuse(format!("{} has an executable/script/shortcut extension - refusing to open it", paths::display(p)))
}

/// Re-validate a stored deliverable right before opening: file exists, extension allowed, and (when projects.yaml
/// loads) still inside the project workspace, its worktrees, or MUTHUR's own state folders.
fn checked_path(d: &Deliverable) -> Result<PathBuf, String> {
    let p = d.best_path().ok_or_else(|| format!("{} no longer exists (original {} and no copy)", d.name, paths::display(&d.path)))?;
    if is_blocked(&p) {
        return Err(blocked_msg(&p));
    }
    let real = paths::canonical(&p)?;
    if is_blocked(&real) {
        return Err(blocked_msg(&real));
    }
    if let Ok(ctx) = status::load() {
        if let Ok(r) = allowed_roots(&ctx, &d.project) {
            let ok = std::iter::once(&r.main).chain(&r.worktrees).chain(&r.extra).any(|r| paths::canonical(r).map(|r| paths::is_within(&real, &r)).unwrap_or_else(|_| paths::is_within(&real, r)));
            if !ok {
                return Err(refuse(format!("{} is no longer inside the project workspace or MUTHUR's folders - not opening it", paths::display(&real))));
            }
        }
    }
    Ok(real)
}

/// Open a web page in the browser.
pub fn open_url(u: &str) -> Result<(), String> {
    let u = check_url(u)?;
    opener::open_browser(&u).map_err(|e| format!("cannot open {u} in the browser: {e}"))
}

/// Open with the default application.
pub fn open(d: &Deliverable) -> Result<(), String> {
    if let Some(u) = &d.url {
        return open_url(u);
    }
    let p = checked_path(d)?;
    opener::open(&p).map_err(|e| format!("cannot open {}: {e}", paths::display(&p)))
}

/// Show in the file manager with the file selected.
pub fn reveal(d: &Deliverable) -> Result<(), String> {
    if d.url.is_some() {
        return Err(refuse(format!("{} is a web page, not a file", d.name)));
    }
    let p = checked_path(d)?;
    opener::reveal(&p).map_err(|e| format!("cannot show {} in {}: {e}", paths::display(&p), platform::FILES))
}

/// Open a folder in the file manager. Only directories: a file path is refused, so nothing is ever executed.
pub fn open_folder(dir: &Path) -> Result<(), String> {
    let real = paths::canonical(dir)?;
    if !real.is_dir() {
        return Err(refuse(format!("{} is not a folder", paths::display(&real))));
    }
    opener::open(&real).map_err(|e| format!("cannot open {}: {e}", paths::display(&real)))
}

/// The project's tasks, after checking that `task` is one of them.
fn task_in(ctx: &Ctx, project: &str, task: &str) -> Result<TaskDb, String> {
    let db = exec::tasks(ctx, project)?;
    db.show(task).and_then(|t| t.ok_or_else(|| "no such task".into())).map_err(|e| format!("task {task} not found in {project}: {e}"))?;
    Ok(db)
}

pub fn run_add(c: &cmd::DeliverableAdd, call: &Call) -> Result<Value, String> {
    let (Some(project), Some(task), Some(path)) = (c.project.as_deref(), c.task.as_deref(), c.place.as_deref()) else {
        return Err(refuse("usage: mu deliverable add <project> <task-id> <path-or-url> --name \"...\" [--cwd DIR]"));
    };
    let ctx = status::load()?;
    let _lock = status::lock_wait(&status::state_dir(&ctx.home), "recurring", 120)?;
    let t = exec::tasks(&ctx, project)?.exactly(task)?.ok_or_else(|| refuse("Task not found"))?;
    if t.closed() && c.run.is_some() {
        return Err(refuse("The task was closed externally"));
    }
    let key = crate::rec::delivery_key(&ctx.home, project, task, c.run.as_deref(), crate::rec::is_scheduled(&t))?;
    if is_url(path) {
        let name = c.name.as_deref().map(str::trim).filter(|n| !n.is_empty()).ok_or_else(|| refuse("--name is required for a URL (the page title, and the version if it has one)"))?;
        let db = task_in(&ctx, project, task)?;
        let d = register_url_in(&status::state_dir(&ctx.home), project, &key, name, path, &exec::stamp(&ctx))?;
        let note = format!("{} {NOTE}{} - {}", exec::stamp(&ctx), d.name, d.url.as_deref().unwrap_or_default());
        db.note(task, &note).map_err(|e| format!("deliverable {} registered, but the {} note failed: {e}", d.id, db.name_for(task)))?;
        return Ok(d.to_json());
    }
    let cwd = c.cwd.as_ref().map_or_else(|| call.cwd.clone(), |d| paths::normalize(d, &call.cwd));
    let file = paths::normalize(path, &cwd);
    let name = c.name.clone().or_else(|| file.file_name().map(|n| n.to_string_lossy().into_owned())).unwrap_or_default();
    let db = task_in(&ctx, project, task)?;
    let roots = allowed_roots(&ctx, project)?;
    let d = register_in(&status::state_dir(&ctx.home), project, &key, &name, &file, &roots, &exec::stamp(&ctx))?;
    let note = format!("{} {NOTE}{} - {}", exec::stamp(&ctx), d.name, paths::display(&d.path));
    db.note(task, &note).map_err(|e| format!("deliverable {} registered, but the {} note failed: {e}", d.id, db.name_for(task)))?;
    Ok(d.to_json())
}

pub fn run_list(c: &cmd::DeliverableList) -> Result<Value, String> {
    let ctx = status::load()?;
    let mut items = load_in(&status::state_dir(&ctx.home))?;
    if let Some(t) = &c.task {
        let (p, id) = t.split_once(':').filter(|(p, i)| !p.is_empty() && !i.is_empty()).ok_or_else(|| refuse("--task must look like <project>:<id>"))?;
        items.retain(|d| d.project == p && (d.task == id || d.task.split_once('@').is_some_and(|(task, _)| task == id)));
    }
    Ok(Value::Array(
        items
            .iter()
            .map(|d| {
                let mut v = d.to_json();
                v["exists"] = json!(d.exists());
                v
            })
            .collect(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mu-deliv-{name}-{}", std::process::id()));
        std::fs::remove_dir_all(&d).ok();
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn touch(p: &Path, body: &str) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    }

    #[test]
    fn blocked_extensions() {
        for n in ["a.exe", "A.EXE", "x.Ps1", "s.cmd", "a.b.bat", "l.lnk", "w.url", "x.exe.", "x.exe ", "m.appref-ms", "j.JS"] {
            assert!(is_blocked(Path::new(n)), "{n}");
        }
        for n in ["a.pptx", "exe", "report.xlsx", "a.json", "notes.md", "x.exe.txt", "x.jsx"] {
            assert!(!is_blocked(Path::new(n)), "{n}");
        }
    }

    #[test]
    fn register_main_and_worktree() {
        let t = tmp("reg");
        let (state, ws) = (t.join("state"), t.join("ws"));
        let wt = ws.join(".claude").join("worktrees").join("p-1");
        touch(&ws.join("out").join("Präsentation Q4.pptx"), "main");
        touch(&wt.join("out").join("a b.xlsx"), "wt");
        touch(&wt.join("out").join("other").join("a b.xlsx"), "wt2");
        let roots = Roots { main: ws.clone(), worktrees: vec![wt.clone()], extra: vec![] };
        let d = register_in(&state, "p", "p-1", "Deck", &ws.join("out").join("Präsentation Q4.pptx"), &roots, "2026-01-01 10:00").unwrap();
        assert_eq!((d.id.as_str(), d.copy.is_none()), ("d1", true));
        let w = register_in(&state, "p", "p-1", " Sheet ", &wt.join("out").join("a b.xlsx"), &roots, "t").unwrap();
        assert_eq!((w.id.as_str(), w.name.as_str()), ("d2", "Sheet"));
        let c = w.copy.clone().unwrap();
        assert!(c.ends_with("a b.xlsx") && paths::is_within(&c, &state.join("deliverables")));
        assert_eq!(std::fs::read_to_string(&c).unwrap(), "wt");
        // same file name from another folder gets a unique copy name
        let w2 = register_in(&state, "p", "p-1", "Sheet 2", &wt.join("out").join("other").join("a b.xlsx"), &roots, "t").unwrap();
        assert!(w2.copy.unwrap().ends_with("a b-2.xlsx"));
        // re-registering the same file updates in place, same id and copy
        std::fs::write(wt.join("out").join("a b.xlsx"), "wt-new").unwrap();
        let again = register_in(&state, "p", "p-1", "Sheet v2", &wt.join("out").join("a b.xlsx"), &roots, "t2").unwrap();
        assert_eq!((again.id.as_str(), again.copy.as_ref()), ("d2", Some(&c)));
        assert_eq!(std::fs::read_to_string(&c).unwrap(), "wt-new");
        assert_eq!(load_in(&state).unwrap().len(), 3);
        // the worktree goes away: the copy still serves
        std::fs::remove_dir_all(&wt).unwrap();
        let back = load_in(&state).unwrap().into_iter().find(|d| d.id == "d2").unwrap();
        assert!(back.exists());
        assert_eq!(back.best_path().unwrap(), c);
        assert_eq!(back.name, "Sheet v2");
        std::fs::remove_dir_all(&t).ok();
    }

    #[test]
    fn refusals() {
        let t = tmp("ref");
        let (state, ws, out) = (t.join("state"), t.join("ws"), t.join("elsewhere"));
        touch(&ws.join("run.ps1"), "x");
        touch(&ws.join("ok.md"), "x");
        touch(&out.join("secret.txt"), "x");
        std::fs::create_dir_all(ws.join("dir.md")).unwrap();
        let roots = Roots { main: ws.clone(), ..Default::default() };
        let go = |p: &Path, name: &str| register_in(&state, "p", "t", name, p, &roots, "t");
        for (r, what) in [
            (go(&ws.join("run.ps1"), "n"), "blocked"),
            (go(&ws.join("dir.md"), "n"), "folder"),
            (go(&ws.join("nope.md"), "n"), "missing"),
            (go(&out.join("secret.txt"), "n"), "outside"),
            (go(&ws.join("ok.md"), "  "), "name"),
        ] {
            assert!(r.as_ref().is_err_and(|e| e.starts_with('\u{2}')), "{what}: {r:?}");
        }
        // an extra allowed folder (attachments) is fine
        assert!(register_in(&state, "p", "t", "n", &out.join("secret.txt"), &Roots { extra: vec![out.clone()], ..roots.clone() }, "t").is_ok());
        assert!(!state.join("deliverables").exists() || std::fs::read_dir(state.join("deliverables")).unwrap().count() == 0);
        std::fs::remove_dir_all(&t).ok();
    }

    #[test]
    fn urls_register_and_validate() {
        let t = tmp("url");
        let state = t.join("state");
        let u = "https://x.atlassian.net/wiki/spaces/A/pages/1";
        let a = register_url_in(&state, "p", "t", " Plan (v2) ", u, "t1").unwrap();
        assert_eq!((a.id.as_str(), a.name.as_str(), a.url.as_deref()), ("d1", "Plan (v2)", Some(u)));
        assert!(a.exists() && a.best_path().is_none());
        let b = register_url_in(&state, "p", "t", "Plan (v3)", u, "t2").unwrap();
        assert_eq!(b.id, "d1");
        let c = register_url_in(&state, "p", "t", "PR", "http://github.com/o/r/pull/1", "t").unwrap();
        assert_eq!(c.id, "d2");
        let back = load_in(&state).unwrap();
        assert_eq!((back.len(), back[0].name.as_str(), back[0].url.as_deref()), (2, "Plan (v3)", Some(u)));
        for bad in ["file:///c:/x.txt", "javascript:alert(1)", "https://", "https:///x", "https://a b", "ftp://x", "C:/x.txt"] {
            assert!(register_url_in(&state, "p", "t", "n", bad, "t").is_err_and(|e| e.starts_with('\u{2}')), "{bad}");
        }
        assert!(register_url_in(&state, "p", "t", " ", u, "t").is_err());
        let file = Deliverable { url: Some("file:///c:/x.exe".into()), ..back[0].clone() };
        assert!(open(&file).is_err() && reveal(&back[0]).is_err());
        std::fs::remove_dir_all(&t).ok();
    }

    #[test]
    fn a_damaged_file_is_refused_and_left_untouched() {
        let t = tmp("damaged");
        let state = t.join("state");
        let u = "https://example.com/a";
        assert!(load_in(&state).unwrap().is_empty(), "no file yet: an empty list");
        register_url_in(&state, "p", "t", "A", u, "t1").unwrap();
        store::forget(&state);
        let whole = std::fs::read_to_string(state.join(file())).unwrap();
        for cut in [&whole[..whole.len() / 2], "", "[]"] {
            store::forget(&state);
            std::fs::write(state.join(file()), cut).unwrap();
            let e = load_in(&state).unwrap_err();
            assert!(e.contains("deliverables.json is damaged") && e.contains("left untouched"), "{e}");
            assert!(register_url_in(&state, "p", "t", "B", "https://example.com/b", "t2").is_err());
            assert_eq!(std::fs::read_to_string(state.join(file())).unwrap(), cut);
        }
        assert!(all(&t).is_empty(), "the app shows none instead of failing");
        std::fs::remove_dir_all(&t).ok();
    }

    #[test]
    fn dotdot_cannot_escape() {
        let t = tmp("esc");
        let (state, ws) = (t.join("state"), t.join("ws"));
        touch(&t.join("outside.txt"), "x");
        std::fs::create_dir_all(&ws).unwrap();
        let sneaky = ws.join("..").join("outside.txt");
        assert!(register_in(&state, "p", "t", "n", &sneaky, &Roots { main: ws.clone(), ..Default::default() }, "t").is_err());
        std::fs::remove_dir_all(&t).ok();
    }

    #[test]
    fn open_folder_refuses_files_and_missing() {
        let t = tmp("of");
        touch(&t.join("a.txt"), "x");
        assert!(open_folder(&t.join("a.txt")).is_err());
        assert!(open_folder(&t.join("missing")).is_err());
        std::fs::remove_dir_all(&t).ok();
    }

    #[test]
    fn open_refuses_missing_and_blocked() {
        let t = tmp("op");
        touch(&t.join("x.bat"), "x");
        let d = Deliverable { id: "d1".into(), project: "p".into(), task: "t".into(), name: "n".into(), path: t.join("x.bat"), copy: None, url: None, registered_at: String::new() };
        assert!(open(&d).is_err() && reveal(&d).is_err());
        let gone = Deliverable { path: t.join("gone.md"), ..d };
        assert!(!gone.exists() && open(&gone).is_err());
        std::fs::remove_dir_all(&t).ok();
    }
}
