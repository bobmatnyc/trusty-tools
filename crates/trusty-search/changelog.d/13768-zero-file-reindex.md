Fixed

- A forced reindex whose walk finds zero files no longer replaces a populated index with an empty one, and an incremental reindex that finds zero files no longer prunes every file when the primary root is absent or unreadable, or when the walk met entries it could not read. The run now fails, `last_walk_error` says nothing was replaced, and the old index stays searchable. To empty an index on purpose, run `trusty-search index remove` and register it again ([#13768](https://github.com/bobmatnyc/trusty-tools/issues/13768))
