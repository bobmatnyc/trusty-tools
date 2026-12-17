Changed

- `tctl install` no longer builds trusty-browser-mcp unless you ask for it. tm's `tm install` and `tm fleet init --no-launch` now skip the `cargo install trusty-browser` source build by default, and `tctl install` reports that skip as an optional info line naming `tm install --install-mcp-servers`, then finishes successfully. A real browser build failure still fails the step. Every browser retry line now names `tm install --install-mcp-servers`, the command that builds it (#13504).
