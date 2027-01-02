Fixed

- Every search reply now says when its own word search gave up waiting for an index reload ([#14425](https://github.com/bobmatnyc/trusty-tools/issues/14425)).
  - Single-index search: `meta.bm25_lane_degraded` stays `true` when the reload finishes just before the reply is built.
  - All-index search: new `bm25_lane_degraded` and `bm25_lane_degraded_index_ids`, and `partial` is `true`.
  - Typeahead and chat: new `bm25_lane_degraded`.
