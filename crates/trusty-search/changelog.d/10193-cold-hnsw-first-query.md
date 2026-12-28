Fixed

- The first query on an idle, large mmap-view index no longer runs past the
  30 s query timeout. The HNSW traversal now runs on the blocking pool under a
  vector-lane deadline, `TRUSTY_VECTOR_LANE_DEADLINE_MS` (default 600 ms, so
  the whole reply fits 1.5 s). Past it the query answers from the lexical
  lanes, flagged `meta.vector_unavailable: true` with `meta.embedder_error`
  naming the vector lane and `meta.timings.vector_deadline_missed: true`.
  The all-index fan-out reports such an index as `partial: true` and names it
  in `vector_degraded_index_ids`; blended typeahead answers `partial: true`
  with `partial_reason`; chat context says it holds keyword matches only
  (`context_partial`, also when the context search fails); and the text
  output of `trusty-search query`, `typeahead` and the lane verbs prints a
  `partial:` line. One index runs at most one traversal per CPU (at least 8)
  at a time, abandoned ones included; a query that gets no slot by the
  deadline answers the same way. `query` and the lane verbs print no such
  line for an index whose
  vector lane is off by configuration when no query embed ran; a
  graph-stage (`kg`) query on a `skip_vector` index still embeds, so it can
  print `partial:` when the embed misses. Known gaps: `trusty-search monitor
  tui` and the web search page do not show partial replies yet; both show a
  partial reply as full. A query on a view index idle for 5 minutes or more
  also reads the snapshot file sequentially beside the query embed, so the
  traversal does not page-fault node by node. The first search after an index
  is loaded, or loaded again after it was unloaded, reads ahead in the same
  way, however recently it was loaded; a keyword-only search does not
  (Refs #10193).
