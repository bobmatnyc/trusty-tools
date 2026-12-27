Fixed

- A write that the index's on-disk store refused is now reported as an error, and no file hash is kept for it.
  - A single-file index request answers an error instead of `indexed: true`. The boot reconcile does not record the new HEAD. A watched save is sent again by a rescan.
  - Until a later write lands or the file is removed, every search of that index carries `meta.dropped.index_changing`, or the top-level `index_changing` for the all-index search. Before, a changed file whose write failed was missing from searches without a warning, and rescans skipped it until its next edit. `grep`, `search_similar`, typeahead and the UI chat do not report this.
  - Migrations M001 and M005 stop with the error and run again at the next start. M005 keeps its resume plan, so the next start re-chunks every file (Refs #13905)
