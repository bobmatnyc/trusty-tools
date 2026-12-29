# Perf-monitoring launchd timer

`com.trusty.perf-monitoring` is a macOS launchd job that samples trusty process memory, runs the daily daemon samplers and drift checks, and records each result in one status file (#12742). The header of `scripts/perf_timer.sh` is the full contract; this page is the summary.

## Files

| File | Role |
|---|---|
| `scripts/perf_timer.sh` | Dispatcher: configuration, clocks, the tick |
| `scripts/lib/perf_timer_gate.sh` | Time bounds, process-group kill, tick lock, R3 busy gate |
| `scripts/lib/perf_timer_status.sh` | Status writes, log trimming, output pruning |
| `scripts/lib/perf_timer_wt.sh` | Daily refresh of the timer worktree |
| `scripts/lib/perf_timer_routines.sh` | R1, R2, R2b, R3 |
| `scripts/perf_proc_mem_sample.py` | R1 sampler |
| `scripts/perf_timer_selftest.sh` | Self-test (temp dirs and stubs only) |
| `scripts/perf_timer_install.sh` | Installs the copy launchd runs and renders the plist |
| `scripts/perf_timer_install_selftest.sh` | Installer self-test |
| `scripts/launchd/com.trusty.perf-monitoring.plist` | launchd template |

## Where the code comes from

- **Install copy** (`.trusty-mpm/perf/timer-bin/`, written by `perf_timer_install.sh`): the dispatcher, `lib/`, the R1 sampler and the self-test, taken from one commit; `SOURCE_COMMIT` holds its sha. launchd runs only this copy, with `PERF_REPO_ROOT` set to the main checkout. It changes only when someone reinstalls.
- **Timer worktree** (`.trusty-mpm/perf/timer-checkout/`, detached at `origin/main`, refreshed daily): the R2, R2b and R3 scripts (`perf_sampler.sh`, `drift_test_mem_search.py` and its libs), `perf_status_write.sh` and `testdata/`.
- **Main checkout**: the cwd of every routine and the home of `.trusty-mpm/perf/`. No timer code runs from it, except the status writer when the worktree is missing.

## Schedule and routines

One tick every 15 minutes (`StartInterval 900`, `RunAtLoad false`). Every routine runs in the foreground of the tick, under one lock.

- **R1**, every tick: `perf_proc_mem_sample.py` reads `launchctl list`, `ps`, swap, memory pressure and `vm_stat`, and appends one row. Read-only. Limit 300 s.
- **R2**, once a day in the 03:00-06:59 local window: `scripts/perf_sampler.sh --tool memory`, then `--tool search`. It calls only allowlisted read methods on the daemon sockets. Each run samples for 1020 s; one call may wait 60 s for its reply, so a run takes about 1085 s plus the last sample's time outside its calls. Limit 1200 s per tool. A sampler stopped by host load, before the first sample (exit 30) or during the run (exit 31, partial data), is retried on the next tick in the window, each tool on its own and each attempt in its own directory. An exit 31 writes `warn` "stopped early ... will be retried". If the window closes without a complete run, one final status gives the attempts and the last stop reason: `failed` when the last attempt left no result (killed), or when one did and no partial data is recorded; else `warn` when partial data exists, `skipped` when every attempt was an exit 30. Attempts with an unknown result are counted in the reason.
- **R2b**, once a day in the same window after R2, behind the busy gate: `scripts/drift_test_mem_search.py --lanes search` against `testdata/drift/mem-search/baseline.json`. Read-only. Limit 900 s.
- **R3**, 14 days after its last start, behind the busy gate: `scripts/drift_test_mem_search.py --dream`. It writes and then deletes `drift-*-test-*` palaces on the live trusty-memory daemon. Limit 3600 s. With no start stamp, R3 is due at the first idle tick.

Before R2, once a day, the timer refreshes its detached worktree of `origin/main` (`git fetch`, then `checkout --detach --force origin/main` only if the worktree is clean; limit 300 s). R2, R2b and R3 take their scripts and test data from that worktree, never from the main checkout. Without the worktree they write `failed` and run nothing.

## Busy gate (R2b and R3)

The machine counts as idle only when all of these hold. An unreadable value counts as busy.

- L1 and L5 load each at most 75% of `hw.logicalcpu`.
- `memory_pressure -Q` free percentage at least 30.
- `kern.memorystatus_vm_pressure_level` is 1 (normal).
- `pmset -g ps` reports AC power.
- launchd jobs `com.trusty.memory` and `com.trusty.search` each have a pid.

A busy R3 skip writes nothing until R3 is one day past due (15 days after its last start). After that, each busy skip writes `drift-checkup skipped` with the measured values, so the status file's `skipped_streak` alerts.

## Stop and signals

The job signals only processes it started. R1, R2 and status writes run under `bounded_run`: past the limit, TERM to the command and its descendants, then KILL. R2b and R3 run in their own process group under `group_run`: SIGINT to the leader (so Python `finally` blocks clean up), then TERM, then KILL to the group, at most about 25 s. A SIGTERM from launchd to the dispatcher is forwarded to the group runner. If a runner dies, the next tick KILLs the recorded group only while its leader has the recorded start time.

## Where it writes

Everything goes under `<repo>/.trusty-mpm/perf/` (excluded locally through `.git/info/exclude`, not by `.gitignore`; `PERF_DIR` overrides it):

- `timer.log` (trimmed to 2000 lines over 1 MiB), `timer-launchd.log` (cleared over 64 KiB)
- `status.json`, through `scripts/perf_status_write.sh`
- `timer-state/` (lock, day stamps, R3 start stamp, group pid files)
- `proc-mem/<YYYY-MM>.ndjson` and `proc-mem/findings.ndjson` (R1; newest 6 months kept)
- `<tool>/sampler/timer-<UTC>/` (R2), `drift-daily/` (R2b), `drift-checkup/` (R3); removed after 90 days
- `timer-checkout/`, the detached worktree; `timer-bin/` and `timer-bin.prev/`, the install copy and the previous one

R3 also appends to `~/.trusty-tools/drift/mem-search/runs.jsonl`.

## Process footprint history

R1 also reads the physical footprint and its lifetime peak of every trusty process, through `scripts/lib/perf_proc_footprint.py` (`proc_pid_rusage`, `proc_pidinfo`; the processes are not paused). RSS counts shared pages, so it cannot show the growth of one process. No rule reads these values yet.

- `proc-mem/<YYYY-MM>.ndjson`: a process row has `footprint_kb` and `footprint_peak_kb`; a shim total row has the sum in `footprint_kb`.
- `proc-mem/shims-<YYYY-MM-DD>.ndjson` (UTC day; newest 14 files kept): one row per shim process per tick, with `ts`, `role`, `pid`, `start_s` (epoch seconds), `ppid`, `footprint_kb`, `footprint_peak_kb` and `rss_kb`. Follow one shim by `pid` plus `start_s`, because pids are reused.
- A value that cannot be read is `null`. The role row counts the reasons in `footprint_missing`: `gone`, `denied`, `reused`, `no_counter`, `error`. A total with this field is the sum of the processes that were read.

## Install and upgrade

1. Create the timer worktree once, from the main checkout: `git worktree add --detach .trusty-mpm/perf/timer-checkout origin/main`.
2. From a clean checkout at the commit to install (the main checkout or any worktree), run:

   ```bash
   scripts/perf_timer_install.sh --plist-out "$TMPDIR/com.trusty.perf-monitoring.plist"
   plutil -lint "$TMPDIR/com.trusty.perf-monitoring.plist"
   ```

   The script copies the timer files from that commit into `<main checkout>/.trusty-mpm/perf/timer-bin` (a temp dir, then a rename; the old copy becomes `timer-bin.prev`), records the sha in `SOURCE_COMMIT`, and renders the plist (`__REPO__` = main checkout, `__BIN__` = install dir). `--repo` and `--dest` override both. It never runs `launchctl` and never writes `~/Library/LaunchAgents`; it prints those steps.
3. Optional: to delay the first R3 by 14 days, write `date +%s` to `.trusty-mpm/perf/timer-state/r3-last`.
4. Operator: copy the rendered plist to `~/Library/LaunchAgents/` and run the printed `launchctl bootout` and `launchctl bootstrap gui/$(id -u) ...` commands.
5. Verify: `launchctl print gui/$(id -u)/com.trusty.perf-monitoring` shows `run interval = 900`. After the first tick, `timer.log` holds an R1 line and `status.json` is updated.

An upgrade is step 2 alone: the next tick runs the new copy. Re-bootstrap only when the plist changed.

## Rollback

1. To return to the previous code: `mv timer-bin timer-bin.bad && mv timer-bin.prev timer-bin` inside `.trusty-mpm/perf/`, between ticks.
2. To stop the job: `launchctl bootout gui/$(id -u)/com.trusty.perf-monitoring`. A running R2b or R3 group stops within about 25 s.
3. If `timer-state/r3.pgid` or `r2b.pgid` still exists, check the leader with `ps -o pid,lstart -p <pgid>` against the recorded start time, then `kill -KILL -<pgid>`.
4. Remove the plist from `~/Library/LaunchAgents/`.
5. Left-over `drift-*-test-*` palaces: the next R3 run removes those older than 1 h; otherwise delete them by hand.
6. Optional: remove `timer-bin/` and `git worktree remove .trusty-mpm/perf/timer-checkout`. The data under `.trusty-mpm/perf/` stays.

## Test

`./scripts/perf_timer_selftest.sh` runs every case in temp dirs with fake clocks, stub routines and temp git repos; it starts no daemon and runs no drift test. `./scripts/perf_proc_mem_sample.py --selftest` covers the R1 parsers and rules. `./scripts/perf_timer_install_selftest.sh` installs from a temp repo and runs the copy. The dispatcher's `--dry-run-r3`, `--dry-run-r2b`, `--dry-run-r2` and `--dry-run-wt` modes run one path against a `PERF_DIR` with stubs.

## Accepted gaps

- While R3 runs (up to an hour), other ticks are skipped, so R1 has a gap.
- R2 retries also cause R1 gaps: in the worst case R2 takes about 200 minutes a day (about 40 without retries), and R1 falls to about one row in 55 minutes inside the window.
- The install swap is two renames; a tick that starts between them fails to start, and the next tick runs normally.
- A night the host sleeps from before the window until after the next midnight is not reported as a skipped R2 or R2b.
- A SIGTERM between the R3 runner's start and its trap line exits without forwarding; launchd's group kill or the next tick's orphan reap covers it.
- If writing `timer-state/r3-first-due` fails, a stamp-less overdue skip stays silent.
- An empty start time in a pgid file (`ps` failed at start) is logged as "leader gone" and nothing is signalled.
- A descendant that calls `setsid` leaves the R3 group and is not reached; the busy gate requires both daemons up so the shims do not start one.
