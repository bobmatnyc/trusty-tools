Fixed

- A folder that an `exclude_globs` entry ending in `/**` leaves out no longer blocks an incremental reindex that finds zero files, so files really deleted are pruned (#13873)
