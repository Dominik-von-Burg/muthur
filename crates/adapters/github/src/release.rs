//! Releases of a GitHub repository, for MUTHUR's own updates. Both calls only read, through `gh` (which uses HTTPS).
use mu_core::code_host::Release;
use serde_json::Value;
use std::path::Path;

fn read(json: &str) -> Result<Release, String> {
    let v: Value = serde_json::from_str(json).map_err(|e| format!("gh returned invalid JSON: {e}"))?;
    let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
    let r = Release { tag: text(&v["tag_name"]), created_at: text(&v["created_at"]), assets: v["assets"].as_array().into_iter().flatten().map(|a| (text(&a["name"]), text(&a["digest"]))).collect() };
    if r.tag.is_empty() || r.created_at.is_empty() {
        return Err("gh returned something else than a release".into());
    }
    Ok(r)
}

pub fn latest(repo: &str) -> Result<Release, String> {
    read(&mu_core::run_raw("gh", &["api", "--hostname", "github.com", &format!("repos/{repo}/releases/latest")])?)
}

pub fn download(repo: &str, tag: &str, asset: &str, dir: &Path) -> Result<(), String> {
    let dir = dir.to_str().ok_or("the folder's name cannot be passed to gh")?;
    mu_core::run_raw("gh", &["release", "download", tag, "--repo", &format!("github.com/{repo}"), "--pattern", asset, "--dir", dir]).map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_release_is_read_from_the_api() {
        let r = read(r#"{"tag_name":"muthur-abc","created_at":"2026-01-02T03:04:05Z","assets":[{"name":"muthur-abc.zip","digest":"sha256:ff"},{"name":"old"}]}"#).unwrap();
        assert_eq!((r.tag.as_str(), r.assets.len(), r.assets[0].1.as_str(), r.assets[1].1.as_str()), ("muthur-abc", 2, "sha256:ff", ""));
        assert!(read(r#"{"message":"Not Found"}"#).is_err());
    }
}
