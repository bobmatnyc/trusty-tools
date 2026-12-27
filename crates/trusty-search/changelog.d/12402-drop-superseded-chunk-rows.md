Fixed

- Upgrading an index to schema 6 removes the duplicate chunk rows an earlier
  chunking left beside the current ones: a long function stored whole beside
  the windows it was split into, and a function's old line span kept after an
  edit shifted it. Migration M006 runs once at start, re-chunks only the files
  holding overlapping rows of one symbol, and deletes superseded rows from
  the corpus, BM25, the vector store and the symbol graph. No chunk is
  re-embedded; current rows keep their vectors. A row is deleted only when
  current rows replace it and the file on disk is the revision that is stored:
  its recorded hash matches, or every chunk the current chunker makes of it is
  stored with identical text. In the second case the next reindex or watcher
  rescan re-embeds the file once. Any other file, an unreadable one included,
  keeps all its rows; the next reindex or watcher rescan that reads it
  re-chunks it, which removes its duplicates. The index status
  counts these files as `m006_files_unproven`. A failed read or write of the
  store or an unknown embedder window leaves the index at schema 5, and the
  next start resumes the pass. The pass holds the index's reindex permit while
  it runs. Out of scope: rows of a renamed symbol are not candidates;
  `reindex --force` removes them (Refs #12402).
- Known limit: duplicates in an extra folder (an additional index root) that is
  not mounted during the upgrade stay until the next reindex. A reindex with the
  folder mounted removes them; it needs no `--force` (Refs #12402).
