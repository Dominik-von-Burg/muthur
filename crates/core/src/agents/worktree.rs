//! A worker's git worktree, `<workspace>/.mu/worktrees/<task>` unless `worktree_folder` says otherwise: create, reuse, and remove once clean and pushed.
use super::*;

pub(super) fn git(ws: &str, args: &[&str]) -> Result<String, String> {
    let mut a = vec!["-C", ws];
    a.extend_from_slice(args);
    run_raw("git", &a)
}

pub(super) fn same_path(a: &str, b: &Path) -> bool {
    let canon = |p: &str| std::fs::canonicalize(p).map(|c| norm_path(&c.to_string_lossy().replace("\\\\?\\", ""))).unwrap_or_else(|_| norm_path(p));
    canon(a) == canon(&b.to_string_lossy())
}

/// Where the worktrees of a project are when nothing else is set.
const FOLDER: &str = ".mu/worktrees";

/// The folder in project `p` that holds its worktrees, one folder per task: `worktree_folder` of the project, else of `mu`.
pub fn folder(ctx: &Ctx, p: &Value) -> Result<String, String> {
    check_folder(&setting(ctx, p, "worktree_folder", FOLDER))
}

/// `s` as a folder inside a project, with `/`. Err: it is none, and why.
pub fn check_folder(s: &str) -> Result<String, String> {
    let bad = |why: &str| Err(refuse(format!("the folder for worktrees must be a relative path inside the project, such as {FOLDER}: '{s}' {why}")));
    let f = s.trim().replace('\\', "/");
    if f.starts_with(['/', '~']) || f.contains(':') {
        return bad("is not relative");
    }
    let parts: Vec<&str> = f.split('/').filter(|p| !p.is_empty() && *p != ".").collect();
    if parts.contains(&"..") {
        return bad("may lead out of it");
    }
    if parts.is_empty() {
        return bad("is the project itself");
    }
    // Windows opens `.git.` and `.git ` as `.git`
    if parts.iter().any(|p| p.trim_end_matches(['.', ' ']).eq_ignore_ascii_case(".git")) {
        return bad("is in .git, which belongs to git");
    }
    // it is a line in git's exclude file too, where these mean something else
    if parts.iter().any(|p| p.trim() != *p || p.ends_with('.') || p.starts_with(['!', '#']) || p.contains(|c: char| c.is_control() || "*?[]\"<>|".contains(c))) {
        return bad("has a name with characters that cannot be used there");
    }
    Ok(parts.join("/"))
}

fn within(p: &Path, root: &Path) -> bool {
    let real = |p: &Path| crate::paths::canonical(p).unwrap_or_else(|_| p.into());
    crate::paths::is_within(&real(p), &real(root))
}

/// The linked worktrees of the repository at `ws` that are there, each with the branch that is checked out in it (empty: none). Never
/// the main checkout, which git lists first, nor the one that holds `ws` itself.
fn worktrees(ws: &str) -> Vec<(PathBuf, String)> {
    let Ok(out) = git(ws, &["worktree", "list", "--porcelain"]) else { return vec![] };
    let mut all: Vec<(PathBuf, String)> = vec![];
    for l in out.lines() {
        if let Some(w) = l.strip_prefix("worktree ") {
            all.push((PathBuf::from(w), String::new()));
        } else if let (Some(b), Some(last)) = (l.strip_prefix("branch refs/heads/"), all.last_mut()) {
            last.1 = b.into();
        }
    }
    all.drain(..all.len().min(1));
    all.retain(|(w, _)| w.is_dir() && !within(Path::new(ws), w));
    all
}

/// Is `dir` listed by `git worktree list` of the repository at `ws`?
fn is_registered_worktree(ws: &str, dir: &Path) -> bool {
    worktrees(ws).iter().any(|(w, _)| same_path(&w.to_string_lossy(), dir))
}

/// The worktree that task `id` has already, wherever in the project it is: the setting may have changed since. Its worker may have
/// checked out another branch there, then the folder's name tells. Err: the task's branch is checked out outside the project.
fn existing(ws: &str, id: &str) -> Result<Option<PathBuf>, String> {
    let all = worktrees(ws);
    let (inside, outside): (Vec<_>, Vec<_>) = all.into_iter().partition(|(w, _)| within(w, Path::new(ws)));
    let branch = format!("mu/{id}");
    let named = |w: &Path| w.file_name().is_some_and(|n| n.to_string_lossy() == id);
    if let Some((w, _)) = inside.iter().find(|(_, b)| *b == branch) {
        return Ok(Some(w.clone()));
    }
    if let Some((w, _)) = outside.iter().find(|(_, b)| *b == branch) {
        return Err(refuse(format!("the branch {branch} is checked out in {}, which is outside the project and may be the user's own, so no worker starts there. Once another branch is checked out there, or that worktree is removed, the task can start", w.display())));
    }
    Ok(inside.iter().find(|(w, _)| named(w)).map(|(w, _)| w.clone()))
}

