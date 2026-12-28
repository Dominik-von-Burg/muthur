//! Attachments: files and pasted images the user hands to MUTHUR (and, through MUTHUR, to workers).
//! They live in state/attachments/<yyyy-mm-dd>/ (state/ is gitignored) and never go into a project repo.
use crate::call::Call;
use crate::cmd;
use crate::paths;
use crate::status;
use crate::{exec, refuse};
use serde_json::{json, Value};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};

/// state/attachments (workers get it through `--add-dir`).
pub fn dir(home: &Path) -> PathBuf {
    status::state_dir(home).join("attachments")
}

fn today(_home: &Path) -> String {
    let tz = status::load().map(|c| c.local).unwrap_or(jiff::tz::TimeZone::UTC);
    jiff::Timestamp::now().to_zoned(tz).strftime("%Y-%m-%d").to_string()
}

/// A file name that is safe on Windows: no folders, no reserved characters, no trailing dots or spaces.
pub(crate) fn clean_name(name: &str) -> String {
    let last = name.rsplit(['/', '\\']).next().unwrap_or("");
    let s: String = last.chars().map(|c| if c.is_control() || "<>:\"|?*".contains(c) { '_' } else { c }).collect();
    let s = s.trim().trim_end_matches('.').trim_end().to_string();
    if s.is_empty() || s == ".." {
        "file".into()
    } else {
        s
    }
}

