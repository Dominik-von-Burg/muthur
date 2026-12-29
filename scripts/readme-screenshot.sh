#!/usr/bin/env bash
# Run the packaged Linux app with the existing test CLIs, under Xvfb.
# Usage: xvfb-run -a bash scripts/readme-screenshot.sh ARCHIVE MOCK OUTPUT.png [SELECTED.png]
set -euo pipefail
archive=$(realpath "$1")
mock=$(realpath "$2")
output=$(realpath -m "$3")
selected_output=
if [[ $# -ge 4 ]]; then selected_output=$(realpath -m "$4"); fi
scratch=$(mktemp -d)
app_pid=
cleanup() {
    if [[ -n "$app_pid" ]]; then
        kill "$app_pid" 2>/dev/null || true
        wait "$app_pid" 2>/dev/null || true
    fi
    rm -rf "$scratch"
}
trap cleanup EXIT
trap 'exit 1' INT TERM
mkdir -p "$scratch/install" "$scratch/bin" "$scratch/user" "$scratch/mock" "$scratch/atlas"
tar -xzf "$archive" -C "$scratch/install"
for tool in claude copilot codex gh bd; do
    install -m 755 "$mock" "$scratch/bin/$tool"
done

# This is entirely synthetic: no real agent, GitHub, Beads, credentials or live workspace.
unset GH_TOKEN GITHUB_TOKEN ANTHROPIC_API_KEY OPENAI_API_KEY MU_STATE_DIR
unset CLAUDE_CODE_SESSION_ID COPILOT_AGENT_SESSION_ID CODEX_HOME COPILOT_HOME
export HOME="$scratch/user" USERPROFILE="$scratch/user" XDG_CONFIG_HOME="$scratch/user/.config"
export XDG_DATA_HOME="$scratch/user/.local/share" XDG_CACHE_HOME="$scratch/user/.cache"
export XDG_RUNTIME_DIR="$scratch/user/runtime"
mkdir -m 700 "$XDG_RUNTIME_DIR"
export CLAUDE_CONFIG_DIR="$scratch/user/.claude"
export MU_HOME="$scratch/install/workspace" MU_MOCK_DIR="$scratch/mock" MU_MOCK_GH="$scratch/mock"
export MU_CLAUDE="$scratch/bin/claude" MU_COPILOT="$scratch/bin/copilot" MU_CODEX="$scratch/bin/codex"
export MU_GH="$scratch/bin/gh" MU_BD="$scratch/bin/bd" PATH="$scratch/bin:$PATH"
export MU_MOCK_USER=demo BEADS_ACTOR=demo MU_MOCK_HOLD=1 MU_MOCK_PID=$$
export MU_TIMEOUT_SECS=5 MU_CLOSE_GONE_SECS=2 TZ=UTC
export MU_THEME=dark MU_APP_SIZE=1440x900 MU_APP_SCREENSHOT="$scratch/window.png@18"
unset MU_APP_SELECT MU_APP_CLICKS MU_APP_ZOOM
if [[ -n "$selected_output" ]]; then
    # Keep the published README image unselected. On the same settled demo, click
    # the first Running row, move the pointer away, and capture its real highlight.
    export MU_APP_SCREENSHOT="$MU_APP_SCREENSHOT,$scratch/selected.png@23"
    export MU_APP_CLICKS='1280,128@20;move:1050,550@21'
fi
export LIBGL_ALWAYS_SOFTWARE=1
mu="$MU_HOME/skills/mu/mu"
cat > "$MU_HOME/projects.yaml" <<YAML
timezone: UTC
mu_repo: demo/muthur
projects:
  - id: atlas
    name: Atlas
    workspace: $scratch/atlas
    pr: none
    worktree: false
    max_parallel: 3
    queue_parallel: 1
YAML
python3 - "$HOME/.claude.json" "$MU_HOME" "$scratch/atlas" <<'PY'
import json, sys
with open(sys.argv[1], "w") as f:
    json.dump({"projects": {p: {"hasTrustDialogAccepted": True} for p in sys.argv[2:]}}, f)
PY
cat > "$MU_MOCK_DIR/gh.json" <<'JSON'
{"user":"demo","repos":{"demo/muthur":{"merge_methods":["merge"],"prs":[],"issues":[],"has_issues":false}}}
JSON
cat > "$MU_MOCK_DIR/demo-terminal.txt" <<'DEMO'
❯ Get the dashboard ready for the next release.

● I'll coordinate the work across Atlas.
  The accessibility review and search improvements can
  run in parallel. I'll keep the remaining work queued
  and bring you decisions as they come up.

  ✓ Accessibility review complete — ready to verify
  ↳ Search filters — worker is running
  ? Dashboard layout — waiting for your decision

DEMO
"$MU_BD" -C "$scratch/atlas" init --prefix atlas
# Unadopted task, visible in the backlog.
"$MU_BD" -C "$scratch/atlas" create "Document keyboard shortcuts" -t task --silent

# Start the real app. Its built-in capture writes only its rendered frame and closes.
"$scratch/install/mu-app" > "$scratch/app.log" 2>&1 &
app_pid=$!
SECONDS=0
until "$mu" status > /dev/null 2>&1; do
    if ! kill -0 "$app_pid" 2>/dev/null || (( SECONDS >= 8 )); then
        cat "$scratch/app.log" >&2
        echo "MUTHUR did not become ready" >&2
        exit 1
    fi
    sleep 0.2
done
task() {
    "$mu" task add atlas --title "$1" --description "$2" --hold |
        python3 -c 'import json,sys; print(json.load(sys.stdin)["id"])'
}
running=$(task "Improve search filters" "Add saved filters and clearer empty states.")
question=$(task "Refine dashboard layout" "Review the summary layout for the next release.")
complete=$(task "Review accessibility" "Check keyboard navigation and contrast.")
task "Refresh onboarding guide" "Update the examples and screenshots." > /dev/null
task "Polish empty states" "Write helpful messages for new users." > /dev/null
"$mu" agent start atlas "$running" > /dev/null
"$mu" ask atlas "$question" --question "Which dashboard layout should we ship?" \
    --context "The compact layout leaves more room for active workers; the spacious layout prioritizes readability." > /dev/null
"$MU_BD" -C "$scratch/atlas" close "$complete" --reason "Keyboard navigation and contrast verified." > /dev/null
"$mu" status --fresh > "$scratch/status.json"
"$mu" inbox --json > "$scratch/inbox.json"
grep -Fq "Which dashboard layout should we ship?" "$scratch/inbox.json"
# Refuse to publish a capture of the startup/empty screen if the demo did not fit in the capture window.
if (( SECONDS >= 15 )); then
    echo "Demo setup took too long for a settled screenshot" >&2
    exit 1
fi
if ! wait "$app_pid"; then
    cat "$scratch/app.log" >&2
    exit 1
fi
app_pid=
style_capture() {
    local input=$1 target=$2 width height
    test -s "$input"
    read -r width height < <(identify -format '%w %h\n' "$input")
    if (( width < 1080 || height < 560 )); then
        echo "Unexpected screenshot dimensions: $width x $height" >&2
        exit 1
    fi
    # Preserve the actual app pixels. Only the surrounding canvas and shadow are designed.
    convert "$input" \( +clone -background black -shadow 55x18+0+12 \) \
        +swap -background none -layers merge +repage "$scratch/window-shadow.png"
    mkdir -p "$(dirname "$target")"
    convert -size "$((width + 144))x$((height + 144))" gradient:'#344f65-#183e3d' \
        "$scratch/window-shadow.png" -gravity center -composite -strip "PNG24:$target"
    identify "$target"
}
style_capture "$scratch/window.png" "$output"
if [[ -n "$selected_output" ]]; then
    style_capture "$scratch/selected.png" "$selected_output"
fi
