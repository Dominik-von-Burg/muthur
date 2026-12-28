//! Where MUTHUR lives: the workspace that `mu`, its core and the app work on.
use std::path::{Path, PathBuf};

/// Name of the MUTHUR workspace folder inside a deploy folder (`<deploy>/mu-app.exe`, `<deploy>/workspace/`).
pub const WORKSPACE_DIR: &str = "workspace";

/// Where mu.exe lives in the MUTHUR home: a skill folder, `<home>/skills/mu/mu.exe`, next to its SKILL.md.
pub const MU_SKILL_DIR: [&str; 2] = ["skills", "mu"];

/// Folders that may be the MUTHUR home, given the folder holding the running exe, in order: `<dir>/workspace` (mu-app.exe
/// at the deploy root), the grandparent of `<dir>` when `<dir>` is `skills/mu` (`<workspace>/skills/mu/mu.exe`),
/// then `<dir>` itself.
pub fn home_candidates(dir: &Path) -> Vec<PathBuf> {
    let mut c = vec![dir.join(WORKSPACE_DIR)];
    let is = |p: Option<&Path>, name: &str| p.and_then(Path::file_name).is_some_and(|n| n.eq_ignore_ascii_case(name));
    if is(Some(dir), MU_SKILL_DIR[1]) && is(dir.parent(), MU_SKILL_DIR[0]) {
        c.extend(dir.parent().and_then(Path::parent).map(Path::to_path_buf));
    }
    c.push(dir.to_path_buf());
    c
}

/// `<home>/skills/mu`: the folder of mu.exe and its SKILL.md.
pub fn mu_skill_dir(home: &Path) -> PathBuf {
    MU_SKILL_DIR.iter().fold(home.to_path_buf(), |p, d| p.join(d))
}

/// A MUTHUR home holds projects.yaml, or AGENTS.md (a fresh unzip, before the first start seeds projects.yaml).
pub fn is_home(d: &Path) -> bool {
    d.join("projects.yaml").is_file() || d.join("AGENTS.md").is_file()
}

/// The workspace the MUTHUR session runs in: env MU_HOME; else the first of `home_candidates` of this exe's folder that
/// `is_home`; else the current folder. Never a repository path.
pub fn find_home() -> PathBuf {
    if let Some(h) = std::env::var_os("MU_HOME").filter(|h| !h.is_empty()) {
        return h.into();
    }
    installed().unwrap_or_else(|| std::env::current_dir().unwrap_or_default())
}

/// The workspace that belongs to this exe, by where it lies.
pub fn installed() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    home_candidates(exe.parent()?).into_iter().find(|d| is_home(d))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn home_candidates_cover_the_deploy_layout() {
        let deploy = Path::new("C:/deploy");
        // mu-app.exe at the deploy root finds <deploy>/workspace first
        assert_eq!(home_candidates(deploy), [deploy.join("workspace"), deploy.to_path_buf()]);
        // mu.exe in <workspace>/skills/mu finds the workspace (a `skills/mu/workspace` folder is checked first, never exists)
        let skill = Path::new("C:/deploy/workspace/skills/mu");
        assert_eq!(home_candidates(skill), [skill.join("workspace"), Path::new("C:/deploy/workspace").to_path_buf(), skill.to_path_buf()]);
        // upper and lower case do not matter
        let skill = Path::new("C:/deploy/workspace/Skills/MU");
        assert_eq!(home_candidates(skill)[1], Path::new("C:/deploy/workspace"));
        // only skills/mu climbs two levels: another `mu` folder or the old bin/ is just itself
        let other = Path::new("C:/deploy/mu");
        assert_eq!(home_candidates(other), [other.join("workspace"), other.to_path_buf()]);
        let bin = Path::new("C:/deploy/workspace/bin");
        assert_eq!(home_candidates(bin), [bin.join("workspace"), bin.to_path_buf()]);
    }

    #[test]
    fn find_home_in_a_deploy_folder() {
        let t = std::env::temp_dir().join(format!("mu-home-{}", std::process::id()));
        let ws = t.join(WORKSPACE_DIR);
        std::fs::create_dir_all(mu_skill_dir(&ws)).unwrap();
        std::fs::write(ws.join("projects.yaml"), "projects: []\n").unwrap();
        let first = |dir: &Path| home_candidates(dir).into_iter().find(|d| d.join("projects.yaml").is_file());
        assert_eq!(first(&t), Some(ws.clone()));
        assert_eq!(first(&mu_skill_dir(&ws)), Some(ws.clone()));
        assert_eq!(first(&ws), Some(ws.clone()));
        assert_eq!(first(&t.join("elsewhere")), None);
        std::fs::remove_dir_all(&t).ok();
    }
}
