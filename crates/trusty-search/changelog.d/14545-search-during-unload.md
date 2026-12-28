Fixed

- A read that overlaps the unload of an idle index no longer answers `200` with
  no rows. It gives the full answer or a retryable `503 index_corpus_unavailable`.
  This covers every search stage, typeahead, similar code, grep, call chain,
  chunk pages, file status and chat. A search during an unload that was rolled
  back no longer leaves the index looking empty until a restart
  ([#14545](https://github.com/bobmatnyc/trusty-tools/issues/14545))
  - typeahead, similar code, call chain and chat on an unloaded index start its
    load. They answer from it, or a retryable `503` ("try again") while it
    loads, so the same call succeeds later without a search. Before, the answer
    was `404 unknown index`, or a chat reply without sources
  - the same four and file status refuse with a `503` when the stored index did
    not open or is being migrated, as search does
  - similar code answers a retryable `503`, not `404 no seed chunk`, while an
    idle index is read back into memory
  - typeahead and chat replies carry `bm25_lane_degraded: true` when the keyword
    part of the search was not ready, so that an empty reply is not final
  - file status during an unload is a retryable `503`, not `present: false`
  - a file deleted on disk during an unload that was rolled back leaves the
    search results
  - a search over all indexes counts an index that unloads during the search in
    `cold_indexes_skipped`, and a grep over all indexes now reports that count
  - an index deleted while its unload waits stays deleted
  - a forced reindex that starts during an unload is refused, to be sent again. It
    no longer empties or shortens the index when the unload is rolled back
