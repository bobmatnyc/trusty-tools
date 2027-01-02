#!/usr/bin/env bash
#
# perf_timer.sh - entry point of the com.trusty.perf-monitoring launchd job
# (runs every 15 minutes). Dispatches the tick checks and three routines under
# one lock. R1 and R2 are read-only; R3 writes to the live trusty-memory
# daemon. The two-week checkup runs unattended on this timer behind a
# busy-machine check.
#
# Tick checks (lib/perf_timer_health.sh, #14231), first in every tick, at any
#   load: overdue results (stale-results: tick checks 60 min, daily runs 36 h),
#   scripts/perf_health_checks.py from the timer checkout (health-checks; exit
#   0 ok, 10 warn, 11 alert, other or missing failed; its `init` runs once per
#   installation, recorded in <perf dir>/health-initialized), alert delivery
#   (alert-delivery), then R1. launchd starts no second instance of a running
#   job, so while the longer routines run a background subshell of the tick
#   repeats the tick checks every TICK_S (900).
#   Alert delivery: one line per change of state, never per tick, naming at
#   most one product (a fault that hides both gives one line for each), from
#   timer-state/health/alerts-due.jsonl (see perf_alert_deliver.py) through
#   `trusty-architect-inbox notify`. The command is ARCHITECT_INBOX_BIN, else
#   R3_BIN_DIR/trusty-architect-inbox (a dry run has no default). The inbox
#   directory is ARCHITECT_INBOX_DIR, else the first line of the uncommitted
#   file <perf dir>/architect-inbox-dir.
#
# Routines:
#   R1  perf_proc_mem_sample.py   every tick. Reads: `launchctl list`,
#       `ps -axo pid,rss,etime,command`, `sysctl vm.swapusage`,
#       `sysctl -n kern.memorystatus_vm_pressure_level`, `memory_pressure -Q`,
#       `vm_stat`, proc_pid_rusage and proc_pidinfo of trusty processes
#       (lib/perf_proc_footprint.py), and its own proc-mem/ history. Each command has a 30 s
#       timeout; the whole run is bounded at R1_LIMIT_S (300).
#   R2  scripts/perf_sampler.sh   once per local day, in the 03:00-06:59
#       window (R2_FIRST_HOUR..R2_LAST_HOUR), as `--tool memory` then
#       `--tool search`, each with --duration-s 1020 and a hard wall-clock
#       limit of R2_LIMIT_S (1200 s = 20 min). Over the limit the worker and
#       its descendants are terminated (see "Bounded runs"). What R2 calls
#       (verified at scripts/perf_sampler.sh, the `rpc` allowlist):
#         daemon socket, JSON-RPC (perl client), only these methods:
#           memory.status, tools/call console_metrics (exact empty args),
#           search.health, search.indexes.list {details:true}
#         any other method returns before sending (exit 3 path).
#       Local reads: sysctl vm.loadavg / hw.memsize / machdep.cpu.brand_string,
#       sw_vers, `ps -o rss= / comm= -p`, `lsof -t <socket>`, the socket's
#       daemon.lock (first 32 bytes), `git rev-parse HEAD`, `git check-ignore`,
#       jq, awk, date, mktemp. It starts no daemon (a missing socket is a
#       `failed` sample) and sends no recall, search query or write. Whether a
#       daemon does lazy work on memory.status or search.health is not
#       verified.
#       It runs at any load and records it (#14231). The timer never passes
#       --load-stop, so the sampler does not stop on load; an exit 30 or 31
#       would be `failed`, because partial data is not a result.
#       Retry (#10210): a tool is tried on every tick in the window until a run
#       ends; that day is then over for it, whatever the exit (ok, a failure
#       and a timeout all count). Only an attempt killed with its tick is
#       tried again. Each attempt has its own output dir.
#       Each tool is tracked on its own: timer-state/r2-done-<tool> holds the
#       day it was done; r2-try-<tool> holds today's attempts. r2-day is
#       stamped once both tools are done (or on missing binaries or worktree).
#       The first tick after the window writes one final sampler-<tool> status
#       per tool not done, once (timer-state/r2-missed-<tool>): `failed` with
#       the number of attempts when every attempt was killed. With no attempt
#       it is `skipped` "no tick in window", only on a day after
#       timer-state/r2-since (first tick seen, so the install day is not a
#       false miss). A night asleep past midnight shows as an overdue result.
#       Failed state writes: r2-try before a run -> `failed`, no run; r2-done
#       -> r2-try marks the tool done; r2-missed -> the final status is
#       `failed` and repeats each tick.
#   R2b scripts/drift_test_mem_search.py --lanes search   (daily drift),
#       once per local day at any hour, after R2, behind R3's busy gate. Read-only: the search lane uses the
#       trusty-search stdio shim with the default tool allowlist (search,
#       index_status; drift_mem_core.py ALLOWED_TOOLS, enforced in Mcp.call);
#       no trusty-memory client is started. Graded against the committed
#       2026-11-16 baseline, testdata/drift/mem-search/baseline.json, passed
#       with --baseline; rows go to drift-daily/runs.jsonl (--results), not
#       the shared ~/.trusty-tools runs.jsonl. Limit R2B_LIMIT_S (900) with
#       R3's group stop (SIGINT to the leader, TERM, KILL). timer-state/r2b-day
#       is written when it starts, so it runs at most once a day. A busy skip
#       retries on the next tick; a day without a run shows as an overdue
#       result with the last busy reason. Verdict: alert when a search lane of
#       the new runs.jsonl row has recall@10 under 0.70 or a degraded share
#       over 10 %, naming it; failed with no new row. Else exit 0 ok, 2 findings -> warn
#       (#12374: the script exits 2 on search-lane latency findings too),
#       2 with `refused:` in the run log (broken install.toml) -> failed,
#       other -> failed.
#   R3  scripts/drift_test_mem_search.py --dream   (two-week checkup), when
#       due and the machine is idle; runs after R1 and R2 in the same tick.
#       Due: R3_PERIOD_S (14 days) after the epoch in timer-state/r3-last,
#       or at once when that stamp is missing, unparseable or more than a day
#       in the future. The stamp is written when R3 starts (not on a skip),
#       so a busy or asleep machine runs it at the first idle tick after it
#       falls due, and a failed run is not retried every tick.
#       Busy gate (fails closed: an unreadable value counts as busy), all of:
#         L1 and L5 load each <= R3_MAX_LOAD_PCT (75) % of hw.logicalcpu;
#         `memory_pressure -Q` free percentage >= R3_MIN_FREE_PCT (30);
#         kern.memorystatus_vm_pressure_level = 1 (normal);
#         `pmset -g ps` reports AC Power;
#         launchd jobs com.trusty.memory and com.trusty.search each have a
#         pid (the stdio shims the test spawns would otherwise start or
#         kickstart a daemon).
#       Busy: R3 is skipped, the measured values are logged, nothing is
#       stamped, and the next tick tries again. status.json is not written
#       while R3 is less than R3_OVERDUE_S (14 days + 1 day) past its last
#       start (or, with no valid stamp, less than a day past the first tick
#       that found it due, timer-state/r3-first-due). Past that, each busy
#       skip writes drift-checkup `skipped` naming "overdue" and the busy
#       reason, so the status file's skipped_streak alerts.
#       Before R3 starts, drift-checkup is set to `failed` "started <log>; no
#       result recorded"; the real verdict overwrites it, so a run that dies
#       mid-way cannot leave an older `ok`. A stamp that cannot be written is
#       a `failed` status and R3 does not run.
#       Stop: on timeout or SIGTERM the runner sends SIGINT to the R3 leader
#       only (Python runs its finally blocks and deletes its test palaces;
#       the MCP shim children must stay up for that), waits R3_INT_GRACE_S
#       (10), sends TERM to the group, waits R3_GRACE_S (10), then KILLs the
#       group: at most about 25 s, inside the plist's ExitTimeOut (30). The
#       dispatcher waits on the runner in the background, so a SIGTERM that
#       launchd sends to bash alone is forwarded to the runner.
#       Run: `python3 -I scripts/drift_test_mem_search.py --dream` from the
#       repo root, PATH prefixed with R3_BIN_DIR (~/.cargo/bin, where
#       trusty-memory and trusty-search live) for that command only, in its
#       own process group (group_run), wall-clock limit R3_LIMIT_S (3600).
#       Output goes to drift-checkup/timer-<UTC stamp>.log. What it writes:
#       it seeds, recalls, dreams and deletes guarded `drift-*-test-*`
#       palaces on the live memory daemon, and appends to
#       ~/.trusty-tools/drift/mem-search/runs.jsonl. It never changes a
#       daemon config or restarts a daemon; search is read-only tools.
#       Exit: 0 ok, 2 findings (or a refused install.toml) -> warn,
#       3 aborted unrecorded -> failed, 124 timeout -> failed.
#
# Scripts: every R2, R2b and R3 scripts/ and testdata/ path
#   comes from TIMER_CHECKOUT, a detached worktree of origin/main: the one
#   <repo>/.trusty-mpm/perf/timer-checkouts/current names, else the first,
#   hand-made .trusty-mpm/perf/timer-checkout; never
#   from the main checkout, which is a detached HEAD the timer cannot move.
#   The cwd of every routine stays the main checkout (the plist
#   WorkingDirectory); only script paths change. Path derivation:
#   perf_sampler.sh and perf_status_write.sh take REPO_ROOT from
#   their own location and are given --out-dir / --status-file explicitly;
#   drift_test_mem_search.py takes golden.public.json, baseline.json and
#   lib/ from its own location (HERE), golden.private.json and runs.jsonl
#   from install paths, and starts its MCP shims with cwd=/tmp
#   (drift_mem_core.py:52, drift_mem_dream.py:59,66), so no script reads
#   the timer's cwd. R1 (perf_proc_mem_sample.py) lives beside this file.
#   Missing worktree: R2, R2b and R3 log an error, write `failed` and run
#   nothing. The status writer itself comes from the worktree; when that is
#   missing it alone falls back to the main checkout's copy (logged), since
#   otherwise no `failed` status could be written at all.
#   perf_alert_deliver.py also lives beside this file.
#   Refresh: once per local day, before R2: fetch, build a new sparse worktree
#   under timer-checkouts/, then switch with one rename, so a kill leaves the
#   old checkout or the new one (lib/perf_timer_wt.sh, #14231). Bounded at
#   WT_REFRESH_S (600). Failure logs and writes `timer-checkout failed`;
#   routines then use the previous commit. A checkout with local changes gives
#   `timer-checkout alert` and is kept as it is. R2, R2b and R3 log the commit.
#
# Writes: <repo>/.trusty-mpm/perf/{timer.log, timer-launchd.log,
#   status.json (via scripts/perf_status_write.sh), timer-state/,
#   proc-mem/*.ndjson (R1), <tool>/sampler/timer-<UTC stamp>/ (R2),
#   drift-checkup/timer-<UTC stamp>.log (R3), drift-daily/{runs.jsonl,
#   timer-<UTC stamp>.log} (R2b)}. PERF_DIR replaces the
#   <repo>/.trusty-mpm/perf prefix.
#   Output caps: proc-mem/<YYYY-MM>.ndjson keeps the newest PRUNE_MONTHS (6)
#   months, proc-mem/shims-<YYYY-MM-DD>.ndjson the newest PRUNE_SHIM_DAYS (14)
#   days; findings.ndjson keeps the last FINDINGS_KEEP_LINES (2000) lines
#   once over FINDINGS_MAX_BYTES (1 MiB); <tool>/sampler/timer-* dirs older
#   than PRUNE_SAMPLER_DAYS (90) are removed (only that prefix, only this
#   job's dirs), and so are drift-checkup/timer-*.log files; timer.log keeps
#   LOG_KEEP_LINES (2000) lines over LOG_MAX_BYTES (1 MiB).
#
# Signals: the job never signals a process it did not start. The only
# processes terminated are the descendants of one R1/R2 command that ran past
# its limit (bounded_run, below) and the process group of one R3 run
# (group_run, below): on timeout, on SIGTERM to the runner, or for members
# left behind after a normal exit. R3's group escapes launchd's own group
# kill, so group_run records "pgid start-time" in timer-state/r3.pgid; if a
# runner dies without clearing it, the next tick signals that group only
# while its leader is alive with the recorded start time. No daemon, launchd
# job or other process is touched. It never installs, restarts or
# reconfigures anything or runs cargo.
#
# Lock (one per tick, $STATE/tick.lock/owner = pid, process start time, boot
# time, epoch). Stale and cleared when: the boot time differs (reboot), the
# pid is gone, the pid's start time differs (pid reused), the lock is older
# than LOCK_MAX_AGE_S (the limits of every step + 900 s margin), or
# the dir has no owner file after 2 minutes. There is no unbounded wait.
# While R3 runs (up to an hour) there is no other tick; see "Tick checks".
#
# Log files: the dispatcher redirects its own output with `>>` (O_APPEND) to
# timer.log and truncates it in place. launchd's StandardOut/ErrorPath point
# at a different file, timer-launchd.log, which only sees output from before
# the redirect; whether launchd opens it O_APPEND is unknown, so it is capped
# by truncation at 64 KiB and a post-truncation NUL gap there is harmless.
#
# Env (all optional): PERF_REPO_ROOT, PERF_DIR, R2_FIRST_HOUR (3),
#   R2_LAST_HOUR (6), R1_LIMIT_S (300), R2_LIMIT_S (1200), R3_LIMIT_S (3600),
#   R3_BIN_DIR ($HOME/.cargo/bin), R3_INT_GRACE_S (10), R3_GRACE_S (10),
#   R2B_LIMIT_S (900),
#   LOG_MAX_BYTES, LOG_KEEP_LINES,
#   PRUNE_MONTHS, PRUNE_SHIM_DAYS, PRUNE_SAMPLER_DAYS, FINDINGS_MAX_BYTES, FINDINGS_KEEP_LINES.
#   The busy thresholds and R3_PERIOD_S are constants at the top, not env.
#
# Layout (#12742): this file holds the header, configuration, clocks and the
#   main tick; lib/perf_timer_health.sh (tick checks, alerts),
#   lib/perf_timer_gate.sh (bounds, group kill, lock, busy gate),
#   lib/perf_timer_status.sh (status, logs, pruning), lib/perf_timer_wt.sh
#   (worktree refresh) and lib/perf_timer_routines.sh (R1, R2, R2b, R3) are
#   sourced. Install, schedule and rollback: docs/reference/perf-monitoring-timer.md.
#   launchd runs an install copy (scripts/perf_timer_install.sh) with
#   PERF_REPO_ROOT set; REPO is derived by walking up only when it is unset.
#
# Test: `perf_timer_selftest.sh` (temp dir; fake pid, old boot time, due
#   logic, busy gate, bound, group kill; runs no routine). Also `bash -n`,
#   the shellcheck lint, `perf_proc_mem_sample.py --selftest`.
#   `perf_timer.sh --selftest` runs the same file.
# Dry run: `--dry-run-health` (PERF_DIR, PERF_WT) runs the overdue check, the
#   health checks and the alert delivery. `PERF_DIR=<tmp> R3_STUB=<executable> perf_timer.sh --dry-run-r3`
#   runs only the R3 path (orphan check, due check, busy gate, stub run,
#   status write) against <tmp>; it refuses to start without both variables
#   and never runs the drift test. R3_FAKE_PROBE="ncpu=.. l1=.. l5=..
#   free_pct=.. level=.. power=.. memory_pid=.. search_pid=.." replaces the
#   measured gate inputs, in this mode only.
#   `--dry-run-r2b` is the same for R2b, with R2B_STUB; R2B_FAKE_HOUR and
#   R2B_FAKE_DAY replace the local clock in that mode only.
#   `--dry-run-r2b` also runs without R2B_STUB when PERF_WT is set: then the
#   real R2b command is built from that worktree (tests point it at a temp
#   repo). `--dry-run-wt` (PERF_DIR, PERF_WT) runs only the daily refresh.
#   `--dry-run-r2` runs the R2 then the R2b steps of a tick against PERF_DIR,
#   with R2_STUB in place of scripts/perf_sampler.sh and R2B_STUB for R2b
#   (both required); the same fake clock and probe apply.
#
# Portability: bash 3.2 (macOS); needs python3, jq (perf_status_write.sh).

