Fixed

- The rescan that follows a dropped watcher event stores a file's content hash
  only after a vector snapshot that holds the file's new vectors is on disk. A
  kill, or a snapshot save that fails or is refused, costs one more embed of
  those files and never leaves an old vector behind a matching hash. The
  snapshot is written every 16,384 chunks or 120 seconds of a pass
  (`TRUSTY_EMBED_CHECKPOINT_CHUNKS`, `TRUSTY_EMBED_CHECKPOINT_SECS`) and at its
  end. A file whose chunks exceed the index's chunk cap never gets a hash, so
  each rescan indexes it again (Refs #14269).
- A rescan no longer adds hashes to the cache of a reindex that is running or
  resumed, and a watcher delete holds the file's write lock (Refs #14269).
