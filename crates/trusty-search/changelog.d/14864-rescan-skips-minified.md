Fixed

- The watcher's start-up and dropped-event rescan, a watcher save and the
  boot reconcile now skip minified JavaScript content, as the full reindex
  does. A daemon restart over an unchanged tree used to index minified files
  the reindex had left out, so the chunk and vector counts grew. Chunks an
  older version already indexed are not removed (Refs #14864).
