Fixed

- `tctl start` runs `launchctl enable` on a launchd member's label before it bootstraps the existing plist or runs `service install`, so a job launchd had disabled starts again instead of failing with error 5; a failed enable or bootstrap is reported with launchctl's stderr (#12849)
- `tctl up` starts trusty-console on macOS through that same launchd path; it used to spawn `trusty-console start`, a verb the console has on Linux only (#12849)
