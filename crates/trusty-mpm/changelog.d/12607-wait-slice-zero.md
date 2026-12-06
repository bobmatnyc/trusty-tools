Added
- `tm wait --slice 0` blocks in one process until the condition is met or the `--timeout` deadline passes, with no intermediate `pending` (exit 75) and no `rerun=` line. It is for `run_in_background` calls only; a foreground call keeps the default 100-second slice, and every slice above 0 behaves as before (#12607).
