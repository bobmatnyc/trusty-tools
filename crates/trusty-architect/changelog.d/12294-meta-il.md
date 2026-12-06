Added
- `trusty_architect::metail`, the port of `meta_il.py` (#12294 W3e-3): the System-maintenance ledger (`ensure`, `tasks`, `update`) with the script's `state.json` bytes, results and errors (goldens recorded from the freeze `57cb71a473`). Departures: the ledger lock wait is bounded at 10 s (the script waits forever), and the clock is a parameter.
