Fixed
- `tm mcp test` and the TUI home's metrics probe now stamp `TRUSTY_EXIT_WITH_PARENT` on the stdio servers they spawn. A `trusty-memory serve --foreground` daemon that such a probe autostarts exits when the spawning process exits, including after a panic or a SIGKILL, instead of running on as an orphan (#12519).
- `scripts/sandbox_daemon.sh --stop --dir <dir>` tears down a sandbox whose launcher died uncleanly, including the trusty-memory daemon holding `<dir>/data` (#12519).
