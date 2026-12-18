Added
- `tm dbatg show` warns once the ledger's `state.json` is past 8 KB: one `dbatg: SIZE: …; run prune` line on stderr, stdout unchanged. The `mpm.dbatg.show` daemon method and the `dbatg` MCP tool's `show` now return `{text, warnings}`, with `warnings` empty under the bar, as `batch` returns it ([#12622](https://github.com/bobmatnyc/trusty-tools/issues/12622))
