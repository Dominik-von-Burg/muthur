A request is one exchange with the user: a question, an approval, a pull request to merge, a permission a worker needs, or something they
told you to do. It is pending, then answered, then resolved; or withdrawn while it was pending. It never changes and never reopens.

Ask       mu ask <project> <task> --question "..." --context "..." [--options '[...]' --recommend <key>] [--file <what it is about>]
          They decide from this alone, often hours later. Every document, report, pull request or web page they should look at goes into
          --file (repeat it for several; a page needs its --name right after it), not only into the text.
Approve   mu ask ... --approval --action "<type>: <exact target and version>" for an outward-facing action. The yes covers exactly that
          scope and content, once. It is no tool permission and no proof that it happened. A pull request: mu help merges.
Answer    Each answer reaches you by itself, with its question; mu action list --pending has them all. Any response ends the request, also
          the user's own words. Those approve nothing under an approval. Something is still open: a new question, mu ask ... --replaces <id>.
Act       Workers do not see the answers: pass one on ({send}), or carry it out yourself when no worker is left. An action whose outcome is
          unknown is never repeated.
Record    What the user answers in the chat: mu respond, only on their explicit word. It is marked as recorded by MUTHUR from the chat, not
          as their click, and they see that in the app.
Resolve   mu action done <rid> --note "<what became of it>" once the answer was passed on or carried out. Until then it is listed at every
          startup and check-in. Closing its task ends it too. A question nobody needs answered any more is taken back the same way.
          Their Adopt and Drop clicks are done when you hear of them: for your information. Feedback on a pull request means it is
          not ready; its task has left their list already.
Failed    An instruction or feedback could not be written, and nothing repeats it: mu action show <rid> says why. The user dismisses it with
          Clear. An answer to a question is always saved; when its note on the task is missing, the answer says so: add it there.
Permission  A worker's prompt or refused command is in the user's list by itself. Only their click there, or their yes in the worker's own
          terminal ({attach}), counts. Never relay one, reword the command or go around the check.
