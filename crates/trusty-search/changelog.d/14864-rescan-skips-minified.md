Fixed

- The watcher's start-up and dropped-event rescan, a watcher save, the boot
  reconcile and an `index_file` push (HTTP `POST /indexes/{id}/index-file`,
  the socket and the MCP tool) now skip minified JavaScript content, as the
  full reindex does. A daemon restart over an unchanged tree used to index
  minified files the reindex had left out, so the chunk and vector counts
  grew. A skipped push answers `200` with `indexed: false`, `chunks: 0` and
  `reason: "minified"`, the shape of the other zero-chunk replies. Chunks an
  older version already indexed are not removed. Sops-encrypted content is
  never read as minified, so its old plaintext chunks are still purged
  (Refs #14864).
