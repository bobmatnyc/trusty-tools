Fixed

- The repo gate scripts that prefer an installed binary over `cargo run` (`check-version-parity.sh`, `check_sld.sh`, `check_capabilities.sh`) now run the installed binary only when its `--version` matches the crate's `Cargo.toml` version. A stale or unreadable installed binary falls back to `cargo run` of the source, so a stale `publish-guard` 0.1.0 no longer reports a false `[FAIL]` that 0.1.1 fixed (Refs #12219).