# shellcheck source-path=SCRIPTDIR
set -u

# R3 busy gate and cadence (constants, not env).
R3_MAX_LOAD_PCT=75  # L1 and L5 each <= 75% of logical CPUs: cap 12 on a 16-core host
R3_MIN_FREE_PCT=30  # memory_pressure free percentage; matches R1 rule D warn
R3_PERIOD_S=1209600 # 14 days
R3_OVERDUE_S=$((R3_PERIOD_S + 86400)) # busy skips past this write `skipped`

SELF_PATH="${BASH_SOURCE[0]}"
HERE="$(cd "$(dirname "$SELF_PATH")" && pwd)"
MODE="${1:-}"

find_repo() {
	if [ -n "${PERF_REPO_ROOT:-}" ]; then
		printf '%s\n' "$PERF_REPO_ROOT"
		return
	fi
	d="$HERE"
	while [ "$d" != "/" ]; do
		if [ -e "$d/.git" ]; then
			printf '%s\n' "$d"
			return
		fi
		d="$(dirname "$d")"
	done
	return 1
}
REPO="$(find_repo)" || {
	echo "perf_timer: repo root not found; set PERF_REPO_ROOT" >&2
	exit 2
}
if [ "$MODE" = "--selftest" ]; then
	PERF="$(mktemp -d "${TMPDIR:-/tmp}/perf_timer_selftest.XXXXXX")/perf"
