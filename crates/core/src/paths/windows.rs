//! Paths on Windows, shared by deliverables, attachments and the app (`paths/linux.rs` has the same functions): one place that understands the
//! forms agents and Git Bash produce (`C:/x`, `/c/x`, `/cygdrive/c/x`, `//?/C:/x`, `~/x`, `/tmp/x`, relative).
use std::path::{Path, PathBuf};

/// Backslash form of `s` without a `\\?\` / `\\?\UNC\` prefix (UNC stays `\\server\share`).
fn strip_verbatim(s: &str) -> String {
    let s = s.replace('/', "\\");
    if let Some(r) = s.strip_prefix("\\\\?\\UNC\\") {
        format!("\\\\{r}")
    } else if let Some(r) = s.strip_prefix("\\\\?\\").or_else(|| s.strip_prefix("\\\\.\\")) {
        r.to_string()
    } else {
        s
    }
}

/// Collapse `.` / `..` and repeated separators lexically; drive letter upper-cased; no trailing separator.
fn collapse(win: &str) -> String {
    let (prefix, rest, abs) = if let Some(r) = win.strip_prefix("\\\\") {
        let mut it = r.splitn(3, '\\');
        let (server, share, rest) = (it.next().unwrap_or(""), it.next().unwrap_or(""), it.next().unwrap_or(""));
        (format!("\\\\{server}\\{share}"), rest.to_string(), true)
    } else if win.as_bytes().get(1) == Some(&b':') && win.as_bytes()[0].is_ascii_alphabetic() {
        let letter = win[..1].to_ascii_uppercase();
        let rest = &win[2..];
        (format!("{letter}:"), rest.trim_start_matches('\\').to_string(), rest.starts_with('\\'))
    } else if win.starts_with('\\') {
        (String::new(), win.trim_start_matches('\\').to_string(), true)
    } else {
        (String::new(), win.to_string(), false)
    };
    let mut stack: Vec<&str> = vec![];
    for c in rest.split('\\') {
        match c {
            "" | "." => {}
            ".." if stack.last().is_some_and(|l| *l != "..") => {
                stack.pop();
            }
            ".." if abs => {}
            c => stack.push(c),
        }
    }
    let body = stack.join("\\");
    match (abs, body.is_empty()) {
        (true, true) => format!("{prefix}\\"),
        (true, false) => format!("{prefix}\\{body}"),
        (false, true) => {
            if prefix.is_empty() {
                ".".into()
            } else {
                prefix
            }
        }
        (false, false) => format!("{prefix}{body}"),
    }
}

fn is_drive(s: &str) -> bool {
    s.len() >= 2 && s.as_bytes()[0].is_ascii_alphabetic() && s.as_bytes()[1] == b':'
}

/// `/c/x`, `/c` -> `C:/x`; `/cygdrive/c/x` -> `C:/x`.
fn msys_drive(f: &str) -> Option<String> {
    let rest = f.strip_prefix("/cygdrive/").or_else(|| f.strip_prefix('/'))?;
    let (d, tail) = rest.split_once('/').unwrap_or((rest, ""));
    (d.len() == 1 && d.as_bytes()[0].is_ascii_alphabetic()).then(|| format!("{}:/{tail}", d.to_ascii_uppercase()))
}

fn home_dir() -> Option<String> {
    ["USERPROFILE", "HOME"].iter().find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty()))
}