/// Create `<folder>/<name>` (or `<stem>-2.<ext>`, `-3`, ...) exclusively and return the open file with its path.
fn create_unique(folder: &Path, name: &str) -> Result<(std::fs::File, PathBuf), String> {
    std::fs::create_dir_all(folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    let (stem, ext) = match name.rsplit_once('.').filter(|(s, _)| !s.is_empty()) {
        Some((s, e)) => (s.to_string(), format!(".{e}")),
        None => (name.to_string(), String::new()),
    };
    for i in 1..10_000 {
        let p = folder.join(if i == 1 { name.to_string() } else { format!("{stem}-{i}{ext}") });
        match OpenOptions::new().write(true).create_new(true).open(&p) {
            Ok(f) => return Ok((f, p)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(format!("{}: {e}", p.display())),
        }
    }
    Err(format!("too many files named {name} in {}", folder.display()))
}

pub fn save_file_in(root: &Path, date: &str, src: &Path) -> Result<PathBuf, String> {
    if !src.is_file() {
        return Err(refuse(format!("{} does not exist or is not a file", paths::display(src))));
    }
    let name = clean_name(&src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
    let mut input = std::fs::File::open(src).map_err(|e| format!("{}: {e}", src.display()))?;
    let (mut out, path) = create_unique(&root.join(date), &name)?;
    if let Err(e) = std::io::copy(&mut input, &mut out) {
        drop(out);
        std::fs::remove_file(&path).ok();
        return Err(format!("cannot copy {} to {}: {e}", src.display(), path.display()));
    }
    Ok(path)
}

pub fn save_bytes_in(root: &Path, date: &str, name: &str, bytes: &[u8]) -> Result<PathBuf, String> {
    let (mut out, path) = create_unique(&root.join(date), &clean_name(name))?;
    if let Err(e) = out.write_all(bytes) {
        drop(out);
        std::fs::remove_file(&path).ok();
        return Err(format!("{}: {e}", path.display()));
    }
    Ok(path)
}

/// Copy a file into today's attachments folder, keeping its name (`-2`, `-3` on collisions). Returns the new path.
pub fn save_file(home: &Path, src: &Path) -> Result<PathBuf, String> {
    save_file_in(&dir(home), &today(home), src)
}

/// Store bytes (e.g. a pasted PNG) as `name` in today's attachments folder.
pub fn save_bytes(home: &Path, name: &str, bytes: &[u8]) -> Result<PathBuf, String> {
    save_bytes_in(&dir(home), &today(home), name, bytes)
}

pub fn run(c: &cmd::Attach, call: &Call) -> Result<Value, String> {
    if c.files.is_empty() {
        return Err(refuse("usage: mu attach <file>... [--task <project>:<id>]"));
    }
    let ctx = status::load()?;
    let srcs: Vec<PathBuf> = c.files.iter().map(|f| paths::normalize(f, &call.cwd)).collect();
    if let Some(s) = srcs.iter().find(|s| !s.is_file()) {
        return Err(refuse(format!("{} does not exist or is not a file - nothing was copied", paths::display(s))));
    }
    let task = match &c.task {
        Some(t) => {
            let (p, id) = t.split_once(':').filter(|(p, i)| !p.is_empty() && !i.is_empty()).ok_or_else(|| refuse("--task must look like <project>:<id>"))?;
            Some((exec::tasks(&ctx, p)?, id.to_string()))
        }
        None => None,
    };
    let mut files = vec![];
    for s in &srcs {
        let p = save_file(&ctx.home, s)?;
        if let Some((db, id)) = &task {
            let note = format!("{} attachment: {}", exec::stamp(&ctx), paths::display(&p));
            db.note(id, &note).map_err(|e| format!("copied {} but the {} note failed: {e}", paths::display(&p), db.name_for(id)))?;
        }
        files.push(paths::display(&p));
    }
    Ok(json!({"files": files}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mu-attach-{name}-{}", std::process::id()));
        std::fs::remove_dir_all(&d).ok();
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn names_cleaned() {
        assert_eq!(clean_name("a/b\\c.txt"), "c.txt");
        assert_eq!(clean_name("we:ird*na?me.png"), "we_ird_na_me.png");
        assert_eq!(clean_name("Präsentation Q4.pptx"), "Präsentation Q4.pptx");
        assert_eq!(clean_name("x.txt. "), "x.txt");
        assert_eq!(clean_name(""), "file");
        assert_eq!(clean_name(".."), "file");
        assert_eq!(clean_name("../"), "file");
    }

    #[test]
    fn collisions_get_suffix() {
        let t = tmp("col");
        let src = t.join("Spec v2.pdf");
        std::fs::write(&src, "one").unwrap();
        let root = t.join("attachments");
        let a = save_file_in(&root, "2026-12-16", &src).unwrap();
        let b = save_file_in(&root, "2026-12-16", &src).unwrap();
        let c = save_file_in(&root, "2026-12-16", &src).unwrap();
        let other_day = save_file_in(&root, "2026-12-17", &src).unwrap();
        let names: Vec<String> = [&a, &b, &c, &other_day].iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
        assert_eq!(names, ["Spec v2.pdf", "Spec v2-2.pdf", "Spec v2-3.pdf", "Spec v2.pdf"]);
        assert!(paths::is_within(&a, &root) && a.parent().unwrap().ends_with("2026-12-16"));
        assert_eq!(std::fs::read_to_string(&c).unwrap(), "one");
        assert!(save_file_in(&root, "d", &t.join("missing.txt")).is_err());
        std::fs::remove_dir_all(&t).ok();
    }

    #[test]
    fn bytes_saved() {
        let t = tmp("bytes");
        let p = save_bytes_in(&t, "2026-12-16", "..\\evil/pasted.png", &[1, 2, 3]).unwrap();
        assert_eq!(p, t.join("2026-12-16").join("pasted.png"));
        assert_eq!(std::fs::read(&p).unwrap(), vec![1, 2, 3]);
        let p2 = save_bytes_in(&t, "2026-12-16", "pasted.png", &[4]).unwrap();
        assert!(p2.ends_with("pasted-2.png"));
        std::fs::remove_dir_all(&t).ok();
    }

    #[test]
    fn dir_is_under_state() {
        let h = tmp("dir");
        if std::env::var("MU_STATE_DIR").map_or(true, |s| s.is_empty()) {
            assert_eq!(dir(&h), h.join("state").join("attachments"));
        }
        std::fs::remove_dir_all(&h).ok();
    }
}
