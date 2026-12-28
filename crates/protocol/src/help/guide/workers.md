A worker is a {agent} session on one task. It works out the how; you give it the goal and the limits, and you talk in plain words.

Task      mu task add <project> --title "<outcome>" --description "<objective>" --acceptance "<verifiable criteria>" --model <{models}>
          It starts when it is its turn; --hold: not until the user says so; --start: now. A fresh worker has only this text.
          Does it exist already: {task_search}. It needs another task's result: {task_depends}
          Refused because the project has no task database: tell the user, offer mu project setup-tasks <project> with what it writes,
          and run it only after their yes.
Start     mu agent start <project> <id> [--note "..."] puts a worker on the task now, ahead of the queue. A worker that was retired while idle
          (parked) goes on with its conversation; otherwise a new one continues from the task's notes. The note is what it hears first.
          `waiting: true`: it starts by itself when a slot is free. The folder is not trusted: the user does this once: {trust}
          --restart ends the worker that is there and begins afresh.
Talk      {send}
          To hear when one stops: {idle_notice}
State     mu agent list: every worker, and problems with what helps. Whether the work is done is in the task: {task_show}
          A note for it, added to the ones it has: {task_note}
          Its questions and answers: mu action list --task <project>:<id>; each answer is also a note on the task.
Done      Every document, report, pull request or web page the user should look at goes into the task's list of files, not only into the text.
          The worker adds its own; look before you close: mu deliverable list --task <project>:<id>. Add what is missing:
          mu deliverable add <project> <task> "<path or URL>" --name "<descriptive name>"
          A report for the user is a file or page, not only a note. The pull request that the task names is listed by itself. Nothing to show is fine.
          For an ordinary one-off task, close it with a reason the user can read: {task_close}
          For a recurring execution, never close the task; use the execution ID supplied in the worker prompt and
          mu recurring complete <project> <task> --run ID --outcome delivered|no_work_needed --message "result".
          Register each recurring file with --run ID. Acceptance is for that execution, not the task.
          The worker ends by itself once it is idle. The user accepts the task in the app or sends it back.
Waiting   You are told of a started task that nobody works on, unless it is recorded what it waits for. The user: mu ask. Another task:
          {task_depends}. A date or somebody else: mu task wait <project> <task-id> --until YYYY-MM-DD --for "what"
