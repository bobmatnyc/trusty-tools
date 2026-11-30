Fixed
- The worktree-ledger ingest-failure sidecar is now replaced atomically (temp file plus rename), so a concurrent reader such as `tm doctor` never parses an empty or partial file ([#12212](https://github.com/bobmatnyc/trusty-tools/issues/12212))
