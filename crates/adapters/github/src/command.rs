//! The `gh` command lines agents run, read for MUTHUR's guard.
use mu_core::code_host::{HostCommand, MergeOrder};

pub const MERGE_RULE: &str = "gh pr merge is allowed only as `gh pr merge <n> -R <owner/repo> --<method> --match-head-commit <sha40>` matching an approval the user gave for that exact PR head within the last 7 days (its merge_command: mu action show <rid>). Never --admin or --auto. Run it alone, as its own Bash call. No approval: present the PR to the user.";

pub fn classify(args: &[String]) -> HostCommand {
    let word = |i: usize| args.get(i).map_or("", String::as_str);
    match (word(0), word(1)) {
        ("pr" | "repo" | "issue", "view" | "list" | "diff" | "checks" | "status") => HostCommand::Read,
        // what verifies a release: its tag and files, and the workflow runs of a commit. Only these two forms read:
        // release create|edit|upload|delete|download and run rerun|cancel|delete|download|watch stay `Other`.
        ("release" | "run", "view" | "list") => HostCommand::Read,
        ("pr", "merge") => HostCommand::Merge(merge_form(&args[2..])),
        ("issue", "create" | "comment") => HostCommand::Issue(repo_flag(args)),
        _ => HostCommand::Other,
    }
}

/// A merge in exactly the allowed form, else None. Allowed: one PR number, `-R`/`--repo <owner/repo>`, exactly one of
/// --squash|--merge|--rebase, and `--match-head-commit <sha40>`. Anything else (--admin, --auto, --delete-branch, a body,
/// a URL) is refused.
fn merge_form(args: &[String]) -> Option<MergeOrder> {
    let (mut repo, mut number, mut method, mut sha) = (None, None, None, None);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let (flag, inline) = match a.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f, Some(v.to_string())),
            _ => (a.as_str(), None),
        };
        let mut value = || inline.clone().or_else(|| it.next().cloned());
        match flag {
            "-R" | "--repo" if repo.is_none() => repo = Some(value()?),
            "--match-head-commit" if sha.is_none() => sha = Some(value()?),
            "--squash" | "--merge" | "--rebase" if method.is_none() && inline.is_none() => method = Some(flag[2..].to_string()),
            "-s" | "-m" | "-r" if method.is_none() => {
                method = Some(
                    match flag {
                        "-s" => "squash",
                        "-m" => "merge",
                        _ => "rebase",
                    }
                    .to_string(),
                )
            }
            n if number.is_none() && !n.starts_with('-') && !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()) => number = Some(n.to_string()),
            _ => return None,
        }
    }
    let sha = sha.filter(|s| s.len() == 40 && s.chars().all(|c| c.is_ascii_hexdigit()))?.to_lowercase();
    Some(MergeOrder { repo: repo?, number: number?, method: method?, sha })
}

/// `-R`/`--repo` of a gh command line.
fn repo_flag(args: &[String]) -> Option<String> {
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == "-R" || a == "--repo" {
            return it.next().cloned();
        }
        if let Some(v) = a.strip_prefix("--repo=") {
            return Some(v.to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn what(line: &str) -> HostCommand {
        classify(&line.split_whitespace().map(String::from).collect::<Vec<_>>())
    }

    #[test]
    fn a_release_and_its_runs_can_be_read_and_nothing_else() {
        for line in [
            "release view muthur-b61e1c3 --repo o/muthur --json tagName,assets,publishedAt",
            "release list -R o/muthur --limit 5",
            "run list --repo o/muthur --commit b61e1c384c483c043090b819c42ed10ce551fd22 --json status,conclusion,databaseId",
            "run view 51449679084 -R o/muthur --json jobs",
        ] {
            assert_eq!(what(line), HostCommand::Read, "{line}");
        }
        for line in [
            "release create v1 -R o/muthur",
            "release edit v1 --draft=false",
            "release upload v1 a.zip",
            "release delete v1 --yes",
            "release delete-asset v1 a.zip",
            "release download v1",
            "release",
            "run rerun 5",
            "run cancel 5",
            "run delete 5",
            "run download 5",
            "run watch 5",
            "run",
            "workflow run release.yml",
            "workflow list",
            "api repos/o/muthur/releases",
        ] {
            assert_eq!(what(line), HostCommand::Other, "{line}");
        }
    }
}
