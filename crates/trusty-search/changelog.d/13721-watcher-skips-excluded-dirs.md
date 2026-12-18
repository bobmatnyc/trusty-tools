Fixed

- On macOS the file watcher no longer asks the operating system for events
  under directories that are never indexed. For each index root it now
  watches the root's top-level directories one by one and skips `.claude`,
  `.git`, `.trusty-search`, `.worktrees`, `.venv`, `__pycache__`,
  `node_modules` and `target`; the root level itself is polled every 2 s. This
  stops fseventsd from carrying events for agent worktrees, build output and
  dependency trees. A new top-level directory is picked up by the poll, and a
  reconcile covers the moment its watch is added. Changes to files directly in
  the root now arrive up to 2 s late. On Linux and every other platform the
  watcher keeps one recursive watch on the root, as before (Refs #13721).
- On macOS, when a root's watch starts, one reconcile of the root now runs, so
  an edit made while its top-level directories were being watched is indexed.
  A top-level directory that is deleted and recreated is watched again, and
  one that cannot be watched is logged as a warning, still reconciled, and
  retried later (Refs #13721).
- A dropped-event rescan no longer writes to a write-quarantined index. A
  queue-overflow rescan could fill such an index's in-memory chunks, which
  search and status then reported; it is now refused and counted like a
  per-file watcher save, and no retry is scheduled (Refs #13721).
- On macOS a save under an index rooted inside `.claude/worktrees/<id>` is
  indexed again: the watcher judged excluded directory names against the
  whole path, so the root's own `.claude` segment dropped every save. On macOS
  watcher events under a nested `.worktrees/` directory are now dropped; what
  a full reindex admits is unchanged. Linux and every other platform keep the
  watcher's skip-directory handling unchanged (Refs #13721).
- On macOS the watcher drops events under excluded directories nested at any
  depth inside a watched root (`a/node_modules/`, `scripts/__pycache__/`,
  `pkg/sub/target/`, and the other directory names a full reindex skips) as
  soon as the operating system reports them, before the 500 ms debounce, so
  they queue no index work. These directories still sit inside a watched
  top-level directory, so the operating system still reports them (Refs
  #13721).
- On macOS, under the Architect's project root only, the watcher also drops,
  before the debounce, everything under `local/cache/`, files in
  `local/meta/` whose name starts with `sched.alive`, and files in `inbox/`
  whose name starts with `statusline-usage.json` (temp and rename siblings
  included). The Architect's root is the one whose `.trusty-mpm.toml` sets
  `profile = "supervisor"`. Any other root keeps live updates for these
  paths. Under the Architect's root, files in `local/cache/` get no live
  updates; a full reindex still covers them. The paths are judged relative to
  each index root, so `local/cache2/` is kept, and a root configured at or
  below one of these paths keeps its own events (Refs #13721).
- On macOS a root that sits inside a directory another index already watches
  no longer opens its own operating-system watches; it is fed from the
  enclosing root's event stream. A root watched before its enclosing root
  keeps its own watches until it restarts (Refs #13721).
