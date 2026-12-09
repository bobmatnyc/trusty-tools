Fixed
- `tm doctor`'s `gh_account` row now kills its `gh auth status` child when the 5 s bound expires. The probe used to stop waiting on an abandoned thread and leave a hung `gh` running, one more per doctor run. It now runs in its own process group, which is killed and reaped at the bound; the row still reports a timeout as an UNKNOWN auth state, never Ok (#12943).
