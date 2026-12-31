//! GitHub as MUTHUR's code host, through its command line tool `gh`. Everything MUTHUR knows about GitHub is here: names
//! and links, the JSON `gh pr view` prints, and the `gh` command lines agents run.
mod command;
mod issues;
mod read;
mod release;
mod report;

use mu_core::code_host::{CodeHost, HostCommand, MergeOrder, Release, Revision};
use mu_core::provider::{Icon, Provider};
use mu_core::review::Review;

// the core's own tests compile this file in and need only the last one
#[allow(unused_imports)]
pub use issues::{Cli, Issues, ISSUES};

pub struct GitHub;

fn owner_repo(path: &str) -> Option<String> {
    let ok = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c));
    let (owner, name) = path.split_once('/')?;
    (ok(owner) && ok(name)).then(|| format!("{owner}/{name}"))
}

/// `<owner/repo>` of a GitHub PR or repo address (`https://github.com/O/R/pull/7`): the repo's current name, also when
/// MUTHUR knew the repo under a name GitHub has since redirected.
fn repo_of_url(url: &str) -> Option<String> {
    let rest = url.strip_prefix("https://github.com/").or_else(|| url.strip_prefix("http://github.com/"))?;
    let mut parts = rest.split('/');
    owner_repo(&format!("{}/{}", parts.next()?, parts.next()?))
}

/// GitHub as code host and its issues as tasks are two providers with one mark.
const ICON: Icon = Icon { png: include_bytes!("../icon.png"), tint: true };

impl Provider for GitHub {
    fn id(&self) -> &'static str {
        "github"
    }
    fn name(&self) -> &'static str {
        "GitHub"
    }
    fn icon(&self) -> Icon {
        ICON
    }
}

impl CodeHost for GitHub {
    fn program(&self) -> &'static str {
        "gh"
    }
    fn valid_repo(&self, repo: &str) -> bool {
        owner_repo(repo).is_some()
    }
    fn repo_of_remote(&self, url: &str) -> Option<String> {
        let u = url.trim();
        let rest = ["https://github.com/", "http://github.com/", "ssh://git@github.com/", "git@github.com:", "git://github.com/"].iter().find_map(|p| u.strip_prefix(p))?;
        let rest = rest.trim_end_matches('/');
        owner_repo(rest.strip_suffix(".git").unwrap_or(rest))
    }
    fn pr_in_url(&self, url: &str) -> Option<(String, String)> {
        let p: Vec<&str> = url.strip_prefix("https://github.com/")?.split('/').collect();
        let n = p.get(3)?.trim_end_matches(|c: char| !c.is_ascii_digit());
        (p[2] == "pull" && !p[0].is_empty() && !p[1].is_empty() && !n.is_empty() && n.chars().all(|c| c.is_ascii_digit())).then(|| (format!("{}/{}", p[0], p[1]), n.to_string()))
    }
    fn pr_url(&self, repo: &str, number: &str) -> String {
        format!("https://github.com/{repo}/pull/{number}")
    }
    fn review(&self, repo: &str, number: &str) -> Result<Review, String> {
        read::review_with(repo, number, &read::gh)
    }
    fn glance(&self, repo: &str, number: &str) -> Result<Review, String> {
        read::glance_with(repo, number, &read::gh)
    }
    fn revision(&self, repo: &str, number: &str) -> Result<Revision, String> {
        read::view(repo, number, &read::gh).map(|v| read::revision(&v))
    }
    fn current_repo(&self, repo: &str) -> Result<String, String> {
        let v = mu_core::run_json("gh", &["repo", "view", repo, "--json", "nameWithOwner"])?;
        Ok(v["nameWithOwner"].as_str().unwrap_or(repo).to_string())
    }
    fn latest_release(&self, repo: &str) -> Result<Release, String> {
        release::latest(repo)
    }
    fn download_release(&self, repo: &str, tag: &str, asset: &str, dir: &std::path::Path) -> Result<(), String> {
        release::download(repo, tag, asset, dir)
    }
    fn command(&self, args: &[String]) -> HostCommand {
        command::classify(args)
    }
    fn merge_at_head(&self, o: &MergeOrder) -> String {
        format!("gh pr merge {} -R {} --match-head-commit {}", o.number, o.repo, o.sha)
    }
    fn issue_rule(&self) -> &'static str {
        "with -R <owner/repo>; search for a duplicate first (gh issue list --state all --search)"
    }
    fn coordinator_commands(&self) -> &'static [&'static str] {
        &[
            "gh pr view",
            "gh pr list",
            "gh pr diff",
            "gh pr checks",
            "gh issue list",
            "gh issue create",
            "gh issue comment",
            "gh release view",
            "gh release list",
            "gh run view",
            "gh run list",
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_links() {
        let g = GitHub;
        assert_eq!(g.repo_of_remote("https://github.com/example/web-dashboard.git\n").as_deref(), Some("example/web-dashboard"));
        assert_eq!(g.repo_of_remote("git@github.com:o/r.git").as_deref(), Some("o/r"));
        assert_eq!(g.repo_of_remote("ssh://git@github.com/o/r").as_deref(), Some("o/r"));
        assert_eq!(g.repo_of_remote("https://bitbucket.example.com/scm/x/y.git"), None);
        assert_eq!(repo_of_url("https://github.com/Acme/tool/pull/73").as_deref(), Some("Acme/tool"));
        assert_eq!(repo_of_url("https://github.com/o/r").as_deref(), Some("o/r"));
        assert_eq!(repo_of_url("https://example.com/o/r/pull/1"), None);
        assert_eq!(repo_of_url(""), None);
        assert_eq!(g.pr_in_url("https://github.com/o/r2/pull/7/files"), Some(("o/r2".into(), "7".into())));
        assert_eq!(g.pr_in_url("https://github.com/o/r2/issues/7"), None);
        assert_eq!(g.pr_in_url(&g.pr_url("o/r", "9")), Some(("o/r".into(), "9".into())));
    }
}
