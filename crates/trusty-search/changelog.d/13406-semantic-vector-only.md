Changed

- Semantic search (`search_semantic`, `trusty-search semantic`, `stage: "semantic"`) is now vector-only: results are ranked by vector similarity alone, each hit's `score` is that similarity and its `match_reason` is `vector`. The BM25 and grep lanes, RRF fusion, entity exact-match injection, the MMR pass and the score multipliers no longer run for it, and the #7675 exact-literal floor no longer applies to it. Hybrid `search` and every other stage are unchanged ([#13406](https://github.com/bobmatnyc/trusty-tools/issues/13406))