else
	PERF="${PERF_DIR:-$REPO/.trusty-mpm/perf}"
fi
if [ "$MODE" = "--dry-run-r2" ] && { [ -z "${PERF_DIR:-}" ] || [ -z "${R2_STUB:-}" ] || [ -z "${R2B_STUB:-}" ]; }; then
	echo "perf_timer: --dry-run-r2 needs PERF_DIR, R2_STUB and R2B_STUB" >&2
	exit 2
fi
if [ "$MODE" = "--dry-run-wt" ] && { [ -z "${PERF_DIR:-}" ] || [ -z "${PERF_WT:-}" ]; }; then
	echo "perf_timer: --dry-run-wt needs PERF_DIR and PERF_WT" >&2
	exit 2
fi
if [ "$MODE" = "--dry-run-r2b" ] && { [ -z "${PERF_DIR:-}" ] || { [ -z "${R2B_STUB:-}" ] && [ -z "${PERF_WT:-}" ]; }; }; then
	echo "perf_timer: --dry-run-r2b needs PERF_DIR and R2B_STUB (or PERF_WT)" >&2
	exit 2
fi
if [ "$MODE" = "--dry-run-health" ] && { [ -z "${PERF_DIR:-}" ] || [ -z "${PERF_WT:-}" ]; }; then
	echo "perf_timer: --dry-run-health needs PERF_DIR and PERF_WT" >&2
	exit 2
