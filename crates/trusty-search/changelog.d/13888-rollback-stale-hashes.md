Fixed

- A reindex that was stopped and rolled back, for example at the memory limit, no longer makes the next reindex skip files that have no chunks. The rollback left its file hashes in memory, so the next reindex and the watcher's rescan read those files as unchanged, and the index reported `ready` with the files missing from search until a restart ([#13888](https://github.com/bobmatnyc/trusty-tools/issues/13888))
