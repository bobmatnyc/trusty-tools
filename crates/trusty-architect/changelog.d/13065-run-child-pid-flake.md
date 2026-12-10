Fixed
- `run_child_times_out_and_reaps_the_child` no longer flakes when a loaded host kills the stub before it writes its pid: the test retries at a longer bound instead of parsing an empty pid file. Test-only; no production change (#13065).
