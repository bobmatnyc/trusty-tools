Fixed

- A finished on-demand restore now counts as activity, so the next residency
  sweep no longer parks a large index before its first query. The idle clock
  used to start when the indexer was built, before a corpus open that can run
  for minutes (Refs #13265).
- `POST /indexes` on an id that is parked cold at the same root answers
  `200 {created: false, reason: "already exists", parked: true}` and opens no
  second indexer. It used to race the lazy load for the redb file and answer
  `503 index_corpus_unavailable`. A request that also carries `roots`,
  `colocated: false`, a size cap or `extra_extensions` is refused with the
  retryable `503 index_not_resident` instead, so the option is checked once
  the index loads rather than dropped. A restore in flight with no cold entry
  answers the retryable `503 index_loading`. A failed cold entry, or one at
  another root, keeps the re-create path (Refs #13265).
- When a lazy load is in flight, the `503 index_corpus_unavailable` message on
  create names it as the holder instead of an embed pass or a delete
  (Refs #13265).
