Fixed

- A folder that an `exclude_globs` entry ending in `/**` leaves out no longer blocks an incremental reindex that finds zero files, so files really deleted are pruned. A zero-file reindex refused for unread locations names each one and points to `exclude_globs`. An include path that fails to resolve with an error other than "not found", such as one under a locked folder or a symlink into one, counts as unread, so a zero-file reindex over it is refused. A reindex names each folder it could not read in `last_walk_error`, also when the index holds no file there (#13873)
