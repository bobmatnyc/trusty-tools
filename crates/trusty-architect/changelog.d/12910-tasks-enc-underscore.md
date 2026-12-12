Fixed
- Tasks view and task ingest: a checkout path holding `_` now matches its `tasks.db` rows, whose `project` is the transcript's Claude Code directory name, so the Architect chat row, tm session and ledger timeline are found for it. Rows ingested before keep their stored `tm` until re-ingested (#12910).
