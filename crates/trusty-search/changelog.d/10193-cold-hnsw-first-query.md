Fixed

- The first query on an idle, large mmap-view index no longer runs past the
  30 s query timeout. The HNSW traversal now runs on the blocking pool under a
  vector-lane deadline, `TRUSTY_VECTOR_LANE_DEADLINE_MS` (default 1500 ms).
  Past it the query answers from the lexical lanes, flagged
  `meta.vector_unavailable: true` with `meta.embedder_error` naming the vector
  lane and `meta.timings.vector_deadline_missed: true`. A query on a view
  index idle for 5 minutes or more also reads the snapshot file sequentially
  beside the query embed, so the traversal does not page-fault node by node
  (Refs #10193).
