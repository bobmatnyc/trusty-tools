Added

- Micro mode shows the model one line after each turn: turn number, turns used, context and window, tokens, estimated cost, time and deadline. A figure that is not known is shown as unknown. `session.status` and `tcode run-task` report the final context and time. (#13775)
- The final `usage:` line of a micro run and `tcode transcript` show tokens as `unknown` when a call reported none, and the cost as `unknown` when a call has neither a reported cost nor a listed price. Both are `unknown` when the deadline cut a model call off. `tcode run-task --json` then has `null` there, and `session.get_transcript` has `cost_usd: null` and `tokens_unknown: true`. Runs with known figures, and the other modes, are unchanged. (#13775)
- A micro agent can drop old turns from its context by writing their numbers to `$TMPDIR/drop`. The stored conversation keeps them. (#13775)
- Micro mode compacts old turns at 75 percent of the model's context window. When a provider reports that the context is too long, it compacts everything but the system and user text and retries once; a second overflow fails the run. (#13775)
- A micro run whose last reply did not stop normally, for example because of a guardrail, now ends as failed and names the stop reason. (#13775)
