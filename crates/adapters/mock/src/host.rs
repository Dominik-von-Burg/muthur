//! A code host whose repos are single words and whose pull requests live at `https://forge.test/<repo>/changes/<n>`. Its
//! tool is `fg`. State: `$MU_MOCK_DIR/forge.json`, `{"<repo>": {"<n>": {title, tip, into, into_tip, status}}}`.
use mu_core::code_host::*;
use mu_core::provider::{Icon, Provider};
use mu_core::review::Review;
use serde_json::Value;

pub struct MockHost;

fn change(repo: &str, number: &str) -> Result<Value, String> {
    let v = crate::load("forge.json")?[repo][number].clone();
    if v.is_null() {
        Err(format!("no change {number} in {repo}"))
    } else {
        Ok(v)
    }
}

fn state(v: &Value) -> Option<PrState> {
    match v["status"].as_str()? {
        "open" => Some(PrState::Open),
        "landed" => Some(PrState::Merged),
        "dropped" => Some(PrState::Closed),
        _ => None,
    }
}

fn s(v: &Value, k: &str) -> String {
    v[k].as_str().unwrap_or("").to_string()
}

impl Provider for MockHost {
    fn id(&self) -> &'static str {
        "forge"
    }
    fn name(&self) -> &'static str {
        "Forge"
    }
    fn icon(&self) -> Icon {
        crate::ICON
    }
}

impl CodeHost for MockHost {
    fn program(&self) -> &'static str {
        "fg"
    }
    fn valid_repo(&self, repo: &str) -> bool {
        !repo.is_empty() && repo.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
    }
    fn repo_of_remote(&self, url: &str) -> Option<String> {
        url.trim().strip_prefix("https://forge.test/").filter(|r| self.valid_repo(r)).map(String::from)
    }
    fn pr_in_url(&self, url: &str) -> Option<(String, String)> {
        let (repo, n) = url.strip_prefix("https://forge.test/")?.split_once("/changes/")?;
        (self.valid_repo(repo) && !n.is_empty() && n.chars().all(|c| c.is_ascii_digit())).then(|| (repo.into(), n.into()))
    }
    fn pr_url(&self, repo: &str, number: &str) -> String {
        format!("https://forge.test/{repo}/changes/{number}")
    }
    fn review(&self, repo: &str, number: &str) -> Result<Review, String> {
        let v = change(repo, number)?;
        Ok(Review {
            title: s(&v, "title"),
            url: self.pr_url(repo, number),
            head_sha: s(&v, "tip"),
            base: s(&v, "into"),
            base_sha: s(&v, "into_tip"),
            state: PrState::json(state(&v)).as_str().unwrap_or("").into(),
            ..Default::default()
        })
    }
    fn glance(&self, repo: &str, number: &str) -> Result<Review, String> {
        self.review(repo, number)
    }
    fn revision(&self, repo: &str, number: &str) -> Result<Revision, String> {
        let v = change(repo, number)?;
        Ok(Revision { head: s(&v, "tip"), base: s(&v, "into"), base_sha: s(&v, "into_tip"), state: state(&v), draft: false })
    }
    fn current_repo(&self, repo: &str) -> Result<String, String> {
        Ok(repo.into())
    }
    fn command(&self, args: &[String]) -> HostCommand {
        let a: Vec<&str> = args.iter().map(String::as_str).collect();
        match a.as_slice() {
            ["show", ..] => HostCommand::Read,
            ["land", repo, number, method, "--if-tip", sha] if ["squash", "merge", "rebase"].contains(method) && sha.len() == 40 => {
                HostCommand::Merge(Some(MergeOrder { repo: repo.to_string(), number: number.to_string(), method: method.to_string(), sha: sha.to_lowercase() }))
            }
            ["land", ..] => HostCommand::Merge(None),
            ["ticket", "new", repo, ..] => HostCommand::Issue(Some(repo.to_string())),
            _ => HostCommand::Other,
        }
    }
    fn merge_command(&self, o: &MergeOrder) -> String {
        format!("fg land {} {} {} --if-tip {}", o.repo, o.number, o.method, o.sha)
    }
    fn issue_rule(&self) -> &'static str {
        "with its repo"
    }
    fn merge_rule(&self) -> &'static str {
        "fg land is allowed only as `fg land <repo> <n> <method> --if-tip <sha40>` matching an approval."
    }
    fn coordinator_commands(&self) -> &'static [&'static str] {
        &["fg show", "fg land"]
    }
}
