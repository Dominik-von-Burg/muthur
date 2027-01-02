//! The workspace in a MUTHUR installation.
use std::path::{Path, PathBuf};

pub const WORKSPACE_DIR: &str = "workspace";

/// The app sits above the workspace. The CLI sits in workspace/bin.
fn workspace_for(dir: &Path) -> PathBuf {
    if dir.file_name().is_some_and(|name| name == "bin") {
        if let Some(workspace) = dir.parent().filter(|p| p.file_name().is_some_and(|name| name == WORKSPACE_DIR)) {
            return workspace.to_path_buf();
        }
    }
    dir.join(WORKSPACE_DIR)
}

/// A new install has AGENTS.md. An existing one can also be identified by its projects.yaml.
pub fn is_home(dir: &Path) -> bool {
    dir.join("AGENTS.md").is_file() || dir.join("projects.yaml").is_file()
}

pub fn find_home() -> PathBuf {
    let exe = std::env::current_exe().expect("cannot locate the MUTHUR executable");
    workspace_for(exe.parent().expect("the MUTHUR executable has no parent directory"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_and_cli_find_the_same_workspace() {
        let deploy = Path::new("C:/deploy");
        let workspace = deploy.join(WORKSPACE_DIR);
        assert_eq!(workspace_for(deploy), workspace);
        assert_eq!(workspace_for(&workspace.join("bin")), workspace);
    }
}
