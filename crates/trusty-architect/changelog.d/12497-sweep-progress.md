Fixed
- `trusty-architect-tasks task-ingest --sweep` (and `--backfill`) no longer sits silent while it reads: it prints the fresh file count to stderr at the start, then `task_ingest: sweep N/M files, K rows, Xs` every 50 files or 5 s and once at the end. A sweep with no fresh files prints nothing. Stdout does not change (#12497).
