//! Read-only GitHub presentation. Only the desktop calls it; it never merges.
use super::{repo_of_url, report};
use mu_core::code_host::Revision;
use mu_core::review::{files_of, FileDiff, Review};
use serde_json::Value;
use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Everything of a PR but its diff; without the file list it is `GLANCE`, a single request however many files changed.
const FIELDS: &str = "number,title,body,url,state,isDraft,headRefOid,baseRefName,baseRefOid,reviewDecision,statusCheckRollup,files";
const GLANCE: &str = "number,title,body,url,state,isDraft,headRefOid,baseRefName,baseRefOid,reviewDecision,statusCheckRollup";

pub fn gh(args: &[&str]) -> Result<String, String> {
    // Never search the current workspace or run a shell shim.
    let name = format!("gh{}", std::env::consts::EXE_SUFFIX);
    let path = std::env::var_os("PATH").unwrap_or_default();
    let exe = std::env::split_paths(&path).filter(|p| p.is_absolute()).map(|p| p.join(&name)).find(|p| p.is_file()).ok_or("Install GitHub CLI and add it to PATH.")?;
    let mut cmd = Command::new(exe);
    mu_core::platform::no_window(&mut cmd);
    let mut child = cmd.args(args).env("GH_PROMPT_DISABLED", "1").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| format!("Starting gh: {e}"))?;
    // Bound retained output, while draining both pipes so the process cannot deadlock.
    fn drain(mut pipe: impl Read) -> Result<Vec<u8>, String> {
        const LIMIT: usize = 8 * 1024 * 1024;
        let mut bytes = Vec::new();
        let mut buf = [0; 8192];
        loop {
            let n = pipe.read(&mut buf).map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            if bytes.len() <= LIMIT {
                bytes.extend_from_slice(&buf[..n]);
            }
        }
        if bytes.len() > LIMIT {
            return Err("GitHub response exceeds 8 MiB; review it in GitHub.".into());
        }
        Ok(bytes)
    }
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    let out = std::thread::spawn(move || drain(stdout));
    let err = std::thread::spawn(move || drain(stderr));
    let deadline = Instant::now() + Duration::from_secs(120);
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("GitHub query timed out or could not be observed; retry.".into());
            }
        }
    };
    let out = out.join().map_err(|_| "GitHub output reader failed")??;
    let err = err.join().map_err(|_| "GitHub error reader failed")??;
    if !status.success() {
        return Err(format!("GitHub query failed: {}", String::from_utf8_lossy(&err).trim()));
    }
    String::from_utf8(out).map_err(|e| e.to_string())
}

pub fn view(repo: &str, n: &str, run: &impl Fn(&[&str]) -> Result<String, String>) -> Result<Value, String> {
    view_fields(repo, n, FIELDS, run)
}

fn view_fields(repo: &str, n: &str, fields: &str, run: &impl Fn(&[&str]) -> Result<String, String>) -> Result<Value, String> {
    let v: Value = serde_json::from_str(&run(&["pr", "view", n, "-R", repo, "--json", fields])?).map_err(|e| e.to_string())?;
    if v["number"].to_string() != n
        || !repo_of_url(v["url"].as_str().unwrap_or("")).is_some_and(|r| r.eq_ignore_ascii_case(repo))
        || !mu_core::exec::is_sha40(v["headRefOid"].as_str().unwrap_or(""))
        || !mu_core::exec::is_sha40(v["baseRefOid"].as_str().unwrap_or(""))
        || v["baseRefName"].as_str().unwrap_or("").is_empty()
    {
        return Err("GitHub returned a different PR or an incomplete revision. Check the request.".into());
    }
    Ok(v)
}

/// What an approval binds to. A missing draft flag counts as a draft: it cannot be approved.
pub fn revision(v: &Value) -> Revision {
    let s = |k: &str| v[k].as_str().unwrap_or("").to_string();
    Revision { head: s("headRefOid"), base: s("baseRefName"), base_sha: s("baseRefOid"), state: report::state(v), draft: v["isDraft"] != false }
}

pub fn review_with(repo: &str, n: &str, run: &impl Fn(&[&str]) -> Result<String, String>) -> Result<Review, String> {
    let before = view(repo, n, run)?;
    let diff = run(&["pr", "diff", n, "-R", repo, "--color=never"])?;
    let after = view(repo, n, run)?;
    if revision(&before) != revision(&after) {
        return Err("PR changed while loading. Reload and review again.".into());
    }
    Ok(review_from(&after, &diff))
}

/// The PR as it is now, without its changed files: one `gh` call.
pub fn glance_with(repo: &str, n: &str, run: &impl Fn(&[&str]) -> Result<String, String>) -> Result<Review, String> {
    Ok(review_from(&view_fields(repo, n, GLANCE, run)?, ""))
}

