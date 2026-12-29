<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/logo-white.svg">
  <img src="assets/logo-black.svg" width="96" height="96" alt="">
</picture>

# MUTHUR

![MUTHUR running on Linux with demonstration tasks](https://raw.githubusercontent.com/Dominik-von-Burg/muthur/readme-screenshot/muthur.png)

MUTHUR is your AI coordinator across projects. Talk to one agent: it turns your requests into tasks, delegates them to autonomous workers, checks the results and brings decisions back to you.

**Coordination, not control.** Workers decide how to do their work within the project's own instructions. MUTHUR delegates, communicates and verifies outcomes. Workflow approvals do not replace native tool permissions or security boundaries.

## How it works

```mermaid
flowchart TD
    user([You]) <--> ui["Desktop UI"]
    subgraph app["MUTHUR app"]
        ui <--> core["Core service<br/>Queue, sessions, requests and approvals"]
    end
    ui <-->|Terminal| coordinator["MUTHUR coordinator"]
    coordinator <-->|mu| core
    coordinator <-->|Delegates and verifies| workers["Worker sessions"]
    core -->|Starts and resumes| workers
    core <-->|Tasks| tasks["Beads / GitHub Issues"]
    workers -->|Work and merge| projects["Project repositories / GitHub PRs"]
    ui -.->|Reads PRs| projects
    user <-->|Answers| channel["Optional request channel"]
    channel <--> core
```

- **Tasks:** MUTHUR discovers Beads tasks and GitHub Issues across your projects. It creates tasks in Beads and leaves existing tasks and issues alone until you adopt them. Ready tasks run through a queue with configurable concurrency.
- **Workers:** Each running task has its own agent session. Workers can be resumed or replaced without losing the task. Closing the app stops work and saves the sessions; nothing runs while it is closed.
- **Decisions:** Questions, approvals, pull requests and native permission requests appear under **Needs you**. You can also answer in Slack. Native permissions are yours to grant, and approvals apply to the exact action or reviewed version.
- **Results:** MUTHUR verifies the worker's outcome; you accept it or send it back. Recurring duties appear under **Scheduled** for you to start or skip.

## Integrations

- **Agents:** Claude Code (default), GitHub Copilot CLI or OpenAI Codex CLI. One provider runs all agent sessions. Copilot and Codex have not been tested with real models/accounts yet.
- **Tasks:** Beads and GitHub Issues.
- **Pull requests:** GitHub.
- **Notifications and requests:** Slack (optional).

## Get started

Get the [latest release](../../releases/latest) for Windows or Linux (Ubuntu 24.04+ x86_64; real-world Linux use is not yet validated). Unpack it, launch `mu-app` and tell MUTHUR about your projects.

See [installation and build instructions](scripts/INSTALL.md) for prerequisites, first-time trust, provider setup, updates and building from source. Ask MUTHUR to run its doctor if something is not working.

For development, see [AGENTS.md](AGENTS.md).
