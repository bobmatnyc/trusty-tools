Fixed
- `tm doctor` shows an installed trusty-browser without an MCP entry as information, with the command that connects it, and no longer as a warning. A `.claude.json` whose `mcpServers` is not an object is reported for trusty-browser as unknown, not as unregistered, and the row says that the file must be repaired ([#14991](https://github.com/bobmatnyc/trusty-tools/issues/14991))
