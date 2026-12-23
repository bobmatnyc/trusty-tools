Added

- The reviewer output cap can be set per model id in `[models.reviewer.max_tokens_by_model]`. An entry for the reviewer model wins over `[models.reviewer].max_tokens` and reaches the single-pass and map-reduce per-file calls; it also raises the map-reduce synthesis call to `max(512, cap)` and the `report` synthesis ceiling to `max(16384, cap)`. A model with no entry keeps its current requests (refs [#13849](https://github.com/bobmatnyc/trusty-tools/issues/13849))
