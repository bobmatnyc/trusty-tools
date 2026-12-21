Fixed
- A timed poller script that starts and then exits non-zero three times in a row (its file is missing, for one) now raises one `script_clocks:exit:<script>` alert, held until a good run. The count is kept in `inbox/script-clocks.json` for `poll --once` and in memory for the loop; existing files still load (#13847).
- The exit status and the last 64 KiB of stderr of each timed script are kept in `inbox/script-runs/`, readable by the owner only; the alert names the file and never quotes it (#13847).
- A timed script that gives no exit status for ten starts in a row raises `script_clocks:silent:<script>`, and a `selftest-state.json` that four starts of the runtime selftest (1200 s) leave unchanged or unreadable raises `script_clocks:stale:runtime selftest` (#13847).
- `tm architect poll` in a loop and `serve` no longer keep a zombie process for each script they started (#13847).
