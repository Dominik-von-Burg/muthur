# Installation and build

## Prerequisites and first start

- Have Git (Git for Windows on Windows), GitHub CLI (`gh`, signed in with `gh auth login`), Beads (`bd`) and one signed-in agent CLI on your `PATH`: Claude Code 2.1.300+ (default), GitHub Copilot CLI 1.0.129+, or OpenAI Codex CLI 0.175.
- Get the [latest release](https://github.com/Dominik-von-Burg/muthur/releases/latest) or build from source below. Unpack it into its own folder and start `mu-app.exe` on Windows or `mu-app` on Linux. Windows may warn because the binaries are unsigned.
- Accept the coordinator's folder trust prompt (or review and trust its hooks on Codex). Tell MUTHUR which project folders to use. For Claude Code and Copilot, start the chosen agent once in each project and accept its trust prompt before workers can start.
- Choose providers under **Integrations** and ask MUTHUR to run its doctor. You can also run `skills/mu/mu.exe doctor` (Linux: `skills/mu/mu doctor`) from the installed `workspace` while MUTHUR is open.

## Building from source

- **Windows:** Install [Rust](https://rustup.rs), select `rustup default stable-x86_64-pc-windows-gnu`, install [w64devkit](https://github.com/skeeto/w64devkit/releases) under `%LOCALAPPDATA%\w64devkit\w64devkit\bin` (on PATH when running Cargo directly), and install [PowerShell 7](https://learn.microsoft.com/powershell/scripting/install/installing-powershell-on-windows). From the repo root run `pwsh -File scripts/package.ps1` (use `-NoBuild` to package an existing build).
- **Linux (Ubuntu 24.04+ x86_64):** Install Rust and `sudo apt install build-essential git python3`; run `scripts/package.sh` (or `--no-build`). Packages are written under `crates/target/package/` and contain no live user state.

For changes touching platform code, also type-check Linux from `crates/` on Windows (Git Bash), after `rustup target add x86_64-unknown-linux-gnu`:

```sh
CC_x86_64_unknown_linux_gnu=true AR_x86_64_unknown_linux_gnu=true CARGO_TARGET_DIR=target/linux-check cargo check --target x86_64-unknown-linux-gnu --workspace --all-targets
```

See [development rules](../AGENTS.md) for the required tests. For a manual test, launch `mu-app` or `mu-testbed serve` with a scratch `MU_HOME` containing `projects.yaml`, then run `mu status` with the same `MU_HOME`. Never use the installed workspace.

## Updates and release notes

Close the app before updating; an archive can be unpacked over the existing installation without replacing settings or state. Read the release notes first.

**Windows**: close the app, then move the files from the zip into your MUTHUR folder and start `mu-app.exe`.

**Linux** (built for Ubuntu 24.04 or newer on x86_64, new and not tested yet): close the app, then unpack `muthur-<commit>-linux-x86_64.tar.gz` into your MUTHUR folder and start `mu-app` from a terminal:

```
mkdir -p ~/muthur
tar -xzf muthur-*-linux-x86_64.tar.gz -C ~/muthur
~/muthur/mu-app
```

- **Programs it needs:** `claude`, `gh`, `bd` and `git`, each on the `PATH` of the terminal and logged in. If MUTHUR cannot find `claude` or `bd`, set `MU_CLAUDE` or `MU_BD` to its full path.
- **Libraries it needs:** a desktop has them, except perhaps one under X11: `sudo apt install libxkbcommon-x11-0 libegl1 libgl1`.
- **Menu entry**, if you want one. A program started from the menu knows only the `PATH` of your login (`~/.profile`), not what `~/.bashrc` adds, for example by nvm:

  ```
  mkdir -p ~/.local/share/applications
  sed "s|@FOLDER@|$HOME/muthur|g" ~/muthur/muthur.desktop.in > ~/.local/share/applications/muthur.desktop
  ```
- **Command line:** `skills/mu/mu` in the folder `workspace`, for example `skills/mu/mu doctor` while the app is open.

**Trust-based approvals:** Workflow approvals no longer grant or deny native merge commands. The CLI's own permission prompts, explicit user answers and branch protection still apply. The reviewed head, recorded decisions and action outcomes are retained; inspect interrupted work before retrying. Restart existing sessions to load updated provider settings.

**This update: MUTHUR's tasks have to be adopted again, once.** Which tasks are MUTHUR's is now in its own `state` folder, and no longer a mark on the task. After the update all open tasks show in the Backlog, recurring duties too. Nothing is lost on them, and nothing starts by itself.

1. Before the update, accept or send back what is under To verify: closed tasks do not show there afterwards. Let the workers finish, and pause the queue ("Pause all", or `mu task pause`).
2. Update. Then ask MUTHUR to adopt your tasks again (`mu respond <id> --adopt` for each); a subtask comes along with its parent. With the queue paused, every task goes back to its old place in the order. Without the pause, do it in the old order and make them Ready with `mu task ready`.
3. Resume the queue.

A worker that still runs during the update works on, but MUTHUR does not count its task as its own until you adopt it; then the task and its worker are together again, and no second worker starts. It is simpler to update when none runs.

MUTHUR now assigns the tasks it takes to you, also on GitHub, and leaves alone what is assigned to somebody else. For Beads you are the name in `git config user.name` (or `BEADS_ACTOR`): it must be the name your tasks are assigned to.

**MUTHUR's own context.** MUTHUR now renews itself at 250000 tokens (`mu.context_limit`, before 150000), and 300000 is the hard limit (`mu.context_hard_limit`, before 200000). When its model holds less, 75% and 90% of the model's window count. If your `projects.yaml` still has the old numbers, they go on counting: remove them with `mu config unset mu.context_hard_limit` and then `mu config unset mu.context_limit`, in this order.

**Tasks are found, no longer set.** MUTHUR now looks for each project's tasks itself: a Beads database in its folder, and the open issues of its GitHub repository (the one in `pr`, else the folder's `origin`, also with `pr: none`). It shows both together.

- **New issues can appear** in the Backlog, in every project whose repository has issues switched on. MUTHUR changes none of them until you adopt one.
- **Old lines in `projects.yaml`** have no effect. `mu doctor` names each one; remove them with `mu config unset --project <id> beads_prefix`, and the same for `issues` and `task_system`.
- **An issues repository other than the project's own** cannot be named any more.
- **A task system counts as there once this version has seen it.** A `.beads` folder deleted before the update is not reported as gone. Later, `mu project recheck <id>` accepts a removal that was on purpose.
- **MUTHUR creates no GitHub issue any more.** In a project without Beads it says so and offers `mu project setup-tasks <id>`; issues you adopt are worked on as before.
- `mu project add` and `import`: `--issues` is gone, `--issues-only` is now `--no-database`.
- **Two projects with the same repository:** its issues show in the first one in `projects.yaml`.

**One agent program for all of MUTHUR.** MUTHUR's own session and all workers now run on the same one, in every project. Claude Code stays the default; the other choices are GitHub Copilot and OpenAI Codex. You choose one under Integrations in the app ("Use" in its row), or with `mu config set mu.agent_provider copilot` (or `codex`) while no session is open.

Settings that are gone, and what to enter again:

| Before | Now |
|---|---|
| `mu.coordinator_cli`, `mu.agent_cli` | `mu.agent_provider`: `claude` (the default), `copilot` or `codex` |
| `agent_cli` of a project | gone: a project has no agent program of its own. Its model and permissions for workers stay (`providers.<program>.…`) |
| `providers.claude.enabled`, and the same for `copilot` and `codex` | gone: the one in use is on |

MUTHUR takes nothing over by itself. If you never set one of these, there is nothing to do. Otherwise `mu doctor` names each old one and the command that removes it.

- **Before this update**, let workers finish that run on another program than the one you will use, or stop them. MUTHUR starts nothing new while one of them still runs, and says which.
- **Changing the program later:** MUTHUR refuses it while a worker is working or idle, and names it. Parked workers are listed first, and you confirm. Their conversations end; each task goes on as a new session from the notes on the task, in the same folder with everything that was not committed. MUTHUR's own session ends too, and a fresh one starts on the new program.

**Worktrees have a new folder.** A task's worktree is now made in `.mu/worktrees` inside the project, no longer in `.claude/worktrees`. Existing ones in the project are found through git and used until their task is done. If a task's branch is checked out outside the project, MUTHUR starts no worker there and says where it is. You can choose another folder inside the project, for all projects (`mu config set mu.worktree_folder <folder>`) or for one (`mu config set --project <id> worktree_folder <folder>`). MUTHUR keeps it out of `git status` with `.git/info/exclude`, and changes no other file for it.

**New: MUTHUR on GitHub Copilot.** You need GitHub Copilot CLI 1.0.129 or newer, signed in; it must trust MUTHUR's folder and the folders of your projects. It also needs Copilot's session messages. Only you can turn them on: `copilot config sessionManagementTools.enabled true`. This is experimental in Copilot, and it holds for all your Copilot sessions: they can then send each other messages. MUTHUR says so when it is missing, and also when your Copilot settings load a PowerShell profile (`powershellFlags`) or let commands run without asking (`defaultPermissionMode`); it does not start then.

MUTHUR checks every step of its own session before it runs. On Copilot one small gap is left: if that check hangs for a whole day, Copilot goes on without it. Then commands that only read, and reading in MUTHUR's own folder, would run unchecked; writing, `git push` and reading elsewhere still ask you. Normally the check answers no by itself after 20 seconds. This was tested for 11 minutes, not for 24 hours. If you change the permission mode by hand in MUTHUR's terminal, Copilot no longer asks you either. MUTHUR on Copilot has not been tried with a real model yet.

Workers on Copilot: choose a model in `providers.copilot.model`. A worker carries out the merges you approved. Its own commands, a merge among them, follow Copilot's permission rules: with `permissions: all` it asks for nothing (the default is `ask`), and what you allowed for good in Copilot itself for a repository, a worker there runs without asking in any case. When MUTHUR's check before a command runs out of time, Copilot runs the command all the same if it is otherwise allowed.

**MUTHUR's handoff.** Before MUTHUR renews itself it writes `state/handoff.md` in its own folder. It no longer asks you for that. This holds for that one file and for MUTHUR's own session only; everything else is asked or refused as before.

**MUTHUR and PowerShell.** MUTHUR's own session may now use PowerShell with every agent CLI, under the same rules as Bash: one plain command per call, and only what it may run anyway.

**New: MUTHUR on OpenAI Codex.** You need OpenAI Codex CLI 0.175, signed in. It was tested only offline with a made-up model, never with a real account.

- **Your trust, once.** Codex runs MUTHUR's hooks only after you trust them, and without them nothing would check what MUTHUR does. At the first start the terminal in the middle shows Codex's question: choose "Trust all and continue", or look at the hooks first. MUTHUR then starts by itself. If you say no, it does not start. After an update of MUTHUR that changes the hooks, Codex asks again.
- **What protects MUTHUR's session:** its hooks check every step before it runs, and before each start MUTHUR looks whether you trust them and whether everything that could go past them is off: sub-agents, goals, web search and typing into running programs. If not, it does not start and says why.
- **What protects a worker:** Codex lets it only read, or also change files in its folder (`providers.codex.permissions`). For everything else it asks you, and without an answer nothing runs. It needs no trust. Workers on Codex have no sub-agents, no goals and no programs that wait for typing; web search stays as you have it in Codex.
- **MUTHUR's commands** on Codex are one plain command each, without line breaks and without `& | < > ^ % ! $`, backslashes or single quotes. Codex does not say which shell runs a command, so only what means the same in all of them passes.
- **After Esc** in MUTHUR's terminal, Codex keeps MUTHUR's messages back (your answers, the end of a worker's turn) until you type something there.
- **What stays in Codex's settings:** your trust, as six entries `[hooks.state.'…<session-flags>…']` with a checksum each in Codex's `config.toml`. They have no effect without exactly these hooks, and you can delete them. The hooks themselves are only in the command line of MUTHUR's session; your own Codex sessions and the workers do not have them. MUTHUR changes nothing else there.

Not tested on Codex: a real account and the tools it may add; Linux; waiting for hours; and Codex's own sandbox for Windows once you have set it up. In that sandbox a command of MUTHUR may fail because it cannot reach the app or the network. You would see "MUTHUR is not running" or a network error in MUTHUR's terminal although the app is open. Tell MUTHUR then to run the command again with escalated permissions.

## Answer MUTHUR's requests in Slack

Optional, and off until you switch it on. MUTHUR shows the requests that wait for you in a Slack channel, and you answer them there or in the app.

**Before you start.** Slack gets every waiting request: project, task, text, links, options, the command a worker wants to run, and up to 300 characters of your answer. It gets no conversations, progress or logs. Slack stores the messages; all members of the channel and perhaps the workspace's administrators can read them. Use a private channel with only you and the MUTHUR app in it, and check that your company allows this. You need a workspace where you may install an app.

**1. Create the Slack app.** Open https://api.slack.com/apps, create a new app from a manifest, pick your workspace and paste this as YAML. The app can write messages and hear what you click in them; it cannot read the channel.

```yaml
display_information:
  name: MUTHUR
features:
  bot_user:
    display_name: MUTHUR
oauth_config:
  scopes:
    bot:
      - chat:write
settings:
  interactivity:
    is_enabled: true
  org_deploy_enabled: false
  socket_mode_enabled: true
  token_rotation_enabled: false
```

Then, under **Basic Information**, create an app-level token with the scope `connections:write` (it starts with `xapp-`), and under **OAuth & Permissions** install the app; the bot token there starts with `xoxb-`. Treat both like passwords. Leave token rotation off: MUTHUR does not renew tokens, and Slack cannot switch it off again.

**2. Prepare the channel.** Create a private channel and write `/invite @MUTHUR` in it. Note three IDs: in a browser the channel's address ends with `/client/T…/C…` (the `T` part is the workspace, the `C` part the channel), and your member ID (`U…` or `W…`) is in your profile's menu.

**3. Set up MUTHUR.** In the app, open **Integrations**, then **Configure** at Slack; enter the two tokens, the workspace ID, the channel ID and, under "Who may answer", your member ID; switch Slack on. Its row says whether it is connected, and if not, why. The tokens can be entered only in the app and are kept in your computer's credential store. The rest can also be set with `mu provider set slack …` and `mu provider enable slack`.

**4. Try it once** before you rely on it:

1. Ask MUTHUR to put a question with two options to you. It appears in the channel within seconds. Press one: you get "Recorded.", the buttons go away and the app shows the answer.
2. The same with "Answer in your own words".
3. Answer a question in the app: its Slack message says so and loses its buttons.
4. An approval, once with Approve and once with Reject. A merge asks once more before it counts.
5. Close MUTHUR, press a button in Slack, start MUTHUR again: Slack may show an error, the request stays open and pressing again works.
6. Let the computer sleep for some minutes, then answer a request.
7. If somebody else is in the channel: they press a button and are told that they may not answer.

**Good to know.**

- Slack works only while MUTHUR's app is open. A press while it is closed or reconnecting is lost: without "Recorded.", press again.
- An answer counts once, whether given in the app or in Slack; a button of an older version of a request is refused. After a crash a request may appear twice; either message answers it.
- What does not fit into a message completely, such as a very long command, is answered in the app. A merge is approved for exactly the version the message names. Allow means allow once.
- Use one MUTHUR per Slack app: with two, each click reaches only one of them.
- Slack does not work behind a proxy that every connection must use. While it cannot be reached, requests wait in the app.

**When something is wrong**, the row under **Integrations** and `mu provider show slack` say why, and the lines with `slack:` in `state/hook.log` keep the reasons, without tokens or request texts.

| MUTHUR says | What to do |
|---|---|
| Slack refuses the token | Copy it again. The app-level token starts with `xapp-`, the bot token with `xoxb-` |
| the bot token belongs to another workspace | The workspace ID is not the one the app is installed in |
| Slack does not find the channel | Check the channel ID and invite the app to the channel |
| the Slack app may not do this (missing_scope) | Compare the scopes with step 1 and install the app again |
| Socket Mode is switched off | Switch it on in the settings of the Slack app |

To stop, switch Slack off in MUTHUR. To take the access away for good, also remove the two tokens there and delete the Slack app. Sent messages stay in the channel until you delete them.

**Recurring tasks:** No new child tasks are created. Existing schedule metadata is retained; historical child tasks and their notes remain untouched. Closed legacy children with structured due dates count as historical dates. Resolve open historical children before starting the parent again. Old unclassified child completions may appear in To verify; the program no longer guesses their outcome from wording. New execution records live in a new `state/recurring-runs.json` file; back up state (including dismissed deliveries and registered files). This addition does not change the format of existing state files. No fresh state is needed for this change alone.
