Added

- Offline replay harness for shadowing (`ask::replay::ReplayHarness`): replays one recorded ask through the ask engine in a sandbox inside the assistant home that holds only an allow list (instructions, a `config.toml` without `[mcp]` or secret keys, and the earlier turns), with no MCP server spawned, every tool refused, stale sandboxes reaped, and the recorded answer withheld until the proposed actions are stored; a case needing mail, calendar or memory state is reported context-unavailable and unscored (refs [#14169](https://github.com/bobmatnyc/trusty-tools/issues/14169))
