Fixed

- A subagent dispatched with an unstamped task id (`Task: <id>`) is now bound to that id. Its handback passes with the same id, stamped or not; another id is a mismatch, and a missing `Task:` line is sent back once. A stamped dispatch still needs the exact stamped tag. The PM guard now passes a dispatch only when its task line binds: an id inside a longer path, or an unstamped id in a code block, gets the task-id warning (or the refusal in `refuse` mode). The warning names the stamped form ([#14486](https://github.com/bobmatnyc/trusty-tools/issues/14486))
