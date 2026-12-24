Added

- `GET /health` now reports the build's git commit beside its version: `commit` (short SHA), `commit_full` and `dirty`. A script can prove which build is running with a plain loopback request and no page origin. The existing `status`, `version` and `uptime_secs` fields are unchanged. A build with no git repository of its own (a crates.io package) reports `unknown` and `dirty: false`. With `TRUSTY_CONSOLE_TOKEN_FILE` set, the route still needs the bearer token ([#13064](https://github.com/bobmatnyc/trusty-tools/issues/13064)).
