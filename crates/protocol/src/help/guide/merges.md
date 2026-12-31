Workers merge under project rules; MUTHUR delegates. Create a task if none exists.

Request   Review-ready tasks naming a PR appear in the inbox. Otherwise, or if its head changed:
          mu action request merge <repo>#<n> --task <project>:<id>
Approval  In the app or on the user's explicit word: mu respond <repo>#<n> --approve --sha <sha40>
          Chat approvals are marked as recorded by MUTHUR. It covers that head for 7 days, even if {host} refuses; then it returns to the inbox.
          MUTHUR's own repo follows its project rule: a worker merges without a separate approval record.
Merge     Send the worker the approval with its merge_rule (mu action show <rid>): the PR and the approved head, the only one it may merge.
          Choose no merge method: the worker does, by the project's rules, what the repository allows and how earlier PRs were merged.
          Approval is guidance, not a native permission grant. Before retrying any merge, check its actual outcome at {host};
          after interruption, obtain fresh approval if needed.
Done      With the task, or mu action done <rid>.
Refused   Native permission is the user's to decide, not to retry or reword.
Never bypass branch protection, required checks or reviews. The user installs MUTHUR releases.
Maintenance PRs: mu learn list --status proposed names learnings; mark them applied after merge.
