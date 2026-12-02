Fixed
- The `tm doctor` `issue_audit_recent` row now gives its `gh issue list` call its own 6 s bound and kills `gh` when it runs out. Before, a slow `gh` outlived the row's 8 s timeout on the daemon's `GET /api/v1/doctor` path and held a blocking thread until it returned, so repeated doctor calls stacked them. A killed `gh` still reports the row as `Unknown`, never as a pass (#12445).
