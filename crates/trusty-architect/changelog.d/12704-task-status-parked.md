Fixed
- A ledger whose task has status `parked` now loads instead of failing with exit 2, and `update --status parked` is accepted for a task, as `datg.py` allows (#12704).
- An unknown goal, item or task status in `state.json` now names the record id and the status in the error (#12704).
