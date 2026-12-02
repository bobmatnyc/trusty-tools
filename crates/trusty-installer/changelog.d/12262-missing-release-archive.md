Fixed

- `tctl install` now fails, exit 2, when a member's release resolves but its
  archive for this host cannot be fetched and the `cargo install` fallback
  also fails. The error names the archive, for example
  `trusty-summarizer-0.2.0-aarch64-apple-darwin.tar.gz`. Before, an optional
  member such as trusty-summarizer was skipped as "no prebuilt for this
  platform" and the install exited 0 (Refs #12262, #12278).
- `tctl install` also fails, exit 2, when the GitHub release list cannot be
  fetched (HTTP 403 or 429 rate limit, a 5xx, a network fault, unparseable
  JSON) and the `cargo install` fallback fails. The error names the
  release-list failure, for example `403 Forbidden`. Before, this read as "no
  release published" and an optional member was skipped with exit 0 (Refs
  #12262).
- An optional member with no published release still skips with exit 0
  (#12341). Its skip line now names that cause and the cargo error, instead
  of a fixed platform reason.
