Added

- In a tm-managed session, every tool call is checked by `tm hook --pm-guard` with a Claude Code `PreToolUse` payload before it runs; tcode tool names map to Claude Code's (`bash`→`Bash`, `write_file`→`Write`, `edit`→`Edit`, `read_file`→`Read`, ...). A deny refuses the call with tm's reason. A `tm` that is absent, fails to start, exceeds 10 s, exits with an unexpected code or prints unparseable output also refuses the call (fail-closed). Unmanaged runs are unchanged. (#12707)
- A session minted, adopted or restored under a managed id stays guarded on every later `task.run`, including one that names it by `session_id`. (#12707)
- tm's `bash` rewrite (`updatedInput` changing only `command`, as the build-lease rule emits) runs the rewritten command, as Claude Code does; a deny beside it still denies. Any other `updatedInput` refuses the call. (#12707)
- A tm `ask` is refused when no client watches the session, and is put to the watching client otherwise. (#12707)
- `tcode run-task --legacy-in-process` refuses to start when `TM_MANAGED_SESSION_ID` is set, since that path has no pm-guard check. (#12707)
- Known gap: `delegate_to_agent` is sent to tm under its own name, so tm's `Agent` rules do not fire for it. (#12707)
- Known gap: a diff-format `edit` sends `file_path` only, so tm's content rules cannot see the change. (#12707)
