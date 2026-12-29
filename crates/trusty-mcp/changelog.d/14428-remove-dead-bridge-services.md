Removed

- `trusty-mcp search` and `trusty-mcp analyze`. Neither could complete an MCP handshake, because the trusty-search and trusty-analyze daemons do not answer `initialize` on their sockets. Each now exits 2 with one stderr line that names the working command: `trusty-search serve` or `trusty-analyze mcp`. `trusty-mcp memory` and the library API are unchanged. The README install command now also covers crates.io and names the required `daemon-bridge-json-rpc` feature ([#14428](https://github.com/bobmatnyc/trusty-tools/issues/14428))
