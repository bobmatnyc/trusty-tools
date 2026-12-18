Fixed

- The file watcher no longer asks the operating system for events under
  directories that are never indexed. For each index root it now watches the
  root's top-level directories one by one and skips `.claude`, `.git`,
  `.trusty-search`, `.worktrees`, `.venv`, `__pycache__`, `node_modules` and
  `target`; the root
  level itself is polled every 2 s. On macOS this stops fseventsd from
  carrying events for agent worktrees, build output and dependency trees. A
  new top-level directory is picked up by the poll, and a reconcile covers the
  moment its watch is added. Changes to files directly in the root now arrive
  up to 2 s late (Refs #13721).
- A dropped-event rescan no longer writes to a write-quarantined index. A
  queue-overflow rescan could fill such an index's in-memory chunks, which
  search and status then reported; it is now refused and counted like a
  per-file watcher save, and no retry is scheduled (Refs #13721).
- When a root's watch starts, one reconcile of the root now runs, so an edit
  made while its top-level directories were being watched is indexed
  (Refs #13721).
- A save under an index rooted inside `.claude/worktrees/<id>` is indexed
  again: the watcher judged excluded directory names against the whole path,
  so the root's own `.claude` segment dropped every save. Watcher events under
  a nested `.worktrees/` directory are now dropped; what a full reindex admits
  is unchanged (Refs #13721).
- On Linux, when a watched top-level directory is deleted or renamed, or a
  top-level directory appears or disappears, the next root-level poll event
  rebuilds the root's whole watch list and runs one reconcile. A directory
  deleted or renamed away and recreated (a branch switch, `rm -rf d && mkdir
  d`, `mv d d.old && mkdir d`) is watched again, a renamed directory is
  watched under its new name, and a directory moved out of the root or to an
  excluded name stops reporting under its old name. A directory deleted or
  moved out of the root and recreated in the same second as the previous
  change, or deleted or renamed out of the root or to an excluded name and
  recreated when the poll sees the change before the operating system's
  delete or rename report is read, stays unwatched until the next root-level
  change. A top-level directory that
  cannot be watched is now logged as a warning and still reconciled, and the
  watch is retried later (Refs #13721).
