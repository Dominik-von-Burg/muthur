//! Where MUTHUR lives: the workspace that `mu`, its core and the app work on.
use std::path::{Path, PathBuf};

/// Name of the MUTHUR workspace folder inside a deploy folder (`<deploy>/mu-app.exe`, `<deploy>/workspace/`).
pub const WORKSPACE_DIR: &str = "workspace";

/// The app sits above the workspace. The CLI sits in its bin directory.
pub fn home_candidates(dir: &Path) -> Vec<PathBuf> {
    if dir.file_name().is_some_and(|name| name == "bin") {
        if let Some(home) = dir.parent().filter(|p| p.file_name().is_some_and(|n| n == WORKSPACE_DIR)) {
            return vec![home.to_path_buf()];
        }
    }
    vec![dir.join(WORKSPACE_DIR), dir.to_path_buf()]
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
        let ws = deploy.join(WORKSPACE_DIR);
        assert_eq!(home_candidates(&ws), [ws.join(WORKSPACE_DIR), ws]);
        let other = Path::new("C:/deploy/mu");
        assert_eq!(home_candidates(other), [other.join("workspace"), other.to_path_buf()]);
        let bin = Path::new("C:/deploy/workspace/bin");
        assert_eq!(home_candidates(bin), [Path::new("C:/deploy/workspace").to_path_buf()]);
    }

    #[test]
    fn find_home_in_a_deploy_folder() {
        let t = std::env::temp_dir().join(format!("mu-home-{}", std::process::id()));
        let ws = t.join(WORKSPACE_DIR);
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::write(ws.join("projects.yaml"), "projects: []\n").unwrap();
        let first = |dir: &Path| home_candidates(dir).into_iter().find(|d| d.join("projects.yaml").is_file());
        assert_eq!(first(&t), Some(ws.clone()));
        assert_eq!(first(&ws.join("bin")), Some(ws.clone()));
        assert_eq!(first(&ws), Some(ws.clone()));
        assert_eq!(first(&t.join("elsewhere")), None);
        std::fs::remove_dir_all(&t).ok();
    }
}
