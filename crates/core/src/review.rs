//! What the user reviews of a pull request, whichever host it is on; never serialized to MUTHUR's coordination store.
//! Hosts fill in a `Review`; the git diff every host serves is split into files here.
use crate::code_host::Checks;
use serde_json::{json, Value};

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct FileDiff {
    pub path: String,
    pub additions: u64,
    pub deletions: u64,
    /// Hunks only (from the first `@@` line), empty for renames without edits, binary files and unavailable diffs.
    pub patch: String,
    pub note: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Review {
    pub title: String,
    pub body: String,
    pub url: String,
    pub head_sha: String,
    pub base: String,
    pub base_sha: String,
    pub state: String,
    pub draft: bool,
    pub files: Vec<FileDiff>,
    pub checks: Checks,
    pub review_decision: String,
}

/// What a later look at the pull request means for the review the user has open.
#[derive(Clone, Debug, PartialEq)]
pub enum Fresh {
    /// Nothing the user sees changed.
    Same,
    /// The same head and destination: the review with its title, description, state, checks and decision as they are now.
    /// The changed files are the ones already loaded, and an approval of it is still an approval of what was read.
    Updated(Review),
    /// Another head or destination: what is on screen is an old version, and its approval would be refused.
    Newer,
}

impl Review {
    /// Compare the loaded review with `now`, the pull request as the host shows it at this moment (`CodeHost::glance`:
    /// everything but the changed files).
    pub fn freshen(&self, now: &Review) -> Fresh {
        if (&self.head_sha, &self.base, &self.base_sha) != (&now.head_sha, &now.base, &now.base_sha) {
            return Fresh::Newer;
        }
        let mut next = self.clone();
        next.title.clone_from(&now.title);
        next.body.clone_from(&now.body);
        next.state.clone_from(&now.state);
        next.draft = now.draft;
        next.checks = now.checks.clone();
        next.review_decision.clone_from(&now.review_decision);
        if next == *self {
            Fresh::Same
        } else {
            Fresh::Updated(next)
        }
    }

    /// Why this review cannot be approved, None when it can: only an open pull request that is not a draft.
    pub fn not_approvable(&self) -> Option<&'static str> {
        match self.state.as_str() {
            "MERGED" => Some("This pull request is merged. There is nothing left to approve."),
            "CLOSED" => Some("This pull request was closed without merging. There is nothing to approve."),
            "OPEN" if self.draft => Some("This pull request is a draft now. It can be approved once it is ready for review again."),
            "OPEN" if self.head_sha.is_empty() => Some("The head of this pull request is unknown, so it cannot be approved."),
            "OPEN" => None,
            _ => Some("The state of this pull request is unknown, so it cannot be approved."),
        }
    }

    pub fn to_json(&self, with_patch: bool) -> Value {
        let files: Vec<Value> = self
            .files
            .iter()
            .map(|f| {
                let mut v = json!({"path": f.path, "additions": f.additions, "deletions": f.deletions});
                if let Some(n) = &f.note {
                    v["note"] = json!(n);
                }
                if with_patch {
                    v["patch"] = json!(f.patch);
                }
                v
            })
            .collect();
        json!({"title": self.title, "body": self.body, "url": self.url, "head_sha": self.head_sha, "base": self.base,
               "state": self.state, "draft": self.draft, "review_decision": self.review_decision,
               "files": files, "checks": self.checks.to_json()})
    }
}