/// Absolute (or base-relative) Windows path for any form an agent may hand over; `.`/`..` collapsed lexically,
/// never a `\\?\` prefix. Unknown MSYS roots (`/tmp/x`) go through `cygpath -w`; without cygpath the input is
/// returned unchanged. Does not touch the disk (no existence check, no symlink resolution).
pub fn normalize(input: &str, base: &Path) -> PathBuf {
    let t = input.trim().trim_matches(|c| c == '"' || c == '\'').trim();
    let f = t.replace('\\', "/");
    let joined = if let Some(r) = f.strip_prefix("//?/UNC/").or_else(|| f.strip_prefix("//./UNC/")) {
        format!("//{r}")
    } else if let Some(r) = f.strip_prefix("//?/").or_else(|| f.strip_prefix("//./")) {
        r.to_string()
    } else if f.starts_with("//") || is_drive(&f) && f.as_bytes().get(2) == Some(&b'/') || f.len() == 2 && is_drive(&f) {
        f.clone()
    } else if let Some(d) = msys_drive(&f) {
        d
    } else if f == "~" || f.starts_with("~/") {
        match home_dir() {
            Some(h) => format!("{}{}", h.replace('\\', "/"), &f[1..]),
            None => f.clone(),
        }
    } else if f.starts_with('/') {
        // `\Users\x` (rooted, no drive) keeps the drive of base; a forward-slash root is an MSYS path
        if t.starts_with('\\') {
            let b = base.to_string_lossy().replace('\\', "/");
            if is_drive(&b) {
                format!("{}{f}", &b[..2])
            } else {
                f.clone()
            }
        } else {
            match crate::run_raw("cygpath", &["-w", t]) {
                Ok(o) if !o.trim().is_empty() => o.trim().to_string(),
                _ => return PathBuf::from(input),
            }
        }
    } else if is_drive(&f) {
        f.clone() // `C:foo`: drive-relative, left as is
    } else {
        format!("{}/{f}", base.to_string_lossy().replace('\\', "/"))
    };
    PathBuf::from(collapse(&strip_verbatim(&joined)))
}

/// Windows form of a path (backslashes, no `\\?\` prefix).
pub fn display(p: &Path) -> String {
    strip_verbatim(&p.to_string_lossy())
}

/// `std::fs::canonicalize` (resolves symlinks, must exist) without the `\\?\` prefix; UNC stays `\\server\share`.
pub fn canonical(p: &Path) -> Result<PathBuf, String> {
    std::fs::canonicalize(p).map(|c| PathBuf::from(strip_verbatim(&c.to_string_lossy()))).map_err(|e| format!("{}: {e}", p.display()))
}

fn comps(p: &Path) -> Vec<String> {
    let s = collapse(&display(p));
    s.to_lowercase().split('\\').filter(|c| !c.is_empty()).map(String::from).collect()
}

/// True when `p` is `root` or lies below it. Lexical, case-insensitive; `..` is collapsed first,
/// so `root\..\other` is not within `root`.
pub fn is_within(p: &Path, root: &Path) -> bool {
    let (p, r) = (comps(p), comps(root));
    !r.is_empty() && p.len() >= r.len() && p[..r.len()] == r[..]
}

/// A path as projects.yaml and the settings of the agent CLI have it: with forward slashes.
pub fn slashes(p: &str) -> String {
    p.replace('\\', "/")
}

