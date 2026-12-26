Fixed

- A daemon restart no longer embeds unchanged files again. The rescan that
  follows a dropped watcher event now stores each file's content hash in the
  corpus, after the file's chunks are committed and only when the corpus holds
  exactly those chunks. Files edited while the daemon was down are still
  indexed again. The first restart after this upgrade re-indexes the files that
  have no stored hash yet (Refs #14269).
- A file deleted while the watcher runs also loses its stored content hash, so
  the same content restored later is indexed again (Refs #14269).
