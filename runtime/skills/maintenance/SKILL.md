---
name: maintenance
description: Use for the weekly maintenance pass (scheduled Fridays, or when the user asks). Turns logged learnings and the week's answers into rule proposals, each a task for a worker. Never merges.
---

# Weekly maintenance

Input is `state/learnings.jsonl`, written only with `mu learn add` (`mu learn --help`), and what the user answered since the last pass. Output is rule proposals, never merged changes. `mu` means `skills/mu/mu.exe` in the MUTHUR workspace; it finds its home from its exe location.

## 1. Review

1. Read the answers since the last pass: `mu action history --since <date>`, with the date on the first line of `state/maintenance-summary.md` (no summary: a week ago). Answers are not logged by themselves. Where one holds a rule or a correction beyond its own case and `mu learn list` does not have it yet, log it: `mu learn add --project <project> --source <ref> --kind decision|pr-review|correction --said "<response>" --rule "<one-sentence candidate rule>"` (`mu` as the project for a coordination rule). Read the question or task behind it (`mu help workers <project>`) only as far as needed. A plain approval, or an answer that only settles its case, needs no entry. Never invent a rule the answer does not support.
2. Run `mu learn list --status open`.
3. Group entries that carry the same rule in substance, even across projects and weeks.
4. A group becomes a proposal when it has entries from at least two distinct sources (two entries from the same source count once), or one entry where the user said "make this a rule" or "always/never". The rest stays `open`.
5. Decide where each proposal belongs, starting from `scope_guess` and correcting it if needed:
   - **MUTHUR**: coordination rules. They belong in mu.exe's own help and output, next to the step they are about; in `AGENTS.md` only when MUTHUR needs them on every turn (it stays under 30 lines).
   - **project**: the project's own `AGENTS.md` or kb.
6. Before drafting, search for existing work carrying each learning ID, and skip any that already has some:
   - PRs: with the code host's search, all states (GitHub: `gh pr list -R <repo> --search "<learning id>" --state all`).
   - Tasks: with the search commands of `mu help workers <project>` (Beads: `bd -C <workspace> search "<learning id>"`, or list and grep).
7. Right before using an entry, re-read it and check it is still `open`.

## 2. Draft

- **MUTHUR rules**: they live in the MUTHUR repo (`crates/protocol/src/help.rs` and `crates/protocol/src/help/`, `runtime/`), not in this workspace (an install that the next release overwrites). You never change them yourself: create one task with the proposed text in the project that holds MUTHUR's source (`mu task add <project> --title ... --description "<proposed text and the learning IDs behind it>"`). Its worker opens the PR on MUTHUR's repo; the change takes effect after the user installs the release. No such project in `projects.yaml`: say so in the summary and leave the entries `open`.
- **Project rules** (every project, including those with PR remotes): create a task in that project with the proposed text, on hold so that it does not start by itself (`mu task add <project> --hold --title "<outcome>" --description "<proposed text and the learning IDs behind it>"`). A worker executes it once the user wants it. The coordinator never edits project repos.
- Keep each change small and phrased as a rule. Quote learning IDs in the PR or task body, not their content.
- Respect each project's own AGENTS.md. Never relax an approval rule.

## 3. Record

- For each entry used: `mu learn set <id> --status proposed --ref <task id>`. For a MUTHUR rule, set `--ref <repo>#<n>` once its worker reports the PR: `mu help merges` finds the entries by it.
- Dismiss an entry only when it is clearly one-off and stale, and be conservative: `mu learn set <id> --status dismissed` and add the reason to the summary.
- Everything else stays `open`.

## 4. Summarize

Write `state/maintenance-summary.md` (overwrite): the date (YYYY-MM-DD, on the first line), the number of answers read and entries reviewed, each proposal with its PR or task and the learning IDs, anything dismissed with the reason and what stays open. The next check-in reads it, and the next pass starts from its date.

## Rules

- Never merge. MUTHUR PRs follow `mu help merges`, which also sets the entries to `applied` once they merge. Project tasks go through a worker, and their entries are set to `applied` when the task closes with the change made.
- If no answer holds a rule and nothing is open, write a one-line summary (date first) and stop.
