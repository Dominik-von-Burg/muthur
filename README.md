<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/logo-white.svg">
  <img src="assets/logo-black.svg" width="96" height="96" alt="">
</picture>

# MUTHUR

![MUTHUR running on Linux with demonstration tasks](https://raw.githubusercontent.com/Dominik-von-Burg/muthur/readme-screenshot/muthur.png)

MUTHUR coordinates AI agents across projects. It creates tasks, delegates work, checks results and asks you to make decisions when needed.

Workers follow each project's instructions. Workflow approvals do not override native tool permissions or security boundaries.

## How MUTHUR works

```mermaid
flowchart TD
    U([You])
    M["MUTHUR"]
    T[("Beads & GitHub Issues")]

    U -->|Instructions| M
    M -->|Questions and results| U
    M <-->|Tasks| T

    M <-->|Delegate and review| W1
    M <-->|Delegate and review| W2
    M <-->|Delegate and review| W3

    subgraph A["Project A"]
        W1["Worker"]
        W2["Worker"]
    end

    subgraph B["Project B"]
        W3["Worker"]
    end

    style M fill:#334155,color:#fff,stroke:#64748b,stroke-width:2px
```

- **Tasks:** MUTHUR discovers Beads tasks and GitHub Issues across your projects. It creates tasks in Beads and leaves existing tasks and issues alone until you adopt them. Ready tasks run through a queue with configurable concurrency.
- **Workers:** Each running task has its own agent session. Shell commands follow the agent CLI’s native permission policy. Workers can be resumed or replaced without losing the task. Closing the app stops work and saves the sessions; nothing runs while it is closed.
- **Decisions:** Questions, approvals, pull requests and native permission requests appear under **Needs you**. You can also answer in Slack or Telegram. Native permissions are yours to grant, and approvals apply to the exact action or reviewed version.
- **Results:** MUTHUR verifies the worker's outcome; you accept it or send it back. Recurring duties appear under **Scheduled** for you to start or skip.

## Integrations

- **Agents:** Claude Code (default), GitHub Copilot CLI or OpenAI Codex CLI. One provider runs all agent sessions.
- **Tasks:** Beads and GitHub Issues.
- **Pull requests:** GitHub.
- **Notifications and requests:** Slack or Telegram (optional).

## Get started

Get the [latest release](../../releases/latest) for Windows or Linux (Ubuntu 24.04+ x86_64). Unpack it, launch `mu-app` and tell MUTHUR about your projects.

See [installation and build instructions](scripts/INSTALL.md) for prerequisites, first-time trust, provider setup, updates and building from source. Ask MUTHUR to run its doctor if something is not working.

For development, see [AGENTS.md](AGENTS.md).

### Worker session migration

After upgrading, restart workers that were launched by an earlier version to refresh their launch environment and permissions. Before restarting, collect their latest task notes and any outputs they report. See `mu help workers` for the coordinator’s artifact handoff. The startup prompt names only the task ID. Start notes and recurring execution context are recorded on the task. For repository-backed tasks, use the native repository issue for the brief workers need. Internal coordination notes stay in MUTHUR. The coordinator handles any follow-up that depends on them.
