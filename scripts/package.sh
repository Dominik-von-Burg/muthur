#!/usr/bin/env bash
# Build MUTHUR on Linux and package it as crates/target/package/muthur-<commit>-linux-x86_64.tar.gz (the counterpart of package.ps1).
#
# The archive holds only what MUTHUR needs to run: mu-app, workspace/AGENTS.md, workspace/skills/ (with mu next to its SKILL.md),
# muthur.desktop.in and muthur.png for a menu entry, VERSION.txt and THIRD-PARTY-NOTICES.txt. No projects.yaml and no state/, so it
# can be unpacked over an install. This script writes only under crates/target.
#
#   scripts/package.sh              build, then package
#   scripts/package.sh --no-build   package what is already in crates/target/release
set -euo pipefail

build=1
case "${1:-}" in
    "") ;;
    --no-build) build=0 ;;
    *) echo "usage: scripts/package.sh [--no-build]" >&2; exit 2 ;;
esac

repo=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
release=$repo/crates/target/release
if [ "$build" = 1 ]; then
    (cd "$repo/crates" && cargo build --release --bin mu --bin mu-app)
fi
for exe in mu mu-app; do
    [ -f "$release/$exe" ] || { echo "$release/$exe is missing: build first (drop --no-build)." >&2; exit 1; }
done

head=$(git -C "$repo" rev-parse --short HEAD 2>/dev/null || echo unknown)
[ -z "$(git -C "$repo" status --porcelain 2>/dev/null)" ] || head=$head-dirty
name=muthur-$head-linux-$(uname -m)
out=$repo/crates/target/package
stage=$out/$name
rm -rf "$stage"
mkdir -p "$stage/workspace"
install -m 755 "$release/mu-app" "$stage/mu-app"
install -m 644 "$repo/runtime/AGENTS.md" "$stage/workspace/AGENTS.md"
cp -R "$repo/runtime/skills" "$stage/workspace/skills"
install -m 755 "$release/mu" "$stage/workspace/skills/mu/mu"
# what the coordinator reads calls the program as it is called on Windows
find "$stage/workspace" -name '*.md' -exec sed -i 's/mu\.exe/mu/g' {} +
install -m 644 "$repo/assets/icon.png" "$stage/muthur.png"
install -m 644 "$repo/scripts/muthur.desktop.in" "$stage/muthur.desktop.in"
echo "MUTHUR $head built $(date +%Y-%m-%dT%H:%M:%S)" > "$stage/VERSION.txt"
python3 "$repo/scripts/notices.py" "$stage/THIRD-PARTY-NOTICES.txt" >&2

# without the folder of its own: it is unpacked into the MUTHUR folder, as the zip on Windows
tar -C "$stage" --owner=0 --group=0 --numeric-owner -czf "$stage.tar.gz" .
echo "Packaged MUTHUR $head" >&2
echo "$stage.tar.gz"
