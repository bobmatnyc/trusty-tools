Fixed

- A write, a removal of files proven deleted, or a `project unpark` refused with
  `503 index_loading` reaches the index through one reindex after the load ends,
  with no retry by the caller, and the refusal carries `reindex_deferred: true`.
  A refused removal that names a file still on disk, or one whose deletion is not
  proven (its index root is absent or empty, or its folder cannot be read), and
  pushed content that differs from the file on disk, answer `false` and a message
  that the change was not applied and must be repeated; `trusty-search remove` and the MCP remove tools
  show it (Refs [#14185](https://github.com/bobmatnyc/trusty-tools/issues/14185))
- `trusty-search add <directory>` exits non-zero when any file was refused, skips
  files the index config excludes, and
  `trusty-search project unpark` exits non-zero when no reindex was queued
  (Refs [#14185](https://github.com/bobmatnyc/trusty-tools/issues/14185))
