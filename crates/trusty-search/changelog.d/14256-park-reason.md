Fixed

- The `503 index_not_resident` refusal (index status, chunks, grep) now names the rule that parked the index: no recent use at daemon start, the start-up cap, a start-up load timeout, a stalled volume, the resident cap or the active-set grace period. It used to blame `TRUSTY_MAX_RESIDENT_INDEXES` for all of them. It also says to search the index and then retry (#14256).
- A cold index load now logs the time of each stage: one `index load stages` line (HNSW open, corpus open, corpus load) and one `corpus load stages` line (scan, sort, entities, BM25 build, publish, graph). The first complete reply after a park logs `first_query_to_complete_ms`, counted from the first query on the parked index, `index_loading` replies included (#14256).