/// Decode a git-quoted path (`"b/Pr\303\244sentation.pptx"`) or return it unchanged.
fn unquote(s: &str) -> String {
    let s = s.trim_end_matches(['\r', '\t']);
    let Some(inner) = s.strip_prefix('"').and_then(|r| r.strip_suffix('"')) else {
        return s.to_string();
    };
    let (b, mut out, mut i) = (inner.as_bytes(), vec![], 0);
    while i < b.len() {
        if b[i] != b'\\' || i + 1 >= b.len() {
            out.push(b[i]);
            i += 1;
            continue;
        }
        let c = b[i + 1];
        if (b'0'..=b'7').contains(&c) {
            let oct: String = b[i + 1..].iter().take(3).take_while(|d| (b'0'..=b'7').contains(d)).map(|d| *d as char).collect();
            out.push(u8::from_str_radix(&oct, 8).unwrap_or(b'?'));
            i += 1 + oct.len();
        } else {
            out.push(match c {
                b'n' => b'\n',
                b't' => b'\t',
                b'r' => b'\r',
                c => c,
            });
            i += 2;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn strip_ab(p: String) -> Option<String> {
    (p != "/dev/null").then(|| p.strip_prefix("a/").or_else(|| p.strip_prefix("b/")).map(String::from).unwrap_or(p))
}

/// Path from the text after `diff --git `: `a/P b/P`, with quotes and spaces handled (the b side wins).
fn header_path(rest: &str) -> Option<String> {
    let rest = rest.trim_end_matches('\r');
    if let Some(quoted) = rest.strip_prefix('"') {
        let mut esc = false;
        let end = quoted
            .char_indices()
            .find(|(_, c)| {
                let hit = *c == '"' && !esc;
                esc = *c == '\\' && !esc;
                hit
            })?
            .0
            + 2;
        return strip_ab(unquote(rest[end..].trim_start()));
    }
    if let Some(i) = rest.find(" \"b/") {
        return strip_ab(unquote(&rest[i + 1..]));
    }
    // plain: "a/P b/P" -> P is the same on both sides unless renamed
    let l = rest.len();
    if l >= 5 && (l - 5).is_multiple_of(2) {
        let n = (l - 5) / 2;
        if rest.is_char_boundary(2 + n) && rest.is_char_boundary(l - n) && rest[2..2 + n] == rest[l - n..] {
            return Some(rest[l - n..].to_string());
        }
    }
    strip_ab(rest[rest.rfind(" b/")? + 1..].to_string())
}

struct Chunk {
    path: String,
    patch: String,
    note: Option<String>,
}

fn chunks(text: &str) -> Vec<Chunk> {
    let lines: Vec<&str> = text.split('\n').collect();
    let starts: Vec<usize> = lines.iter().enumerate().filter(|(_, l)| l.starts_with("diff --git a/") || l.starts_with("diff --git \"a/")).map(|(i, _)| i).collect();
    let mut out = vec![];
    for (k, &s) in starts.iter().enumerate() {
        let e = starts.get(k + 1).copied().unwrap_or(lines.len());
        let body = &lines[s..e];
        let hunk_at = body.iter().position(|l| l.starts_with("@@"));
        let head = &body[..hunk_at.unwrap_or(body.len())];
        let find = |p: &str| head.iter().find_map(|l| l.strip_prefix(p)).map(|v| v.trim_end_matches('\r'));
        let path = find("rename to ")
            .map(unquote)
            .or_else(|| find("+++ ").and_then(|v| strip_ab(unquote(v))))
            .or_else(|| find("--- ").and_then(|v| strip_ab(unquote(v))))
            .or_else(|| header_path(&body[0]["diff --git ".len()..]));
        let Some(path) = path else { continue };
        let binary = head.iter().any(|l| l.starts_with("Binary files ") || l.starts_with("GIT binary patch"));
        let note = if binary {
            Some("binary file, no text diff".to_string())
        } else if let Some(from) = find("rename from ") {
            Some(format!("renamed from {}", unquote(from)))
        } else if hunk_at.is_none() {
            Some(
                if find("new file mode ").is_some() {
                    "empty new file"
                } else if find("deleted file mode ").is_some() {
                    "deleted empty file"
                } else {
                    "no content changes (mode change)"
                }
                .to_string(),
            )
        } else {
            None
        };
        let mut patch = if binary { String::new() } else { hunk_at.map(|h| body[h..].join("\n")).unwrap_or_default() };
        while patch.ends_with('\n') {
            patch.pop();
        }
        out.push(Chunk { path, patch, note: if binary || hunk_at.is_none() || find("rename from ").is_some() { note } else { None } });
    }
    out
}

fn count(patch: &str) -> (u64, u64) {
    patch.split('\n').fold((0, 0), |(a, d), l| match l.as_bytes().first() {
        Some(b'+') => (a + 1, d),
        Some(b'-') => (a, d + 1),
        _ => (a, d),
    })
}

/// The changed files: those in `diff`, completed by the host's own `listing` (path, additions, deletions), which also
/// covers files the diff leaves out.
pub fn files_of(diff: &str, listing: Vec<FileDiff>) -> Vec<FileDiff> {
    let mut files: Vec<FileDiff> = vec![];
    for c in chunks(diff) {
        let (additions, deletions) = count(&c.patch);
        files.push(FileDiff { path: c.path, additions, deletions, patch: c.patch, note: c.note });
    }
    for f in listing {
        match files.iter_mut().find(|x| x.path == f.path) {
            Some(x) if x.patch.is_empty() => (x.additions, x.deletions) = (f.additions, f.deletions),
            Some(_) => {}
            None => files.push(FileDiff { note: (!diff.is_empty()).then(|| "not in the diff".to_string()), ..f }),
        }
    }
    files
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split_diff(text: &str) -> Vec<(String, String)> {
        chunks(text).into_iter().map(|c| (c.path, c.patch)).collect()
    }
    const DIFF: &str = "diff --git a/src/new.rs b/src/new.rs
new file mode 100644
index 0000000..e69de29
--- /dev/null
+++ b/src/new.rs
@@ -0,0 +1,2 @@
+fn a() {}
+fn b() {}
diff --git a/old.txt b/old.txt
deleted file mode 100644
index 1111111..0000000
--- a/old.txt
+++ /dev/null
@@ -1,2 +0,0 @@
-one
-two
diff --git a/docs/a.md b/docs/b.md
similarity index 100%
rename from docs/a.md
rename to docs/b.md
diff --git a/img/logo.png b/img/logo.png
new file mode 100644
index 0000000..2222222
Binary files /dev/null and b/img/logo.png differ
diff --git a/my docs/read me.md b/my docs/read me.md
index 3333333..4444444 100644
--- a/my docs/read me.md\t
+++ b/my docs/read me.md\t
@@ -1,3 +1,3 @@
 keep
-old
+new
+++ b/not a header
 tail
diff --git \"a/Pr\\303\\244sentation.md\" \"b/Pr\\303\\244sentation.md\"
index 5555555..6666666 100644
--- \"a/Pr\\303\\244sentation.md\"
+++ \"b/Pr\\303\\244sentation.md\"
@@ -1 +1 @@
-x
+y
diff --git a/empty.txt b/empty.txt
new file mode 100644
index 0000000..e69de29
";

    #[test]
    fn splits_every_kind() {
        let f = split_diff(DIFF);
        let names: Vec<&str> = f.iter().map(|(p, _)| p.as_str()).collect();
        assert_eq!(names, ["src/new.rs", "old.txt", "docs/b.md", "img/logo.png", "my docs/read me.md", "Präsentation.md", "empty.txt"]);
        assert_eq!(f[0].1, "@@ -0,0 +1,2 @@\n+fn a() {}\n+fn b() {}");
        assert_eq!(f[1].1, "@@ -1,2 +0,0 @@\n-one\n-two");
        assert_eq!(f[2].1, "");
        assert_eq!(f[3].1, "");
        assert!(f[4].1.starts_with("@@ -1,3 +1,3 @@\n keep") && f[4].1.contains("+++ b/not a header") && f[4].1.ends_with(" tail"));
        assert_eq!(f[5].1, "@@ -1 +1 @@\n-x\n+y");
        assert_eq!(f[6].1, "");
    }

    #[test]
    fn notes_and_counts() {
        let f = |path: &str, additions, deletions| FileDiff { path: path.into(), additions, deletions, ..Default::default() };
        let files = files_of(DIFF, vec![f("docs/b.md", 0, 0), f("src/new.rs", 2, 0), f("extra.txt", 5, 1)]);
        let by = |p: &str| files.iter().find(|f| f.path == p).unwrap();
        assert_eq!(by("docs/b.md").note.as_deref(), Some("renamed from docs/a.md"));
        assert_eq!(by("img/logo.png").note.as_deref(), Some("binary file, no text diff"));
        assert_eq!(by("empty.txt").note.as_deref(), Some("empty new file"));
        assert_eq!((by("src/new.rs").additions, by("src/new.rs").deletions), (2, 0));
        assert_eq!((by("my docs/read me.md").additions, by("my docs/read me.md").deletions), (2, 1), "'+++ ' inside a hunk is content");
        assert_eq!(by("extra.txt").note.as_deref(), Some("not in the diff"));
    }

    #[test]
    fn header_only_paths() {
        assert_eq!(header_path("a/x y/z.txt b/x y/z.txt").as_deref(), Some("x y/z.txt"));
        assert_eq!(header_path("a/old name.txt b/new name.txt").as_deref(), Some("new name.txt"));
        assert_eq!(header_path("a/ä.txt b/ä.txt").as_deref(), Some("ä.txt"));
        assert_eq!(header_path("\"a/Pr\\303\\244.md\" \"b/Pr\\303\\244.md\"").as_deref(), Some("Pr\u{e4}.md"));
        assert_eq!(unquote("\"a\\\"b\\\\c\\td\""), "a\"b\\c\td");
        assert!(split_diff("").is_empty() && split_diff("not a diff\n").is_empty());
        // CRLF headers
        assert_eq!(split_diff("diff --git a/f.txt b/f.txt\r\nnew file mode 100644\r\n")[0].0, "f.txt");
    }

    fn open_review() -> Review {
        Review {
            title: "Old title".into(),
            body: "Old text".into(),
            head_sha: "a".repeat(40),
            base: "main".into(),
            base_sha: "b".repeat(40),
            state: "OPEN".into(),
            files: vec![FileDiff { path: "a.rs".into(), additions: 1, patch: "@@ -0,0 +1 @@\n+x".into(), ..Default::default() }],
            ..Default::default()
        }
    }

    /// What the host says now has no changed files (`CodeHost::glance`).
    fn glance(rv: &Review) -> Review {
        Review { files: vec![], ..rv.clone() }
    }

    #[test]
    fn a_new_head_or_destination_makes_the_open_review_an_old_version() {
        let shown = open_review();
        assert_eq!(shown.freshen(&glance(&shown)), Fresh::Same);
        let changes: [fn(&mut Review); 3] = [|r| r.head_sha = "c".repeat(40), |r| r.base = "release".into(), |r| r.base_sha = "d".repeat(40)];
        for change in changes {
            let mut now = glance(&shown);
            change(&mut now);
            // also when the title changed with it: nothing of the new version is mixed into the old one
            now.title = "New title".into();
            assert_eq!(shown.freshen(&now), Fresh::Newer);
        }
    }

    #[test]
    fn a_new_title_description_or_check_shows_in_the_open_review() {
        let shown = open_review();
        let mut now = glance(&shown);
        now.title = "New title".into();
        now.body = "New text".into();
        now.checks.failed = vec!["test".into()];
        now.review_decision = "CHANGES_REQUESTED".into();
        let Fresh::Updated(next) = shown.freshen(&now) else { panic!("an edited title and description must show") };
        assert_eq!((next.title.as_str(), next.body.as_str(), &next.checks, next.review_decision.as_str()), ("New title", "New text", &now.checks, "CHANGES_REQUESTED"));
        // the same head: the files read stay, and so does what an approval binds to
        assert_eq!((&next.files, &next.head_sha, &next.base, &next.base_sha), (&shown.files, &shown.head_sha, &shown.base, &shown.base_sha));
        assert_eq!(next.freshen(&now), Fresh::Same);
    }

    #[test]
    fn a_pull_request_merged_closed_or_made_a_draft_while_open_cannot_be_approved() {
        let shown = open_review();
        assert_eq!(shown.not_approvable(), None);
        for (state, draft, word) in [("MERGED", false, "merged"), ("CLOSED", false, "closed"), ("OPEN", true, "draft"), ("", false, "unknown")] {
            let mut now = glance(&shown);
            (now.state, now.draft) = (state.into(), draft);
            let Fresh::Updated(next) = shown.freshen(&now) else { panic!("{word}: the state must show") };
            assert!(next.not_approvable().is_some_and(|why| why.contains(word)), "{word}");
        }
        // merged with one more commit pushed first: an old version, not a silent update
        let mut now = glance(&shown);
        (now.state, now.head_sha) = ("MERGED".into(), "c".repeat(40));
        assert_eq!(shown.freshen(&now), Fresh::Newer);
    }

    #[test]
    fn review_json_shape() {
        let r = Review { head_sha: "abc".into(), files: files_of(DIFF, vec![]), ..Default::default() };
        assert_eq!(r.files.len(), 7);
        let j = r.to_json(false);
        assert!(j["files"][0].get("patch").is_none() && r.to_json(true)["files"][0]["patch"].as_str().unwrap().starts_with("@@"));
    }
}
