---
name: maintenance
description: Use for the weekly maintenance pass (scheduled Fridays, or when the user asks). Turns the week's answers, rejections and send-backs into rule proposals, each a task for a worker. Never merges.
---

# Weekly maintenance

Input is what the user answered, rejected or sent back since the last pass. Output is rule proposals, never merged changes. Run `mu` from the MUTHUR workspace.

## 1. Review

1. Run `mu action history --since <date>`, with the date on the first line of `state/maintenance-summary.md` (no summary: a week ago). It lists every answer, approval, rejection, PR feedback, send-back (`rework`, also of finished tasks), adopt and drop with the user's words.
2. Find the rules and corrections that hold beyond their own case. Read the question or task behind one (`mu help workers <project>`) only as far as needed. A plain approval, or an answer that only settles its case, holds none. Never invent a rule the answer does not support.
3. Entries that carry the same rule, even across projects, become one proposal.
4. Decide where each proposal belongs:
   - **MUTHUR**: coordination rules. They belong in mu.exe's own help and output, next to the step they are about; in `AGENTS.md` only when MUTHUR needs them on every turn (it stays under 30 lines).
   - **project**: the project's own `AGENTS.md` or kb.

## 2. Propose

Before drafting, search the tasks (`mu help workers <project>`; Beads: `bd -C <workspace> search "<words>"`) and, with the code host's search, the PRs of all states for the rule or its request ID. Skip what already exists: a rule stated in chat already has its task.

- **MUTHUR rules**: they live in the MUTHUR repo (`crates/protocol/src/help.rs` and `crates/protocol/src/help/`, `runtime/`), not in this workspace (an install that the next release overwrites). You never change them yourself: create one task with the proposed text, on hold, in the project that holds MUTHUR's source (`mu task add <project> --hold --title "<outcome>" --description "<proposed text and the request IDs behind it>"`). Its worker opens the PR on MUTHUR's repo; the change takes effect after the user installs the release. No such project in `projects.yaml`: say so in the summary.
- **Project rules** (every project, including those with PR remotes): create a task in that project the same way, on hold so that it does not start by itself. A worker executes it once the user wants it. The coordinator never edits project repos.
- Keep each change small and phrased as a rule. Quote request IDs in the PR or task body.
- Respect each project's own AGENTS.md. Never relax an approval rule.

## 3. Summarize

Write `state/maintenance-summary.md` (overwrite): the date (YYYY-MM-DD, on the first line), the number of answers read, and each proposal with its task or PR and the request IDs; also any rule that has no place yet. The next check-in reads it, and the next pass starts from its date.

## Rules

- Never merge. MUTHUR PRs follow `mu help merges`. Project tasks go through a worker.
- If no answer holds a rule, write a one-line summary (date first) and stop.
