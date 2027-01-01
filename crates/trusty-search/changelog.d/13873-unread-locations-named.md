Fixed

- A folder that an `exclude_globs` entry ending in `/**` leaves out no longer blocks an incremental reindex that finds zero files, so files really deleted are pruned. A zero-file reindex refused for unread locations names each one and points to `exclude_globs` (#13873)
