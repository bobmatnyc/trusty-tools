Fixed

- On an index with no vector lane, a search that arrives while BM25 is
  rebuilding after idle eviction now answers from the grep fallback within
  the 500 ms query wait, still flagged `meta.bm25_lane_degraded`. It used to
  return no results. The rehydrate now publishes the chunk map before it
  builds BM25, so the grep fallback can scan it during the build. Indexes
  with a vector lane answer as before (Refs #10193).
