Fixed

- `cargo clippy -p trusty-mpm --all-targets -- -D warnings` no longer reports `needless_borrows_for_generic_args` on toolchain 1.99.0: the pm-guard's `curl` write-target reader passes its path closure by value, with identical behavior ([#13540](https://github.com/bobmatnyc/trusty-tools/pull/13540))
