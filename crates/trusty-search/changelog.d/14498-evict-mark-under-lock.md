Fixed

- A search that arrives while memory eviction is emptying the word index no longer loses its word matches without a warning. The eviction mark is now set before the emptied index is released, so the search reloads the index or answers flagged `meta.bm25_lane_degraded` ([#14498](https://github.com/bobmatnyc/trusty-tools/issues/14498)).
