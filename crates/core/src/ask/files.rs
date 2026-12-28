//! The files and web pages a question or an approval is about (`mu ask --file`, `--content`).
//!
//! MUTHUR keeps a copy of each file, and the user is shown that copy, checked against its sha256 each time. A digest check
//! on the original alone could only say "it changed": the user would then have nothing to decide on, and with the worker's
//! folder gone they would not see the file at all. The original is compared too, so a change is still reported.
//!
//! A copy is found by its content (state/question-files/<sha256>/<file name>), never by a path from the question.
use crate::cmd::AskedFile;
use crate::{attach, deliverable, paths, platform, refuse, status};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

/// What became of the file since the question was asked.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    /// Unchanged, or a web page.
    #[default]
    Same,
    /// The original has other content now; MUTHUR's copy shows what the question is about.
    Changed,
    /// The original is gone or cannot be read; MUTHUR's copy is there.
    Missing,
    /// Neither the original nor MUTHUR's copy has the content the question is about.
    Lost,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AskFile {
    pub name: String,
    /// The original; empty for a web page.
    pub path: String,
    pub url: Option<String>,
    pub sha256: String,
    /// The approval is bound to exactly this content (its digest).
    pub content: bool,
    /// Filled in by `check`, not part of the question.
    #[serde(default)]
    pub state: State,
}

/// sha256 as lower-case hex.
pub fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

impl AskFile {
    /// What the question says about it.
    pub fn to_json(&self) -> Value {
        match &self.url {
            Some(u) => json!({"name": self.name, "url": u}),
            None => json!({"name": self.name, "path": self.path, "sha256": self.sha256}),
        }
    }

    /// MUTHUR's copy, whether or not it exists. None for a web page and for a question without a usable digest.
    pub fn copy(&self, home: &Path) -> Option<PathBuf> {
        let hex = self.sha256.len() == 64 && self.sha256.bytes().all(|b| b.is_ascii_hexdigit());
        (self.url.is_none() && hex).then(|| status::state_dir(home).join("question-files").join(&self.sha256).join(attach::clean_name(&self.path)))
    }

    /// Whether these bytes are the content the question is about.
    pub fn is(&self, bytes: &[u8]) -> bool {
        sha256(bytes) == self.sha256
    }

    fn holds(&self, p: &Path) -> bool {
        p.is_file() && std::fs::read(p).is_ok_and(|b| self.is(&b))
    }

    /// Compare the original and the copy with the digest.
    pub fn check(&self, home: &Path) -> State {
        if self.url.is_some() {
            return State::Same;
        }
        let original = Path::new(&self.path);
        if self.holds(original) {
            return State::Same;
        }
        match self.copy(home).is_some_and(|c| self.holds(&c)) {
            false => State::Lost,
            true if original.is_file() => State::Changed,
            true => State::Missing,
        }
    }

    /// The file to show: always the content the question is about, MUTHUR's copy first.
    pub fn shown(&self, home: &Path) -> Result<PathBuf, String> {
        self.copy(home).into_iter().chain([PathBuf::from(&self.path)]).find(|p| self.holds(p)).ok_or_else(|| self.notice(State::Lost).unwrap_or_default())
    }

    /// What the user has to know about `state`, in a sentence or two.
    pub fn notice(&self, state: State) -> Option<String> {
        Some(match (state, self.content) {
            (State::Same, _) => return None,
            (State::Changed, true) => "The file was changed after you were asked. You see the version from the question, and your approval covers only that one.".into(),
            (State::Changed, false) => "The file was changed after you were asked. You see the version from the question.".into(),
            (State::Missing, _) => "The original was moved, deleted or cannot be read. You see the copy MUTHUR kept with the question.".into(),
            (State::Lost, true) => "The content to approve can no longer be shown: the file was changed or deleted, and MUTHUR has no copy. It cannot be approved: add a note, so that MUTHUR asks again with the current version.".into(),
            (State::Lost, false) => "This file can no longer be shown as it was when you were asked: it was changed or deleted, and MUTHUR has no copy.".into(),
        })
    }

    /// Scripts and programs are never opened, only shown as text.
    pub fn runs(&self) -> bool {
        self.url.is_none() && deliverable::is_blocked(Path::new(&self.path))
    }

    /// Open it in its own program (a web page in the browser).
    pub fn open(&self, home: &Path) -> Result<(), String> {
        if let Some(u) = &self.url {
            return deliverable::open_url(u);
        }
        if self.runs() {
            return Err(refuse(format!("{} is a script or program: MUTHUR shows it only as text", self.name)));
        }
        let p = self.shown(home)?;
        opener::open(&p).map_err(|e| format!("cannot open {}: {e}", paths::display(&p)))
    }

    /// Show it in its folder: the original while it is unchanged, else MUTHUR's copy.
    pub fn reveal(&self, home: &Path) -> Result<(), String> {
        if self.url.is_some() {
            return Err(refuse(format!("{} is a web page, not a file", self.name)));
        }
        let original = PathBuf::from(&self.path);
        let p = if self.holds(&original) { original } else { self.shown(home)? };
        opener::reveal(&p).map_err(|e| format!("cannot show {} in {}: {e}", paths::display(&p), platform::FILES))
    }
}

