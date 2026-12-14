Added

- In a tm-managed session (`task.run` with `managed_session_id`), every tool call is checked by `tm hook --pm-guard` with a Claude Code `PreToolUse` payload before it runs; tcode tool names map to Claude Code's (`bash`→`Bash`, `write_file`→`Write`, `edit`→`Edit`, `read_file`→`Read`, ...). A deny refuses the call with tm's reason. A `tm` that is absent, fails to start, exceeds 10 s, exits with an unexpected code or prints unparseable output also refuses the call (fail-closed). Unmanaged runs are unchanged. (#12707)
