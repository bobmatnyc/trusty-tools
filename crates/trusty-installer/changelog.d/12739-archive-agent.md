Added
- `tctl archive-agent` prints the daily `tm archive run` LaunchAgent plist; `--install` writes it to `~/Library/LaunchAgents` and loads it. The job runs once a day from `StartCalendarInterval`, does not run at load, and exits after one pass (#12739).
