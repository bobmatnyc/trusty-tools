Added
- `ta okg ingest <instance> --root <dir> --source-id <id> [--ext …] [--exclude …]`
  seeds an assistant's own OKG (`<home>/okg`, the store `ta ask` searches) from
  a document root with no model turn
  ([#12453](https://github.com/bobmatnyc/trusty-tools/issues/12453)). It runs
  the same engine as the `okg_ingest_docstore` tool: unchanged files are
  skipped by content hash, so a rerun reports 0 new. `--exclude` takes file or
  directory name globs (`requirements*.txt`, `node_modules`); an excluded
  directory is not entered. The root must be under `[okg] docstore_roots` and
  must not contain the okg directory or sit inside it; the run only reads it.
  Output is counts only. Undo in this release: copy `<home>/okg` before the
  run and restore the copy.
