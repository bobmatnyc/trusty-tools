Fixed

- `GET /api/console/assistants/{id}/handoffs` serves a handoff to the Architect with `harness` `architect`; before, the fold skipped such a ledger record as malformed (#12453 M22).
