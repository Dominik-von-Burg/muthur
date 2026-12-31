A worker is a {agent} session on one task. It works out the how; you give it the goal and the limits, and you talk in plain words.

Task      mu task add <project> --title "<outcome>" --description "<objective>" --acceptance "<verifiable criteria>" --model <{models}> [--effort LEVEL]
          It starts when it is its turn; --hold: not until the user says so; --start: now. A fresh worker gets the task and any task-specific context.
          Does it exist already: {task_search}. It needs another task's result: {task_depends}
          Refused because the project has no task database: tell the user, offer mu project setup-tasks <project> with what it writes,
          and run it only after their yes.
Models    Choose the worker's model and thinking level for the task. {model_help}
Start     mu agent start <project> <id> [--model M] [--effort LEVEL] [--note "..."] puts a worker on the task now, ahead of the queue. A worker that was retired while idle
          (parked) goes on with its conversation; otherwise a new one continues from the task's notes. The note is saved on the task before launch.
          `waiting: true`: it starts by itself when a slot is free. The folder is not trusted: the user does this once: {trust}
          --restart ends the worker that is there and begins afresh.
Talk      {send}
          To hear when one stops: {idle_notice}
State     mu agent list: every worker, and problems with what helps. Whether the work is done is in the task: {task_show}
          A note for it, added to the ones it has: {task_note}
          Its questions and answers: mu action list --task <project>:<id>; each answer is also a note on the task.
Done      Ask the worker for the documents, absolute file paths or URLs, and supporting information the user needs.
          The worker produces and reports these using its normal task workflow. Check the outcome and register the reported outputs yourself.
          See registered files and pages: mu deliverable list --task <project>:<id>
          Register files and links with mu deliverable add <project> <task> "<path or URL>" --name "<descriptive name>"
          The pull request named by the task is listed automatically. Deliverables are optional; project guidance governs documentation.
          For an ordinary one-off task, close it with a reason the user can read: {task_close}
          For a recurring execution, the task stays open. Record the outcome using its execution ID:
          mu recurring complete <project> <task> --run ID --outcome delivered|no_work_needed --message "result".
          When registering a recurring deliverable, use --run ID. Acceptance is for that execution, not the task.
          The worker ends by itself once it is idle. The user accepts the task in the app or sends it back.
Waiting   You are told of a started task that nobody works on, unless it is recorded what it waits for. The user: mu ask. Another task:
          {task_depends}. A date or somebody else: mu task wait <project> <task-id> --until YYYY-MM-DD --for "what"
