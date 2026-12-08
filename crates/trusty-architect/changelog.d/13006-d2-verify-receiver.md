Added

- `architect_send` runs `~/.cargo/bin/ta handoff verify` once for a message that carries `proof`, with a 5 s bound, and records the verdict on the queue line as `"proof": "ok"` or `"proof": "fail:<reason>"`; any verifier error is `fail:verifier_unavailable` and the message is still queued, while the server logs the distinct cause (no message content) to its own stderr. A message without `proof` is queued unchanged ([#13006](https://github.com/bobmatnyc/trusty-tools/issues/13006))
