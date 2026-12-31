//! What `mu` and MUTHUR's core call things on this operating system. The connection has its own files (`ipc/`), and what only the
//! core or only the window needs is in theirs (`core/src/platform.rs`, `app/src/platform.rs`).
use std::borrow::Cow;

/// The file name of the `mu` command.
pub const MU: &str = if cfg!(windows) { "mu.exe" } else { "mu" };
/// The coordinator gets the workspace bin directory on PATH.
pub const MU_TYPED: &str = "mu";
/// Outside the coordinator, use the path relative to the workspace.
pub const MU_LOCAL: &str = if cfg!(windows) { "./bin/mu.exe" } else { "./bin/mu" };

/// A path as the file system compares it: Windows takes upper and lower case for the same.
pub fn fold_case(path: &str) -> String {
    if cfg!(windows) {
        path.to_lowercase()
    } else {
        path.to_string()
    }
}

/// A text of MUTHUR itself with its programs called as they are here. The texts are written for Windows.
pub fn named(text: &str) -> Cow<'_, str> {
    if cfg!(windows) {
        Cow::Borrowed(text)
    } else {
        Cow::Owned(without_exe(text))
    }
}

fn without_exe(text: &str) -> String {
    text.replace("mu.exe", "mu").replace("mu-app.exe", "mu-app")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn programs_lose_only_their_ending() {
        assert_eq!(without_exe("run ./mu.exe startup, or mu-app.exe; an x.exe stays"), "run ./mu startup, or mu-app; an x.exe stays");
        assert_eq!(named("mu.exe"), MU);
        assert_eq!(fold_case("A/b") == "A/b", !cfg!(windows));
    }
}
