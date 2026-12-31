# Developing MUTHUR

You are developing MUTHUR, not acting as its coordinator. The files in `runtime/` are shipped product text, not instructions for you. The source repo is never the live installation.

## Architecture

- **Coordination, not control:** trust workers to follow project rules and user decisions. Delegate goals, communicate and verify outcomes; don't police native commands or introduce a competing workflow or messaging engine. Workers perform project work and approved task PR merges with native tools.
- `crates/core` owns all coordination decisions and state, including the single coordinator lifecycle, workers, recovery and requests. `crates/protocol` defines typed IPC, commands and help, and `mu` is only the client. Keep protocol independent and the core independent of concrete providers.
- `crates/app` is a thin frontend: it reads local coordination state, hosts the terminal, presents PRs through read-only native `gh` and submits user `Instruction`s on a background thread. Never expose those instructions over IPC, do live task-system operations from the app, or introduce GitHub writes there.
- `crates/adapters` translate provider-specific formats and calls; the core decides using provider-neutral interfaces and abilities. Use one agent provider for the coordinator and every worker; hold the provider-change lock before settings/session locks when starting sessions or changing provider. No concrete provider names, paths, tools or settings in core outside tests. Never invent values for missing abilities.
- Discover all task systems per project, never configure one or treat a failed check as absence. Beads owns its task data, GitHub owns issues and PR data, and MUTHUR owns coordination state. Do not replicate provider state; the core uses GitHub Issues, not PR calls.
- Keep task, session, request and action lifecycles distinct. Show actual progress and failures; never infer success or termination from disappearance, notification or timeout. Verify unknown outcomes before retrying. State format changes require a fresh state directory and release notes.

## Safety

- Workflow approvals are durable records, not native permissions. Preserve project approval rules, provider permissions, branch protection, workspace/role and credential safeguards, and duplicate-execution prevention independently. Pin merge approvals to the reviewed head. Requests and answers are immutable; free text never approves an action.
- Only the user may answer native permission prompts, one call at a time; no answer is no grant. Keep the coordinator's guard to one rule: it refuses recognised project work and leaves other commands to native permissions, with no permissions beyond the provider's settings except the approved `state/handoff.md` write. Never bypass or write Codex hook trust, even in tests.
- Keep secrets only in the OS credential store; never in files, logs, commands, hooks or answers. No fallback store.
- Never deploy, use live state or point `MU_HOME` at the user's install. Tests must run from `crates/` with Cargo's isolated `MU_HOME` and real-agent CLI blocking. Use mocks, never real agents or services; use a scratch workspace for manual tests.

## Changes and tests

- Follow the existing Windows/Linux platform module pairs; don't scatter platform checks. Write product text as MUTHUR, commands/paths/settings as `mu` (use `mu.exe` in shared texts), sessions/releases/repo as `muthur`. Don't read legacy chief metadata.
- Keep `runtime/AGENTS.md` at most 30 lines and provider-neutral, with no personal configuration in templates or `CLAUDE.md`. Put usage in CLI help, provider details in adapter-filled guides; keep runtime paths relative to the deployed workspace. Worker prompts provide task context, not project workflow or universal reporting rules; the one exception is the line on adding files and links with `mu deliverable add`.
- New commands/topics need help registrations and usage errors that lead to help; new providers need adapter contract tests, and new agent CLIs need real-CLI blocking. Change mocks and relevant e2e tests whenever native calls change.
- From `crates/`, run `cargo build --release`, `cargo test --release --workspace --lib --bins --test adapters`, and affected `cargo test --release -p mu --test e2e <name>` tests before a PR. Run full e2e locally only for wide changes; CI must pass on Windows and Linux before calling a PR ready. See [test guidance](crates/mu/tests/README.md) and [build/toolchain instructions](scripts/INSTALL.md) (including Linux type-checks after platform changes).
- Build and inspect packages for packaging changes; never extract/copy into the live installation. Deployment is the user's step. Packages must not contain user projects, state or test executables.

## Pull requests

Work from your Beads task on `mu/<task-id>`; include its ID in the PR body. Prefix PR titles with `feat/`, `fix/` or `chore/`. In this repo a worker may merge its own task PR only after green CI and MUTHUR's review, using a merge commit pinned to the reviewed head (`gh pr merge <n> --merge --match-head-commit <sha>`), unless the task's authority says otherwise.
