Fixed

- A search that ran while a file's entries were being replaced or removed
  could miss that file, or answer with nothing. It now waits and repeats, for
  up to 1 second and 3 repeats. If files are still being replaced then, the
  answer says so in `meta.dropped.index_changing`; the all-index search uses a
  top-level `index_changing`. `grep`, `search_similar`, typeahead and the UI
  chat neither wait nor report this. A failed or cancelled commit still leaves
  the file missing until the retry (Refs #14411).
- Known cost: searches are slower during a large rescan. While 1,024 files were
  rescanned, the median search time rose from 0.08 to 1.54 seconds, and 14 of 20
  answers carried the mark above (one run per side, debug build, mock embedder).
  The slowest searches took 7 to 9 seconds with or without this change
  (Refs #14411).
- A save seen by the watcher no longer removes the file's entries before the
  new ones are embedded, so a search finds the old ones until then, and a failed
  embedding keeps them. An entry that the symbol graph still names but a save has
  replaced no longer takes the place of a search result. The symbol graph
  follows a save 2 to 3 seconds after the last write, or within about 60 seconds
  while writes go on (Refs #14411).
- A save that could not be written to the index is now retried by a rescan,
  except when the chunk cap refused it. Known limits (Refs #14411):
  - If only the write of the new entries to the on-disk store fails, the failure
    is logged and no rescan follows. The running daemon still finds the file.
  - A file that can never be embedded is retried without end: after 5 seconds,
    then at growing intervals of up to 5 minutes. Each retry walks the whole
    tree.
  - A rescan writes changed files in batches of up to 256. A batch that fails
    ends that rescan: its other files, the later batches and the removal of
    deleted files wait for a retry that gets past it.
