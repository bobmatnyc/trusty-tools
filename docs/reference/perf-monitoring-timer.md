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
| `scripts/launchd/com.trusty.perf-monitoring.plist` | launchd template |

## Schedule and routines

One tick every 15 minutes (`StartInterval 900`, `RunAtLoad false`). Every routine runs in the foreground of the tick, under one lock.

- **R1**, every tick: `perf_proc_mem_sample.py` reads `launchctl list`, `ps`, swap, memory pressure and `vm_stat`, and appends one row. Read-only. Limit 300 s.
- **R2**, once a day in the 03:00-06:59 local window: `scripts/perf_sampler.sh --tool memory`, then `--tool search`. It calls only allowlisted read methods on the daemon sockets. Limit 1200 s per tool. A sampler exit 30 (host load too high) is a busy skip, retried on the next tick in the window.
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

Everything goes under `<repo>/.trusty-mpm/perf/` (gitignored; `PERF_DIR` overrides it):

- `timer.log` (trimmed to 2000 lines over 1 MiB), `timer-launchd.log` (cleared over 64 KiB)
- `status.json`, through `scripts/perf_status_write.sh`
- `timer-state/` (lock, day stamps, R3 start stamp, group pid files)
- `proc-mem/<YYYY-MM>.ndjson` and `proc-mem/findings.ndjson` (R1; newest 6 months kept)
- `<tool>/sampler/timer-<UTC>/` (R2), `drift-daily/` (R2b), `drift-checkup/` (R3); removed after 90 days
- `timer-checkout/`, the detached worktree

R3 also appends to `~/.trusty-tools/drift/mem-search/runs.jsonl`.

## Install

1. Create the timer worktree from the main checkout: `git worktree add --detach .trusty-mpm/perf/timer-checkout origin/main`.
2. Render the template:

   ```bash
   repo="$(git rev-parse --show-toplevel)"
   sed "s|__REPO__|$repo|g" scripts/launchd/com.trusty.perf-monitoring.plist \
     >"${TMPDIR:-/tmp}/com.trusty.perf-monitoring.plist"
   plutil -lint "${TMPDIR:-/tmp}/com.trusty.perf-monitoring.plist"
   ```

3. Optional: to delay the first R3 by 14 days, write `date +%s` to `.trusty-mpm/perf/timer-state/r3-last`.
4. Copy the rendered file to `~/Library/LaunchAgents/` and run `launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/com.trusty.perf-monitoring.plist`.
5. Verify: `launchctl print gui/$(id -u)/com.trusty.perf-monitoring` shows `run interval = 900`. After the first tick, `timer.log` holds an R1 line and `status.json` is updated.

## Rollback

1. `launchctl bootout gui/$(id -u)/com.trusty.perf-monitoring`. A running R2b or R3 group stops within about 25 s.
2. If `timer-state/r3.pgid` or `r2b.pgid` still exists, check the leader with `ps -o pid,lstart -p <pgid>` against the recorded start time, then `kill -KILL -<pgid>`.
3. Remove the plist from `~/Library/LaunchAgents/`.
4. Left-over `drift-*-test-*` palaces: the next R3 run removes those older than 1 h; otherwise delete them by hand.
5. Optional: `git worktree remove .trusty-mpm/perf/timer-checkout`. The data under `.trusty-mpm/perf/` stays.

## Test

`./scripts/perf_timer_selftest.sh` runs every case in temp dirs with fake clocks, stub routines and temp git repos; it starts no daemon and runs no drift test. `./scripts/perf_proc_mem_sample.py --selftest` covers the R1 parsers and rules. The dispatcher's `--dry-run-r3`, `--dry-run-r2b`, `--dry-run-r2` and `--dry-run-wt` modes run one path against a `PERF_DIR` with stubs.

## Accepted gaps

- While R3 runs (up to an hour), other ticks are skipped, so R1 has a gap.
- A night the host sleeps from before the window until after the next midnight is not reported as a skipped R2 or R2b.
- A SIGTERM between the R3 runner's start and its trap line exits without forwarding; launchd's group kill or the next tick's orphan reap covers it.
- If writing `timer-state/r3-first-due` fails, a stamp-less overdue skip stays silent.
- An empty start time in a pgid file (`ps` failed at start) is logged as "leader gone" and nothing is signalled.
- A descendant that calls `setsid` leaves the R3 group and is not reached; the busy gate requires both daemons up so the shims do not start one.
