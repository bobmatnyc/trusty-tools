Fixed

- `tctl upgrade` no longer runs `cargo install` after a successful prebuilt
  download. On `Outcome::Installed` for a daemon member it called
  `upgrade_and_restart`, whose first action is `cargo install <crate> --locked` —
  a full from-source rebuild into a different directory than the one the
  prebuilt had just written, spawned unconditionally and without the
  cargo-presence check the fallback branch has. On a machine with no Rust
  toolchain the upgrade therefore errored out *after* the new binary had already
  landed. The in-code comment calling that step "a no-op if the binary is
  already current" was wrong: cargo skips only when its own `.crates2.json`
  records that version, and the prebuilt path writes no cargo metadata (#4964)
- `tctl upgrade` now actually restarts a daemon. Its restart step was
  `upgrade_and_restart`, which restarts by calling `std::process::exit(1)` gated
  on launchd supervising the *current* process — and `tctl` is a terminal
  process launchd has never heard of, so the check always failed and the command
  reported success while the daemon kept serving the old binary. The
  prebuilt-success daemon path now health-gates the concrete placed path and
  drives launchd through the same port-guard → `bootout` → `bootstrap` sequence
  `tctl restart` already ships (`lifecycle::restart_member`). `launchctl
  kickstart -k` is not used — it SIGKILLs and drops in-flight requests. The
  cargo-fallback daemon branch is unchanged: there cargo *is* the installer
  (#4964)
- The upgrade's restart step treats "nothing loaded to bounce" as a normal
  outcome, not a failure: `launchctl bootout` fails when the label is not
  loaded, which would have turned a successful binary upgrade into a reported
  failure for a daemon the operator had deliberately stopped. On non-macOS,
  where there is no launchd at all, it returns the manual-restart note rather
  than the platform error `tctl restart` raises (#4964)
