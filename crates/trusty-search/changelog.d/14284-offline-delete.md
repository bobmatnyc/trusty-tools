Fixed

- A file deleted while the daemon was down leaves the index after the restart.
  Every watcher start now runs one rescan, on every platform, and the rescan
  removes each stored file that is proven deleted: its chunks, vectors, content
  hash, entities and graph nodes. A delete seen while the daemon runs also
  removes a file this process had not tracked yet (Refs #14284).
- The rescan and the watcher no longer remove files when an index root is
  absent or empty, when a folder cannot be read, or when a stat fails for any
  reason but "not found". The files are kept and the rescan is retried. An
  index whose root stays absent is retried at most every 5 minutes
  (Refs #14284).
