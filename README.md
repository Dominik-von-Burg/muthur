<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/logo-white.svg">
  <img src="assets/logo-black.svg" width="96" height="96" alt="">
</picture>

# MUTHUR

![MUTHUR running on Linux with demonstration tasks](https://raw.githubusercontent.com/Dominik-von-Burg/muthur/readme-screenshot/muthur.png)

MUTHUR runs the work of AI agents across your projects. You talk to one coordinator, MUTHUR. It turns what you ask for into tasks, gives each task to a worker (an AI agent session of its own) and checks the result. How the work is done is up to the worker and the project's own instructions. What only you can decide waits for you in the app.

**Coordination, not control.** MUTHUR coordinates autonomous, trusted workers rather than micromanaging or policing how they work. It delegates, communicates, tracks progress and verifies results. Workers follow project instructions and user decisions; native permissions and security boundaries remain independent.

**In the diagrams:** yellow is you, green is MUTHUR, blue is a worker, grey is an outside program or service.

[The parts](#the-parts) · [Tasks](#tasks) · [Workers](#workers) · [Requests to you](#requests-to-you) · [Pull requests](#pull-requests) · [Permissions](#permissions) · [MUTHUR's session](#muthurs-session) · [While the app is closed](#while-the-app-is-closed) · [Providers](#providers) · [Set up](#set-up) · [Use](#use)

## The parts

```mermaid
%%{init: {"flowchart": {"wrappingWidth": 340}}}%%
flowchart TD
    you["You"]:::you <--> app["The app<br/>your lists and MUTHUR's terminal"]:::muthur
    app <--> core["Core service, inside the app<br/>queue, requests, approvals, sessions"]:::muthur
    app -->|"shows"| session["MUTHUR session<br/>plans, delegates, checks"]:::muthur
    session <-->|"mu commands"| core
    core -->|"starts and stops"| workers["Workers<br/>one for each task"]:::worker
    session <-->|"messages"| workers
    core <--> tasks["Tasks<br/>Beads and GitHub Issues"]:::out
    workers -->|"push and merge"| prs["Pull requests<br/>GitHub"]:::out
    app -->|"only reads"| prs
    core <-.->|"if you switch it on"| slack["Slack<br/>answer requests there"]:::out
    classDef you fill:#FFE3A3,stroke:#B7791F,color:#1B1F24
    classDef muthur fill:#CDEFE6,stroke:#187C78,color:#1B1F24
    classDef worker fill:#D6E4FF,stroke:#3B6FD4,color:#1B1F24
    classDef out fill:#E4E4E7,stroke:#71717A,color:#1B1F24
```

Tasks, workers and requests are separate things. A worker can end without its task being done, and a task goes on while a question about it waits for you.

## Tasks

```mermaid
%%{init: {"flowchart": {"wrappingWidth": 340}}}%%
flowchart TD
    ask["You ask MUTHUR for something"]:::you --> open
    adopt["You adopt a task or issue<br/>from the Backlog"]:::you --> open
    open["Open<br/>in the queue: Ready or On hold"]:::muthur -->|"its turn, or you start it"| progress["In progress<br/>a worker is on it"]:::worker
    progress <-->|"needs another task<br/>or a date"| waiting["Waiting"]:::muthur
    progress -->|"MUTHUR checks the result"| done["Done<br/>listed under To verify"]:::muthur
    done -->|"Looks good, close it"| accepted["Accepted"]:::you
    done -->|"Reopen with a note"| open
    classDef you fill:#FFE3A3,stroke:#B7791F,color:#1B1F24
    classDef muthur fill:#CDEFE6,stroke:#187C78,color:#1B1F24
    classDef worker fill:#D6E4FF,stroke:#3B6FD4,color:#1B1F24
    classDef out fill:#E4E4E7,stroke:#71717A,color:#1B1F24
```

**The queue.** Ready tasks start by themselves from the top, one at a time in each project unless you set more. Nothing starts by itself while the queue is paused, MUTHUR shuts down or renews its session, or 95% of a plan limit is used. A task on hold waits for you.

**Where tasks come from.** MUTHUR finds them itself in each project: a Beads database in its folder, the issues of its GitHub repository, or both, shown together. Open issues show in the Backlog, except those assigned to somebody else, and MUTHUR leaves them alone until you adopt one. Others see on GitHub that an issue is assigned, closed or reopened. MUTHUR creates no issue: in a project without Beads it creates no task and offers to set Beads up. MUTHUR's own notes stay on your computer.

**Whose a task is.** Several people can share a task list, each with a MUTHUR of their own. Yours works only on tasks that it created, adopted or started, and on their subtasks. It assigns them to you. It does not start a task that is assigned to somebody else, and does not list one that it had not taken before. If two people adopt the same GitHub issue within a second or two, both get it; Beads refuses the second.

**Duties and reminders.** Ask MUTHUR for work that comes back, such as a weekly report. It shows under Scheduled when it is due, and you start or skip it. Reminders come up when you ask for a briefing.

## Workers

```mermaid
%%{init: {"flowchart": {"wrappingWidth": 340}}}%%
flowchart TD
    start["MUTHUR starts a worker<br/>for one task"]:::muthur --> works["Working"]:::worker
    works -->|"crashed or stuck"| new["MUTHUR starts a new one<br/>from the task's notes"]:::muthur
    new --> works
    works <-->|"asks for a permission"| perm["Waits for you"]:::you
    works <-->|"turn ends, or<br/>a message arrives"| idle["Idle"]:::worker
    idle -->|"idle for long, or<br/>you close the app"| parked["Parked<br/>files and conversation kept"]:::worker
    parked -->|"MUTHUR resumes it"| works
    idle -->|"its task is done"| ended["Ended"]:::muthur
    classDef you fill:#FFE3A3,stroke:#B7791F,color:#1B1F24
    classDef muthur fill:#CDEFE6,stroke:#187C78,color:#1B1F24
    classDef worker fill:#D6E4FF,stroke:#3B6FD4,color:#1B1F24
    classDef out fill:#E4E4E7,stroke:#71717A,color:#1B1F24
```

Closing the app also parks workers that are busy. A new worker continues from the task's notes, so a worker can be replaced. When a started task stands still for 10 minutes (an hour while something the worker started still runs) and nothing is recorded that it waits for, MUTHUR is woken to look into it.

## Requests to you

Everything that needs you is a request under **Needs you**: a question, an approval, a pull request to merge or a worker's permission. Failed actions show there too.

```mermaid
%%{init: {"flowchart": {"wrappingWidth": 340}}}%%
flowchart TD
    need["A worker or MUTHUR needs a decision"]:::worker --> safe{"May MUTHUR<br/>decide this?"}:::muthur
    safe -->|"yes: known, or safe<br/>and easy to undo"| self["MUTHUR answers the worker"]:::muthur
    safe -->|"no"| pending["Pending<br/>under Needs you"]:::you
    pending -->|"you answer"| answered["Answered<br/>saved, then passed on"]:::muthur
    pending -->|"changed, or<br/>not needed any more"| withdrawn["Withdrawn"]:::muthur
    answered -->|"dealt with"| resolved["Resolved"]:::muthur
    answered -.->|"something is still open"| again["A new request"]:::muthur
    withdrawn -.->|"if it changed"| again
    again -.-> pending
    classDef you fill:#FFE3A3,stroke:#B7791F,color:#1B1F24
    classDef muthur fill:#CDEFE6,stroke:#187C78,color:#1B1F24
    classDef worker fill:#D6E4FF,stroke:#3B6FD4,color:#1B1F24
    classDef out fill:#E4E4E7,stroke:#71717A,color:#1B1F24
```

A request never changes and never opens again. If another decision is needed, you get a new request.

**MUTHUR hears of your answer by itself.** Your answer is saved first and then wakes the MUTHUR session. If MUTHUR has not taken it within a minute, the app types a line into its terminal once it is idle.

| What | Who decides |
|---|---|
| A question that is already settled, or safe and easy to undo | MUTHUR |
| Any other question | You |
| Something others will see, such as a post or an email | You, for exactly the text and target shown, once |
| Merging a pull request | You, for exactly the version shown. The project's own rules say whether a worker needs this |
| A worker's permission | Only you, one call at a time. MUTHUR cannot give it |
| Whether finished work is good | You |

You answer in the app, or in Slack if you set it up. You can also tell MUTHUR in the chat, except for permissions; the app then shows that MUTHUR recorded the answer for you. Your own words in the text field of an approval approve nothing: use **Approve**.

An approval allows an action. It does not say that the action worked.

## Pull requests

```mermaid
%%{init: {"flowchart": {"wrappingWidth": 340}}}%%
flowchart TD
    ready["A worker's pull request<br/>is ready for review"]:::worker --> review["Needs you<br/>you see one exact version"]:::you
    review -->|"Request changes"| fix["Worker pushes a new version"]:::worker
    fix --> review
    review -->|"Approve merge"| saved["MUTHUR saves the approval<br/>for this version, for 7 days"]:::muthur
    saved --> merge["Worker merges this version<br/>with GitHub's own tool"]:::worker
    merge --> github{"GitHub"}:::out
    github -->|"merged"| done["Worker goes on with the task"]:::worker
    github -->|"there is a newer version"| review
    github -->|"refused for another reason"| solve["Worker solves it;<br/>the approval still counts"]:::worker
    solve -->|"same version"| merge
    classDef you fill:#FFE3A3,stroke:#B7791F,color:#1B1F24
    classDef muthur fill:#CDEFE6,stroke:#187C78,color:#1B1F24
    classDef worker fill:#D6E4FF,stroke:#3B6FD4,color:#1B1F24
    classDef out fill:#E4E4E7,stroke:#71717A,color:#1B1F24
```

MUTHUR coordinates trusted agents; it does not police their commands for workflow approval. The task's worker merges according to the project's instructions; MUTHUR itself handles approved pull requests that belong to no task. An approval records the reviewed version and supplies a recommended head-pinned native command, but neither grants nor denies native tool permission. The provider may still prompt; GitHub branch protection and required checks remain independent. If a worker is interrupted before its outcome is confirmed, check the host before retrying. Write your approval rules in the project's own instructions, for example its `AGENTS.md`.

## Permissions

The program that runs a worker has its own safety checks. When it asks you, you see the exact call under **Needs you**; with Claude Code also a command that it refused.

```mermaid
%%{init: {"flowchart": {"wrappingWidth": 340}}}%%
flowchart TD
    call["Worker wants to run something"]:::worker --> check{"Check of the<br/>agent program"}:::out
    check -->|"allowed"| run["It runs"]:::worker
    check -->|"asks you"| prompt["Needs you<br/>the worker waits"]:::you
    prompt -->|"Allow once"| run
    prompt -->|"Deny"| without["Worker goes on without it"]:::worker
    check -->|"refuses a command<br/>(Claude Code)"| refused["Needs you<br/>the worker was told no"]:::you
    refused -->|"Allow once"| retry["The worker may run exactly this<br/>command, once, within 30 minutes"]:::muthur
    refused -->|"Dismiss"| nothing["Nothing is allowed"]:::muthur
    classDef you fill:#FFE3A3,stroke:#B7791F,color:#1B1F24
    classDef muthur fill:#CDEFE6,stroke:#187C78,color:#1B1F24
    classDef worker fill:#D6E4FF,stroke:#3B6FD4,color:#1B1F24
    classDef out fill:#E4E4E7,stroke:#71717A,color:#1B1F24
```

## MUTHUR's session

Only one MUTHUR session runs at a time. When its memory is nearly full, the app replaces it with a fresh one, and the workers go on.

```mermaid
%%{init: {"flowchart": {"wrappingWidth": 340}}}%%
flowchart TD
    open["You open the app"]:::you --> other{"Is there another<br/>MUTHUR session?"}:::muthur
    other -->|"in another window,<br/>or not clear"| no["Not started: the app says why.<br/>Fix it, then Start MUTHUR"]:::you
    other -->|"left over from a crash"| stop["It is stopped"]:::muthur
    other -->|"no"| read
    stop --> read["A new session reads what is saved: tasks,<br/>workers, your answers, the handoff note"]:::muthur
    read --> ready["MUTHUR works"]:::muthur
    ready -->|"memory nearly full"| note["It writes a handoff note"]:::muthur
    note -->|"a fresh session"| read
    ready -->|"you close the app"| closed["Workers and session stop.<br/>Everything saved stays"]:::muthur
    closed -->|"next time"| open
    classDef you fill:#FFE3A3,stroke:#B7791F,color:#1B1F24
    classDef muthur fill:#CDEFE6,stroke:#187C78,color:#1B1F24
    classDef worker fill:#D6E4FF,stroke:#3B6FD4,color:#1B1F24
    classDef out fill:#E4E4E7,stroke:#71717A,color:#1B1F24
```

The session is replaced at 250,000 tokens, or at 75% of what its model holds if that is less. You can change the 250,000 with the setting `mu.context_limit`.

## While the app is closed

Closing the app stops MUTHUR and all its workers. If a worker is busy, the app names it first and you can cancel. Minimizing the window stops nothing.

- **Stopped workers** keep their files and their conversation. The next start lists them, and MUTHUR can resume them. None starts again by itself.
- **Nothing happens meanwhile:** no task starts, and no worker works.
- **`mu` commands** do not work, except for the help.
- **Slack:** an answer you give there is lost. The request stays open, and you can answer it again later.
- **A permission** that a worker was waiting for is over. The worker asks again if it still needs it.
- **Your tasks** stay in Beads and GitHub, where you can read and change them as always.

After a crash, workers may still be running. The next start shows them.

## Providers

| For | Provider | |
|---|---|---|
| Agents | Claude Code | The default: runs the MUTHUR session and all workers |
| | GitHub Copilot | Runs the MUTHUR session and all workers instead. The MUTHUR session is not tried with a real model yet |
| | OpenAI Codex | Runs the MUTHUR session and all workers instead. Not tried with a real account yet |
| Tasks | Beads | The default |
| | GitHub Issues | Found by itself; MUTHUR creates none |
| Pull requests | GitHub | |
| Answering requests | Slack | Off until you switch it on |

You set them up under **Integrations** in the app. Passwords and tokens that you give MUTHUR are kept in the credential store of your computer, never in a file.

One agent program runs everything, in every project; there is no mixing. You choose it under **Integrations**. You cannot change it while a worker is working or idle. Parked workers are listed first and you confirm: their conversations end, and their tasks go on in new sessions from the task's notes, with their files as they are. MUTHUR's own session starts afresh too. The [install text](scripts/INSTALL.md) says what Copilot and Codex need and how they differ from Claude Code.

## Set up

### Programs you need

| Program | What for |
|---|---|
| [Claude Code](https://code.claude.com/docs) 2.1.300 or newer, signed in | Runs MUTHUR and the workers. If you choose another one, you need that instead, signed in: GitHub Copilot CLI 1.0.129 or newer, or OpenAI Codex CLI 0.175 |
| [Git](https://git-scm.com) | Code and pull requests. On Windows, Git for Windows |
| [GitHub CLI](https://cli.github.com) (`gh`), signed in with `gh auth login` | Pull requests and GitHub Issues |
| [Beads](https://github.com/gastownhall/beads) (`bd`) | Tasks |

All of them must be on your `PATH`.

### Get MUTHUR

Take the newest [release](../../releases/latest), or build it yourself. **Linux is untested:** MUTHUR is written for Ubuntu 24.04 or newer on x86_64, but nobody has run it there yet.

**Build on Windows**

1. Install [Rust](https://rustup.rs), then run `rustup default stable-x86_64-pc-windows-gnu`.
2. Unpack [w64devkit](https://github.com/skeeto/w64devkit/releases) so that `%LOCALAPPDATA%\w64devkit\w64devkit\bin` exists. The script below looks for it there; to run `cargo` yourself, put that folder on your `PATH`.
3. Install [PowerShell 7](https://learn.microsoft.com/powershell/scripting/install/installing-powershell-on-windows) (`pwsh`).
4. In the repository, run `pwsh -File scripts\package.ps1`. It writes `crates\target\package\muthur-<commit>.zip`.

**Build on Linux**

1. Run `sudo apt install build-essential git python3` and install [Rust](https://rustup.rs).
2. In the repository, run `scripts/package.sh`. It writes `crates/target/package/muthur-<commit>-linux-x86_64.tar.gz`.

To change MUTHUR itself, read [AGENTS.md](AGENTS.md).

### First start

1. Unpack the archive into a new folder of its own and start `mu-app.exe` (on Linux `mu-app`). The programs are not signed, so Windows may warn you.
2. If the terminal in the middle asks whether you trust the folder (on Codex: MUTHUR's hooks), say yes.
3. Tell MUTHUR which projects you have and where their folders are.
4. Run your agent program (`claude` or `copilot`) once in each project folder and accept its trust question. Otherwise no worker can start there. Codex does not need this.
5. Ask MUTHUR to run its doctor. It checks the programs, the folders and the settings, and says how to fix what is wrong.

To update, close the app and unpack the new version over the old one. Your settings and data stay. Read the notes of the release first: the [install text](scripts/INSTALL.md) has them, with more about Linux and the setup of Slack.

## Use

Talk to MUTHUR in the middle of the window. "Morning" or "status" gets you a briefing, "shut down" ends the day.

| Place | What it shows |
|---|---|
| **Needs you** | Questions, approvals, pull requests, permissions and failures |
| **Answered** | What you decided, and how far it is |
| **Running** | Tasks that a worker is on |
| **To verify** | Finished tasks for you to accept or send back |
| **Queue** | What starts next. Change the order, hold a task or pause all |
| **Scheduled** | Recurring duties |
| **Backlog** | Open tasks and issues that MUTHUR leaves alone until you adopt them |
| **Integrations** | Providers and their settings |

If something looks wrong, ask MUTHUR to run its doctor, or run `skills\mu\mu.exe doctor` in the folder `workspace` while the app is open.

### Recurring tasks

Adopt an ordinary open Beads task or GitHub issue, then add a schedule with
`mu recurring add <project> <task-id> --schedule "weekly Mon 09:00 America/Chicago"`.
The Scheduled menu still requires the user's Start or Skip for each date. There is no automatic start and no child issue. An authorized execution uses the same worker and slot queue as other tasks. The task goes from Open to In progress to Open; closing the task externally suspends its schedule.

Workers register files with `mu deliverable add <project> <task-id> <file-or-url> --run <id> --name "Report"`, then use `mu recurring complete <project> <task-id> --run <id> --outcome delivered|no_work_needed --message "result"` (choose one outcome). Delivered executions have their own human acceptance and immutable file snapshots; no-work and skipped executions do not require review. A sent-back delivery authorizes a fresh attempt of that date. Execution history is in `state/recurring-runs.json` and exposed as `recurring_runs` in status. If a worker cannot finish, stop it and cancel any queued start before explicitly completing with `--outcome cancelled`.
