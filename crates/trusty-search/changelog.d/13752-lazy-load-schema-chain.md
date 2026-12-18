Fixed

- An index that registers after the boot-time migration pass now runs the
  schema-migration chain, M006 included, before it serves; no daemon restart
  is needed. This covers an index loaded on first request after it was parked
  cold (age gate, residency cap, idle park), and an index whose boot restore
  outlasted its deadline and finished in the background. While the chain
  runs, requests for the index answer the existing retryable
  `503 index_loading`. Once the index serves, the chain holds nothing, so a
  config PATCH right after the load is accepted. A failed chain is reported
  as `migration_error` with status `degraded`, as at boot; a chain stopped by
  a delete registers nothing. `TRUSTY_DISABLE_MIGRATIONS=1` skips it, as at
  boot (Refs #13752).
