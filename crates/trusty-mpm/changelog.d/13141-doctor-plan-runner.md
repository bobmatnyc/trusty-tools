Added

- `tm doctor` has a `plan_runner` row for the LaunchAgent that runs `ta plan run`. It warns when the job is not installed, not loaded, or loaded but not running (with launchd's last exit code or signal), and names the `ta plan install-agent --load` command that repairs it. It also warns when the label is disabled, even while the job runs, and names `launchctl enable` first. It reports Unknown when launchd's answer cannot be read, and stays OK on Linux and for a user with no assistants. Read-only (Refs [#13141](https://github.com/bobmatnyc/trusty-tools/issues/13141)).
