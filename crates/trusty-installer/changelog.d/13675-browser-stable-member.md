Added

- trusty-browser is a stable-set member. `tctl install trusty-browser` (or `trusty-browser-mcp`) installs it into the cargo bin dir tm's auto-setup checks, a bare `tctl install` and the picker's `all` include it, and `tctl status`, `tctl updates` and `tctl upgrade` report it with its version. It is an optional, non-daemon member: `tctl start|stop|restart` never touch the `com.trusty.browser` service that `trusty-browser install-service` owns, `tctl config` forwards no verb to it, and `doctor --self-check` probes it with `--version` (Refs #13675, #12503).
