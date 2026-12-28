Fixed

- A read that overlaps the unload of an idle index no longer answers `200` with
  no rows. It gives the full answer or a retryable `503 index_corpus_unavailable`.
  This covers every search stage, typeahead, similar code, grep, call chain,
  chunk pages and chat. A search during an unload that was rolled back no longer
  leaves the index looking empty until a restart
  ([#14545](https://github.com/bobmatnyc/trusty-tools/issues/14545))
  - typeahead, similar code, call chain and chat answer a retryable `503` for an
    unloaded index, not `404 unknown index` or a reply without sources
  - a search over all indexes counts an index that unloads during the search in
    `cold_indexes_skipped`, and a grep over all indexes now reports that count
  - an index deleted while its unload waits stays deleted