/// A word of a shell's command line, for comparing what it names: a Windows path may have either slash.
pub fn shell_word(w: &str) -> String {
    slashes(w)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(s: &str) -> String {
        display(&normalize(s, Path::new("C:\\base\\dir")))
    }

    #[test]
    fn drive_forms() {
        assert_eq!(n("C:\\x\\y.txt"), "C:\\x\\y.txt");
        assert_eq!(n("C:/x/y.txt"), "C:\\x\\y.txt");
        assert_eq!(n("c:/x\\y/z"), "C:\\x\\y\\z");
        assert_eq!(n("/c/data/f.txt"), "C:\\data\\f.txt");
        assert_eq!(n("/C/Users"), "C:\\Users");
        assert_eq!(n("/c"), "C:\\");
        assert_eq!(n("/c/"), "C:\\");
        assert_eq!(n("/cygdrive/d/work/a.md"), "D:\\work\\a.md");
        assert_eq!(n("C:\\"), "C:\\");
        assert_eq!(n("C:"), "C:");
    }

    #[test]
    fn verbatim_and_unc() {
        assert_eq!(n("\\\\?\\C:\\x\\y"), "C:\\x\\y");
        assert_eq!(n("//?/C:/x/y"), "C:\\x\\y");
        assert_eq!(n("\\\\?\\UNC\\srv\\share\\d\\f.txt"), "\\\\srv\\share\\d\\f.txt");
        assert_eq!(n("\\\\srv\\share\\d\\..\\f.txt"), "\\\\srv\\share\\f.txt");
        assert_eq!(n("//srv/share/f"), "\\\\srv\\share\\f");
        assert_eq!(display(Path::new("\\\\?\\C:\\x")), "C:\\x");
        assert_eq!(display(Path::new("\\\\?\\UNC\\s\\h\\x")), "\\\\s\\h\\x");
    }

    #[test]
    fn quotes_and_spaces_and_unicode() {
        assert_eq!(n("\"C:\\data\\My Docs\\Präsentation Q4.pptx\""), "C:\\data\\My Docs\\Präsentation Q4.pptx");
        assert_eq!(n("'/c/data/My Docs/Präsentation Q4.pptx'"), "C:\\data\\My Docs\\Präsentation Q4.pptx");
        assert_eq!(n("  Präsentation Q4.pptx  "), "C:\\base\\dir\\Präsentation Q4.pptx");
        assert_eq!(n("日本語/ファイル.txt"), "C:\\base\\dir\\日本語\\ファイル.txt");
    }

    #[test]
    fn relative_and_dots() {
        assert_eq!(n("out/report.md"), "C:\\base\\dir\\out\\report.md");
        assert_eq!(n("./out\\report.md"), "C:\\base\\dir\\out\\report.md");
        assert_eq!(n("../x.md"), "C:\\base\\x.md");
        assert_eq!(n("a/./b/../c"), "C:\\base\\dir\\a\\c");
        assert_eq!(n("C:/a/b/../../.."), "C:\\");
        assert_eq!(n("C:\\a\\\\b\\"), "C:\\a\\b");
        assert_eq!(n("\\Users\\x"), "C:\\Users\\x");
        assert_eq!(display(&normalize("x", Path::new("rel"))), "rel\\x");
        assert_eq!(display(&normalize("../../x", Path::new("rel"))), "..\\x");
    }

    #[test]
    fn worktree_like() {
        assert_eq!(n("/c/work/proj/.claude/worktrees/web-12/out/a b.xlsx"), "C:\\work\\proj\\.claude\\worktrees\\web-12\\out\\a b.xlsx");
        let ws = Path::new("C:/work/proj");
        let wt = normalize("/c/WORK/proj/.claude/worktrees/web-12/x.md", ws);
        assert!(is_within(&wt, ws));
    }

    #[test]
    fn home_expansion() {
        let h = home_dir().unwrap_or_default().replace('\\', "/");
        if !h.is_empty() {
            assert_eq!(n("~/a/b.txt"), collapse(&strip_verbatim(&format!("{h}/a/b.txt"))));
            assert_eq!(n("~"), collapse(&strip_verbatim(&h)));
        }
    }

    #[test]
    fn within() {
        let root = Path::new("C:\\Code\\Proj");
        assert!(is_within(Path::new("c:/code/proj/a/b.txt"), root));
        assert!(is_within(Path::new("C:\\code\\proj"), root));
        assert!(!is_within(Path::new("C:\\Code\\Proj2\\a"), root), "sibling with a common prefix");
        assert!(!is_within(Path::new("C:\\Code\\Proj\\..\\Other\\a"), root));
        assert!(is_within(Path::new("C:\\Code\\Proj\\a\\..\\b"), root));
        assert!(is_within(Path::new("\\\\?\\C:\\Code\\Proj\\a"), root));
        assert!(!is_within(Path::new("D:\\Code\\Proj\\a"), root));
        assert!(!is_within(Path::new("C:\\a"), Path::new("")));
    }

    #[test]
    fn canonical_strips_prefix() {
        let c = canonical(&std::env::temp_dir()).unwrap();
        assert!(!display(&c).starts_with("\\\\?\\"));
        assert!(canonical(Path::new("C:\\definitely\\not\\here\\xyz")).is_err());
    }

    #[test]
    fn msys_root_via_cygpath_or_unchanged() {
        let r = display(&normalize("/tmp/x y", Path::new("C:\\base")));
        if crate::resolve("cygpath").is_ok() {
            assert!(r.starts_with(|c: char| c.is_ascii_alphabetic()) && r.contains(":\\") && r.ends_with("x y"), "{r}");
        } else {
            assert_eq!(r, "\\tmp\\x y");
        }
    }
}
