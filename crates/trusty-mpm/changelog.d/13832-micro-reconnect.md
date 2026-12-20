Fixed

- A request for any runtime other than `tcode-micro`, or with no runtime set, no longer gets a live `tcode-micro` session back ([#13832](https://github.com/bobmatnyc/trusty-tools/issues/13832)). A micro session runs one task, so the new task was dropped while the call reported success. The micro session is now skipped: the request reconnects to a live session on another runtime or starts a new one. This covers the MCP tool `session_new` and `sm.sessions.launch` called without a runtime.
