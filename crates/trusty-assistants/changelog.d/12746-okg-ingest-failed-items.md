Fixed
- `ta okg ingest` names every failed item and unreadable file on stderr, one
  line each (`okg ingest: failed: <path> (<reason>)`,
  `okg ingest: unreadable: <path> (<reason>)`), by its path relative to
  `--root` and a reason kind, never content; the first 50 of each, then
  `… and N more`. A run with `failed > 0` now exits 3, not 0; a run with
  unreadable files only still exits 0. The count lines are unchanged. The
  `okg_ingest_docstore` tool result gains an `unreadable` array of
  `{path, reason}` ([#12746](https://github.com/bobmatnyc/trusty-tools/issues/12746)).