fn review_from(v: &Value, diff: &str) -> Review {
    let s = |k: &str| v[k].as_str().unwrap_or("").to_string();
    let listing = v["files"].as_array().into_iter().flatten().map(|f| FileDiff {
        path: f["path"].as_str().unwrap_or("?").to_string(),
        additions: f["additions"].as_u64().unwrap_or(0),
        deletions: f["deletions"].as_u64().unwrap_or(0),
        ..Default::default()
    });
    Review {
        title: s("title"),
        body: s("body"),
        url: s("url"),
        head_sha: s("headRefOid"),
        base: s("baseRefName"),
        base_sha: s("baseRefOid"),
        state: s("state"),
        draft: v["isDraft"].as_bool().unwrap_or(false),
        files: files_of(diff, listing.collect()),
        checks: report::checks(&v["statusCheckRollup"]),
        review_decision: s("reviewDecision"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn review_reads_diff_between_matching_observations() {
        let v = serde_json::json!({"number":7,"url":"https://github.com/o/r/pull/7","headRefOid":"a".repeat(40),"baseRefName":"main","baseRefOid":"b".repeat(40),"state":"OPEN","isDraft":false});
        let calls = std::cell::Cell::new(0);
        let run = |args: &[&str]| {
            calls.set(calls.get() + 1);
            if args[1] == "diff" {
                Ok(String::new())
            } else {
                Ok(v.to_string())
            }
        };
        assert_eq!(review_with("o/r", "7", &run).unwrap().head_sha, "a".repeat(40));
        assert_eq!(calls.get(), 3);
        calls.set(0);
        let changed = |args: &[&str]| {
            calls.set(calls.get() + 1);
            if args[1] == "diff" {
                return Ok(String::new());
            }
            let mut v = v.clone();
            if calls.get() == 3 {
                v["headRefOid"] = serde_json::json!("c".repeat(40));
            }
            Ok(v.to_string())
        };
        assert!(review_with("o/r", "7", &changed).is_err());
    }
    #[test]
    fn a_glance_is_one_call_without_the_files_and_sees_what_changed() {
        use mu_core::review::Fresh;
        let pr = |head: &str, title: &str, state: &str| {
            serde_json::json!({"number":7,"url":"https://github.com/o/r/pull/7","title":title,"body":"text","headRefOid":head.repeat(40),
            "baseRefName":"main","baseRefOid":"b".repeat(40),"state":state,"isDraft":false,"reviewDecision":"","statusCheckRollup":[],"files":[{"path":"a.txt","additions":1,"deletions":0}]})
        };
        let now = std::cell::RefCell::new(pr("a", "Old", "OPEN"));
        let calls = std::cell::RefCell::new(Vec::<String>::new());
        let run = |args: &[&str]| {
            calls.borrow_mut().push(args.join(" "));
            if args[1] == "diff" {
                Ok("diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -0,0 +1 @@\n+x\n".into())
            } else {
                Ok(now.borrow().to_string())
            }
        };
        let shown = review_with("o/r", "7", &run).unwrap();
        calls.borrow_mut().clear();
        assert_eq!(shown.freshen(&glance_with("o/r", "7", &run).unwrap()), Fresh::Same);
        assert_eq!(*calls.borrow(), [format!("pr view 7 -R o/r --json {GLANCE}")]);
        assert!(!GLANCE.contains("files"));
        // an edited title
        *now.borrow_mut() = pr("a", "New", "OPEN");
        let Fresh::Updated(next) = shown.freshen(&glance_with("o/r", "7", &run).unwrap()) else { panic!("the new title must show") };
        assert_eq!((next.title.as_str(), next.files.len()), ("New", 1));
        // merged while open
        *now.borrow_mut() = pr("a", "Old", "MERGED");
        let Fresh::Updated(next) = shown.freshen(&glance_with("o/r", "7", &run).unwrap()) else { panic!("the merge must show") };
        assert!(next.not_approvable().is_some());
        // a push
        *now.borrow_mut() = pr("c", "Old", "OPEN");
        assert_eq!(shown.freshen(&glance_with("o/r", "7", &run).unwrap()), Fresh::Newer);
        // another PR's answer is not taken for this one
        now.borrow_mut()["number"] = serde_json::json!(8);
        assert!(glance_with("o/r", "7", &run).is_err());
    }

    #[test]
    fn changed_destination_is_not_the_same_revision() {
        let a = serde_json::json!({"headRefOid":"a","baseRefName":"main","baseRefOid":"b","state":"OPEN","isDraft":false});
        let mut b = a.clone();
        assert_eq!(revision(&a), revision(&b));
        b["baseRefName"] = serde_json::json!("release");
        assert_ne!(revision(&a), revision(&b));
        b = a.clone();
        b["baseRefOid"] = serde_json::json!("c");
        assert_ne!(revision(&a), revision(&b));
    }

    #[test]
    fn review_fields() {
        let v = serde_json::json!({"title": "T", "headRefOid": "abc", "baseRefName": "master", "state": "MERGED", "isDraft": false, "reviewDecision": null,
                       "statusCheckRollup": [], "files": [{"path": "a.txt", "additions": 5, "deletions": 1}]});
        let r = review_from(&v, "");
        assert_eq!((r.head_sha.as_str(), r.review_decision.as_str(), r.state.as_str()), ("abc", "", "MERGED"));
        assert_eq!((r.files[0].path.as_str(), r.files[0].additions, r.files[0].deletions), ("a.txt", 5, 1));
    }
}
