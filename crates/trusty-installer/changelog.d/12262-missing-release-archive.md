Fixed

- `tctl install` now fails, exit 2, when a member's release resolves but its
  archive for this host cannot be fetched and the `cargo install` fallback
  also fails. The error names the archive, for example
  `trusty-summarizer-0.2.0-aarch64-apple-darwin.tar.gz`. Before, an optional
  member such as trusty-summarizer was skipped as "no prebuilt for this
  platform" and the install exited 0. An optional member with no published
  release still skips with exit 0 (#12341), and its skip line now names the
  real cause instead of a fixed platform reason. `Outcome::Fallback` gains an
  `archive` field carrying the new `ArchiveUnavailable` fact (Refs #12262,
  #12278).