fi
if [ "$MODE" = "--dry-run-r3" ] && { [ -z "${PERF_DIR:-}" ] || [ -z "${R3_STUB:-}" ]; }; then
	echo "perf_timer: --dry-run-r3 needs PERF_DIR and R3_STUB" >&2
	exit 2
fi
LOG="$PERF/timer.log"
LAUNCHD_LOG="$PERF/timer-launchd.log"
STATE="$PERF/timer-state"
STATUS_FILE="$PERF/status.json"
LOCK="$STATE/tick.lock"
STATUS_LOCK="$STATE/status.lock"
R2_FIRST_HOUR="${R2_FIRST_HOUR:-3}"
R2_LAST_HOUR="${R2_LAST_HOUR:-6}"
R1_LIMIT_S="${R1_LIMIT_S:-300}"
R2_LIMIT_S="${R2_LIMIT_S:-1200}"
# #14646: one call may wait 60 s; 1020 + 65 leaves 115 s of R2_LIMIT_S for the
# last sample's time outside its calls (it was 110 s with a 5 s wait).
R2_DURATION_S="${R2_DURATION_S:-1020}"
R3_LIMIT_S="${R3_LIMIT_S:-3600}"
R2B_LIMIT_S="${R2B_LIMIT_S:-900}"
# Scripts come from a worktree of origin/main, never the main checkout:
# WT_BASE, or the one WT_SETS/current names (wt_resolve sets TIMER_CHECKOUT).
WT_BASE="${PERF_WT:-$REPO/.trusty-mpm/perf/timer-checkout}"
WT_SETS="${WT_BASE}s"
WT_REFRESH_S=600 # a fetch took 33 s and one status of 16,000 files 18 s on a calm host
WT_DIRTY_S=300
R3_BIN_DIR="${R3_BIN_DIR:-$HOME/.cargo/bin}"
# Tick checks (#14231).
TICK_S="${TICK_S:-900}"                     # the plist's StartInterval; ticker period
HEALTH_LIMIT_S="${HEALTH_LIMIT_S:-180}"     # the script bounds itself at 120
HEALTH_SEEN="$PERF/health-initialized"
HEALTH_DATA="${HEALTH_DATA:-scripts/perf_health_data.json}" # inside the timer checkout
# Alert delivery (#14231). A dry run never falls back to the real command.
INBOX_DIR="${ARCHITECT_INBOX_DIR:-}" # else the first line of $PERF/architect-inbox-dir
INBOX_BIN="${ARCHITECT_INBOX_BIN:-}"
[ -n "$INBOX_BIN" ] || [ -n "$MODE" ] || INBOX_BIN="$R3_BIN_DIR/trusty-architect-inbox"
DELIVER_LIMIT_S=120
STALE_TICK_S=3600
STALE_DAILY_S=129600 # 36 h
R3_INT_GRACE_S="${R3_INT_GRACE_S:-10}" # SIGINT-to-TERM (Python finally blocks)
R3_GRACE_S="${R3_GRACE_S:-10}"         # TERM-to-KILL; INT+TERM+5 s fits ExitTimeOut (30)
R3_PGID_FILE="$STATE/r3.pgid"
LOCK_MAX_AGE_S=$((2 * R1_LIMIT_S + 2 * HEALTH_LIMIT_S + 3 * DELIVER_LIMIT_S + 2 * R2_LIMIT_S + R2B_LIMIT_S + R3_LIMIT_S + WT_REFRESH_S + WT_DIRTY_S + 900)) # 10020
LOG_MAX_BYTES="${LOG_MAX_BYTES:-1048576}"
LOG_KEEP_LINES="${LOG_KEEP_LINES:-2000}"
LAUNCHD_LOG_MAX_BYTES=65536
PRUNE_MONTHS="${PRUNE_MONTHS:-6}"
PRUNE_SHIM_DAYS="${PRUNE_SHIM_DAYS:-14}"
PRUNE_SAMPLER_DAYS="${PRUNE_SAMPLER_DAYS:-90}"
FINDINGS_MAX_BYTES="${FINDINGS_MAX_BYTES:-1048576}"
FINDINGS_KEEP_LINES="${FINDINGS_KEEP_LINES:-2000}"
STATUS_WRITE_LIMIT_S="${STATUS_WRITE_LIMIT_S:-60}"
PRUNE_LIMIT_S="${PRUNE_LIMIT_S:-60}"
STATUS_WRITER_FALLBACK=""
STATUS_WRITER_FIXED="${STATUS_WRITER:-}" # set by the caller: wt_resolve keeps it

