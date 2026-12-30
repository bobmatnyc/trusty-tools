# Perf-monitoring launchd timer

`com.trusty.perf-monitoring` is a macOS launchd job that samples trusty process memory, runs the daily daemon samplers and drift checks, and records each result in one status file (#12742). The header of `scripts/perf_timer.sh` is the full contract; this page is the summary.

## Files

| File | Role |
|---|---|
| `scripts/perf_timer.sh` | Dispatcher: configuration, clocks, the tick |
| `scripts/lib/perf_timer_gate.sh` | Time bounds, process-group kill, tick lock, R3 busy gate |
| `scripts/lib/perf_timer_status.sh` | Status writes, log trimming, output pruning |
| `scripts/lib/perf_timer_wt.sh` | Daily update of the timer checkout |
| `scripts/lib/perf_timer_health.sh` | Tick checks: overdue results, health checks, alerts; their repeat in a long tick |
| `scripts/perf_health_checks.py` | Memory and Search health checks: the `tick`, `init`, `pause` and `resume` commands |
| `scripts/perf_health_data.json` | The calls, checks and limits of the health checks |
| `scripts/lib/perf_health_calls.py` | Bounded read-only calls of the health checks |
| `scripts/lib/perf_health_rules.py` | Grading of the replies, validation of the data file |
| `scripts/lib/perf_health_state.py` | Health state file, alert rule and pause |
| `scripts/perf_alert_deliver.py` | Sends due alerts to the Architect inbox, once each |
| `scripts/lib/perf_timer_routines.sh` | R1, R2, R2b, R3 |
| `scripts/perf_proc_mem_sample.py` | R1 sampler |
| `scripts/lib/perf_proc_footprint.py` | Physical footprint of a process, for R1 and the health checks |
| `scripts/perf_timer_selftest.sh` | Self-test (temp dirs and stubs only) |
| `scripts/perf_timer_install.sh` | Installs the copy launchd runs and renders the plist |
| `scripts/perf_timer_install_selftest.sh` | Installer self-test |
| `scripts/launchd/com.trusty.perf-monitoring.plist` | launchd template |

## Where the code comes from

- **Install copy** (`.trusty-mpm/perf/timer-bin/`, written by `perf_timer_install.sh`): the dispatcher, `lib/`, the R1 sampler, the alert delivery and the self-test, taken from one commit; `SOURCE_COMMIT` holds its sha. launchd runs only this copy, with `PERF_REPO_ROOT` set to the main checkout. It changes only when someone reinstalls.
- **Timer checkout** (a detached worktree of `origin/main`, updated daily: the one `.trusty-mpm/perf/timer-checkouts/current` names, else the hand-made `.trusty-mpm/perf/timer-checkout/`): `perf_health_checks.py` with its libs and data file, the R2, R2b and R3 scripts (`perf_sampler.sh`, `drift_test_mem_search.py` and its libs), `perf_status_write.sh` and `testdata/`.
- **Main checkout**: the cwd of every routine and the home of `.trusty-mpm/perf/`. No timer code runs from it, except the status writer when the worktree is missing.

## Schedule and routines

One tick every 15 minutes (`StartInterval 900`, `RunAtLoad false`). Every routine runs in the foreground of the tick, under one lock.

- **Tick checks**, first in every tick, at any load (#14231): overdue results, `scripts/perf_health_checks.py tick` (limit 180 s), alert delivery, then R1. While a longer routine runs, launchd starts no second tick, so the running tick repeats these checks every 15 minutes in the background.
- **R1**, every tick: `perf_proc_mem_sample.py` reads `launchctl list`, `ps`, swap, memory pressure and `vm_stat`, and appends one row. Read-only. Limit 300 s.
- **R2**, once a day in the 03:00-06:59 local window: `scripts/perf_sampler.sh --tool memory`, then `--tool search`. It calls only allowlisted read methods on the daemon sockets. It runs at any load and records it; a reply after more than 5 s fails that day's sample, also under load. Each run samples for 1020 s; one call may wait 60 s for its reply, so a run takes about 1085 s plus the last sample's time outside its calls. Limit 1200 s per tool. Each tool runs once a day, whatever its result; only an attempt killed with its tick is tried again on the next tick in the window, in its own directory. If the window closes with no completed run, one final status is `failed` with the number of attempts, or `skipped` when there was none. An incomplete sample is never a result.
- **R2b**, once a day at any hour, behind the busy gate: `scripts/drift_test_mem_search.py --lanes search` against `testdata/drift/mem-search/baseline.json`. Read-only. Limit 900 s. `alert` when a search lane has recall@10 under 0.70 or more than 10% degraded answers; other findings are `warn`.
- **R3**, 14 days after its last start, behind the busy gate: `scripts/drift_test_mem_search.py --dream`. It writes and then deletes `drift-*-test-*` palaces on the live trusty-memory daemon. Limit 3600 s. With no start stamp, R3 is due at the first idle tick.

Before R2, once a day, the timer updates its checkout (limit 600 s): `git fetch`, a new sparse worktree of `origin/main` (root files, `scripts/`, `testdata/`) under `timer-checkouts/`, then one rename of the file `timer-checkouts/current`. An update killed at any moment leaves the old checkout or the new one in use. The next update removes a half-built one and clean old ones. A checkout with local changes gives `timer-checkout alert` (`failed` when the update failed too, which does not count as a result) and is never changed or removed; remove it with `git worktree remove` after a look at its changes. R2, R2b and R3 take their scripts and test data from the checkout in use, never from the main checkout. Without one they write `failed` and run nothing.

## Overdue results and alerts

`status.json` holds `stale-results`: `alert` when the newest result (`ok`, `warn` or `alert`) of `health-checks` or `proc-mem` is older than 60 minutes, or that of a daily run (`sampler-memory`, `sampler-search`, `drift-daily`, `timer-checkout`) older than 36 hours.

One line goes to the Architect inbox per change of state (`trusty-architect-inbox notify`, kind `blocker` when something goes bad, `fyi` when it recovers), never per tick. Sources: the health checks, an overdue result, drift recall or degraded answers past the limit, a dirty checkout, and health checks that are missing or fail. An alert names at most one product. When the health checks do not run, or `health-checks` or `proc-mem` is overdue, Trusty Memory and Trusty Search each get their own alert and their own recovery. Alerts about the timer itself (a dirty or overdue checkout, the state file or the pause of the health checks) name neither. The reason given to `pause` stays in `pause.json` and reaches no alert. All go through `timer-state/health/alerts-due.jsonl`. A failed send stays due for the next tick; later messages of the same check wait behind it, those of other checks do not. After a kill between a send and its record, the next run looks for the alert's id in the inbox file and sends again only if it is not there. `alert-delivery` in `status.json` is `failed` when a send fails or the command or the inbox location is missing.

## Health checks

`scripts/perf_health_data.json` lists every call, check and limit, and what is not checked and why. The calls go to the daemon sockets. No trusty CLI is run, because the CLI starts a daemon that is down; a stopped daemon is reported as `unreachable`. The summary line in `status.json` has one field each for `memory`, `search` and `engine` (the script itself).

- **The checks query one Search index (`trusty-tools-4e2cf878`) every 15 minutes, so that index never becomes idle.** Anything the daemon does for an idle index does not happen to this one, and its memory is part of every Search footprint recorded here.
- Each degraded flag of Search is its own check (`search.flag.*`), so a lasting one does not hide a new one. `results_may_be_stale` is not checked: it is true after every pull until the next reindex or reconcile.
- `search.freshness` compares the corpus file's time (`meta.last_indexed` of a query) with the newest commit of the main checkout that touches `crates/*/src/*.rs`. A file-watcher update moves that time, and so does a daemon start, so a stale index can look fresh for 24 h after a start.
- `search.chunks` stays bad until the count is back within 10% of the count before the loss. After a deliberate removal, accept the new count between two ticks: delete `search.chunks` from `series` and from `checks` in `timer-state/health/state.json`.
- The memory counts are recorded as `warn` and never send an alert.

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
- `health-initialized`: the health checks ran their `init` here. Delete it only for a deliberate fresh start, together with `timer-state/health/`; with it present, a missing health state file is an alert
- `status.json`, through `scripts/perf_status_write.sh`
- `timer-state/` (lock, day stamps, `result-<tool>` times, R3 start stamp, group pid files, `health/` with `alerts-due.jsonl` and `alerts-sent.jsonl`)
- `proc-mem/<YYYY-MM>.ndjson` and `proc-mem/findings.ndjson` (R1; newest 6 months kept)
- `<tool>/sampler/timer-<UTC>/` (R2), `drift-daily/` (R2b), `drift-checkup/` (R3); removed after 90 days
- `timer-checkout/` and `timer-checkouts/`, the detached worktrees; `timer-bin/` and `timer-bin.prev/`, the install copy and the previous one

R3 also appends to `~/.trusty-tools/drift/mem-search/runs.jsonl`.

## Process footprint history

R1 also reads the physical footprint and its lifetime peak of every trusty process, through `scripts/lib/perf_proc_footprint.py` (`proc_pid_rusage`, `proc_pidinfo`; the processes are not paused). RSS counts shared pages, so it cannot show the growth of one process. No R1 rule reads these values yet. The health checks grade the two daemons by the same counter (`search.footprint`, `memory.footprint`) and never run `footprint(1)`, which can pause the process it reads.

- `proc-mem/<YYYY-MM>.ndjson`: a process row has `footprint_kb` and `footprint_peak_kb`; a shim total row has the sum in `footprint_kb`.
- `proc-mem/shims-<YYYY-MM-DD>.ndjson` (UTC day; newest 14 files kept): one row per shim process per tick, with `ts`, `role`, `pid`, `start_s` (epoch seconds), `ppid`, `footprint_kb`, `footprint_peak_kb` and `rss_kb`. Follow one shim by `pid` plus `start_s`, because pids are reused.
- A value that cannot be read is `null`. The role row counts the reasons in `footprint_missing`: `gone`, `denied`, `reused`, `no_counter`, `error`. A total with this field is the sum of the processes that were read.

## Install and upgrade

1. Create the timer worktree once, from the main checkout: `git worktree add --detach .trusty-mpm/perf/timer-checkout origin/main`.
2. Tell the timer where the Architect inbox is: write that directory's absolute path as the only line of `.trusty-mpm/perf/architect-inbox-dir` (not committed). Without it no alert can be delivered, so the installer refuses: it prints an error, exits 1 and changes nothing.
3. From a clean checkout at the commit to install (the main checkout or any worktree), run:

   ```bash
   scripts/perf_timer_install.sh --plist-out "$TMPDIR/com.trusty.perf-monitoring.plist"
   plutil -lint "$TMPDIR/com.trusty.perf-monitoring.plist"
   ```

   The script copies the timer files from that commit into `<main checkout>/.trusty-mpm/perf/timer-bin` (a temp dir, then a rename; the old copy becomes `timer-bin.prev`), records the sha in `SOURCE_COMMIT`, and renders the plist (`__REPO__` = main checkout, `__BIN__` = install dir). `--repo` and `--dest` override both. It never runs `launchctl` and never writes `~/Library/LaunchAgents`; it prints those steps.
4. Optional: to delay the first R3 by 14 days, write `date +%s` to `.trusty-mpm/perf/timer-state/r3-last`.
5. Operator: copy the rendered plist to `~/Library/LaunchAgents/` and run the printed `launchctl bootout` and `launchctl bootstrap gui/$(id -u) ...` commands.
6. Verify: `launchctl print gui/$(id -u)/com.trusty.perf-monitoring` shows `run interval = 900`. After the first tick, `timer.log` holds an R1 line and `status.json` is updated.

An upgrade is step 3 alone: the next tick runs the new copy. If the timer checkout has no health script yet, the first tick writes `health-checks skipped`, sends no alert and updates the checkout. A script still missing on the next tick is an alert. Re-bootstrap only when the plist changed.

## Rollback

1. To return to the previous code: `mv timer-bin timer-bin.bad && mv timer-bin.prev timer-bin` inside `.trusty-mpm/perf/`, between ticks.
2. To stop the job: `launchctl bootout gui/$(id -u)/com.trusty.perf-monitoring`. A running R2b or R3 group stops within about 25 s.
3. If `timer-state/r3.pgid` or `r2b.pgid` still exists, check the leader with `ps -o pid,lstart -p <pgid>` against the recorded start time, then `kill -KILL -<pgid>`.
4. Remove the plist from `~/Library/LaunchAgents/`.
5. Left-over `drift-*-test-*` palaces: the next R3 run removes those older than 1 h; otherwise delete them by hand.
6. Optional: remove `timer-bin/` and `git worktree remove .trusty-mpm/perf/timer-checkout`. The data under `.trusty-mpm/perf/` stays.

## Test

`./scripts/perf_timer_selftest.sh` runs every case in temp dirs with fake clocks, stub routines and temp git repos; it starts no daemon and runs no drift test. `python3 -m unittest discover -s scripts/tests -p 'test_perf_health_checks.py'` covers the health checks against fake daemons. `./scripts/perf_proc_mem_sample.py --selftest` covers the R1 parsers and rules. `./scripts/perf_timer_install_selftest.sh` installs from a temp repo and runs the copy. The dispatcher's `--dry-run-health`, `--dry-run-r3`, `--dry-run-r2b`, `--dry-run-r2` and `--dry-run-wt` modes run one path against a `PERF_DIR` with stubs.

## Accepted gaps

- A stopped timer cannot report itself; something else has to watch it.
- A daily run that has no result yet counts from the first tick that looks for it, so its first overdue alert comes 36 h after the install.
- The install swap is two renames; a tick that starts between them fails to start, and the next tick runs normally.
- A night the host sleeps from before the window until after the next midnight is not reported as a skipped R2; it shows as an overdue result after 36 h.
- A SIGTERM between the R3 runner's start and its trap line exits without forwarding; launchd's group kill or the next tick's orphan reap covers it.
- If writing `timer-state/r3-first-due` fails, a stamp-less overdue skip stays silent.
- An empty start time in a pgid file (`ps` failed at start) is logged as "leader gone" and nothing is signalled.
- A descendant that calls `setsid` leaves the R3 group and is not reached; the busy gate requires both daemons up so the shims do not start one.
