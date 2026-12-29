# Developing MUTHUR

This repository is the **source** of MUTHUR, the user's cross-project coordinator. You are developing it, not running it: you are not the coordinator, and the coordinator's rules in `runtime/AGENTS.md` are product text you may edit, not instructions for you. MUTHUR runs from a separate deploy folder installed from a release, never from this repo.

## Architecture

The app `mu-app.exe` hosts the core service (`crates/core/src/service.rs`); `mu.exe` is only its client.

**The coordinator** (the MUTHUR session)
- It owns coordination and judgment.
- **Coordination, not control.** MUTHUR coordinates autonomous, trusted workers. Prefer delegation, communication and outcome verification over micromanagement or command policing. Do not introduce worker-control mechanisms merely to enforce compliance with workflow instructions; preserve independent native permissions and security boundaries.
- **Trust-based orchestration:** workers and the coordinator follow project instructions and user decisions. Workflow approvals are durable coordination records, not command permissions. Do not intercept or parse native commands to enforce them. Keep native CLI permissions, explicit native permission decisions, branch protection, role/workspace and credential safeguards, duplicate-execution prevention and recovery distinct.
- Keep the agent CLI's own messaging with workers where it has one.
- It uses `bd`/`gh` directly for coordination and verification; workers execute assigned approved merges with native `gh`. Do not wrap ordinary native operations. Preserve project approval rules.

