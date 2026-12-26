Fixed

- A search that ran while a file's entries were being replaced or removed
  could miss that file, or answer with nothing. It now waits and repeats, for
  up to 1 second and 3 repeats. If files are still being replaced then, the
  answer says so in `meta.dropped.index_changing`; the all-index search uses a
  top-level `index_changing`. `grep`, `search_similar`, typeahead and the UI
  chat neither wait nor report this. A failed or cancelled commit still leaves
  the file missing until the retry (Refs #5264).
- A save seen by the watcher no longer removes the file's entries before the
  new ones are embedded, so a search finds the old ones until then, and a failed
  embedding keeps them. A save that could not be written to the index is retried
  by a rescan, except when the chunk cap refused it. A file that can never be
  embedded is retried without end, at most every 5 minutes, and each retry walks
  the whole tree. An entry that the symbol graph still names but a save has
  replaced no longer takes the place of a search result. The symbol graph
  follows a save 2 to 3 seconds after the last write, or within about 60 seconds
  while writes go on (Refs #5264).
