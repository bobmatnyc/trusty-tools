Fixed
- A `tm prompt` run is now recorded like any session: its hooks register it with the daemon, so `tm sessions info <id>` and `tm sessions events <id>` find it, and its `SessionEnd` marks the record Stopped, so it never reads as live. When the daemon cannot be reached, `tm prompt` still runs and warns on stderr that the run will not be recorded (#9879).
