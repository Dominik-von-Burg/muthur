//! Which folders Claude Code trusts (`~/.claude.json`), and its version.
use serde_json::Value;
use std::path::Path;

/// Claude Code compares trust paths case-sensitively apart from the drive letter, against the working directory as
/// spelled (seen with 2.1.351: a folder trusted from a shell in `/C/users/...` is trusted for `C:/users/...` and not for
/// `C:/Users/...`), so only the drive letter is folded here.
fn trust_path(p: &str) -> String {
    let s = mu_core::paths::slashes(p).trim_end_matches('/').to_string();
    let mut c = s.chars();
    match (c.next(), c.next()) {
        (Some(d), Some(':')) => format!("{}{}", d.to_ascii_lowercase(), &s[1..]),
        _ => s,
    }
}

/// The `~/.claude.json` project key that makes `path` trusted: the folder, or an ancestor up to and including its git
/// root (trust does not reach into a nested git repository), with hasTrustDialogAccepted true.
pub fn trusted_by(claude_json: &Value, path: &str) -> Option<String> {
    let keys: Vec<(&String, String)> = claude_json["projects"].as_object().into_iter().flatten().filter(|(_, v)| v["hasTrustDialogAccepted"] == true).map(|(k, _)| (k, trust_path(k))).collect();
    // Claude Code checks the folder as spelled in the process's working directory, which MUTHUR sets to the workspace
    let mut cur = trust_path(path);
    loop {
        if let Some((k, _)) = keys.iter().find(|(_, n)| *n == cur) {
            return Some((*k).clone());
        }
        if Path::new(&cur).join(".git").exists() {
            return None;
        }
        match cur.rfind('/') {
            Some(i) if i > 0 && !cur[..i].ends_with(':') => cur.truncate(i),
            _ => return None,
        }
    }
}

pub fn parse_version(s: &str) -> Option<(u32, u32, u32)> {
    let v: Vec<u32> = s.split_whitespace().next()?.split('.').filter_map(|n| n.parse().ok()).collect();
    (v.len() >= 3).then(|| (v[0], v[1], v[2]))
}

pub fn claude_json() -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(super::home_dir()?.join(".claude.json")).ok()?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn trust_lookup() {
        if !cfg!(windows) {
            let j = json!({"projects": {"/home/x/code": {"hasTrustDialogAccepted": true}, "/home/x/other": {"hasTrustDialogAccepted": false}}});
            assert_eq!(trusted_by(&j, "/home/x/code/proj/").as_deref(), Some("/home/x/code"));
            assert!(["/home/x/Code", "/home/x/other/sub", "/srv"].iter().all(|p| trusted_by(&j, p).is_none()));
            return;
        }
        let j = json!({"projects": {"C:/Users/x/code": {"hasTrustDialogAccepted": true}, "C:/Users/x/other": {"hasTrustDialogAccepted": false}, "c:/Users/x/Own": {"hasTrustDialogAccepted": true}}});
        assert_eq!(trusted_by(&j, "c:\\Users\\x\\code\\proj").as_deref(), Some("C:/Users/x/code"));
        assert_eq!(trusted_by(&j, "C:/Users/x/Own/").as_deref(), Some("c:/Users/x/Own"));
        assert!(trusted_by(&j, "C:/Users/x/own").is_none(), "Claude Code compares case-sensitively");
        assert!(trusted_by(&j, "C:/Users/x/other/sub").is_none());
        assert!(trusted_by(&j, "D:/code").is_none());
        assert_eq!(parse_version("2.1.346 (Claude Code)"), Some((2, 1, 346)));
        assert!(parse_version("2.0.9").unwrap() < super::super::MIN_VERSION);
    }
}
