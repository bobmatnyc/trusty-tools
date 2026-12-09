Changed
- The `tm` restart gate (`ledger::fresh::ready`) reads `owed_none` by Python truthiness, as `datg_ready.py` does: `0`, `0.0`, `""`, `[]` and `{}` no longer count as recorded, so the gate now refuses a ledger that `datg.py ready` refuses (#12298).
- A `goals` or `tasks` item that is not an object now makes the ledger unreadable (code 2) in both `ledger::fresh::ready` and `il::ready::op_ready`, with the error `state.json <list>[<index>] is not an object`. Before, the item was skipped and the gate could answer ready. `datg.py ready` exits 1 with a traceback on the same input (#12298).
