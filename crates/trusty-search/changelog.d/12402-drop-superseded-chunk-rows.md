Fixed

- Upgrading an index to schema 6 removes the duplicate chunk rows an earlier
  chunking left beside the current ones: a long function stored whole beside
  the windows it was split into, and a function's old line span kept after an
  edit shifted it. Migration M006 runs once at start, re-chunks only the files
  holding overlapping rows of one symbol, and deletes superseded rows from
  the corpus, BM25, the vector store and the symbol graph. No chunk is
  re-embedded; current rows keep their vectors. A row is deleted only when
  the file on disk is the revision that was indexed and every current row of
  the same symbol that overlaps it is stored. Any other file keeps all its
  rows, and the next reindex re-chunks it, which removes its duplicates. A
  failed delete or snapshot save, an unreadable file or an unknown embedder
  window leaves the index at schema 5, and the next start resumes the pass.
  The pass holds the index's reindex permit while it runs. Out of scope: rows of a renamed symbol are not candidates; `reindex --force`
  removes them (Refs #12402).
