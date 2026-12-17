Fixed
- `tm fleet init --no-launch` no longer runs `cargo install trusty-browser`. It lays out the fleet only and builds nothing. Its report line says the install was skipped under `--no-launch` and that `tm install --install-mcp-servers` installs it. A `tm fleet init` without `--no-launch` still installs the browser as before ([#13504](https://github.com/bobmatnyc/trusty-tools/issues/13504))
