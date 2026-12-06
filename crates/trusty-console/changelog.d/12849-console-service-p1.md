Fixed

- `serve` no longer crash-loops under launchd when its port is held: with a live trusty-console on the port it logs one line naming the port and holder and exits 0; with any other holder it logs one WARN and re-checks in-process every 1 s doubling to 60 s, then starts once the port frees (#12849)
- The plist `trusty-console service install` writes now uses `KeepAlive` `SuccessfulExit=false`, so launchd relaunches a crash but not a clean exit (#12849)
- A failing `console_metrics` poll now backs off from the poll interval doubling to 120 s and resets on success; the poller, `McpServiceHandle` and service-state lines log one WARN when a service starts failing, one INFO when it recovers, and repeats at DEBUG; a service flapping between up and down warns at most once per 10 minutes (#12849)
