//! Paths on Linux: `/x`, `~/x` and relative ones. A backslash is a letter like any other, and upper and lower case differ.
//! The same functions as in `paths/windows.rs`; the tests run on every system, since only text is worked on.
use std::path::{Path, PathBuf};

/// Collapse `.`, `..` and repeated separators lexically; no trailing separator.
fn collapse(p: &str) -> String {
    let abs = p.starts_with('/');
    let mut stack: Vec<&str> = vec![];
    for c in p.split('/') {
        match c {
            "" | "." => {}
            ".." if stack.last().is_some_and(|l| *l != "..") => {
                stack.pop();
            }
            ".." if abs => {}
            c => stack.push(c),
        }
    }
    match (abs, stack.join("/")) {
        (true, body) => format!("/{body}"),
        (false, body) if body.is_empty() => ".".into(),
        (false, body) => body,
    }
}

/// Absolute (or base-relative) path for any form an agent may hand over; `.`/`..` collapsed lexically. Does not touch the disk
/// (no existence check, no symlink resolution).
pub fn normalize(input: &str, base: &Path) -> PathBuf {
    let t = input.trim().trim_matches(|c| c == '"' || c == '\'').trim();
    let home = || std::env::var("HOME").ok().filter(|h| !h.is_empty());
    let full = match t.strip_prefix('~').filter(|r| r.is_empty() || r.starts_with('/')).and_then(|r| Some(home()? + r)) {
        Some(p) => p,
        None if t.starts_with('/') => t.to_string(),
        None => format!("{}/{t}", base.to_string_lossy()),
    };
    PathBuf::from(collapse(&full))
}

pub fn display(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// `std::fs::canonicalize` (resolves symlinks, must exist).
pub fn canonical(p: &Path) -> Result<PathBuf, String> {
    std::fs::canonicalize(p).map_err(|e| format!("{}: {e}", p.display()))
}

/// True when `p` is `root` or lies below it. Lexical; `..` is collapsed first, so `root/../other` is not within `root`.
pub fn is_within(p: &Path, root: &Path) -> bool {
    let (p, root) = (collapse(&p.to_string_lossy()), collapse(&root.to_string_lossy()));
    root != "." && (root == "/" && p.starts_with('/') || p.strip_prefix(&root).is_some_and(|r| r.is_empty() || r.starts_with('/')))
}

/// A path as projects.yaml and the settings of the agent CLI have it: with forward slashes.
pub fn slashes(p: &str) -> String {
    p.to_string()
}

/// A word of a shell's command line, for comparing what it names. The shell drops a backslash and takes what follows as it is.
pub fn shell_word(w: &str) -> String {
    w.replace('\\', "")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(s: &str) -> String {
        display(&normalize(s, Path::new("/base/dir")))
    }

    #[test]
    fn every_form_becomes_an_absolute_path() {
        for (given, want) in [
            ("/x/y.txt", "/x/y.txt"),
            ("/c/data", "/c/data"),
            ("/", "/"),
            ("/a//b/./c/", "/a/b/c"),
            ("/a/../../b", "/b"),
            ("out/report.md", "/base/dir/out/report.md"),
            ("./a/../b", "/base/dir/b"),
            ("../../../x", "/x"),
            ("", "/base/dir"),
            (" 'My Docs/Präsentation Q4.pptx' ", "/base/dir/My Docs/Präsentation Q4.pptx"),
            ("\"/a b/c\"", "/a b/c"),
            ("a\\b", "/base/dir/a\\b"),
            ("~x/y", "/base/dir/~x/y"),
        ] {
            assert_eq!(n(given), want, "{given:?}");
        }
        assert_eq!(display(&normalize("../../x", Path::new("rel"))), "../x");
        if let Some(h) = std::env::var("HOME").ok().filter(|h| h.starts_with('/')) {
            assert_eq!((n("~"), n("~/a/b.txt")), (collapse(&h), collapse(&format!("{h}/a/b.txt"))));
        }
    }

    #[test]
    fn within_is_exact() {
        let is = |p: &str, r: &str| is_within(Path::new(p), Path::new(r));
        assert!(is("/code/proj/a", "/code/proj") && is("/code/proj", "/code/proj/") && is("/code/proj/a/../b", "/code/proj") && is("/a", "/"));
        for p in ["/code/proj2/a", "/code/proj/../other", "/Code/proj/a", "code/proj/a", "/code"] {
            assert!(!is(p, "/code/proj"), "{p}");
        }
        assert!(!is("/a", "") && !is("a", "/"));
    }

    #[test]
    fn a_shell_word_is_what_the_program_gets() {
        assert_eq!(shell_word("state/..\\/x"), "state/../x");
        assert_eq!(slashes("/a\\b/c"), "/a\\b/c");
    }
}
