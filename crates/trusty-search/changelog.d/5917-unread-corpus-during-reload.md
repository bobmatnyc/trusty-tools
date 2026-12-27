Fixed

- A search that finds nothing while the index is still reloading from disk now checks that the index can be read. If it cannot, the answer is `503 index_corpus_unavailable` naming the index, and the all-index search counts it in `corpus_read_failed_indexes_skipped`. Until now a reload that failed after the query's short wait (500 ms) gave `200` with no results. A slow reload of a readable index still answers within that wait, flagged `meta.bm25_lane_degraded` ([#5917](https://github.com/bobmatnyc/trusty-tools/issues/5917)).
