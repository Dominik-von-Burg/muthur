# End-to-end tests (no Claude Code, GitHub or Beads)

`e2e.rs` runs the real `mu.exe` against **mu-mock** (`crates/mu/mock/main.rs`), a test-only exe that stands in for
`claude`, `copilot`, `codex`, `gh` and `bd`. No tokens, no network, nothing outside the temp folder is touched. They run with the rest:

    cd crates && cargo test --release            # everything, as CI does (GitHub's run on a PR; slow locally)
    cd crates && cargo test --release -p mu --test e2e   # only these
    cd crates && cargo test --release -p mu --test e2e <name>   # only the tests a change touches (see AGENTS.md)

mu-mock is a second bin of the `mu` package so the tests get its path (`CARGO_BIN_EXE_mu-mock`); `scripts/package.ps1`
packages only `mu.exe` and `mu-app.exe`, so it never ships.

Each sandbox has its own core service, `mu-testbed serve` (`Host` in `e2e.rs`), started when a test first needs it; `mu.exe` talks to it as to the app. An environment variable given to one call (`e.run(.., env)`) is for the service: it is restarted with it. What the user does in the app goes to it as a line on its stdin (`desktop`), as the window hands it over. Two lines read what the window shows: `"look"` asks every program again and answers with that view, `"view"` gives the latest one as it is. The programs are asked in turn only once an hour in the tests (`MU_TASKS_EVERY_SECS`, `MU_SESSIONS_EVERY_SECS`), so what shows up in `"view"` came by an event. It checks queued and non-MUTHUR tasks, PR review, the full view of one task and removal without starting an Opus session.

A service holds MUTHUR's state in memory and reads its files only when it starts. A test that edits one closes the app first (`e.close_to_edit()`), and one that looks into a file calls `e.saved()` first: most saves follow the answer. `MU_SAVE_DELAY_MS` makes every save slow.

## How a test is wired

Each test builds a sandbox under `%TEMP%\mu-e2e-<name>-<pid>` (deleted when the test passes, kept when it fails):

