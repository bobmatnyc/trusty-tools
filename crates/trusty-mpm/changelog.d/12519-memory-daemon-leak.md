Fixed
- `tm mcp test` now stamps `TRUSTY_EXIT_WITH_PARENT` on the stdio servers it probes. A `trusty-memory serve --foreground` daemon that the probe autostarts exits when the spawning process exits, including after a panic or a SIGKILL, instead of running on as an orphan (#12519).
- `scripts/sandbox_daemon.sh --stop --dir <dir>` tears down a sandbox whose launcher died uncleanly, including the trusty-memory daemon holding `<dir>/data` (#12519).