/// After a worker stopped: delete its worktree (only that folder, and only one inside the project) when it is clean and
/// everything is pushed. Returns what happened, in words.
pub fn remove_worktree(ws: &str, dir: &Path) -> String {
    if !dir.exists() {
        return String::new();
    }
    let d = dir.to_string_lossy().into_owned();
    if !is_registered_worktree(ws, dir) {
        return format!("worktree {d} kept: not a registered git worktree");
    }
    if !within(dir, Path::new(ws)) {
        return format!("worktree {d} kept: it is not inside the project");
    }
    match git(&d, &["status", "--porcelain"]) {
        Ok(o) if o.trim().is_empty() => {}
        Ok(_) => return format!("worktree {d} kept: it has uncommitted changes"),
        Err(e) => return format!("worktree {d} kept: git status failed: {e}"),
    }
    match git(&d, &["rev-list", "--count", "HEAD", "--not", "--remotes"]) {
        Ok(o) if o.trim() == "0" => {}
        Ok(o) => return format!("worktree {d} kept: {} commit(s) are not pushed", o.trim()),
        Err(e) => return format!("worktree {d} kept: git rev-list failed: {e}"),
    }
    match git(ws, &["worktree", "remove", &d]) {
        Ok(_) => {
            git(ws, &["worktree", "prune"]).ok();
            format!("worktree {d} removed")
        }
        Err(e) => format!("worktree {d} kept: could not remove it ({})", e.lines().next().unwrap_or("")),
    }
}

/// The task's git worktree on branch mu/<id>: the one it has, else a new one at `<ws>/<folder>/<id>`.
pub fn ensure_worktree(ws: &str, folder: &str, id: &str, base: Option<&str>) -> Result<PathBuf, String> {
    let dir = match existing(ws, id)? {
        Some(d) => d,
        None => create(ws, folder, id, base)?,
    };
    // a worker must never end up in the main checkout
    match git(&dir.to_string_lossy(), &["rev-parse", "--show-toplevel"]) {
        Ok(t) if same_path(t.trim(), &dir) => Ok(dir),
        other => Err(refuse(format!("{} is not a git worktree of its own (git says {:?}) - not starting a worker there", dir.display(), other.map(|t| t.trim().to_string())))),
    }
}

fn create(ws: &str, folder: &str, id: &str, base: Option<&str>) -> Result<PathBuf, String> {
    let dir = Path::new(ws).join(folder).join(id);
    // a folder on the way may be a link
    if let Some(there) = dir.ancestors().skip(1).find(|p| p.exists()).filter(|p| !within(p, Path::new(ws))) {
        return Err(refuse(format!("{} leads out of the project, so no worktree is made there: choose another worktree_folder (mu config)", there.display())));
    }
    git(ws, &["worktree", "prune"]).ok();
    if dir.is_dir() {
        // a leftover plain folder (e.g. from an earlier attempt): git there would resolve to the main checkout. Move it aside, never hand it to a worker.
        let stale = dir.with_file_name(format!("{id}.stale-{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)));
        std::fs::rename(&dir, &stale).map_err(|e| refuse(format!("{} exists but is not a git worktree, and could not be moved aside: {e}", dir.display())))?;
    }
    exclude(ws, folder, id)?;
    let branch = format!("mu/{id}");
    let dir_s = dir.to_string_lossy().into_owned();
    let start = match base {
        Some(b) => {
            git(ws, &["fetch", "origin"])?;
            format!("origin/{b}")
        }
        None => "HEAD".to_string(),
    };
    if git(ws, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{branch}")]).is_ok() {
        git(ws, &["worktree", "add", &dir_s, &branch])?;
    } else {
        git(ws, &["worktree", "add", &dir_s, "-b", &branch, &start])?;
    }
    Ok(dir)
}

/// Never commit the worktrees: when the project's own ignore rules do not cover their folder, exclude it locally. No file of the
/// project changes.
fn exclude(ws: &str, folder: &str, id: &str) -> Result<(), String> {
    if git(ws, &["check-ignore", "-q", &format!("{folder}/{id}/x")]).is_ok() {
        return Ok(());
    }
    let Ok(p) = git(ws, &["rev-parse", "--git-path", "info/exclude"]) else { return Ok(()) };
    let p = Path::new(ws).join(p.trim());
    // the workspace may be a folder in its repository
    let line = format!("/{}{folder}/", git(ws, &["rev-parse", "--show-prefix"]).unwrap_or_default().trim());
    let cur = std::fs::read_to_string(&p).unwrap_or_default();
    if cur.lines().any(|l| l.trim() == line) {
        return Ok(());
    }
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d).ok();
    }
    let sep = if cur.is_empty() || cur.ends_with('\n') { "" } else { "\n" };
    std::fs::write(&p, format!("{cur}{sep}{line}\n")).map_err(|e| format!("{}: {e}", p.display()))
}

