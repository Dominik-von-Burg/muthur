//! The `gh` command lines agents run, read for MUTHUR's guard.
use mu_core::code_host::HostCommand;

pub fn classify(args: &[String]) -> HostCommand {
    let word = |i: usize| args.get(i).map_or("", String::as_str);
    match (word(0), word(1)) {
        ("pr" | "repo" | "issue", "view" | "list" | "diff" | "checks" | "status") => HostCommand::Read,
        // what verifies a release: its tag and files, and the workflow runs of a commit. Only these two forms read:
        // release create|edit|upload|delete|download and run rerun|cancel|delete|download|watch stay `Other`.
        ("release" | "run", "view" | "list") => HostCommand::Read,
        ("pr", "merge") => HostCommand::Merge,
        ("issue", "create" | "comment") => HostCommand::Issue(repo_flag(args)),
        _ => HostCommand::Other,
    }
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
