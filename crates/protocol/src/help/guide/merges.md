The user approves a pull request at the head they reviewed; its worker merges it. Whether a worker may merge without them is up to its project's
instructions; MUTHUR does not stop it.

Request   A review-ready task that names its pull request is in the inbox by itself. Otherwise, and again when it changed after the approval:
          mu action request merge <repo>#<n> --task <project>:<id>
Approval  Given in the app, or on the user's explicit word in chat: mu respond <repo>#<n> --approve --sha <sha40>
          The second is marked as recorded by MUTHUR from the chat, for the user to see.
          It covers that head for 7 days, also when {host} refuses a first try; after that the user is asked again by itself.
          MUTHUR's own repo follows its project rule like any other: a worker merges under it, with no approval record.
Merge     The task's worker uses the recommended merge_command (mu action show <rid>); without a task you do. It names the reviewed head,
          so {host} refuses anything newer. This is guidance, not a native permission grant: the agent CLI may ask the user separately.
          Before retrying any merge, check its actual outcome at {host}; after an interruption, obtain a fresh approval if needed.
Done      The request is resolved with its task, or with mu action done <rid>.
Refused   The agent CLI's own permission check refused the merge or your message about it: that is the user's to decide, not to retry or reword.
Never bypass branch protection, required checks or reviews. The user installs MUTHUR releases themselves.
A maintenance pull request: mu learn list --status proposed names its learnings (`ref`); set them to applied once it is merged.
