//! Linux.
use std::fs::{File, Permissions, TryLockError};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

pub const NAME: &str = "Linux";
/// Where the user sees files.
pub const FILES: &str = "the file manager";
/// Where the user ends a process.
pub const END_IT: &str = "in the system monitor or with kill";
/// What a line for the shell of the system needs before a program in quotes: nothing.
pub const CALL: &str = "";
/// Endings of files that run when they are opened here, besides those that MUTHUR never opens anyway (`deliverable::is_blocked`).
pub const RUNS: &[&str] = &["desktop", "sh", "bash", "run", "appimage", "deb", "rpm", "flatpakref", "snap"];

/// Programs have no window of their own here.
pub fn no_window(_: &mut Command) {}

/// Hold the file `path` until it is dropped or this process ends. None: somebody else holds it. Linux only locks out those who
/// ask as well, and all that ask do it here. A file that was deleted meanwhile holds nobody back, so it must still be the one
/// under that name.
pub fn hold(path: &Path) -> std::io::Result<Option<File>> {
    for _ in 0..10 {
        let f = File::options().write(true).create(true).truncate(false).open(path)?;
        match f.try_lock() {
            Ok(()) => {
                let mine = f.metadata()?;
                if std::fs::metadata(path).is_ok_and(|m| (m.dev(), m.ino()) == (mine.dev(), mine.ino())) {
                    return Ok(Some(f));
                }
            }
            // a program that is just being started has a copy of the open file for a moment
            Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(20)),
            Err(TryLockError::Error(e)) => return Err(e),
        }
    }
    Ok(None)
}

/// Nobody but this user may look into the folder.
pub fn keep_private(dir: &Path) {
    std::fs::set_permissions(dir, Permissions::from_mode(0o700)).ok();
}

/// A new file takes the place of a read-only one without more.
pub fn make_replaceable(_: &Path) {}

/// The program `name` in the folder `dir`, with the arguments that come first (none here).
pub fn program_in(dir: &Path, name: &str) -> Option<(PathBuf, Vec<PathBuf>)> {
    let p = dir.join(name);
    std::fs::metadata(&p).is_ok_and(|m| m.is_file() && m.mode() & 0o111 != 0).then_some((p, vec![]))
}

/// For the tests: a link to a folder, and its removal without what it leads to.
#[cfg(test)]
pub fn link_folder(link: &Path, to: &Path) {
    std::os::unix::fs::symlink(to, link).unwrap();
}
#[cfg(test)]
pub fn unlink_folder(link: &Path) {
    std::fs::remove_file(link).unwrap();
}
/// For the tests: a path as this system writes it, from the Windows form `C:/x`.
#[cfg(test)]
pub fn local(text: &str) -> String {
    text.replace("C:/", "/c/")
}

/// Windows requires the packaged directory first. Linux can exclude an earlier mu by name.
pub(crate) fn clear_mu_prefix(folder: &std::path::Path, mu: &str) -> bool {
    matches!(folder.join(mu).symlink_metadata(), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
}
