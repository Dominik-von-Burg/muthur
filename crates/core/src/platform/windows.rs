//! Windows.
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const NAME: &str = "Windows";
/// Where the user sees files.
pub const FILES: &str = "Explorer";
/// Where the user ends a process.
pub const END_IT: &str = "in Task Manager";
/// What a line for the shell of the system (here PowerShell) needs before a program in quotes.
pub const CALL: &str = "& ";
/// Endings of files that run when they are opened here, besides those that MUTHUR never opens anyway (`deliverable::is_blocked`).
pub const RUNS: &[&str] = &[];

/// No window for a console program: mu-app has no console, so each one would flash a window on every refresh.
pub fn no_window(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
}

/// Hold the file `path`: nobody else can open it until it is dropped or this process ends. None: somebody else holds it.
pub fn hold(path: &Path) -> std::io::Result<Option<File>> {
    use std::os::windows::fs::OpenOptionsExt;
    match File::options().write(true).create(true).truncate(false).share_mode(0).open(path) {
        // ERROR_SHARING_VIOLATION
        Err(e) if e.raw_os_error() == Some(32) => Ok(None),
        f => f.map(Some),
    }
}

/// The user's own folders are closed to others already.
pub fn keep_private(_: &Path) {}

/// Windows does not replace a read-only file.
#[allow(clippy::permissions_set_readonly_false)]
pub fn make_replaceable(p: &Path) {
    if let Ok(m) = std::fs::metadata(p) {
        let mut perm = m.permissions();
        perm.set_readonly(false);
        std::fs::set_permissions(p, perm).ok();
    }
}

/// The program `name` in the folder `dir`, with the arguments that come first.
pub fn program_in(dir: &Path, name: &str) -> Option<(PathBuf, Vec<PathBuf>)> {
    let exe = dir.join(format!("{name}.exe"));
    if exe.is_file() {
        Some((exe, vec![]))
    } else {
        npm_shim(dir, name)
    }
}

/// npm's Windows shim `<dir>\<name>.cmd` runs `node "%dp0%\node_modules\...\x.js"`. Prefer a native
/// `<name>.exe` next to that script (some packages ship one), else node with the script.
fn npm_shim(dir: &Path, name: &str) -> Option<(PathBuf, Vec<PathBuf>)> {
    let text = std::fs::read_to_string(dir.join(format!("{name}.cmd"))).ok()?;
    let marker = "%dp0%\\node_modules\\";
    let start = text.find(marker)? + "%dp0%\\".len();
    let rel = &text[start..];
    let js = dir.join(&rel[..rel.find('"')?]);
    if !js.is_file() {
        return None;
    }
    let native = js.parent()?.join(format!("{name}.exe"));
    if native.is_file() {
        return Some((native, vec![]));
    }
    let node = Some(dir.join("node.exe")).filter(|p| p.is_file()).or_else(|| crate::path_dirs().into_iter().map(|d| d.join("node.exe")).find(|p| p.is_file()))?;
    Some((node, vec![js]))
}

/// For the tests: a link to a folder (a junction, which needs no special rights), and its removal without what it leads to.
#[cfg(test)]
pub fn link_folder(link: &Path, to: &Path) {
    let (l, t) = (crate::paths::display(link), crate::paths::display(to));
    assert!(std::process::Command::new("cmd").args(["/c", "mklink", "/J", &l, &t]).output().unwrap().status.success(), "{l}");
}
#[cfg(test)]
pub fn unlink_folder(link: &Path) {
    std::fs::remove_dir(link).unwrap();
}
/// For the tests: a path as this system writes it, from the Windows form `C:/x`.
#[cfg(test)]
pub fn local(text: &str) -> String {
    text.to_string()
}

/// Windows requires the packaged directory first. Linux can exclude an earlier mu by name.
/// May `folder` stand before MUTHUR's on PATH? Only without any file that a shell or Windows runs as `mu`. Git Bash, which
/// runs hooks and Bash commands of agent CLIs, puts folders of its own there.
pub(crate) fn clear_mu_prefix(folder: &std::path::Path, mu: &str) -> bool {
    let stem = mu.strip_suffix(".exe").unwrap_or(mu);
    ["", ".exe", ".com", ".bat", ".cmd", ".ps1"].iter().all(|end| matches!(folder.join(format!("{stem}{end}")).symlink_metadata(), Err(e) if e.kind() == std::io::ErrorKind::NotFound))
}
