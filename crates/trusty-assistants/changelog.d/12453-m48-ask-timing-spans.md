Added

- Each ask now logs `ask timing: instance=<id> phase=<name> ms=<n>` lines in the ask daemon log, measured from the `ask: instance=` line: `memory_recall_start`, `memory_recall_done` (with `took_ms`), and per model request `request_sent`, `first_byte` and `first_token`. A non-streaming request marks `first_token` with `same_as=first_byte`. The existing start, MCP and end lines are unchanged, and timing never changes an ask's result (#12453 M48).
