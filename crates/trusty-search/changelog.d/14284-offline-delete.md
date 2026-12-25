Fixed

- A file deleted while the daemon was down leaves the index after the restart.
  A watcher start on an index that already holds files now runs one rescan;
  while a reindex runs, the rescan waits for it. On macOS the watcher of a root
  with a top-level folder sends its own start rescan whatever the index holds,
  and the first reindex may wait for it. The rescan removes each stored file
  that is proven deleted: its chunks, vectors, content hash, entities and graph
  nodes. A delete seen while the daemon runs also removes a file this process
  had not tracked yet, and a delete that fails is tried again by a rescan
  (Refs #14284).
- The rescan and the watcher no longer remove files when an index root is
  absent or empty, when a folder cannot be read, or when a stat fails for any
  reason that does not prove the file gone. The files are kept and the rescan
  is retried, with one retry timer per index and at most 5 minutes between
  tries (Refs #14284).
- Behaviour change: content pushed through `index_file` for a path with no file
  on disk is removed at the next rescan, and the index generation is raised. A
  rescan runs after a restart, after an idle index wakes, after the system
  loses file events, and on macOS after a top-level folder is added, removed or
  renamed. This affects outside clients that push content without a file, on an
  index with a file watcher. A reindex already removed such content
  (Refs #14284).
- Known limit: a volume that is mounted inside a healthy index root and is not
  mounted when a rescan runs looks like a deleted folder, so its files leave
  the index. They are indexed again by the first rescan after it is mounted,
  which costs a full index of those files (Refs #14284).
- Known limit: files deleted while the index could not be opened stay until the
  next full rescan, reindex or restart (Refs #14284).
- A removed file's entity rows leave the corpus in the same transaction as its
  chunks and hash, so a kill during the removal cannot leave them behind
  (Refs #14284).
