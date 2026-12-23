Fixed

- The first query on a cold-parked index whose restore outlasts the query
  deadline now answers the retryable `503 index_loading` with
  `retry_after_secs`, not `408 query_timeout`. The lazy-load wait inside a
  query now ends one second before the query deadline. The restore keeps
  running detached and registers the index, so a later query is served. The
  wait used to follow only `TRUSTY_INDEX_COLD_RELOAD_TIMEOUT_SECS`, so a
  restore bound above the deadline (the host's
  `TRUSTY_WARMBOOT_INDEX_TIMEOUT_SECS=60`) let the deadline fire first at
  stage=resolve. The corpus open now logs `corpus: opened <path> in <ms> ms`
  beside the existing `corpus: opening` line (Refs #13387).
