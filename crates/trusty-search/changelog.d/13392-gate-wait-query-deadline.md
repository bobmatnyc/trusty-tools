Fixed

- A query on a cold-parked index that queues behind a write already loading
  it now answers the retryable `503 index_loading` before the query deadline,
  not `408 query_timeout`. Inside a query, the wait for the per-index loading
  gate now counts against the same lazy-load wait as the restore. Writes and
  reloads still wait for the gate as before. Adds
  `get_or_load_index_with_gate_wait` and `GateWait` (Refs #13392).