/// The files of a question, from its request's subject. The digest of an approval marks the file it is bound to.
pub fn parse(subject: &Value) -> Vec<AskFile> {
    let digest = subject["digest"].as_str().filter(|d| !d.is_empty());
    let text = |v: &Value| v.as_str().unwrap_or("").trim().to_string();
    subject["files"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|f| {
            let (path, url, sha256) = (text(&f["path"]), Some(text(&f["url"])).filter(|u| !u.is_empty()), text(&f["sha256"]).to_lowercase());
            let of = url.clone().unwrap_or_else(|| path.clone());
            if of.is_empty() {
                return None;
            }
            let name = Some(text(&f["name"])).filter(|n| !n.is_empty()).unwrap_or(of);
            let content = url.is_none() && digest.is_some_and(|d| d.eq_ignore_ascii_case(&sha256));
            Some(AskFile { name, path: if url.is_some() { String::new() } else { path }, url, sha256, content, state: State::Same })
        })
        .collect()
}

/// The files named on the command line, read once: what is hashed is what is kept.
#[derive(Default)]
pub struct Given {
    pub files: Vec<AskFile>,
    pub(super) bytes: Vec<Vec<u8>>,
    /// sha256 of the --content file.
    pub digest: Option<String>,
}

/// Read the files and web pages of a question. Refuses (2) what cannot be shown.
pub fn given(asked: &[AskedFile], cwd: &Path) -> Result<Given, String> {
    let mut out = Given::default();
    for AskedFile { place, content, name } in asked {
        let (content, name) = (*content, name.as_deref());
        if !content && deliverable::is_url(place) {
            let url = deliverable::check_url(place)?;
            let name = name.ok_or_else(|| refuse(format!("--name is required after --file {url} (the page title, and the version if it has one)")))?;
            out.files.push(AskFile { name: name.into(), url: Some(url), ..Default::default() });
            out.bytes.push(vec![]);
            continue;
        }
        let path = paths::normalize(place, cwd);
        if path.is_dir() {
            return Err(refuse(format!("{} is a folder - name the files inside", paths::display(&path))));
        }
        let bytes = std::fs::read(&path).map_err(|e| refuse(format!("cannot read {}: {e}", paths::display(&path))))?;
        let sha256 = sha256(&bytes);
        if content {
            out.digest = Some(sha256.clone());
        }
        let path = paths::display(&paths::canonical(&path)?);
        // the content file may be named with --file too: one row
        if let Some(i) = out.files.iter().position(|f| f.path == path) {
            let f = &mut out.files[i];
            (f.sha256, f.content) = (sha256, f.content || content);
            if let Some(n) = name {
                f.name = n.into();
            }
            out.bytes[i] = bytes;
            continue;
        }
        let name = name.map(String::from).unwrap_or_else(|| attach::clean_name(&path));
        out.files.push(AskFile { name, path, sha256, content, ..Default::default() });
        out.bytes.push(bytes);
    }
    Ok(out)
}

