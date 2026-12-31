Changed
- `tm install` and `tm fleet init` no longer register the trusty-browser MCP server by themselves. Without `tm install --install-mcp-servers` they print one line that says the browser tools are not connected and names that command. An existing entry stays as it is ([#14847](https://github.com/bobmatnyc/trusty-tools/issues/14847))
- The trusty-browser step reports a `.claude.json` that is not valid JSON as `registration FAILED` and leaves the file in place; before, it moved the file aside and wrote a new one ([#14847](https://github.com/bobmatnyc/trusty-tools/issues/14847))