mkdir -p "$PERF" "$STATE" || exit 2

log() { printf '%s [%s] %s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$1" "$2"; }

# ---- clocks and process identity (overridden by --selftest) ---------------
now_epoch() { date -u +%s; }
local_hour() { date +%H; }
local_day() { date +%Y-%m-%d; }
if [ "$MODE" = "--dry-run-r2b" ] || [ "$MODE" = "--dry-run-r2" ] || [ "$MODE" = "--dry-run-wt" ]; then # fake clock, these modes only
	[ -n "${R2B_FAKE_HOUR:-}" ] && local_hour() { echo "$R2B_FAKE_HOUR"; }
	[ -n "${R2B_FAKE_DAY:-}" ] && local_day() { echo "$R2B_FAKE_DAY"; }
fi
# kern.boottime reads `{ sec = 1700000000, usec = 123456 } <date>`; the boot
# second is the `sec` field. (A greedy `.*sec = ` matches `usec = ` instead.)
parse_boot_sec() { sed -n 's/.*[{ ]sec = \([0-9][0-9]*\).*/\1/p'; }
boot_sec() { sysctl -n kern.boottime 2>/dev/null | parse_boot_sec; }
proc_lstart() { ps -p "$1" -o lstart= 2>/dev/null | sed 's/^ *//;s/ *$//'; }

# ---- libraries (one file per concern) ------------------------------------------
# shellcheck source=lib/perf_timer_gate.sh
. "$HERE/lib/perf_timer_gate.sh"
# shellcheck source=lib/perf_timer_status.sh
. "$HERE/lib/perf_timer_status.sh"
# shellcheck source=lib/perf_timer_wt.sh
. "$HERE/lib/perf_timer_wt.sh"
# shellcheck source=lib/perf_timer_routines.sh
. "$HERE/lib/perf_timer_routines.sh"
# shellcheck source=lib/perf_timer_health.sh
. "$HERE/lib/perf_timer_health.sh"
wt_resolve

# One tick, under the tick lock: the short checks first, then the daily and
# two-week work, with the checks repeated meanwhile (ticker_start).
tick_body() {
	r3_reap_orphan
	reap_orphan "$R2B_PGID_FILE" R2b
	tick_checks
	ticker_start
	prune_bounded
	if wt_refresh_due; then run_wt_refresh; fi
	if r2_due; then run_r2; fi
	r2_window_check
	if r2b_due; then run_r2b; fi
	if r3_due; then run_r3; fi
	ticker_stop
	deliver_alerts # what the daily work found
}

# ---- main ---------------------------------------------------------------------
if [ "$MODE" = "--selftest" ]; then
	# Sourced by perf_timer_selftest.sh: stop after the definitions. Run
	# directly: drop this run's temp dir and hand over to the test file.
	# shellcheck disable=SC2317 # reached when run directly, not sourced
	return 0 2>/dev/null || {
		rm -rf "$(dirname "$PERF")"
		exec "$BASH" "$HERE/perf_timer_selftest.sh"
	}
fi
if [ "$MODE" = "--prune" ]; then # child of prune_bounded; takes no lock
	prune_outputs
	exit 0
fi
if [ "$MODE" = "--wt-refresh" ]; then # child of run_wt_refresh; takes no lock
	# Under launchd nothing can answer a prompt: fail fast instead of waiting.
	export GIT_TERMINAL_PROMPT=0 GIT_SSH_COMMAND="ssh -o BatchMode=yes"
	wt_refresh_steps
	exit $?
fi
if [ "$MODE" = "--wt-dirty" ]; then # child of run_wt_refresh; takes no lock
	wt_dirty_steps
	exit $?
fi
case "$MODE" in '' | --dry-run-health | --dry-run-r3 | --dry-run-r2b | --dry-run-r2 | --dry-run-wt) ;; *)
	echo "usage: perf_timer.sh [--selftest | --dry-run-health | --dry-run-r3 | --dry-run-r2b | --dry-run-r2 | --dry-run-wt]" >&2
	exit 2
	;;
