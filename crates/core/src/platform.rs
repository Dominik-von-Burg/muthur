//! What the core needs from the operating system. Each system has a file with the same functions and names; processes and paths
//! have theirs in `process/` and `paths/`, the connection in `cmd::ipc`, the window in the app's `platform.rs`.
#[cfg(windows)]
#[path = "platform/windows.rs"]
mod system;
#[cfg(not(windows))]
#[path = "platform/linux.rs"]
mod system;

pub use system::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_held_by_one_at_a_time() {
        let d = std::env::temp_dir().join(format!("mu-hold-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let first = hold(&d.join("a")).unwrap();
        assert!(first.is_some());
        assert!(hold(&d.join("a")).unwrap().is_none(), "held");
        drop(first);
        assert!(hold(&d.join("a")).unwrap().is_some(), "free again");
        assert!(hold(&d.join("none").join("a")).is_err(), "not held is not the same as cannot tell");
        std::fs::remove_dir_all(&d).ok();
    }
}
