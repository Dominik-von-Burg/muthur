"""Write the licences of everything built into mu and mu-app to one text file (package.sh puts it into the archive).

    python3 scripts/notices.py <file> [<target triple>]

The same text as notices.ps1 writes on Windows: the crates come from cargo, their licence files from cargo's download folder. A
crate that ships no licence file is listed with its licence and address.
"""
import json
import re
import subprocess
import sys
from pathlib import Path

CLI = Path(__file__).resolve().parent.parent / "crates"
TARGET = sys.argv[2] if len(sys.argv) > 2 else "x86_64-unknown-linux-gnu"
LICENCE = re.compile(r"^(licen[cs]e|copying|notice|unlicense|ofl|ufl)", re.I)


def cargo(*args):
    return subprocess.run(["cargo", *args], cwd=CLI, check=True, stdout=subprocess.PIPE, encoding="utf-8").stdout


tree = cargo("tree", "--locked", "-e", "normal", "--target", TARGET, "--prefix", "none", "-f", "{p}", "-p", "mu", "-p", "mu-app")
used = {" ".join(line.split(" ")[:2]) for line in tree.splitlines() if line}
packages = json.loads(cargo("metadata", "--locked", "--format-version", "1", "--filter-platform", TARGET))["packages"]

texts, without, count = {}, [], 0
for p in sorted(packages, key=lambda p: (p["name"], p["version"])):
    if not p["source"] or f"{p['name']} v{p['version']}" not in used:
        continue
    count += 1
    crate = f"{p['name']} {p['version']} ({p['license']})"
    folder = Path(p["manifest_path"]).parent
    files = sorted(f for depth in ("*", "*/*", "*/*/*") for f in folder.glob(depth) if f.is_file() and LICENCE.match(f.name))
    if not files:
        without.append(f"{crate} {p['repository'] or ''}")
    for f in files:
        crates = texts.setdefault(f.read_text(encoding="utf-8", errors="replace").strip(), [])
        if crate not in crates:
            crates.append(crate)

line = "=" * 80
out = ["MUTHUR contains the following software of others. Each is under its own licence.",
       "It is built with Rust, whose standard library is under MIT or Apache-2.0 (https://www.rust-lang.org)."]
for text, crates in texts.items():
    out += ["", line, *crates, line, "", text]
if without:
    out += ["", line, "Without a licence file of their own:", *without]
Path(sys.argv[1]).write_text("\n".join(out) + "\n", encoding="utf-8", newline="\n")
print(f"Licence notices: {count} crates, {len(texts)} texts, {len(without)} without a file")
