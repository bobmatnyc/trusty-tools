Fixed
- `tctl install` no longer says that `tm install` may build trusty-browser or sets up MCP server entries, and its browser MCP line says `not changed` instead of `not set up`, which was false on a host with an existing entry ([#14847](https://github.com/bobmatnyc/trusty-tools/issues/14847))
- `tctl install` reports a failed trusty-browser registration as a failure also when the browser build was skipped ([#14847](https://github.com/bobmatnyc/trusty-tools/issues/14847))