/// For comparing two folders.
pub fn norm_path(p: &str) -> String {
    crate::cmd::platform::fold_case(crate::paths::slashes(p).trim_end_matches('/'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worktree_reused_and_excluded() {
        let d = std::env::temp_dir().join(format!("mu-wt-{}", std::process::id()));
        std::fs::remove_dir_all(&d).ok();
        std::fs::create_dir_all(&d).unwrap();
        let ws = d.to_string_lossy().into_owned();
        let g = |a: &[&str]| git(&ws, a);
        if g(&["init", "-q"]).is_err() {
            return; // no git on this machine
        }
        g(&["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--allow-empty", "-m", "i"]).unwrap();
        let wt = ensure_worktree(&ws, FOLDER, "t-1", None).unwrap();
        assert!(wt.is_dir());
        assert!(same_path(&ensure_worktree(&ws, FOLDER, "t-1", None).unwrap().to_string_lossy(), &wt), "an existing folder is reused");
        assert!(g(&["check-ignore", "-q", ".mu/worktrees/t-1/x"]).is_ok(), "excluded locally");
        assert!(g(&["status", "--porcelain"]).unwrap().trim().is_empty(), "the worktree folder is not an untracked change");
        // a second task whose branch exists already (folder removed): the branch is reused
        g(&["worktree", "remove", "--force", &wt.to_string_lossy()]).unwrap();
        assert!(ensure_worktree(&ws, FOLDER, "t-1", None).unwrap().is_dir());
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn stale_folder_replaced_and_clean_worktree_removed() {
        let d = std::env::temp_dir().join(format!("mu-wt2-{}", std::process::id()));
        std::fs::remove_dir_all(&d).ok();
        std::fs::create_dir_all(&d).unwrap();
        let ws = d.to_string_lossy().into_owned();
        let g = |a: &[&str]| git(&ws, a);
        if g(&["init", "-q"]).is_err() {
            return;
        }
        g(&["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--allow-empty", "-m", "i"]).unwrap();
        // #42: a plain folder where the worktree should be
        let stale = d.join(".mu").join("worktrees").join("t-2");
        std::fs::create_dir_all(&stale).unwrap();
        std::fs::write(stale.join("old.txt"), "x").unwrap();
        let wt = ensure_worktree(&ws, FOLDER, "t-2", None).unwrap();
        assert!(is_registered_worktree(&ws, &wt), "recreated as a real worktree");
        assert!(!wt.join("old.txt").exists());
        let moved = std::fs::read_dir(d.join(".mu").join("worktrees")).unwrap().filter_map(|e| e.ok()).any(|e| e.file_name().to_string_lossy().starts_with("t-2.stale-"));
        assert!(moved, "the leftover is kept aside, not deleted");
        // #40: uncommitted work is kept, a clean one removed; the project folder is never touched
        std::fs::write(wt.join("new.txt"), "work").unwrap();
        assert!(remove_worktree(&ws, &wt).contains("uncommitted"));
        assert!(wt.is_dir());
        std::fs::remove_file(wt.join("new.txt")).unwrap();
        // a commit that is not on any remote is unpushed (the initial commit counts as pushed: fake a remote ref for it)
        g(&["update-ref", "refs/remotes/origin/master", "HEAD"]).unwrap();
        let w = wt.to_string_lossy().into_owned();
        git(&w, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--allow-empty", "-m", "wip"]).unwrap();
        assert!(remove_worktree(&ws, &wt).contains("not pushed"));
        assert!(wt.is_dir());
        git(&w, &["reset", "-q", "--hard", "HEAD~1"]).unwrap();
        assert!(remove_worktree(&ws, &wt).contains("removed"));
        assert!(!wt.exists());
        assert!(d.join(".git").is_dir(), "the project is untouched");
        assert_eq!(remove_worktree(&ws, &wt), "", "nothing left to do");
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn a_worktree_folder_is_inside_the_project() {
        for (s, want) in [(".mu/worktrees", ".mu/worktrees"), ("./a//b/", "a/b"), ("a\\b", "a/b"), (" trees ", "trees"), (".github", ".github"), (".agents/worktrees", ".agents/worktrees")] {
            assert_eq!(check_folder(s).as_deref(), Ok(want), "{s}");
        }
        let refused = [
            ("the project itself", &["", ".", "./"][..]),
            ("lead out", &["..", "a/../../b", "a/../b"]),
            ("not relative", &["/a", "\\\\host\\x", "C:/a", "C:a", "~/a"]),
            ("in .git", &[".git", ".GIT/x", ".git./x", "a/.git/b"]),
            ("characters", &["a*", "a ./b", "a/!b", "a\nb"]),
        ];
        for (why, all) in refused {
            for s in all {
                assert!(check_folder(s).is_err_and(|e| e.contains(why)), "{s}: {:?}", check_folder(s));
            }
        }
    }

    #[test]
    fn a_task_keeps_its_worktree_when_the_folder_changes() {
        let d = std::env::temp_dir().join(format!("mu-wt3-{}", std::process::id()));
        std::fs::remove_dir_all(&d).ok();
        let main = d.join("ws");
        std::fs::create_dir_all(&main).unwrap();
        let ws = main.to_string_lossy().into_owned();
        let g = |a: &[&str]| git(&ws, a);
        if g(&["init", "-q"]).is_err() {
            return;
        }
        g(&["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--allow-empty", "-m", "i"]).unwrap();
        g(&["update-ref", "refs/remotes/origin/master", "HEAD"]).unwrap();
        let (one, two) = (ensure_worktree(&ws, "old/trees", "t-1", None).unwrap(), ensure_worktree(&ws, "old/trees", "t-2", None).unwrap());
        assert!(one.ends_with("old/trees/t-1"));
        // its worker went on on another branch
        git(&two.to_string_lossy(), &["checkout", "-q", "-b", "mu/t-2-more"]).unwrap();
        for (id, was) in [("t-1", &one), ("t-2", &two)] {
            assert!(same_path(&ensure_worktree(&ws, FOLDER, id, None).unwrap().to_string_lossy(), was), "{id}");
        }
        assert!(!main.join(".mu").exists());
        assert!(ensure_worktree(&ws, FOLDER, "t-3", None).unwrap().ends_with(".mu/worktrees/t-3"), "a new one goes to the new folder");
        assert!(g(&["status", "--porcelain"]).unwrap().trim().is_empty(), "no file of the project changed");
        for wt in [&one, &two, &main.join(".mu").join("worktrees").join("t-3")] {
            let said = remove_worktree(&ws, wt);
            assert!(said.ends_with("removed"), "{said}");
        }
        // one that lies elsewhere is somebody's own
        let away = d.join("away");
        g(&["worktree", "add", "-q", &away.to_string_lossy(), "-b", "mu/t-4"]).unwrap();
        assert!(remove_worktree(&ws, &away).contains("not inside the project") && away.is_dir());
        let e = ensure_worktree(&ws, FOLDER, "t-4", None).unwrap_err();
        assert!(e.contains("mu/t-4") && e.contains("away") && e.contains("outside the project"), "{e}");
        assert!(!main.join(".mu").join("worktrees").join("t-4").exists());
        // the branch of the task is checked out in the project itself: that is never its worktree
        g(&["checkout", "-q", "-b", "mu/t-5"]).unwrap();
        assert!(ensure_worktree(&ws, FOLDER, "t-5", None).is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&d, main.join("out")).unwrap();
            assert!(ensure_worktree(&ws, "out/trees", "t-6", None).unwrap_err().contains("leads out"));
        }
        std::fs::remove_dir_all(&d).ok();
    }

    /// The project's folder is itself a linked worktree: the repository's main checkout is somewhere else, and no worker's.
    #[test]
    fn the_main_checkout_is_never_a_tasks_worktree() {
        let d = std::env::temp_dir().join(format!("mu-wt4-{}", std::process::id()));
        std::fs::remove_dir_all(&d).ok();
        let (main, linked) = (d.join("main"), d.join("linked"));
        std::fs::create_dir_all(&main).unwrap();
        let g = |a: &[&str]| git(&main.to_string_lossy(), a);
        if g(&["init", "-q"]).is_err() {
            return;
        }
        g(&["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--allow-empty", "-m", "i"]).unwrap();
        g(&["checkout", "-q", "-b", "mu/t-1"]).unwrap();
        g(&["worktree", "add", "-q", &linked.to_string_lossy(), "-b", "project"]).unwrap();
        let ws = linked.to_string_lossy().into_owned();
        assert_eq!(existing(&ws, "t-1"), Ok(None));
        assert!(ensure_worktree(&ws, FOLDER, "t-1", None).is_err(), "git has the branch checked out already");
        assert!(!is_registered_worktree(&ws, &main));
        remove_worktree(&ws, &main);
        assert!(main.join(".git").is_dir(), "and it is never deleted");
        assert!(ensure_worktree(&ws, FOLDER, "t-2", None).unwrap().ends_with(".mu/worktrees/t-2"), "other tasks get theirs in the project");
        std::fs::remove_dir_all(&d).ok();
    }
}
