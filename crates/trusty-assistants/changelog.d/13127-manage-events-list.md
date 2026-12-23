Added

- An assistant's ask can list calendar events with their titles through the
  gworkspace `manage_events` tool
  ([#13127](https://github.com/bobmatnyc/trusty-tools/issues/13127)). Only
  `action: "list"` runs: every other action, and a missing or non-string
  action, is refused with no gworkspace call, whichever account is named. On
  an assistant with several gworkspace accounts the call must name its
  `account`; one that omits it is refused instead of running as the primary.
