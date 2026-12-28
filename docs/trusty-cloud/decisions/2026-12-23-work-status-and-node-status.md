# Keep work status apart from node status

- **Date:** 2026-12-23
- **State:** decided

## Decision

A run records `work_status` and `node.status` as two fields. A session stays `active` until its work stops (`done`, `failed` or `cancelled`). Then the node is decommissioned.

## Reason

The work and the machine change at different times. A finished run with an active node shows that teardown has not run.

## Alternatives

One status field for the run.

## Replaces

Nothing.