| Folder | Role | Env var |
|---|---|---|
| `workspace\` | MUTHUR workspace with a generated `projects.yaml` (one project `alpha`, GitHub `acme/alpha`, MUTHUR repo `acme/muthur`) | Located beside `mu-testbed` and above the CLI in `workspace/bin` |
| `ws\alpha\` | the project workspace; its fake Beads DB is `.beads-mock.json` | (from projects.yaml) |
| `bin\` | mu-mock copied as `claude.exe`, `copilot.exe`, `codex.exe`, `gh.exe`, `bd.exe`, marked as programs without a console (`windowless_mock`: one process less per call) | `MU_CLAUDE`, `MU_COPILOT`, `MU_CODEX`, `MU_GH`, `MU_BD` |
| `user\` | the user profile: `.claude.json` (folder trust), `.claude\projects\` (transcripts) | `USERPROFILE`, `HOME`, `CLAUDE_CONFIG_DIR` |
| `mock\` | the mock's state: `claude.json` (sessions), `gh.json` (repos, PRs, issues), `calls.jsonl`, `hooks.jsonl` | `MU_MOCK_DIR` |

`MU_CLAUDE`/`MU_GH`/`MU_BD` are how MUTHUR is pointed at any tool (`lib.rs` `resolve`); nothing test-specific was
added to MUTHUR for this. The same works by hand, e.g. to try the app without spending tokens: copy mu-mock to
`claude.exe` somewhere, set `MU_CLAUDE` to it and `MU_MOCK_DIR` to an empty folder. The app's PR view still asks the real
GitHub (see below).

## What the mock does

**copilot** (`mock/copilot.rs`): the server `--headless --stdio --sync-session=off`, with its sessions in `copilot.json`. A message that contains `WRITE<file>` asks the hook of MUTHUR whether it may create the file, and `RUN<command>` makes the session call the shell with it: it asks for permission unless a rule allows the command. `ran` and `refused` say what became of it. `untrusted` lists folders it does not trust, and a file `copilot-version` is the version it says.

`--session-id <id> .. --plugin-dir <folder> .. -i <prompt>` is MUTHUR's session in its terminal, in `copilot-terminal.json`, until its stdin ends. It runs the plugin's hooks and, for a command that begins with `mu`, the real `mu.exe` (`said`: what that printed). What the server sends it, or a test types, is a line in `copilot-inbox-<id>`; `SLEEP` makes the turn last a second. `copilot-settings.json` has the user's settings, `copilot-tokens` the size of its context, `copilot-gone` the id of a session that the server lost, and with a file `copilot-no-plugins` no hook runs.

**codex** (`mock/codex.rs`): the server `app-server`, with its sessions in `codex.json`, as version 0.175.0 behaves. In a message, `RUN<command>` makes the session call the shell, `WRITE<file>` changes a file, `ASK<x>` asks for something MUTHUR never grants and `FAIL<why>` fails the turn. `ran` and `refused` say what became of a call. A test can give it trusted folders with rules (`projects`, `ruled`), an answer that says more than asked (`wide`) and another version (the file `codex-version`). MUTHUR's own session there is in `mock/codex_terminal.rs`, with what a test can say about trust, switches and hooks.

**claude**: `--version`; `agents --json --all` (entries shaped like Claude Code's; a session whose process runs, i.e. has a `status`, gets a `pid`:
`MU_MOCK_PID`, which the tests set to their own process id, else 4, because MUTHUR counts only a running pid as alive);
`--bg --resume <session-id> [prompt]` wakes a session without a process under the same id (SessionStart `resume` and
UserPromptSubmit), or starts a copy under a new id when it still runs, as Claude Code 2.1.353 does; `--bg -n <name> ...
<prompt>` registers a background session in the current folder, writes a transcript with the prompt and one assistant
turn (with usage), fires the SessionStart and UserPromptSubmit hooks from the `--settings` file (the real
`mu.exe hook ...` commands, with Claude Code's payloads on stdin) and prints `backgrounded · <short-id> · <name>`;
`stop <id>` (fires SessionEnd); `attach`, `logs`; `--session-id <uuid> -n muthur --settings <file> [prompt]` (the app's
MUTHUR session; with `MU_MOCK_HOLD` it stays, listed under its own pid). A file `claude-version` in the mock's folder is the version it says. `MU_MOCK_AGENTS=fail` makes `agents` fail, `=empty` makes it print nothing. `MU_MOCK_LAUNCH` makes `--bg` fail like Claude Code: `untrusted`, `noid` (no id printed), `dies`
(stops at once), `quiet` (no hooks).

A test makes a session act with `claude mock <short-id|session-id|name> <step>...`:

| Step | Effect in `claude agents` | Hook fired |
|---|---|---|
| `start` | — | SessionStart |
| `prompt[:text]` | working / busy | UserPromptSubmit (and a user line in the transcript) |
| `permission[:text]` | blocked / waiting, waitingFor `permission prompt` | Notification `permission_prompt` |
| `idle[:last message]` | idle (busy when the Stop hook blocks) | Stop, then Notification `idle_prompt` unless blocked |
| `continued[:last message]` | idle | the same with `stop_hook_active`: the turn a blocked Stop went on with |
| `background` | working / busy | the same with a shell in `background_tasks` |
| `finish` | done, no process (parked) | Stop |
| `end` | stopped | SessionEnd |
| `crash` | stopped | none (a dead session) |
| `retire` | last state kept, no process (parked) | none (Claude Code's idle retirement) |
| `usage` | — | none; one more assistant turn in the transcript |
| `denied:<command>` | — | Simulates a provider denial and prints `denied:<command>` |
| `paused:<command>` | — | Simulates a provider pause and prints `paused:<command>` |
| `asks:<command>` | blocked / waiting until the hook answers | PermissionRequest: a permission prompt for a Bash command; the step waits for the hook and prints its answer |
| `bash:<command>` | — | PreToolUse of a Bash command; the step prints the hook's answer |
| `permissive:<command>` | — | Simulates a provider that runs a Bash command without prompting and prints `ran:<command>` |
| `rewake` | busy when a hook exits 2 | the Stop hooks marked `asyncRewake`, which every other step skips (Claude Code leaves them running after the turn); waits for them and prints `<exit code>:<stderr>` |

`claude mock add '<json>'` adds a raw entry (a session MUTHUR did not launch, e.g. for duplicates).

**gh**: `api user`; `api repos/<repo>/issues/<n>` (why an issue is closed); `repo view --json <merge flags>`; `pr view|list|diff|comment|merge` (merge refuses `--admin`/`--auto`, a
method the repo does not allow, and a head that differs from `--match-head-commit`); `issue list --search|--limit|view|create|edit --add-assignee|comment|close|reopen`
(a file `mock\issues-fail` makes every `gh issue` fail as over the rate limit; like gh before 2.50, `gh issue` refuses the field `stateReason`).
State is `mock\gh.json`: `{user, repos: {"owner/repo": {merge_methods, prs: [...], issues: [...]}}}`; tests edit it to
push a new head or add comments.

**bd**: `-C <ws>` with `init`, `list --json --all`, `show --json`, `comments <id> --json`, `create` (`-t -l -d --acceptance --parent
--no-inherit-labels --metadata <json|@file> -a --silent`; children get `<parent>.<n>`), `update` (`-s --set-metadata
--append-notes --add-label --remove-label -a --if-assignee`), `close -r`, `reopen`, `comments add`, `config get issue_prefix`.
While a file `mock\stop-fails` exists, no session of any agent CLI ends when it is told to; while `mock\list-hangs` exists, the mock agent CLI does not answer for a minute.

A file `mock\bd-fail` makes `bd` misbehave. Its first word says how: `fail` (exit 1, "database is locked"), `none` (answers `[]`), `empty` (exit 0 and
nothing printed) or `hang` (no answer for 120 s; run MUTHUR with a low `MU_TIMEOUT_SECS`). A second word limits it to one
subcommand (`fail list`, `fail update`), or to a workspace folder (`hang @beta`); without one it hits every `bd` call, the test's own too, so write the file after the setup.

## Two of everything: mu-testbed and the contract

`mu-mock` pretends to be `claude`, `gh` and `bd`, so it tests the Claude Code, GitHub and Beads adapters, not the interfaces behind them. For those:

- `crates/adapters/mock` holds a second agent CLI (`mock`), code host (`forge`, tool `fg`) and task system (`cards`, tool `card`), unlike the real ones on purpose. State: `mock\mock-agent.json` (`lacks` takes abilities away) `mock\forge.json` and `mock\cards.json`. Its request channel (`pager`) sends plain words and changes no message: `mock\pager-out.jsonl` has what it sent, a line in `mock\pager-in.jsonl` is an answer, and while `mock\pager-down` exists its service is away.
- `mu-testbed serve both` (`mock/testbed.rs`) hosts the core with all of them registered next to the real ones. The `two_*` tests in `e2e.rs` use it with a second project, `beta`. There is one agent CLI for everything: `use_mock` makes it the mock one, which `coordinates: true` in `mock-agent.json` lets run MUTHUR.
- `adapters.rs` runs every adapter through the shared contract (`crates/adapters/mock/src/contract.rs`) and checks that the core and the app name no implementation. The contract also runs against the real `bd` (a throwaway database), only when asked: `cargo test --release -p mu --test adapters -- --ignored`. Do so after a change to the Beads adapter or a Beads update.

## The core service without a window

`close_app` and `kill_app` in `e2e.rs` end the service as the user or a crash would, `host` starts it again, and `mu-testbed burst` sends many commands at once. `mu respond` counts as said by the MUTHUR session because the test process is registered as its program for that call (`as_mu`). A file `launch-hold` in the mock's folder stops a worker start half way, to close or kill the service there. `many_callers_at_once_lose_nothing` fails at once when the file locks are taken out; keep it that dense.

## Two users

`Env::colleague` in `e2e.rs` is a second sandbox with a MUTHUR of its own on the same tasks and the same GitHub, as another person (`BEADS_ACTOR`, `MU_MOCK_USER`, `MU_MOCK_GH`).

## Covered

The test names in `e2e.rs` say what each one covers, and the comment above a test says why it exists.

## Where MUTHUR calls external tools (the contract the mock covers)

The core calls them through `lib.rs` `run_raw`/`run_json`/`run_in`, so `MU_<TOOL>` redirects every one of its calls. The one
call that does not go that way is the app's own read-only `gh` (below).

- **claude**: `crates/adapters/claude` (`agents --json --all`, `--bg ...` in the workspace, `--bg --resume <session-id> <prompt>`, `stop <short>`,
  `--version`; also `stop <short>` of another session named muthur before a MUTHUR session starts). The app starts no `claude` by
  itself: it asks the core (`StartMu`) and runs the command line it gets back (`--session-id <uuid> -n muthur --settings ... [prompt]`)
  in a ConPTY. Claude Code then calls `mu.exe hook <event>` / `statusline`.
- **gh**: `crates/adapters/github` only. The core runs `issue list|view|create|edit|close|reopen`, `api repos/<repo>/issues/<n>` and `api user` for a project with the setting `issues`
  (`issues.rs`) and `repo view <repo> --json nameWithOwner` in `mu doctor`; never anything about a PR. For PRs the tests play the
  worker or the MUTHUR session: the hook leaves merge permission to the native CLI, while tests exercise the reviewed head and action outcome. The app reads PRs with a `gh` of its own (`read.rs`):
  the first `gh.exe` on PATH, not `MU_GH`, so the mock does not stand in for it.
- **bd**: `crates/adapters/beads` only (`list`, `show`, `comments`, `create`, `update`, `close`, `reopen`, `comments add`,
  `config get issue_prefix`, `init`).
- **git** (real git, not mocked; the e2e project has `worktree: false`): `agents.rs` worktrees, `project.rs`, `deliverable.rs`.
- **tasklist**/**taskkill** (Windows): dead-pid checks (`tasklist` on every pid the mock lists) and the app's process tree.

Not covered: `recurring due` and `skip`, `attach`, and the app's own window (mu-app.exe).
