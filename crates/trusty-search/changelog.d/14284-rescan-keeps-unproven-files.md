Fixed

- The rescan and the watcher no longer remove files when an index root is
  absent or empty, when a folder cannot be read, or when a stat fails for any
  reason that does not prove the file gone. The files are kept and the rescan
  is retried, with one retry timer per index and at most 5 minutes between
  tries. A folder without permission causes no such retries (#14513)
  (Refs #14284).
