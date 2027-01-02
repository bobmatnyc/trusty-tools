Fixed

- An index that registers after the boot-time migration pass now runs the
  schema-migration chain, M006 included, before it serves; no daemon restart
  is needed. This covers an index loaded on first request after it was parked
  cold (age gate, residency cap, idle park), and an index whose boot restore
  outlasted its deadline and finished in the background. While the chain
  runs, queries for the index answer the existing retryable
  `503 index_loading`, status answers `503 index_not_resident`, and a config
  PATCH answers `404`. File writes and removals, not only queries, can get
  the retryable `503 index_loading` while an index loads. Once the index
  serves, the chain holds nothing, so it does not refuse a config PATCH right
  after the load; a running reindex or watcher rescan still answers `409`, and
  a retry after it ends is accepted. A failed chain is reported as `migration_error` with status
  `degraded`, as at boot. An index deleted
  while it loads stays deleted: it is not registered, not parked cold, and
  its files are not written back. A request that was waiting for the load when
  the index was deleted no longer brings it back; it answers `404`.
  `TRUSTY_DISABLE_MIGRATIONS=1` skips the chain, as at boot (Refs #13752).
