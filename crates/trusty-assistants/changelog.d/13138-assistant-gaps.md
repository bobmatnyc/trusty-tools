Changed

- The date and time line an ask gives the model uses the user profile's
  `timezone` (`~/.trusty-agents/user.toml`, e.g. `America/New_York`) instead of
  the daemon host's zone
  ([#13138](https://github.com/bobmatnyc/trusty-tools/issues/13138)). With no
  zone set the line stays host-local; a zone that is not an IANA name is logged
  as a warning and the line falls back to host-local time.
- The `ask: tool call` log line of a gworkspace call ends with
  `account=<name>`, the bound account profile the call ran as after scoping
  ([#13138](https://github.com/bobmatnyc/trusty-tools/issues/13138)). Only the
  profile name is logged; other tool calls are unchanged.
