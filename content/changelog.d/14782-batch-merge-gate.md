Changed

- `tm-workflow` and the `version-control` agent describe the batch rule for bobmatnyc/trusty-tools (#14782): `tm pr merge` refuses `--auto`, a single merge beside a compatible open peer, a missing or incomplete batch record and stale evidence. The gate is in `tm pr merge`; a hook that refuses a merge typed outside `tm` is a follow-up. `tm-workflow` gives the batch record format.