esac

exec >>"$LOG" 2>&1
if ! lock_acquire; then
	log info "previous tick still running; skipped"
	exit 0
fi
trap 'ticker_stop nowait; lock_release' EXIT
trap 'exit 143' TERM INT
[ -n "$STATUS_WRITER_FALLBACK" ] &&
	log warn "status writer: timer-checkout copy missing; using $STATUS_WRITER for status only"
if [ "$MODE" = "--dry-run-wt" ]; then # daily refresh only, against PERF_DIR and PERF_WT
	log info "dry-run-wt start (worktree $TIMER_CHECKOUT, hour $(local_hour), day $(local_day))"
	if wt_refresh_due; then run_wt_refresh; else log info "timer-checkout refresh not due"; fi
	log info "dry-run-wt end"
	exit 0
fi
if [ "$MODE" = "--dry-run-health" ]; then # overdue check and health checks, no R1
	log info "dry-run-health start (worktree $TIMER_CHECKOUT)"
	check_stale
	run_health
	deliver_alerts
	log info "dry-run-health end"
	exit 0
fi
if [ "$MODE" = "--dry-run-r3" ]; then # R3 path only, against PERF_DIR, stub command
	log info "dry-run-r3 start (stub $R3_STUB)"
	r3_reap_orphan
	if r3_due; then run_r3; else log info "R3 not due (last start $(cat "$STATE/r3-last"))"; fi
	log info "dry-run-r3 end"
	exit 0
fi
if [ "$MODE" = "--dry-run-r2" ]; then # R2 then R2b steps of a tick, stubs
	log info "dry-run-r2 start (hour $(local_hour), day $(local_day))"
	if r2_due; then run_r2; else log info "R2 not due"; fi
	r2_window_check
	if r2b_due; then run_r2b; else log info "R2b not due"; fi
	log info "dry-run-r2 end"
	exit 0
fi
if [ "$MODE" = "--dry-run-r2b" ]; then # R2b path only, against PERF_DIR, stub command
	log info "dry-run-r2b start (stub ${R2B_STUB:-none; worktree $TIMER_CHECKOUT}, hour $(local_hour), day $(local_day))"
	reap_orphan "$R2B_PGID_FILE" R2b
	if r2b_due; then run_r2b; else log info "R2b not due"; fi
	log info "dry-run-r2b end"
	exit 0
fi
rotate_logs
log info "tick start"
tick_body
log info "tick end"
exit 0
