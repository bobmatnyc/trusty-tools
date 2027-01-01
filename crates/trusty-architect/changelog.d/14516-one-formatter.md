Changed

- One IL formatter writes every message for a Codex thread, from `trusty-architect-mcp reply` and from the new `forward` alike (Refs #14516). A reply for a Codex thread that is no IL body of its task is now refused before anything is stored, exit 1, and the error names the refusal's code, field and line; it no longer goes out as a reference. No title line or footer is ever added. The sensitive and oversize references stay.
- The task a body is bound to comes from the envelope only: `--done` or `--task`, else the `task` line of the message that asked when that message is an IL body. The reply's own `task` line never chooses it; with neither, a reply for a Codex thread is refused before it is stored. A `--done` or `--task` other than the task the message names is refused.
- A thread record that cannot be read no longer lets a reply skip the check: the reply is refused before it is stored unless it is an IL body of its task, and the error says why the record could not be read.
- A body of type `receipt` is stored and never queued or claimed.
- `architect_get_reply` with `ack` writes one row per event: a second ack of the same event writes nothing and answers `already acknowledged <event id>`.
