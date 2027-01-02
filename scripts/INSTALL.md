# Installation and build

## Install

You need Git, GitHub CLI (`gh`, signed in with `gh auth login`), Beads (`bd`) and one signed-in agent CLI on your `PATH`:

- Claude Code 2.1.300+ (default)
- GitHub Copilot CLI 1.0.129+
- OpenAI Codex CLI 0.175

Download the [latest release](https://github.com/Dominik-von-Burg/muthur/releases/latest) and unpack it into its own folder. Start `mu-app.exe` on Windows (the binaries are unsigned) or `mu-app` on Linux (Ubuntu 24.04+ x86_64). 

To update, click **Update** in the title bar; it appears when a newer release exists (MUTHUR looks at start and every six hours). MUTHUR downloads the package, checks it against the digest GitHub states, closes as usual, replaces its program files and starts again. Versions without the button, and updates by hand: close the app and unpack the new archive over the installation. Settings and state are not included in the archive. `workspace/AGENTS.md` and `workspace/skills/` are replaced either way; the button keeps copies that differ in `previous-version/`. A build from source is not offered updates.

On Linux, the desktop may need `sudo apt install libxkbcommon-x11-0 libegl1 libgl1`. If MUTHUR cannot find Claude Code or Beads, set `MU_CLAUDE` or `MU_BD` to the full executable path.

To add MUTHUR to the Linux application menu, assuming it is installed in `~/muthur`:

```sh
mkdir -p ~/.local/share/applications
sed "s|@FOLDER@|$HOME/muthur|g" ~/muthur/muthur.desktop.in > ~/.local/share/applications/muthur.desktop
```

Applications launched from the menu use the login environment, not necessarily the `PATH` configured in your interactive shell.

## First start

1. Accept the coordinator's folder trust prompt (or review and trust its hooks on Codex).
2. Tell MUTHUR where your project folders are. For Claude Code and Copilot, start the selected CLI once in each project and accept its trust prompt.
3. Choose your agent provider and optional request channels under **Integrations**.
4. Ask MUTHUR to run its doctor, or use `./bin/mu.exe doctor` on Windows or `./bin/mu doctor` on Linux from the installed `workspace` while the app is open.

MUTHUR discovers Beads and GitHub Issues automatically; it creates tasks in Beads and leaves other people's assigned tasks alone. Make sure `git config user.name` (or `BEADS_ACTOR`) matches your Beads identity. If a project lacks Beads, MUTHUR can set it up. Task worktrees use `.mu/worktrees` by default.

## Agent providers

The same provider runs the coordinator and all workers. Changing providers requires no active or idle workers; parked conversations end with your confirmation, while task notes and files are retained. The coordinator starts a fresh session.

Workflow approvals record your decisions, but do not grant native tool permission. Native CLI permissions and GitHub branch protection still apply. MUTHUR keeps secrets in the operating system's credential store.

### GitHub Copilot

Enable the experimental session messaging feature with `copilot config sessionManagementTools.enabled true`. This applies to all your Copilot sessions. MUTHUR requires safe permission settings and no PowerShell profile flags.

Copilot hooks may fail open after 24 hours if they hang; the check normally refuses after 20 seconds, and native permissions still apply. Avoid changing the coordinator's permission mode manually. Copilot has not been tested with a real model yet.

### OpenAI Codex

Choose **Trust all and continue** when asked about the coordinator's hooks, or review them first. MUTHUR will not start without trusted hooks and safe coordinator settings. Codex workers use native sandbox/permission decisions; the coordinator is refused project work, and only plain, shell-independent commands can be answered without asking you.

The coordinator initializes `workspace/.codex/rules/muthur.rules` with a native permission rule for the packaged client (all subcommands) by its absolute path. This does not authorize a user decision, bypass MUTHUR's coordination guard, change global Codex rules, or change worker permissions. The guard hooks and workflow approval checks still apply. To opt out or narrow the rules, edit the file (leave it empty to disable these rules) and restart MUTHUR; existing files are preserved. If you move the installation, review the absolute path in the rules file.

Codex has been tested offline, not with a real account. In the Windows sandbox, an IPC or network error may require an escalated command. If Esc pauses incoming coordinator messages, type something to resume them.

## Slack requests (optional)

Use a private channel. Slack receives waiting request content, including commands and answers, but not conversations, progress or logs. Slack stores the messages, and channel members and workspace administrators may see them.

1. Create a Slack app from a manifest at [api.slack.com/apps](https://api.slack.com/apps):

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

2. Create an app-level token (`xapp-`) with `connections:write` and install the app to obtain its bot token (`xoxb-`). Keep token rotation off.
3. Invite the app to a private channel. Note the workspace ID, channel ID and your member ID.
4. In MUTHUR, configure Slack under **Integrations** with both tokens and the three IDs, then enable it. Send a test question and confirm that your answer is recorded.

Use one MUTHUR installation per Slack app. Answers count once for the exact request; a merge requires a second confirmation. Slack only works while MUTHUR is open and connected, and does not support a mandatory proxy. If an answer is not recorded, answer again in the app or Slack. Integration status and `mu provider show slack` help diagnose connection problems.

To revoke access, disable Slack, remove the tokens and delete the Slack app.

## Telegram requests (optional)

1. Create a dedicated bot with Telegram's BotFather and open its private chat. Press **Start**.
2. Find your numeric user ID in Telegram Desktop under **Settings → Advanced → Export Telegram data**. Export account information as JSON and look for `personal_information.user_id` in `result.json`.
3. Under **Integrations** in MUTHUR, enable **Telegram**. Enter the bot token and your user ID. The token is saved in the operating system's credential store.
4. Answer using the buttons or reply directly to a request that offers a written answer. Telegram shows a second button to confirm a merge approval.

Use a separate bot for each MUTHUR installation. MUTHUR polls Telegram while the app is open. Telegram can queue updates during short outages. Requests still have to be open and match the version shown when the answer is processed. Telegram bot chats are stored by Telegram and use its standard cloud chat encryption.

## Building from source

- **Windows:** Install [Rust](https://rustup.rs), select `rustup default stable-x86_64-pc-windows-gnu`, install [w64devkit](https://github.com/skeeto/w64devkit/releases) under `%LOCALAPPDATA%\w64devkit\w64devkit\bin` (on PATH for Cargo), and install PowerShell 7. Run `pwsh -File scripts/package.ps1` (or `-NoBuild` for an existing build).
- **Linux:** Install Rust and `sudo apt install build-essential git python3`, then run `scripts/package.sh` (or `--no-build`).

Packages are written under `crates/target/package/`. See the [development rules](../AGENTS.md) for required tests. For platform changes, also type-check Linux from `crates/` on Windows (Git Bash), after `rustup target add x86_64-unknown-linux-gnu`:

```sh
CC_x86_64_unknown_linux_gnu=true AR_x86_64_unknown_linux_gnu=true CARGO_TARGET_DIR=target/linux-check cargo check --target x86_64-unknown-linux-gnu --workspace --all-targets
```

For manual tests, unpack a build into a scratch folder and put a test `projects.yaml` in its `workspace/`. Launch `mu-app` from that installation and use its `workspace/bin/mu status`. For tests without a window, place `mu-testbed` next to `mu-app` and run `mu-testbed serve`. The app and CLI find their workspace by executable location, so you can launch them from any working directory.