**The core** (`crates/core`) holds the rules and owns coordination state.
- It decides which MUTHUR session runs (`coordinator.rs`, the only lifecycle; an unknown session is never treated as ended).
- It manages workers, durable user instructions, approvals and recovery.
- Build the task/session view and durable approval requests independently of the coordinator's turns; no replicated provider resource state.
- Beads is authoritative for task data; GitHub for PR data and, for repositories with issues, for the text and open/closed state of issues (MUTHUR's part of them is in `state/issues/`). The core asks `gh repo view` whether a repository has issues, calls `gh issue` for those that do, and never anything about PRs.
- It depends on nothing outside, except the typed requests of `mu` in `crates/protocol`, which itself uses only `serde` and what the local connection needs.

**The window** (`crates/app`) is a thin frontend.
- It reads MUTHUR-owned coordination state, hosts the MUTHUR session's terminal (start, renewal and close are requests to the core), fetches PR presentation directly with read-only native `gh`, and submits instructions.
- No live Beads reads or writes, no GitHub writes, and no provider access of its own: that goes through an `Instruction`, from a background thread.
- What the window asks of the core is in `core/src/desktop.rs` (`Instruction`), its side of it in `app/src/client.rs`; what programs may send is in `protocol/src/ipc.rs`, the local connection. An `Instruction` is the user's own act: never make one reachable over the connection.
- A PR approval is submitted for the head the user reviewed.

**Task systems are found, never set** (`core/src/sources.rs`): each says itself whether a project has tasks in it (`TaskSystem::find`), and a project shows all of them together. A check that fails is never "not there".

**Providers.** The core owns four interfaces: `AgentCli` (`agent_cli.rs`, the program that runs sessions), `CodeHost` (`code_host.rs`, where pull requests live), `TaskSystem` (`task_system.rs`, where tasks live) and `RequestChannel` (`channel.rs`, where requests can be answered besides the window).
- The implementations are in `crates/adapters/`; the exes list them in their `main.rs` and nothing else names them.
- What all providers share is `Provider` (`provider.rs`); the one list of them is in `adapters.rs`.
- One agent CLI (`mu.agent_provider`) runs the MUTHUR session and every worker of every project: never a mix. `agents/provider_change.rs` owns the change and its lock; whoever starts a session or changes the provider holds that lock, taken before the locks of the settings and of MUTHUR's session.
- Put a new command line, payload, file format or address in the adapter, and every decision in the core: no product name, or provider's path, tool name or setting, in `crates/core` outside tests. A second CLI, host or task system is a new crate plus its entry in those lists.
- `crates/mu/tests/adapters.rs` checks both the direction and the shared contract. Run provider tests against mu-mock.

**MUTHUR on GitHub Copilot** (`crates/adapters/copilot`): Copilot brings the terminal, the hooks (from a plugin folder) and the messages between sessions. No hook of it can wake a session, so the core sends answers, stalled work and the end of a worker's turn as a message. It gets a fixed list of tools, without those that start subagents, workflows or sessions. A hook that hangs longer than its limit may let a call through; the limit is 24 hours, tested for 11 minutes, not for 24 hours.

**MUTHUR on OpenAI Codex** (`crates/adapters/codex`): its session is a `codex` in the terminal, with the hooks and every switch in the flags of that one command line. Before each start a second server with the same flags says what they come to: no start when the user has not trusted the hooks (then their terminal for that comes first, `TerminalCommand::confirm`) or a switch is not off. A hook there says no or nothing; the yes comes at the permission prompt (`Event::MayRun`). It does not name the shell of a command (`ToolCall::AnyShell`). Workers have no hooks: their limits and the permission requests over the connection protect them. Never use `--dangerously-bypass-hook-trust`, also not in a test, and never write the trust.

**One lifecycle per action.** Keep task, session and action state distinct. Show real progress in the original card or row; never infer success from notification, disappearance or a timeout. Expose failures and safe recovery. Keep a PR approval tied to the reviewed head: MUTHUR manages the approval, the worker the merge.

**Names.** The product and its coordinator are MUTHUR in every text; what is typed is `mu` (command, exe, folders, `MU_*` variables, setting keys, branches); its session, the releases and the repository are `muthur`. The old name, chief, stays only where it is part of a record (task IDs such as `chief#96`, task metadata `origin=chief`), and nothing reads those.

**Windows and Linux** run the same code. The differences are in pairs of files with the same functions: `protocol/src/ipc/`, `protocol/src/platform.rs` (program names; `named` turns `mu.exe` in our own texts into `mu`), `core/src/platform/`, `core/src/process/`, `core/src/paths/`, `core/src/credentials/` and `app/src/platform/`. Put a new difference there, never a `cfg(windows)` or the word Windows into other code. Write our texts with `mu.exe`.

Keep changes focused on these boundaries; no competing messaging layer or workflow engine.

## Layout

- `crates/protocol`: every command of `mu` as a typed request with its parser (`command.rs` is the one table of commands, fields and flags), all help texts, the local connection, and the client that `mu.exe` is.
- `crates/core`, `crates/app`, `crates/mu` (`mu.exe`): see above.
- `crates/adapters/`: `claude`, `copilot`, `codex`, `github` (pull requests, and issues as tasks), `beads`, `slack`, and `mock` (a second CLI, host, task system and channel for the tests). The core's unit tests compile `claude`, `github` and `beads` in as modules (`core/src/lib.rs`), so inside an adapter use `super::`, not `crate::`.
- `crates/mu/mock/`, `crates/mu/tests/`: `mu-mock.exe`, a stand-in for `claude`, `copilot`, `codex`, `gh` and `bd`; `mu-testbed.exe`, the core service without a window; the end-to-end tests (`tests/README.md`). Both exes are for tests and never packaged.
- `runtime/`: what the coordinator session reads at run time, copied into the deploy workspace. `AGENTS.md` holds only what the coordinator needs on every turn (at most 30 lines, no provider named); `projects.yaml` is an empty template built into the exes, written only when the workspace has none (no user settings, names or projects in it). Tests check this. There is no `CLAUDE.md` anywhere. You may see `runtime/AGENTS.md` loaded when you work on files under `runtime/`: it is still product text.
- `crates/protocol/src/help/guide/`: MUTHUR's instructions that name a provider, printed by `mu help <topic>`. The texts name no provider: the core (`guide.rs`) fills each `{key}` from the project's adapter. A worker's start prompt (`core/src/agents/start.rs`, `build_prompt`) only names its task, how to find it if needed, and task-specific context. How to work, document, branch and merge is the project's business. Deliverable registration is a capability, not a universal reporting rule.
- `scripts/`: `package.ps1` and `package.sh` build and package; `INSTALL.md` is the install step and the release notes of every release.
- `assets/`: app icon and logo.

## Build and test

On Windows the toolchain is GNU (`stable-x86_64-pc-windows-gnu`), which needs w64devkit on PATH. In Git Bash:

    export PATH="$HOME/AppData/Local/w64devkit/w64devkit/bin:$PATH"
    cd crates && cargo build --release && cargo test --release --workspace --lib --bins --test adapters

**Before a PR**, run locally those two commands (build; all tests but the end-to-end suite) and the end-to-end tests your change touches (`cargo test --release -p mu --test e2e <name>`). Do not run the whole end-to-end suite locally unless the change is wide; it takes several minutes. GitHub's run on the PR is the full check (`.github/workflows/release.yml`, step "Build and test": `cargo test --release`, on Windows and Linux). It must be green before the PR is called ready.

- The end-to-end tests are the real `mu.exe` against mu-mock, without Claude Code, GitHub, Beads or network. A change to how MUTHUR calls `claude`, `gh` or `bd` needs the mock and an e2e test to follow.
- **The tests never call a real agent CLI**: it costs the user money. `crates/.cargo/config.toml` blocks each one for everything Cargo starts, and a test checks that; run the tests with Cargo from `crates/`. The same file gives everything Cargo starts a throwaway `MU_HOME`, so that no test reaches the live workspace or its secrets, which a worker's session has in `MU_HOME`; a test checks that too.
- To try a build without deploying, start `mu-app.exe` (or, without a window, `mu-testbed.exe serve`) with `MU_HOME=<scratch folder with projects.yaml>`, then run `mu.exe status` with the same `MU_HOME`. Never point `MU_HOME` at the user's deploy workspace.
- **Linux** (Ubuntu 24.04): `sudo apt install build-essential git python3`, Rust from https://rustup.rs, then `cd crates && cargo build --release && cargo test --release`. On Windows, type-check the Linux code for every change that touches a platform place: `rustup target add x86_64-unknown-linux-gnu` once, then

      CC_x86_64_unknown_linux_gnu=true AR_x86_64_unknown_linux_gnu=true CARGO_TARGET_DIR=target/linux-check cargo check --target x86_64-unknown-linux-gnu --workspace --all-targets

  (no Linux C toolchain needed; the crate `ring` only asks for one, and the program `true` is enough).

## Deploy

`pwsh -File scripts\package.ps1 [-NoBuild]` builds the release zip (on Linux `scripts/package.sh`); for a change to packaging, build and inspect it, or extract it into a scratch folder. The zip holds neither `projects.yaml` nor `state\`, so it can be unzipped over an install. CI publishes a release for every merge to master.

**Deploying is the user's step.** Agents build and test (the package scripts write only under `crates/target`), but never extract a zip or copy exes into the live deploy folder.

The exes use no repo paths: they find their workspace through env `MU_HOME` or from where they lie (`protocol/src/home.rs`), and write hooks and settings for the sessions into `<workspace>/state/settings/`.

## Rules for changes

- Beads: this repo has its own Beads DB (`bd`); work from your task.
- Branch `mu/<task-id>`, PR on this repository's `origin` with the Beads ID in the body. Merge commits (`gh pr merge <n> --merge --match-head-commit <sha>`), under the next rule once ready, unless your task's authority says otherwise.
- Start the PR title with `feat/` for a feature, `fix/` for a bug fix or `chore/` for maintenance, followed by a short description such as `fix/close stale permission requests`.
- In MUTHUR's own repository (Dominik-von-Burg-rezi/muthur) a worker may merge its own task's pull request without a separate approval from the user, once CI is green and MUTHUR has reviewed it.
- Changing what the coordinator does means editing `runtime/` (and the CLI if needed); keep `runtime/AGENTS.md`, the skills and the CLI's `--help` text in step. Paths in `runtime/` are relative to the deploy workspace (`skills/mu/mu.exe`, `state/`, `skills/...`), never to this repo.
- How to use MUTHUR belongs in the CLI's output, not in `runtime/AGENTS.md` or `SKILL.md`; deployment and build details belong here and in `scripts/INSTALL.md`, not in `runtime/`.
- A new command of `mu` needs its line in `help.rs` `COMMANDS` (a test checks it), a new topic its entry in `help.rs` `GUIDES` or `TOPICS`. Keep refusal messages for typing mistakes in the form that brings up the closest help (`is_usage_error`: `usage: ...`, `missing ...`, `... is required`, `unknown ...`).
- What the core does differently for one agent CLI is something any `AgentCli` can declare, named by what it means (`hook_wakes`, `reports_within`, `fit_to_coordinate`, `Abilities`): never a special case. Every adapter reports the shell a call really uses for native permission requests and coordinator safety; do not match workflow approvals to shell commands.
- Adapters translate and never decide. A new provider also needs its call of the contract in `crates/mu/tests/adapters.rs`, and a new agent CLI a line in `crates/.cargo/config.toml` that keeps the tests from starting the real one.
- A missing ability is said to the user, never guessed around or shown as a made-up value (a dash or `not available`, never 0).
- The MUTHUR session's shell commands pass only by the guard's list (`crates/core/src/guard.rs`; of PowerShell it reads one plain command per call, `guard/powershell.rs`): what it does not understand is refused. Its yes is also the permission for MUTHUR's own program and the coordinator's commands; it must give none that the settings of Claude Code do not give, with one exception the user decided: writing `state/handoff.md` (a test in `hook.rs`).
- A secret is kept only in the operating system's credential store: no file, log, command, hook or answer contains it, and there is no second place when the store is unusable.
- A native permission hook without an answer never grants tool permission; otherwise the provider decides. A workflow decision is not a native permission. A request's content and response never change, free text approves nothing, and nothing with an unknown outcome is repeated before looking.
- MUTHUR reads only the current format of its state: a change to a state file means a fresh `state` folder, and the release notes (`scripts/INSTALL.md`) say so.
- Local `state/` in this repo (gitignored) is test data at most; the live state is in the deploy workspace.
