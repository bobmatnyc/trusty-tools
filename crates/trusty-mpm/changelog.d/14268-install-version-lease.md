Fixed
- `cargo install <crate> --version X` now takes a build lease: `tm build-lease` no longer refuses it with exit 64, and the PreToolUse hook leases it. `cargo --version`, `cargo install --help` and `cargo install --list` still take none ([#14268](https://github.com/bobmatnyc/trusty-tools/issues/14268))
