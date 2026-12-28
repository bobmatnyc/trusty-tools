Added

- `trusty-architect-mcp serve` records which Codex thread asked and that its reply was read, so an outside sender can wake that thread when the answer is ready. With `inbox/codex-push.on` present, a message from a `codex` sender whose call carries `_meta.threadId` adds `{id, thread}` to `inbox/codex-threads.jsonl`; `architect_get_reply` adds `{id, replies}` to `inbox/codex-acks.jsonl` each time it has delivered replies. A record that cannot be written is reported on stderr and never refuses the message or loses the reply. The server never writes into a Codex thread (#14516).
