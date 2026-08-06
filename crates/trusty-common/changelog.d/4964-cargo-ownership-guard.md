Fixed

- `cargo install` refuses to overwrite a binary in its destination that Cargo's
  own `.crates2.json` does not record, exiting 101 with "Add --force to
  overwrite". Every `perform_upgrade` / `perform_upgrade_captured` /
  `upgrade_and_restart` route now renames a cargo-UNTRACKED destination binary
  aside before the install and restores it if the install fails; a cargo-tracked
  destination is left alone, because Cargo replaces those itself. Placed at the
  single `cargo_install_cmd` seam so all nine reach points are covered by
  construction. `--force` was rejected: it reverses the restructuring #1262 /
  #1318 did across trusty-console, trusty-bm25-daemon, and trusty-embedderd, and
  it disables Cargo's already-installed skip.

  This is dormant in production until #4964 Phase 3 flips the install
  destination — today the downloader writes `~/.local/bin` and cargo writes
  `$CARGO_HOME/bin`, so the collision is not reachable. It lands now because
  Phase 3 must not ship the exit-101 as the default upgrade experience. Tested
  synthetically against a temp `CARGO_HOME` fixture. Known gap: the guard clears
  `<bin dir>/<crate name>` only, so an alias binary (`tctl`, `tm`,
  `trusty-embedderd`, `tagent`) still collides — a crate's binary list is not
  derivable here, and closing it belongs with Phase 3 (#4964)
- The ownership guard survives an interrupted install. An unresolved
  `DisplacedBinary` restores on `Drop`, so a panic, an early return, or a
  discarded handle can no longer leave the destination empty; and because
  `Drop` cannot run when the process is killed — Ctrl-C reaches the whole
  process group during an inherited `cargo install`, which sits in that window
  for minutes — `displace` also reclaims a stranded aside copy at the start of
  the next run. Without that, the strand was permanent: the destination was
  gone, so every later run declined to act. For the in-daemon callers that
  destination can be the daemon's own `ProgramArguments[0]`, where launchd's
  KeepAlive respawn would have failed indefinitely (#4964)
