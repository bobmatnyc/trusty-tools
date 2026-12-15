Fixed

- The `daemon_addr` unit tests each get an exclusively created temp directory. The old directory name was the process id plus a wall-clock timestamp, which ticks in microseconds on macOS, so two parallel tests could share one `http_addr` file and `check_already_running_returns_none_when_address_dead` failed intermittently. Test-only change; no shipped behaviour changes (Refs [#13342](https://github.com/bobmatnyc/trusty-tools/issues/13342))