impl Given {
    /// Keep a copy of every file. The same content is kept once, read-only, so a program that opens it cannot change it.
    pub fn keep(&self, home: &Path) -> Result<(), String> {
        for (f, bytes) in self.files.iter().zip(&self.bytes) {
            let Some(copy) = f.copy(home).filter(|c| !f.holds(c)) else { continue };
            let failed = |e: String| format!("nothing was asked: cannot keep a copy of {}: {e}", f.name);
            std::fs::create_dir_all(copy.parent().unwrap_or(home)).map_err(|e| failed(e.to_string()))?;
            // a damaged copy is replaced
            platform::make_replaceable(&copy);
            status::write_atomic(&copy, bytes).map_err(failed)?;
            if let Ok(m) = std::fs::metadata(&copy) {
                let mut p = m.permissions();
                p.set_readonly(true);
                std::fs::set_permissions(&copy, p).ok();
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[allow(clippy::permissions_set_readonly_false)]
    fn writable(p: &Path) {
        let mut perm = std::fs::metadata(p).unwrap().permissions();
        perm.set_readonly(false);
        std::fs::set_permissions(p, perm).unwrap();
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mu-askfiles-{name}-{}", std::process::id()));
        clean(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// Also removes the read-only copies.
    fn clean(d: &Path) {
        for e in std::fs::read_dir(d.join("state/question-files")).into_iter().flatten().flatten() {
            std::fs::read_dir(e.path()).into_iter().flatten().flatten().for_each(|f| writable(&f.path()));
        }
        std::fs::remove_dir_all(d).ok();
    }

    fn ask(d: &Path, args: &[&str]) -> Result<Given, String> {
        let c: crate::cmd::Ask = crate::cmd::parse(&[&["ask", "p", "p-1"][..], args].concat())?.try_into().unwrap();
        given(&c.files, d)
    }

    #[test]
    fn files_are_named_kept_once_and_read_back() {
        let d = tmp("given");
        std::fs::write(d.join("plan.md"), "# Plan").unwrap();
        std::fs::write(d.join("deck.pptx"), "PK").unwrap();
        let g = ask(&d, &["--file", "plan.md", "--name", "The plan", "--file", "https://x.y/1", "--name", "Page (v2)", "--file", "plan.md", "--content", "deck.pptx"]).unwrap();
        assert_eq!(g.files.iter().map(|f| (f.name.as_str(), f.content)).collect::<Vec<_>>(), [("The plan", false), ("Page (v2)", false), ("deck.pptx", true)]);
        g.keep(&d).unwrap();
        g.keep(&d).unwrap();
        let copy = g.files[0].copy(&d).unwrap();
        assert!(copy.ends_with("plan.md") && std::fs::metadata(&copy).unwrap().permissions().readonly());
        let list: Vec<Value> = g.files.iter().map(AskFile::to_json).collect();
        assert_eq!(parse(&json!({"digest": g.digest, "files": list})), g.files);
        clean(&d);
    }

    #[test]
    fn content_named_twice_is_one_row() {
        let d = tmp("twice");
        std::fs::write(d.join("a.md"), "x").unwrap();
        for args in [["--file", "a.md", "--name", "Draft", "--content", "a.md"], ["--content", "a.md", "--file", "a.md", "--name", "Draft"]] {
            let g = ask(&d, &args).unwrap();
            assert_eq!((g.files.len(), g.files[0].name.as_str(), g.files[0].content), (1, "Draft", true));
        }
        clean(&d);
    }

    #[test]
    fn refusals() {
        assert_eq!(sha256(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        let d = tmp("refuse");
        std::fs::write(d.join("a.md"), "x").unwrap();
        for (args, why) in [
            (vec!["--file", "gone.md"], "cannot read"),
            (vec!["--file", "."], "folder"),
            (vec!["--file", "https://x.y/1"], "--name is required"),
            (vec!["--file", "https:///x", "--name", "n"], "not a valid"),
            (vec!["--name", "n", "--file", "a.md"], "goes right after"),
            (vec!["--file", "a.md", "--question", "Q?", "--name", "n"], "goes right after"),
            (vec!["--content", "a.md", "--content", "a.md"], "given twice"),
        ] {
            let e = ask(&d, &args).err().unwrap_or_default();
            assert!(e.starts_with('\u{2}') && e.contains(why), "{args:?}: {e}");
        }
        clean(&d);
    }

    /// The user sees the content they were asked about, or is told that it is gone; never the new text.
    #[test]
    fn a_changed_or_missing_file_still_shows_the_content_of_the_question() {
        let d = tmp("changed");
        let original = d.join("draft.md");
        std::fs::write(&original, "approved text").unwrap();
        let g = ask(&d, &["--content", "draft.md"]).unwrap();
        let f = &g.files[0];
        assert_eq!(f.check(&d), State::Same, "the original is there");
        g.keep(&d).unwrap();
        let shown = || f.shown(&d).map(|p| std::fs::read_to_string(p).unwrap());

        std::fs::write(&original, "other text").unwrap();
        assert_eq!((f.check(&d), shown().as_deref()), (State::Changed, Ok("approved text")));
        assert!(f.notice(State::Changed).unwrap().contains("covers only that one"));
        std::fs::remove_file(&original).unwrap();
        assert_eq!((f.check(&d), shown().as_deref()), (State::Missing, Ok("approved text")));

        // a copy somebody changed is not shown either
        let copy = f.copy(&d).unwrap();
        writable(&copy);
        std::fs::write(&copy, "forged").unwrap();
        assert_eq!(f.check(&d), State::Lost);
        assert!(shown().unwrap_err().contains("cannot be approved") && f.open(&d).is_err() && f.reveal(&d).is_err());
        std::fs::write(&original, "approved text").unwrap();
        assert_eq!((f.check(&d), shown().as_deref()), (State::Same, Ok("approved text")), "the original has the content again");
        g.keep(&d).unwrap();
        assert!(f.holds(&copy), "asking again repairs the copy");
        clean(&d);
    }

    #[test]
    fn damaged_metadata_is_never_a_path_to_a_copy() {
        for files in [json!("not json"), json!({"path": "x"}), json!([1, {"name": "n"}, {"path": " "}]), Value::Null] {
            assert!(parse(&json!({"files": files})).is_empty(), "{files}");
        }
        let f = &parse(&json!({"digest": "", "files": [{"path": "C:/gone/x.md", "sha256": "../../secrets"}]}))[0];
        assert_eq!((f.name.as_str(), f.content, f.copy(Path::new("."))), ("C:/gone/x.md", false, None));
        assert_eq!(f.check(Path::new(".")), State::Lost);
    }

    #[test]
    fn scripts_are_never_opened() {
        let d = tmp("script");
        std::fs::write(d.join("deploy.ps1"), "rm x").unwrap();
        let g = ask(&d, &["--file", "deploy.ps1"]).unwrap();
        g.keep(&d).unwrap();
        assert!(g.files[0].runs() && g.files[0].open(&d).unwrap_err().contains("only as text"));
        clean(&d);
    }
}
