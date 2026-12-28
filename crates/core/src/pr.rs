//! How MUTHUR names pull requests: `<repo>#<n>`. A repo of the default host is written as the host writes it
//! (`owner/repo`); a repo of any other host carries the host's id (`<host>:<repo>`). The name alone therefore says where
//! a pull request lives, and everything MUTHUR stored before it knew several hosts keeps its meaning.
use crate::adapters;
use crate::code_host::CodeHost;
use crate::refuse;
use serde_json::Value;

/// The name MUTHUR uses for `repo` of `host`.
pub fn qualify(host: &dyn CodeHost, repo: &str) -> String {
    if host.id() == adapters::default_host().id() {
        repo.to_string()
    } else {
        format!("{}:{repo}", host.id())
    }
}

/// The host of a repo name and the repo as the host itself calls it. The default host's id is not accepted as a prefix:
/// one pull request must have one name, or an approval could be recorded twice.
pub fn host_of(repo: &str) -> Result<(&'static dyn CodeHost, &str), String> {
    match repo.split_once(':') {
        None => Ok((adapters::default_host(), repo)),
        Some((id, rest)) => adapters::host(id).filter(|h| h.id() != adapters::default_host().id()).map(|h| (h, rest)).ok_or_else(|| refuse(format!("no code host '{id}' for {repo}"))),
    }
}

pub fn valid_repo(repo: &str) -> bool {
    host_of(repo).is_ok_and(|(h, r)| h.valid_repo(r))
}

/// `<repo>#<n>` -> (repo, n). Refused (2) when malformed.
pub fn split_spec(spec: &str) -> Result<(String, String), String> {
    let bad = || refuse(format!("expected <owner/repo>#<n>, e.g. example/web-dashboard#67, got '{spec}'"));
    let (repo, n) = spec.split_once('#').ok_or_else(bad)?;
    if !valid_repo(repo) || n.is_empty() || n.len() > 10 || !n.chars().all(|c| c.is_ascii_digit()) || n.starts_with('0') {
        return Err(bad());
    }
    Ok((repo.to_string(), n.to_string()))
}

/// What the user calls the code host of a pull request, `<repo>#<n>`.
pub fn host_name(spec: &str) -> &'static str {
    spec.split_once('#').and_then(|(repo, _)| host_of(repo).ok()).map_or("the code host", |(h, _)| h.name())
}

/// The provider id of the code host of a pull request, `<repo>#<n>`.
pub fn host_id(spec: &str) -> Option<&'static str> {
    spec.split_once('#').and_then(|(repo, _)| host_of(repo).ok()).map(|(h, _)| h.id())
}

/// The web address of pull request `n` of `repo`, empty when its host is unknown.
pub fn url(repo: &str, n: &str) -> String {
    host_of(repo).map(|(h, r)| h.pr_url(r, n)).unwrap_or_default()
}

/// The pull request a web address points at, on any host.
pub fn in_url(url: &str) -> Option<String> {
    adapters::hosts().iter().find_map(|h| h.pr_in_url(url).map(|(repo, n)| format!("{}#{n}", qualify(*h, &repo))))
}

/// The code host a web address is on, whatever it shows there: the one whose pull requests have the same scheme and server.
pub fn host_of_address(url: &str) -> Option<&'static dyn CodeHost> {
    let server = |u: &str| u.split_once("://").map(|(scheme, rest)| (scheme.to_lowercase(), rest.split(['/', '?', '#']).next().unwrap_or("").to_lowercase()));
    let wanted = server(url)?;
    adapters::hosts().iter().copied().find(|h| server(&h.pr_url("a/b", "1")).as_ref() == Some(&wanted))
}

/// The code host, repo (MUTHUR's name for it) and default branch of a `pr:` setting: `<host> <repo> [<branch>]`.
pub struct ProjectRepo {
    pub host: &'static dyn CodeHost,
    pub repo: String,
    pub branch: Option<String>,
}

/// None for a project without pull requests (`none`) or on a host MUTHUR does not know.
pub fn project_repo(project: &Value) -> Option<ProjectRepo> {
    let mut w = project["pr"].as_str()?.split_whitespace();
    let host = adapters::host(w.next()?)?;
    Some(ProjectRepo { host, repo: qualify(host, w.next()?), branch: w.next().map(String::from) })
}

/// The `pr:` setting that puts a project on `repo`.
pub fn setting(repo: &str, branch: &str) -> String {
    host_of(repo).map_or_else(|_| format!("{repo} {branch}"), |(h, r)| format!("{} {r} {branch}", h.id()))
}

/// The forms `pr:` accepts, for messages: `'<host> <owner/repo> <branch>'`.
pub fn setting_forms(branch: &str) -> String {
    adapters::hosts().iter().map(|h| format!("'{} <owner/repo> <{branch}>'", h.id())).collect::<Vec<_>>().join(" or ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn specs() {
        assert_eq!(split_spec("example/web-dashboard#67").unwrap(), ("example/web-dashboard".into(), "67".into()));
        for bad in ["example/web-dashboard", "web#1", "o/r#", "o/r#x", "o/r#01", "o/r/x#1", "o/r#1 2", "/r#1", "o r/x#1"] {
            assert!(split_spec(bad).is_err_and(|e| e.starts_with('\u{2}')), "{bad}");
        }
    }

    #[test]
    fn a_web_address_says_its_code_host() {
        let host = |u: &str| host_of_address(u).map(|h| h.id());
        let own = adapters::default_host();
        let page = own.pr_url("a/b", "7");
        for u in [page.as_str(), &page.replace("/pull/", "/issues/"), &page.to_uppercase()] {
            assert_eq!(host(u), Some(own.id()), "{u}");
        }
        for u in ["https://example.com/a/b/pull/7", &page.replacen("://", "://evil.", 1), &format!("https://example.com/?u={page}"), "no address", ""] {
            assert_eq!(host(u), None, "{u}");
        }
    }

    #[test]
    fn the_default_host_has_no_prefix_and_an_unknown_one_is_refused() {
        let h = adapters::default_host();
        assert_eq!(qualify(h, "o/r"), "o/r");
        for bad in [format!("{}:o/r#1", h.id()), "nohost:o/r#1".into(), ":o/r#1".into()] {
            assert!(split_spec(&bad).is_err(), "one pull request has one name: {bad}");
        }
        assert_eq!(in_url(&url("o/r", "7")).as_deref(), Some("o/r#7"));
        assert_eq!(in_url("https://example.com/o/r/pull/7"), None);
        let p = serde_json::json!({"pr": setting("o/r", "main")});
        let r = project_repo(&p).unwrap();
        assert_eq!((r.host.id(), r.repo.as_str(), r.branch.as_deref()), (h.id(), "o/r", Some("main")));
        assert!(project_repo(&serde_json::json!({"pr": "none"})).is_none() && project_repo(&serde_json::json!({"pr": "nohost o/r main"})).is_none());
    }
}
