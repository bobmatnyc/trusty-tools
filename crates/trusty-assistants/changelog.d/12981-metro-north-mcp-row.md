Added

- `ta ask` may spawn an instance's `metro-north` read-only MCP server and offer exactly its two tools, `metro_north_departures` and `metro_north_alerts`; any other tool of that server is still dropped. The server is instance-scoped: a `metro-north` entry in the global servers file reaches no instance whose own `[mcp]` table omits it (refs [#12981](https://github.com/bobmatnyc/trusty-tools/issues/12981)).
