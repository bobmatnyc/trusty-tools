#!/usr/bin/env bash
#
# perf_timer_selftest.sh - cases for scripts/perf_timer.sh, the
# com.trusty.perf-monitoring launchd dispatcher (#12742).
#
# Why: the timer runs unattended and signals processes; its lock, due
#   logic, busy gate, bounds and group kill must be proven without running
#   any routine against a live daemon.
# What: sources perf_timer.sh with `--selftest` (definitions only, state in a
#   temp dir), fakes the clocks and process identity, and checks the lock,
#   R2/R3 due logic, the busy gate, bounded_run and group_run kills, orphan
#   reaping, the bounded status write, pruning, the tick order and the overdue
#   check. Black-box cases run the
#   dispatcher's --dry-run-health/-r3/-r2b/-r2/-wt modes against temp dirs with stub
#   commands and temp git repos; R3_SUT, R2B_SUT, R2R_SUT and WT_SUT point
#   them at another copy (a pre-change baseline).
# Test: this IS the test. Run `./scripts/perf_timer_selftest.sh`; it prints
#   one ok/FAIL line per case and `selftest: N failure(s)`.
#
# Portability: bash 3.2 (macOS); needs python3 and git.

# The sourced dispatcher ends in `exit`; shellcheck cannot see that it
# returns early under --selftest, so it calls the rest unreachable.
# shellcheck disable=SC2317,SC2329 source-path=SCRIPTDIR
if [ -z "${BASH_VERSION:-}" ]; then exec bash "$0" "$@"; fi

# shellcheck source=perf_timer.sh
. "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/perf_timer.sh" --selftest

# ---- self-test (temp dir; runs no routine, no sampler) -------------------------
selftest() {
	fails=0
	# Nothing here may reach the real inbox, whatever the caller's environment.
	export ARCHITECT_INBOX_BIN=/nonexistent/inbox ARCHITECT_INBOX_DIR=/nonexistent
	INBOX_BIN=/nonexistent/inbox
	INBOX_DIR=/nonexistent
	check() { # $1 name, rest: command that must succeed
		name="$1"
		shift
		if "$@"; then echo "ok   $name"; else echo "FAIL $name"; fails=$((fails + 1)); fi
	}
	# Fake clocks and process identity.
	FAKE_NOW=2000000000
	FAKE_BOOT=1999000000
	FAKE_HOUR=03
	FAKE_DAY=2033-05-18
	now_epoch() { echo "$FAKE_NOW"; }
	boot_sec() { echo "$FAKE_BOOT"; }
	local_hour() { echo "$FAKE_HOUR"; }
	local_day() { echo "$FAKE_DAY"; }
	real_lstart() { ps -p "$1" -o lstart= 2>/dev/null | sed 's/^ *//;s/ *$//'; }
	proc_lstart() { real_lstart "$1"; }
	set_owner() { # pid lstart boot epoch
		mkdir -p "$LOCK"
		printf 'pid=%s\nlstart=%s\nboot=%s\nepoch=%s\n' "$1" "$2" "$3" "$4" >"$LOCK/owner"
	}
	# shellcheck disable=SC2329 # called through check()
	stale() { [ -n "$(lock_stale_reason)" ]; }
	# shellcheck disable=SC2329 # called through check()
	fresh() { [ -z "$(lock_stale_reason)" ]; }
	me="$$"
	me_ls="$(real_lstart "$me")"

	check "lock: fresh acquire" lock_acquire
	lock_acquire 2>/dev/null && { echo "FAIL second acquire succeeded"; fails=$((fails + 1)); } || echo "ok   lock: second acquire refused"
	check "lock: live owner is not stale" fresh
	set_owner 4000000 "Mon Jan  1 00:00:00 2001" "$FAKE_BOOT" "$FAKE_NOW"
	check "lock: fake dead pid is stale" stale
	set_owner "$me" "$me_ls" 1 "$FAKE_NOW"
	check "lock: fake old boot time is stale" stale
	set_owner "$me" "Mon Jan  1 00:00:00 2001" "$FAKE_BOOT" "$FAKE_NOW"
	check "lock: reused pid (start time differs) is stale" stale
	set_owner "$me" "$me_ls" "$FAKE_BOOT" $((FAKE_NOW - LOCK_MAX_AGE_S - 1))
	check "lock: older than max age is stale" stale
	set_owner "$me" "$me_ls" "$FAKE_BOOT" $((FAKE_NOW - LOCK_MAX_AGE_S + 5))
	check "lock: just inside max age is held" fresh
	rm -f "$LOCK/owner"
	check "lock: no owner file, fresh dir is held" fresh
	touch -t 200001010000 "$LOCK"
	check "lock: no owner file, old dir is stale" stale
	set_owner 4000000 "x" "$FAKE_BOOT" "$FAKE_NOW"
	check "lock: stale lock is cleared and re-acquired" lock_acquire
	check "lock: re-acquired lock records this pid" test "$(owner_field pid)" = "$me"
	lock_release

	rm -f "$STATE/r2-day"
	FAKE_HOUR=02; r2_due && { echo "FAIL r2 due at 02"; fails=$((fails + 1)); } || echo "ok   r2: not due at 02"
	FAKE_HOUR=03; check "r2: due at 03" r2_due
	FAKE_HOUR=06; check "r2: due at 06 (catch-up)" r2_due
	FAKE_HOUR=07; r2_due && { echo "FAIL r2 due at 07"; fails=$((fails + 1)); } || echo "ok   r2: not due at 07"
	FAKE_HOUR=04
	local_day >"$STATE/r2-day"
	r2_due && { echo "FAIL r2 twice a day"; fails=$((fails + 1)); } || echo "ok   r2: not due twice the same day"
	FAKE_DAY=2033-05-19; check "r2: due the next day" r2_due

	# shellcheck disable=SC2329 # called through check()
	not_due() { ! r3_due; }
	rm -f "$STATE/r3-last"
	check "r3: due with no stamp" r3_due
	echo garbage >"$STATE/r3-last"
	check "r3: due with an unparseable stamp" r3_due
	echo $((FAKE_NOW - R3_PERIOD_S + 60)) >"$STATE/r3-last"
	check "r3: not due a minute before 14 days" not_due
	echo $((FAKE_NOW - R3_PERIOD_S)) >"$STATE/r3-last"
	check "r3: due at 14 days" r3_due
	echo $((FAKE_NOW - 40 * 86400)) >"$STATE/r3-last"
	check "r3: overdue (missed during sleep) is due" r3_due
	echo $((FAKE_NOW + 3600)) >"$STATE/r3-last"
	check "r3: stamp an hour ahead (skew) is not due" not_due
	echo $((FAKE_NOW + 2 * 86400)) >"$STATE/r3-last"
	check "r3: stamp two days ahead (clock reset) is due" r3_due

	idle="ncpu=16 l1=3.1 l5=4.0 free_pct=70 level=1 power=AC memory_pid=1 search_pid=2"
	# shellcheck disable=SC2329 # called through check()
	idle_ok() { [ -z "$(r3_busy_reason "$idle")" ]; }
	# shellcheck disable=SC2329 # called through check()
	busy_on() { # $1 key=value replacing the idle one, $2 expected reason fragment
		p="$(printf '%s\n' "$idle" | sed "s/${1%%=*}=[^ ]*/$1/")"
		r="$(r3_busy_reason "$p")"
		case "$r" in *"$2"*) return 0 ;; *) echo "     got: '$r'"; return 1 ;; esac
	}
	check "gate: idle probe passes" idle_ok
	# shellcheck disable=SC2329 # called through check()
	at_cap() { [ -z "$(r3_busy_reason "$(printf '%s\n' "$idle" | sed 's/l1=[^ ]*/l1=12.00/')")" ]; }
	check "gate: L1 at the cap (12.00 on 16) passes" at_cap
	check "gate: L1 over 75% of cores is busy" busy_on l1=12.01 "L1 12.01 > 12"
	check "gate: L5 over 75% of cores is busy" busy_on l5=12.50 "L5 12.50 > 12"
	check "gate: free 29% is busy" busy_on free_pct=29 "free 29% < 30%"
	check "gate: pressure level 2 is busy" busy_on level=2 "pressure level 2"
	check "gate: battery is busy" busy_on power=Battery "power Battery"
	check "gate: memory daemon down is busy" busy_on memory_pid=? "com.trusty.memory not running"
	check "gate: unreadable load is busy" busy_on l5=? "L5 unreadable"
	check "gate: empty probe is busy" test -n "$(r3_busy_reason "")"

	# Group run: on timeout the whole group dies (grandchild included), a
	# bystander survives, the pgid file is cleared.
	sleep 60 &
	by=$!
	gpf="$STATE/gc3.pid"
	start="$(date +%s)"
	# shellcheck disable=SC2016 # $1/$! expand in the child shell
	group_run 2 1 2 "$R3_PGID_FILE" bash -c '(trap "" TERM; exec sleep 63) & echo $! >"$1"; wait' _ "$gpf" 2>/dev/null
	rc=$?
	took=$(($(date +%s) - start))
	check "group: timeout returns 124 (rc=$rc, ${took}s)" test "$rc" -eq 124
	check "group: bounded by limit + grace" test "$took" -lt 20
	# shellcheck disable=SC2016 # $1 expands in the child shell
	check "group: TERM-ignoring member killed" bash -c '! kill -0 "$(cat "$1")" 2>/dev/null' _ "$gpf"
	check "group: bystander survives" kill -0 "$by"
	check "group: pgid file cleared" test ! -e "$R3_PGID_FILE"
	# shellcheck disable=SC2016 # $1/$! expand in the child shell
	group_run 30 1 2 "$R3_PGID_FILE" bash -c '(exec sleep 64) & echo $! >"$1"; exit 2' _ "$gpf" 2>/dev/null
	rc=$?
	check "group: exit code passes through (rc=$rc)" test "$rc" -eq 2
	# shellcheck disable=SC2016 # $1 expands in the child shell
	check "group: member left after a normal exit is swept" bash -c '! kill -0 "$(cat "$1")" 2>/dev/null' _ "$gpf"
	check "group: bystander still survives" kill -0 "$by"
	kill "$by" 2>/dev/null
	# Orphan group from a dead runner: a group leader (setsid, pid = pgid).
	python3 -I -c 'import os, time; os.setsid(); time.sleep(60)' &
	by=$!
	sleep 1
	printf '%s %s\n' "$by" "Mon Jan  1 00:00:00 2001" >"$R3_PGID_FILE"
	r3_reap_orphan >/dev/null
	check "orphan: leader with another start time is not signalled" kill -0 "$by"
	check "orphan: pgid file removed" test ! -e "$R3_PGID_FILE"
	printf '%s %s\n' "$by" "$(real_lstart "$by")" >"$R3_PGID_FILE"
	r3_reap_orphan >/dev/null
	wait "$by" 2>/dev/null
	check "orphan: verified leader's group is killed" test "$?" -eq 137

	# Bound: grandchild must die on timeout; a bystander must survive.
	pidf="$STATE/gc.pid"
	sleep 60 &
	by=$!
	start="$(date +%s)"
	# shellcheck disable=SC2016 # $1/$! expand in the child shell
	bounded_run 2 bash -c 'sleep 61 & echo $! >"$1"; wait' _ "$pidf" 2>/dev/null
	rc=$?
	took=$(($(date +%s) - start))
	check "bound: timeout returns 124 (rc=$rc, ${took}s)" test "$rc" -eq 124
	check "bound: ran for about the limit, not the sleep" test "$took" -lt 30
	# shellcheck disable=SC2016 # $1 expands in the child shell
	check "bound: grandchild terminated" bash -c '! kill -0 "$(cat "$1")" 2>/dev/null' _ "$pidf"
	check "bound: bystander process untouched" kill -0 "$by"
	kill "$by" 2>/dev/null
	bounded_run 5 bash -c 'exit 3'
	check "bound: exit code passes through" test "$?" -eq 3
	bounded_run 5 /nonexistent/binary 2>/dev/null
	check "bound: missing binary returns 127" test "$?" -eq 127

	# KILL phase after the root is reaped (regression: an 11 s old pid snapshot
	# plus the reaped root pid let a reused pid be signalled).
	# Real flow: root exits on TERM, its grandchild ignores TERM and must still
	# be KILLed (orphan, same start time); a bystander must survive.
	sleep 60 &
	by=$!
	gcf="$STATE/gc2.pid"
	# shellcheck disable=SC2016 # $1/$! expand in the child shell
	bounded_run 2 bash -c 'trap "exit 0" TERM; (trap "" TERM; exec sleep 62) & echo $! >"$1"; wait' _ "$gcf" 2>/dev/null
	# shellcheck disable=SC2016 # $1 expands in the child shell
	check "kill phase: TERM-ignoring orphan is killed (rc=$?)" bash -c '! kill -0 "$(cat "$1")" 2>/dev/null' _ "$gcf"
	check "kill phase: bystander survives" kill -0 "$by"
	kill "$by" 2>/dev/null
	# Forged snapshot: reaped root pid, and a live unrelated process whose pid
	# carries a start time that does not match (a reused pid). It must not be
	# a KILL target; a live process with the matching start time must be.
	read -r -d '' KILL_HARNESS_PY <<'PYEOF'
import subprocess, sys
ns = {"__name__": "bounded_under_test"}
exec(sys.argv[1], ns)
root = subprocess.Popen(["true"]); root.wait()
ns["child"] = root
neg = subprocess.Popen(["sleep", "60"])  # unrelated process, "reused pid"
pos = subprocess.Popen(["sleep", "60"])  # still ours, same start time
tab = ns["table"]()
snap = {root.pid: tab.get(root.pid, (0, "x"))[1] or "x",
        neg.pid: "Mon Jan  1 00:00:00 2001", pos.pid: tab[pos.pid][1]}
targets = ns["kill_targets"](snap)
ns["kill_phase"](snap)
try:
    pos_rc = pos.wait(timeout=5)
except subprocess.TimeoutExpired:
    pos_rc = None
neg_alive = neg.poll() is None
neg.kill(); neg.wait(); pos.kill(); pos.wait()
print("targets=%s root=%d neg_alive=%s pos_rc=%s" % (sorted(targets), root.pid, neg_alive, pos_rc))
sys.exit(0 if (root.pid not in targets and neg.pid not in targets and neg_alive
               and pos.pid in targets and pos_rc == -9) else 1)
PYEOF
	check "kill phase: reaped root and reused pid not signalled" \
		python3 -I -c "$KILL_HARNESS_PY" "$BOUNDED_PY"

	# Status write under a time bound: a hung writer gives a logged timeout.
	fakew="$STATE/hang_writer.sh"
	printf '#!/bin/sh\nsleep 30\n' >"$fakew"
	chmod +x "$fakew"
	STATUS_WRITER="$fakew"
	STATUS_WRITE_LIMIT_S=2
	start="$(date +%s)"
	wout="$(write_status proc-mem ok "selftest" timer-selftest 2>&1)"
	took=$(($(date +%s) - start))
	check "status: hung writer is bounded (${took}s)" test "$took" -lt 20
	# shellcheck disable=SC2016 # $1 expands in the child shell
	check "status: timeout is logged" bash -c 'printf "%s\n" "$1" | grep -q "status write (proc-mem ok) timed out after 2s"' _ "$wout"
	check "status: lock released after timeout" test ! -d "$STATUS_LOCK"

	# Boot time: the `sec` field, not `usec`.
	check "boot: parses sec, not usec" test \
		"$(printf '{ sec = 1700000000, usec = 123456 } Tue Nov 14 22:13:20 2023\n' | parse_boot_sec)" = 1700000000

	# R3 black-box cases (round 2): each runs `<SUT> --dry-run-r3` in its own
	# PERF_DIR with a recording status writer and a stub R3, so a baseline copy
	# can be tested too (R3_SUT). The drift test never runs.
	sut="${R3_SUT:-$HERE/$(basename "$SELF_PATH")}"
	bbroot="$(dirname "$PERF")/bb"
	idle_p="ncpu=16 l1=1.0 l5=1.0 free_pct=70 level=1 power=AC memory_pid=1 search_pid=2"
	busy_p="ncpu=16 l1=12.5 l5=12.5 free_pct=70 level=1 power=AC memory_pid=1 search_pid=2"
	bb_setup() { # $1 case name; sets bb
		bb="$bbroot/$1"
		mkdir -p "$bb/perf/timer-state"
		printf '#!/bin/sh\nprintf "%%s\\n" "$*" >>"%s/rec.txt"\n' "$bb" >"$bb/rec.sh"
		printf '#!/bin/sh\necho ran >"%s/ran"\n' "$bb" >"$bb/stub.sh"
		chmod +x "$bb/rec.sh" "$bb/stub.sh"
	}
	bb_run() { # $1 probe; runs the SUT once in the foreground
		PERF_DIR="$bb/perf" R3_STUB="$bb/stub.sh" R3_FAKE_PROBE="$1" STATUS_WRITER="$bb/rec.sh" \
			"$sut" --dry-run-r3
	}
	rnow="$(date -u +%s)"
	# shellcheck disable=SC2329 # called through check()
	rec_has() { grep -q -- "$1" "$bb/rec.txt" 2>/dev/null; }
	# shellcheck disable=SC2329 # called through check()
	rec_empty() { [ ! -s "$bb/rec.txt" ]; }

	# Item 1: busy past 14 d + 1 d writes `skipped` naming overdue; before it, nothing.
	bb_setup overdue
	echo $((rnow - R3_OVERDUE_S - 3600)) >"$bb/perf/timer-state/r3-last"
	bb_run "$busy_p"
	check "r3 overdue: busy skip writes skipped status" rec_has "--verdict skipped"
	check "r3 overdue: reason names overdue and the busy value" rec_has "overdue (.*busy: L1 12.5 > 12"
	bb_setup notyet
	echo $((rnow - R3_PERIOD_S - 3600)) >"$bb/perf/timer-state/r3-last"
	bb_run "$busy_p"
	check "r3 overdue: busy skip inside the extra day writes nothing" rec_empty

	# Item 2: a `failed ... started` record precedes the real verdict.
	bb_setup started
	echo $((rnow - R3_PERIOD_S - 60)) >"$bb/perf/timer-state/r3-last"
	bb_run "$idle_p"
	# shellcheck disable=SC2329 # called through check()
	first_is_started() { head -n 1 "$bb/rec.txt" | grep -q -- "--verdict failed --reason started drift-checkup/"; }
	# shellcheck disable=SC2329 # called through check()
	last_is_ok() { tail -n 1 "$bb/rec.txt" | grep -q -- "--verdict ok"; }
	check "r3 start: failed 'started ...' written before the run" first_is_started
	check "r3 start: real verdict overwrites it" last_is_ok

	# Item 3: an unwritable stamp is a failed status and R3 does not run.
	bb_setup stampfail
	mkdir "$bb/perf/timer-state/r3-last.tmp"
	bb_run "$idle_p"
	check "r3 stamp: write failure keeps R3 from running" test ! -e "$bb/ran"
	check "r3 stamp: write failure writes failed status" rec_has "--verdict failed --reason not run: r3-last stamp"

	# Items 4 and 5: launchd unload signals bash only. A stub that ignores TERM
	# (and a member ignoring INT and TERM) must be gone afterwards, and the
	# stub's finally block must have run (SIGINT first).
	bb_setup unload
	cat >"$bb/stub.sh" <<STUBEOF
#!/usr/bin/env python3
import os, signal, subprocess, time
signal.signal(signal.SIGTERM, signal.SIG_IGN)
subprocess.Popen(["/bin/sh", "-c", "trap '' INT TERM; exec sleep 61"])
open("$bb/pgid.tmp", "w").write(str(os.getpgid(0)))
os.replace("$bb/pgid.tmp", "$bb/pgid")
try:
    time.sleep(120)
finally:
    open("$bb/finally", "w").write("ran")
STUBEOF
	PERF_DIR="$bb/perf" R3_STUB="$bb/stub.sh" R3_FAKE_PROBE="$idle_p" STATUS_WRITER="$bb/rec.sh" \
		R3_INT_GRACE_S=2 R3_GRACE_S=2 "$sut" --dry-run-r3 &
	bp=$!
	n=0
	while [ ! -s "$bb/pgid" ] && [ "$n" -lt 30 ]; do sleep 0.5; n=$((n + 1)); done
	pg="$(cat "$bb/pgid" 2>/dev/null)"
	sleep 1
	kill -TERM "$bp"
	live() { s="$(ps -p "$1" -o stat= 2>/dev/null)"; [ -n "$s" ] && case "$s" in Z*) false ;; *) true ;; esac; }
	n=0
	while live "$bp" && [ "$n" -lt 60 ]; do sleep 0.5; n=$((n + 1)); done
	# shellcheck disable=SC2329 # called through check()
	group_gone() { [ -n "$pg" ] && ! ps -axo pgid=,stat= | awk -v g="$pg" '$1 == g && $2 !~ /^Z/' | grep -q .; }
	check "r3 unload: TERM to bash only exits the dispatcher within 30 s" test "$n" -lt 60
	check "r3 unload: R3 group ($pg) is gone afterwards" group_gone
	check "r3 unload: SIGINT first, stub finally block ran" test -e "$bb/finally"
	# Cleanup only of what this test started: the stub group and the SUT.
	[ -n "$pg" ] && kill -KILL -- "-$pg" 2>/dev/null
	kill -KILL "$bp" 2>/dev/null
	wait "$bp" 2>/dev/null

	# R2b black-box cases: `<SUT> --dry-run-r2b` with a fake clock, a recording
	# status writer and a stub, so a pre-change copy can be tested (R2B_SUT).
	sut2="${R2B_SUT:-$HERE/$(basename "$SELF_PATH")}"
	good_row='{"metrics":{"search:as-called":{"recall10":0.87,"degraded_share":0.0},"search:best-mode":{"recall10":0.70,"degraded_share":0.1}}}'
	# shellcheck disable=SC2016 # expands in the stub
	drift_stub() { # $1 file, $2 marker, $3 result row, $4 exit code: a fake drift run
		printf '#!/bin/sh\necho ran >>"%s"\n[ "$1" != --results ] || echo '"'%s'"' >>"$2"\nexit %s\n' "$2" "$3" "$4" >"$1"
		chmod +x "$1"
	}
	r2b_setup() { # $1 case name; sets bb, a counting stub
		bb_setup "r2b-$1"
		drift_stub "$bb/stub.sh" "$bb/ran" "$good_row" 0
	}
	r2b_run() { # $1 probe, $2 hour, $3 day
		PERF_DIR="$bb/perf" R2B_STUB="$bb/stub.sh" R3_FAKE_PROBE="$1" STATUS_WRITER="$bb/rec.sh" \
			R2B_FAKE_HOUR="$2" R2B_FAKE_DAY="$3" "$sut2" --dry-run-r2b 2>/dev/null
	}
	# shellcheck disable=SC2329 # called through check()
	ran_n() { c=0; [ -f "$bb/ran" ] && c="$(wc -l <"$bb/ran" | tr -d ' ')"; [ "$c" = "$1" ]; }

	r2b_setup once
	r2b_run "$idle_p" 04 2033-05-18
	r2b_run "$idle_p" 05 2033-05-18
	check "r2b: runs once per local day (two idle ticks, one run)" ran_n 1
	check "r2b: run writes drift-daily ok" rec_has "drift-daily --verdict ok"
	r2b_run "$idle_p" 03 2033-05-19
	check "r2b: runs again the next day" ran_n 2

	r2b_setup retry
	r2b_run "$busy_p" 03 2033-05-18
	check "r2b: busy tick does not run" ran_n 0
	check "r2b: busy tick inside the window writes no status" rec_empty
	r2b_run "$idle_p" 04 2033-05-18
	check "r2b: next idle tick in the window runs" ran_n 1

	# #14231: any hour, behind the same busy gate.
	r2b_setup anyhour
	r2b_run "$busy_p" 13 2033-05-18
	check "r2b any hour: busy at 13:00 does not run" ran_n 0
	r2b_run "$idle_p" 14 2033-05-18
	check "r2b any hour: idle at 14:00 runs" ran_n 1

	# #14231: recall and degraded limits, whatever the exit code; the verdict
	# names the lane and the figure. Other findings stay warn.
	drift_case() { # $1 case, $2 as-called recall@10, $3 its degraded share, $4 exit code
		r2b_setup "$1"
		drift_stub "$bb/stub.sh" "$bb/ran" '{"metrics":{"search:as-called":{"recall10":'"$2"',"degraded_share":'"$3"'},"search:best-mode":{"recall10":0.87,"degraded_share":0.0}}}' "$4"
		r2b_run "$idle_p" 04 2033-05-18
	}
	drift_case low-recall 0.6999 0.0 0
	check "drift limits: recall@10 0.6999 is an alert naming the lane" \
		rec_has "drift-daily --verdict alert --reason search:as-called recall@10 0.6999 < 0.70;"
	drift_case degraded 0.87 0.2667 2
	check "drift limits: degraded 26.7% is an alert naming the lane" \
		rec_has "drift-daily --verdict alert --reason search:as-called degraded 26.7% > 10%;"
	drift_case both 0.47 0.5 2
	check "drift limits: both named" rec_has "recall@10 0.47 < 0.70; search:as-called degraded 50% > 10%"
	drift_case other 0.70 0.10 2
	check "drift limits: at the limits, other findings stay warn" rec_has "drift-daily --verdict warn"
	r2b_setup norow
	printf '#!/bin/sh\nexit 0\n' >"$bb/stub.sh"
	mkdir -p "$bb/perf/drift-daily"
	echo "$good_row" >"$bb/perf/drift-daily/runs.jsonl"
	r2b_run "$idle_p" 04 2033-05-18
	check "drift limits: no new row is failed, yesterday's row is not graded" rec_has "drift-daily --verdict failed --reason exit 0 without"

	r2b_setup timeout
	cat >"$bb/stub.sh" <<STUBEOF
#!/bin/sh
trap '' INT TERM
sh -c "trap '' INT TERM; exec sleep 62" &
ps -o pgid= -p \$\$ | tr -d ' ' >"$bb/pgid"
sleep 60
STUBEOF
	start="$(date +%s)"
	PERF_DIR="$bb/perf" R2B_STUB="$bb/stub.sh" R3_FAKE_PROBE="$idle_p" STATUS_WRITER="$bb/rec.sh" \
		R2B_FAKE_HOUR=04 R2B_FAKE_DAY=2033-05-18 R2B_LIMIT_S=2 R3_INT_GRACE_S=1 R3_GRACE_S=1 \
		"$sut2" --dry-run-r2b 2>/dev/null
	took=$(($(date +%s) - start))
	pg="$(cat "$bb/pgid" 2>/dev/null)"
	check "r2b timeout: dispatcher returns near the limit (${took}s)" test "$took" -lt 20
	check "r2b timeout: INT/TERM-ignoring group ($pg) is gone" group_gone
	check "r2b timeout: failed status names the limit" rec_has "drift-daily --verdict failed --reason exceeded the 2s limit"

	r2b_setup refused
	printf '#!/bin/sh\necho "drift_test_mem_search: refused: bad install.toml" >&2\nexit 2\n' >"$bb/stub.sh"
	r2b_run "$idle_p" 04 2033-05-18
	check "r2b refused: exit 2 with refused: is failed, not warn" \
		rec_has "drift-daily --verdict failed --reason refused (exit 2"
	[ -n "$pg" ] && kill -KILL -- "-$pg" 2>/dev/null

	# R2 retry black-box cases: `<SUT> --dry-run-r2` (R2 then R2b steps) with a
	# stub sampler whose exit code per tool comes from rc-<tool>, so a
	# pre-change copy can be tested too (R2R_SUT).
	sut3="${R2R_SUT:-$HERE/$(basename "$SELF_PATH")}"
	r2r_setup() { # $1 case name; sets bb, stub sampler and counting R2b stub
		bb_setup "r2r-$1"
		cat >"$bb/sampler.sh" <<SAMPEOF
#!/bin/sh
t=""
o=""
while [ \$# -gt 0 ]; do
	[ "\$1" = "--tool" ] && t="\$2"
	[ "\$1" = "--out-dir" ] && o="\$2"
	shift
done
echo "\$t" >>"$bb/ran"
mkdir -p "\$o" && echo run >>"\$o/samples.ndjson"
[ -f "$bb/kill-\$t" ] && kill -KILL "\$(sed -n 's/^pid=//p' "$bb/perf/timer-state/tick.lock/owner")"
rc=0
[ -f "$bb/rc-\$t" ] && rc="\$(cat "$bb/rc-\$t")"
exit "\$rc"
SAMPEOF
		drift_stub "$bb/stub.sh" "$bb/ran2b" "$good_row" 0
		chmod +x "$bb/sampler.sh"
	}
	r2r_run() { # $1 hour, $2 day, $3 probe (default idle)
		PERF_DIR="$bb/perf" R2_STUB="$bb/sampler.sh" R2B_STUB="$bb/stub.sh" R3_FAKE_PROBE="${3:-$idle_p}" \
			STATUS_WRITER="$bb/rec.sh" R2B_FAKE_HOUR="$1" R2B_FAKE_DAY="$2" "$sut3" --dry-run-r2 2>/dev/null
	}
	# shellcheck disable=SC2329 # called through check()
	ran_tool() { [ "$(grep -c -x "$1" "$bb/ran" 2>/dev/null)" = "$2" ]; }
	# shellcheck disable=SC2329 # called through check()
	rec_count() { [ "$(grep -c -- "$1" "$bb/rec.txt" 2>/dev/null)" = "$2" ]; }

	# shellcheck disable=SC2329 # called through check()
	last_rec() { grep -- "--tool sampler-$1 " "$bb/rec.txt" 2>/dev/null | tail -n 1 | grep -q -- "$2"; }
	# shellcheck disable=SC2329 # called through check()
	dirs_n() { # $1 tool, $2 count: that many attempt dirs, each written once
		[ "$(find "$bb/perf/$1/sampler" -name samples.ndjson 2>/dev/null | wc -l | tr -d ' ')" = "$2" ] &&
			[ "$(cat "$bb/perf/$1/sampler"/*/samples.ndjson | wc -l | tr -d ' ')" = "$2" ]
	}

	# #10210: an attempt killed with its tick is retried in the window. The
	# stub writes a sample, then kills the dispatcher.
	r2r_setup killed
	touch "$bb/kill-search"
	r2r_run 03 2033-05-18
	check "r2 retry: a killed attempt leaves r2-day unstamped" test ! -e "$bb/perf/timer-state/r2-day"
	check "r2 retry: a killed attempt writes no sampler status" rec_count "sampler-search" 0
	rm -f "$bb/kill-search"
	r2r_run 04 2033-05-18
	check "r2 retry: a tool done today is not rerun" ran_tool memory 1
	check "r2 retry: the next tick reruns the killed one" ran_tool search 2
	check "r2 retry: completed retry stamps r2-day" test "$(cat "$bb/perf/timer-state/r2-day" 2>/dev/null)" = 2033-05-18
	check "r2 retry: completed retry ends ok" last_rec search "--verdict ok"
	r2r_run 05 2033-05-18
	r2r_run 07 2033-05-18
	check "r2 retry: no rerun once done" ran_tool search 2
	check "r2 retry: ok stays the last status" last_rec search "--verdict ok"
	check "r2 retry: one output dir per attempt" dirs_n search 2

	r2r_setup close
	touch "$bb/kill-memory"
	r2r_run 03 2033-05-18
	r2r_run 06 2033-05-18
	r2r_run 07 2033-05-18
	r2r_run 08 2033-05-18
	check "r2 close: tried on every tick in the window only" ran_tool memory 2
	check "r2 close: one final failed with the attempts, on the install day too" rec_count \
		"sampler-memory --verdict failed --reason window closed without a complete run on 2033-05-18; attempts: 2, none left a result" 1
	check "r2 close: never ok" rec_count "sampler-memory --verdict ok" 0
	r2r_run 03 2033-05-19
	r2r_run 07 2033-05-19
	check "r2 close: the next day counts from 1" last_rec memory "2033-05-19; attempts: 1,"

	r2r_setup notick
	r2r_run 23 2033-05-17
	r2r_run 07 2033-05-18
	r2r_run 08 2033-05-18
	check "r2 close: no tick in the window is one skipped per tool" \
		rec_count "sampler-.* --verdict skipped --reason window closed without a run on 2033-05-18; no tick in window" 2

	# #14231: an early-stopped or partial sample is not a result: it is
	# `failed`, it stamps nothing, and the overdue check still raises its alert.
	r2r_setup partial
	echo 31 >"$bb/rc-memory"
	echo 30 >"$bb/rc-search"
	old_result=$(($(date -u +%s) - 37 * 3600))
	for t in memory search; do echo "$old_result" >"$bb/perf/timer-state/result-sampler-$t"; done
	r2r_run 03 2033-05-18
	check "r2 partial: exit 31 is failed" last_rec memory "--verdict failed --reason perf_sampler.sh exit 31"
	check "r2 partial: exit 30 is failed" last_rec search "--verdict failed --reason perf_sampler.sh exit 30"
	check "r2 partial: neither counts as a result" \
		test "$(cat "$bb/perf/timer-state/result-sampler-memory" "$bb/perf/timer-state/result-sampler-search" | sort -u)" = "$old_result"
	PERF_DIR="$bb/perf" PERF_WT="$bb/wt" STATUS_WRITER="$bb/rec.sh" "$sut3" --dry-run-health 2>/dev/null
	for t in memory search; do
		check "r2 partial: sampler-$t is still overdue" \
			grep -q "\"check\":\"stale-sampler-$t\",\"change\":\"bad\"" "$bb/perf/timer-state/health/alerts-due.jsonl"
	done
	check "r2 failed run: R2b still runs in that tick" test -s "$bb/ran2b"
	r2r_run 04 2033-05-18
	check "r2 failed run: not repeated that day" ran_tool memory 1

	r2r_setup nobin
	r2r_run 23 2033-05-17
	PATH=/usr/bin:/bin:/opt/homebrew/bin r2r_run 03 2033-05-18
	PATH=/usr/bin:/bin:/opt/homebrew/bin r2r_run 07 2033-05-18
	check "r2 missing binaries: failed per tool" rec_count "sampler-.* --verdict failed --reason missing binaries: lsof" 2
	check "r2 missing binaries: window close does not overwrite with skipped" rec_count "--verdict skipped" 0

	r2r_setup stampfail
	mkdir -p "$bb/perf/timer-state/r2-done-memory"
	r2r_run 03 2033-05-18
	r2r_run 04 2033-05-18
	check "r2 stamp failure: tool not rerun next tick" ran_tool memory 1
	check "r2 stamp failure: r2-day stamped" test "$(cat "$bb/perf/timer-state/r2-day" 2>/dev/null)" = 2033-05-18

	r2r_setup donefail
	mkdir -p "$bb/perf/timer-state/r2-done-memory"
	touch "$bb/kill-search"
	r2r_run 03 2033-05-18
	r2r_run 04 2033-05-18
	check "r2 done stamp failure: tool not rerun" ran_tool memory 1
	check "r2 done stamp failure: the other tool is still retried" ran_tool search 2
	r2r_run 07 2033-05-18
	check "r2 done stamp failure: no false final status" last_rec memory "--verdict ok"

	r2r_setup tryfail
	mkdir -p "$bb/perf/timer-state/r2-try-memory"
	r2r_run 03 2033-05-18
	r2r_run 04 2033-05-18
	check "r2 try write failure: sampler not run" ran_tool memory 0
	check "r2 try write failure: failed status, once" \
		rec_count "sampler-memory --verdict failed --reason not run: timer-state/r2-try-memory write failed" 1

	r2r_setup allfail
	mkdir -p "$bb/perf/timer-state/r2-try-memory" "$bb/perf/timer-state/r2-done-memory" "$bb/perf/timer-state/r2-missed-memory"
	r2r_run 23 2033-05-17
	r2r_run 03 2033-05-18
	r2r_run 07 2033-05-18
	check "r2 all stamps fail: sampler not run" ran_tool memory 0
	check "r2 all stamps fail: failed after the window" last_rec memory "--verdict failed .*r2-missed-memory write failed"
	check "r2 all stamps fail: never ok" rec_count "sampler-memory --verdict ok" 0

	# Timer-checkout cases: temp git repos (origin, a main clone, a detached
	# worktree of origin/main); `<SUT> --dry-run-wt` / `--dry-run-r2b`, so a
	# pre-change copy can be tested too (WT_SUT).
	sut4="${WT_SUT:-$HERE/$(basename "$SELF_PATH")}"
	gitq() { git -c user.name=t -c user.email=perf-timer@example.com -c commit.gpgsign=false \
		-c init.defaultBranch=main -c core.hooksPath=/dev/null "$@"; }
	wt_repos() { # in $bb: origin.git, seed, main, wt; sets sha_a, sha_b
		gitq init -q --bare "$bb/origin.git"
		gitq clone -q "$bb/origin.git" "$bb/seed" 2>/dev/null
		mkdir -p "$bb/seed/scripts"
		echo a >"$bb/seed/scripts/x"
		echo a >"$bb/seed/scripts/z"
		echo '/scripts/z filter=slow' >"$bb/seed/.gitattributes"
		mkdir -p "$bb/seed/crates"
		echo a >"$bb/seed/crates/big"
		gitq -C "$bb/seed" add -A
		gitq -C "$bb/seed" commit -q -m A
		gitq -C "$bb/seed" push -q origin HEAD:main 2>/dev/null
		gitq clone -q "$bb/origin.git" "$bb/main" 2>/dev/null
		gitq -C "$bb/main" worktree add -q --detach "$bb/wt" origin/main 2>/dev/null
		sha_a="$(git -C "$bb/wt" rev-parse HEAD)"
		echo b >"$bb/seed/scripts/x"
		echo b >"$bb/seed/scripts/z"
		gitq -C "$bb/seed" commit -q -am B
		gitq -C "$bb/seed" push -q origin HEAD:main 2>/dev/null
		sha_b="$(git -C "$bb/seed" rev-parse HEAD)"
	}
	# shellcheck disable=SC2329 # called through check()
	active() { # the checkout the timer uses: the one wts/current names, else wt
		if [ -s "$bb/wts/current" ]; then echo "$bb/wts/$(cat "$bb/wts/current")"; else echo "$bb/wt"; fi
	}
	# shellcheck disable=SC2329 # called through check()
	active_is() { # $1 content, $2 sha: HEAD, every script and a clean status agree
		a="$(active)"
		[ "$(git -C "$a" rev-parse HEAD)" = "$2" ] && [ "$(cat "$a/scripts/x")$(cat "$a/scripts/z")" = "$1$1" ] &&
			[ -z "$(git -C "$a" status --porcelain)" ]
	}
	wt_run() { # $1 mode, $2 day
		PERF_DIR="$bb/perf" PERF_WT="$bb/wt" PERF_REPO_ROOT="$bb/main" STATUS_WRITER="$bb/rec.sh" \
			R3_FAKE_PROBE="$idle_p" R3_BIN_DIR="$bb/bin" R2B_FAKE_HOUR=04 R2B_FAKE_DAY="${2:-2033-05-18}" \
			"$sut4" "$1" 2>/dev/null
	}

	bb_setup wt-ok
	wt_repos
	wt_run --dry-run-wt
	check "wt refresh: the checkout in use is the new origin/main, clean" active_is b "$sha_b"
	check "wt refresh: the previous checkout is untouched" test "$(git -C "$bb/wt" rev-parse HEAD)" = "$sha_a"
	check "wt refresh: only scripts and testdata are written" test ! -e "$(active)/crates"
	check "wt refresh: writes timer-checkout ok" rec_has "timer-checkout --verdict ok"
	check "wt refresh: main clone HEAD untouched" test "$(git -C "$bb/main" rev-parse HEAD)" = "$sha_a"

	bb_setup wt-fail
	wt_repos
	git -C "$bb/main" remote set-url origin "$bb/missing.git"
	wt_run --dry-run-wt
	check "wt refresh failure: worktree keeps the old commit" test "$(git -C "$bb/wt" rev-parse HEAD)" = "$sha_a"
	check "wt refresh failure: writes timer-checkout failed" rec_has "timer-checkout --verdict failed --reason refresh rc="

	# #14231: an update killed half way. A smudge filter stops git after it
	# wrote scripts/x and before scripts/z; then the whole group gets KILL.
	wt_run_killed() { # $1 day, $2 seconds to wait, or `hang` to wait for scripts/z
		rm -f "$bb/at-z"
		PERF_DIR="$bb/perf" PERF_WT="$bb/wt" PERF_REPO_ROOT="$bb/main" STATUS_WRITER="$bb/rec.sh" \
			R2B_FAKE_HOUR=04 R2B_FAKE_DAY="$1" python3 -I -c \
			'import os, sys; os.setsid(); os.execv(sys.argv[1], sys.argv[1:])' "$sut4" --dry-run-wt 2>/dev/null &
		kp=$!
		if [ "$2" = hang ]; then
			n=0
			while [ ! -e "$bb/at-z" ] && [ "$n" -lt 60 ]; do sleep 0.5; n=$((n + 1)); done
		else
			sleep "$2"
		fi
		kill -KILL -- "-$kp" 2>/dev/null
		wait "$kp" 2>/dev/null
	}
	bb_setup wt-kill
	wt_repos
	printf '#!/bin/sh\nif [ -e "%s/hang" ]; then touch "%s/at-z"; sleep 40; fi\ncat\n' "$bb" "$bb" >"$bb/slow.sh"
	git -C "$bb/main" config filter.slow.smudge "sh '$bb/slow.sh'"
	touch "$bb/hang"
	wt_run_killed 2033-05-18 hang 2>/dev/null
	check "wt kill: the update was stopped half way" test -e "$bb/at-z"
	check "wt kill: the checkout in use is still the old one, whole and clean" active_is a "$sha_a"
	rm -f "$bb/hang"
	wt_run --dry-run-wt 2033-05-19
	check "wt kill: the next update succeeds" active_is b "$sha_b"
	check "wt kill: the stopped build is removed" test "$(find "$bb/wts" -mindepth 1 -maxdepth 1 -type d | wc -l | tr -d ' ')" = 1

	bb_setup wt-kills
	wt_repos
	whole=yes
	for k in 1:0.3 2:0.6 3:0.9 4:1.2 5:1.6; do
		wt_run_killed "2033-05-1${k%%:*}" "${k#*:}" 2>/dev/null
		active_is a "$sha_a" || active_is b "$sha_b" || whole="no, after ${k#*:} s"
	done
	check "wt kill: 5 kills at other moments, always the old or the new one ($whole)" test "$whole" = yes

	# #14231: a dirty checkout is an alert every day, is kept as it is, and
	# does not stop the update.
	bb_setup wt-dirty
	wt_repos
	echo mine >"$bb/wt/scripts/x"
	wt_run --dry-run-wt 2033-05-18
	check "wt dirty: alert names the checkout" rec_has "timer-checkout --verdict alert --reason dirty checkout: wt: 1 changed paths"
	check "wt dirty: routines move to a clean new checkout" active_is b "$sha_b"
	echo mine >"$(active)/scripts/x"
	dirty2="$(active)"
	sleep 1 # a checkout's name holds the second it was built in
	wt_run --dry-run-wt 2033-05-19
	check "wt dirty: alert again the next day" test "$(grep -c "timer-checkout --verdict alert" "$bb/rec.txt")" = 2
	check "wt dirty: a dirty checkout in use is replaced" active_is b "$sha_b"
	wt_run --dry-run-wt 2033-05-20
	check "wt dirty: one alert is queued for three dirty days" \
		test "$(jq -r '.check + " " + .change' "$bb/perf/timer-state/health/alerts-due.jsonl" 2>/dev/null)" = "dirty-checkout bad"
	check "wt dirty: no dirty checkout is changed or removed" test "$(cat "$bb/wt/scripts/x")$(cat "$dirty2/scripts/x")" = minemine

	# Fake drift script: records cwd, its own path and the --baseline argument.
	wt_fake_script() { # $1 dir to place scripts/ in, $2 marker file
		mkdir -p "$1/scripts" "$bb/bin"
		printf '#!/bin/sh\n' >"$bb/bin/trusty-search"
		chmod +x "$bb/bin/trusty-search"
		cat >"$1/scripts/drift_test_mem_search.py" <<PYSTUB
import os, sys
a = sys.argv
b = a[a.index("--baseline") + 1] if "--baseline" in a else ""
open("$2", "w").write("cwd=%s\nscript=%s\nbaseline=%s\n" % (
    os.getcwd(), os.path.realpath(__file__), os.path.realpath(b)))
PYSTUB
	}

	bb_setup wt-missing
	mkdir -p "$bb/main"
	wt_fake_script "$bb/main" "$bb/main-ran"
	PERF_DIR="$bb/perf" PERF_WT="$bb/no-such-worktree" PERF_REPO_ROOT="$bb/main" STATUS_WRITER="$bb/rec.sh" \
		R3_FAKE_PROBE="$idle_p" R3_BIN_DIR="$bb/bin" R2B_FAKE_HOUR=04 R2B_FAKE_DAY=2033-05-18 \
		"$sut4" --dry-run-r2b 2>/dev/null
	check "wt missing: main checkout's script not run" test ! -e "$bb/main-ran"
	check "wt missing: drift-daily failed names the checkout" rec_has "drift-daily --verdict failed --reason timer-checkout missing"

	bb_setup wt-cwd
	mkdir -p "$bb/main" "$bb/wt/testdata/drift/mem-search"
	: >"$bb/wt/.git"
	echo '{}' >"$bb/wt/testdata/drift/mem-search/baseline.json"
	wt_fake_script "$bb/wt" "$bb/seen"
	wt_run --dry-run-r2b
	main_p="$(cd "$bb/main" && pwd -P)"
	wt_p="$(cd "$bb/wt" && pwd -P)"
	check "wt cwd: routine cwd is the main checkout" grep -qx "cwd=$main_p" "$bb/seen"
	check "wt cwd: script path is in the worktree" grep -qx "script=$wt_p/scripts/drift_test_mem_search.py" "$bb/seen"
	check "wt cwd: baseline comes from the worktree" \
		grep -qx "baseline=$wt_p/testdata/drift/mem-search/baseline.json" "$bb/seen"

	# #14231: a failed update beside a dirty checkout is not a new result.
	bb_setup wt-dirty-fail
	wt_repos
	echo mine >"$bb/wt/scripts/x"
	git -C "$bb/main" remote set-url origin "$bb/missing.git"
	wt_run --dry-run-wt
	check "wt dirty and update failed: the status is failed and names both" \
		rec_has "timer-checkout --verdict failed --reason dirty checkout: wt: 1 changed paths, kept as is; .*refresh rc=3"
	check "wt dirty and update failed: it does not count as a result" \
		test ! -e "$bb/perf/timer-state/result-timer-checkout"
	check "wt dirty and update failed: the dirty checkout is still an alert" \
		grep -q '"check":"dirty-checkout","change":"bad"' "$bb/perf/timer-state/health/alerts-due.jsonl"

	# #14231: the health checks, `<SUT> --dry-run-health` with a fake script in
	# the checkout. No load or idle probe is given.
	hc_setup() { # $1 case, $2 body of the fake perf_health_checks.py
		bb_setup "hc-$1"
		mkdir -p "$bb/wt/scripts"
		: >"$bb/wt/.git"
		[ -z "$2" ] || printf 'import sys, time\nopen("%s/args", "a").write(" ".join(sys.argv[1:]) + "\\n")\nif sys.argv[1] == "init": sys.exit(0)\n%s\n' "$bb" "$2" >"$bb/wt/scripts/perf_health_checks.py"
	}
	hc_run() {
		PERF_DIR="$bb/perf" PERF_WT="$bb/wt" PERF_REPO_ROOT="$bb" STATUS_WRITER="$bb/rec.sh" HEALTH_LIMIT_S=3 \
			"$sut4" --dry-run-health 2>/dev/null
	}
	for c in 0:ok 10:warn 11:alert 7:failed; do
		hc_setup "${c%%:*}" "print('noise'); print('sum ${c%%:*}'); sys.exit(${c%%:*})"
		hc_run
		check "health: exit ${c%%:*} is ${c#*:} with the last stdout line" \
			grep -q -- "health-checks --verdict ${c#*:} --reason .*sum ${c%%:*} --job timer-health" "$bb/rec.txt"
	done
	hd="$bb/perf/timer-state/health"
	tick_args="tick --data $bb/wt/scripts/perf_health_data.json --state-dir $hd"
	check "health: new installation: init, then tick --data FILE --state-dir DIR" \
		test "$(tr '\n' ';' <"$bb/args")" = "init --state-dir $hd;$tick_args;"
	rm -rf "$bb/perf/timer-state" "$bb/args"
	mkdir -p "$bb/perf/timer-state"
	hc_run
	check "health: a lost state file is not initialised again" test "$(cat "$bb/args")" = "$tick_args"
	hc_setup missing ""
	date >"$bb/perf/health-initialized"
	hc_run
	check "health: a missing script is failed, not a skip" rec_has "health-checks --verdict failed --reason missing: "
	# The first tick after an install, on a day whose update ran before it.
	hc_first() { # $1 case, $2 yes when origin/main has the script
		bb_setup "$1"
		wt_repos
		if [ "$2" = yes ]; then
			printf 'print("sum")\n' >"$bb/seed/scripts/perf_health_checks.py"
			gitq -C "$bb/seed" add scripts/perf_health_checks.py
			gitq -C "$bb/seed" commit -q -m C
			gitq -C "$bb/seed" push -q origin HEAD:main 2>/dev/null
		fi
		mkdir -p "$bb/perf/timer-state"
		echo 2033-05-18 >"$bb/perf/timer-state/wt-day"
		for m in health wt health; do wt_run "--dry-run-$m"; done
	}
	# shellcheck disable=SC2329 # called through check()
	due_checks() { jq -r '.check + " " + .change' "$bb/perf/timer-state/health/alerts-due.jsonl" 2>/dev/null | tr '\n' ';'; }
	hc_first hc-first yes
	check "health: the first tick after an install waits for the update, no alert" test -z "$(due_checks)"
	check "health: that tick is recorded as skipped" rec_has "health-checks --verdict skipped --reason waiting for the first update"
	check "health: the next tick runs the updated script" rec_has "health-checks --verdict ok --reason sum"
	hc_first hc-stays no
	check "health: a script still missing after the update is an alert" test "$(due_checks)" = "health-run-memory bad;health-run-search bad;"
	hc_setup hung "time.sleep(60)"
	hc_run
	check "health: a hung script is bounded and failed" rec_has "health-checks --verdict failed --reason exceeded the 3s limit"

	# #14231: tick order, and the repeat of the checks while a long routine
	# runs (launchd starts no second instance). Every routine is a fake.
	tick_probe() {
		r3_reap_orphan() { :; }
		reap_orphan() { :; }
		prune_bounded() { :; }
		wt_refresh_due() { return 1; }
		r2_due() { return 0; }
		r2_window_check() { :; }
		r2b_due() { return 1; }
		r3_due() { return 0; }
		now_epoch() { date -u +%s; }
		run_health() { echo health >>"$tick_log"; }
		check_stale() { echo stale >>"$tick_log"; }
		deliver_alerts() { echo deliver >>"$tick_log"; }
		run_r1() { echo r1 >>"$tick_log"; }
		run_r2() { echo r2 >>"$tick_log"; }
		run_r3() { echo r3-start >>"$tick_log"; sleep 7; echo r3-end >>"$tick_log"; }
		TICK_S=2
		tick_body >/dev/null
	}
	tick_log="$STATE/tick.log"
	(tick_probe)
	check "tick: overdue check, health and R1 run before the long routines" \
		test "$(head -n 6 "$tick_log" 2>/dev/null | tr '\n' ' ')" = "stale health deliver r1 r2 r3-start "
	n="$(sed -n '/r3-start/,/r3-end/p' "$tick_log" 2>/dev/null | grep -c health)"
	check "tick: health repeats while R3 runs ($n times in 7 s at a 2 s period)" test "$n" -ge 2
	n="$(wc -l <"$tick_log")"
	sleep 3
	check "tick: the repeat ends with the tick" test "$n" = "$(wc -l <"$tick_log")"
	check "tick: a whole period, both limits and R1 stay under 60 min" \
		test $((900 + HEALTH_LIMIT_S + R1_LIMIT_S)) -lt "$STALE_TICK_S"

	# #14231: overdue results. Fake clock; graded runs stamp, others do not.
	bb_setup stale
	STATUS_WRITER="$bb/rec.sh"
	STATUS_WRITER_FIXED="$bb/rec.sh"
	STATUS_WRITE_LIMIT_S=60
	rm -f "$STATE"/result-*
	for t in health-checks proc-mem sampler-memory sampler-search drift-daily timer-checkout; do
		write_status "$t" ok x timer-selftest >/dev/null
	done
	FAKE_NOW=$((FAKE_NOW + 3600))
	: >"$bb/rec.txt"
	check_stale >/dev/null
	check "overdue: 60 min and 1 h old results are inside the limits" rec_has "stale-results --verdict ok"
	FAKE_NOW=$((FAKE_NOW + 1))
	write_status proc-mem warn x timer-selftest >/dev/null
	write_status health-checks failed x timer-selftest >/dev/null
	check_stale >/dev/null
	check "overdue: tick check past 60 min is an alert; a failed run is no result" \
		rec_has "stale-results --verdict alert --reason overdue: health-checks: no result for 60 min (limit 60); --job"
	write_status health-checks ok x timer-selftest >/dev/null
	FAKE_NOW=$((FAKE_NOW + 129600 - 3600))
	for t in health-checks proc-mem sampler-memory sampler-search timer-checkout; do
		write_status "$t" ok x timer-selftest >/dev/null
	done
	write_status drift-daily skipped x timer-selftest >/dev/null
	check_stale >/dev/null
	check "overdue: daily run past 36 h is an alert" \
		rec_has "stale-results --verdict alert --reason overdue: drift-daily: no result for 2160 min (limit 2160);"
	write_status drift-daily warn x timer-selftest >/dev/null
	check_stale >/dev/null
	check "overdue: a new result clears it" test "$(tail -n 1 "$bb/rec.txt" | grep -c "stale-results --verdict ok")" = 1

	# #14231: delivery to the Architect inbox, with a fake command that appends
	# its arguments to the inbox file as the real one appends its message.
	due="perf/timer-state/health/alerts-due.jsonl"
	inbox_setup() { # $1 case, $2 health script body; sets bb, a fake inbox and command
		hc_setup "$1" "$2"
		mkdir -p "$bb/inbox"
		date >"$bb/perf/health-initialized" # not a first install: a missing script alerts at once
		cat >"$bb/inbox-cmd" <<INBOXEOF
#!/bin/sh
echo "\$*" >>"$bb/calls"
rc=0
[ -f "$bb/inbox-rc" ] && rc="\$(cat "$bb/inbox-rc")"
[ "\$rc" = 0 ] || { echo "append failed" >&2; exit "\$rc"; }
echo "\$*" >>"\$ARCHITECT_INBOX_DIR/pm-messages.jsonl"
echo "queued-local abc"
if [ -e "$bb/kill-after" ]; then kill -KILL "\$PPID"; fi
INBOXEOF
		chmod +x "$bb/inbox-cmd"
	}
	inbox_run() { # rest: environment for one health tick
		env PERF_DIR="$bb/perf" PERF_WT="$bb/wt" PERF_REPO_ROOT="$bb" STATUS_WRITER="$bb/rec.sh" \
			ARCHITECT_INBOX_BIN="$bb/inbox-cmd" ARCHITECT_INBOX_DIR="$bb/inbox" "$@" "$sut4" --dry-run-health 2>/dev/null
	}
	# shellcheck disable=SC2329 # called through check()
	calls_are() { [ "$(cat "$bb/calls" 2>/dev/null | wc -l | tr -d ' ')" = "$1" ]; }
	calls() { sed 's/-[0-9]*\]$/-N]/' "$bb/calls" 2>/dev/null; } # ids end in a time

	inbox_setup in-once ""
	inbox_run
	inbox_run
	# One message per product, and none that names both (#14231).
	health_calls() { # $1 kind, $2 change, $3 text: the message for each product
		for p in memory:Memory search:Search; do
			echo "notify --kind $1 --session tm-performance-monitoring perf-monitoring $2: Trusty ${p#*:}: $3 [timer-health-run-${p%:*}-$2-N]"
		done
	}
	# shellcheck disable=SC2329 # called through check()
	names_both() { grep -i memory "$1" | grep -iq search; }
	# shellcheck disable=SC2329 # called through check()
	one_product_each() { [ -s "$1" ] && ! names_both "$1"; }
	check "inbox: a missing health script is one blocker per product in two ticks" test "$(calls)" = \
		"$(health_calls blocker bad "health checks did not run: the script is missing from the timer checkout")"
	printf 'import sys\nsys.exit(0)\n' >"$bb/wt/scripts/perf_health_checks.py"
	inbox_run
	inbox_run
	check "inbox: the recovery is one fyi per product" test "$(calls | tail -n +3)" = \
		"$(health_calls fyi recovered "health checks run again")"
	check "inbox: no message names both products" one_product_each "$bb/calls"
	printf '%s\n' '{"id":"hc-7","ts":"t","check":"search-exact","change":"bad","text":"two\nlines"}' >>"$bb/$due"
	inbox_run
	inbox_run
	check "inbox: a line from the health checks is sent once, on one line" \
		test "$(calls | tail -n +5)" = "notify --kind blocker --session tm-performance-monitoring perf-monitoring bad: two lines [hc-N]"

	# A failed run whose own reason names a check of each product.
	inbox_setup in-both "print('perf-health failed: search.exact and memory.reply'); sys.exit(20)"
	inbox_run
	check "inbox: a failed run is one message per product" test "$(calls)" = \
		"$(health_calls blocker bad "health checks failed (rc=20), reason: health-checks in status.json")"
	check "inbox: a failed run's messages each name one product" one_product_each "$bb/calls"

	inbox_setup in-retry ""
	echo 2 >"$bb/inbox-rc"
	inbox_run
	check "inbox: a refused send is failed in the status" rec_has "alert-delivery --verdict failed --reason rc=20 send failed: exit 2 append failed; 0 sent, 2 due"
	rm -f "$bb/inbox-rc"
	inbox_run
	inbox_run
	check "inbox: it is retried on the next tick and then not again" calls_are 4
	check "inbox: delivery is ok afterwards" rec_has "alert-delivery --verdict ok --reason 2 sent, 0 due"

	inbox_setup in-kill ""
	touch "$bb/kill-after"
	inbox_run
	check "inbox kill: killed after the send, before the record" \
		test "$(tail -n 1 "$bb/perf/timer-state/health/alerts-sent.jsonl" | jq -r .state)" = sending
	rm -f "$bb/kill-after"
	inbox_run
	check "inbox kill: it is not sent again, the other one is sent" calls_are 2

	inbox_setup in-config ""
	inbox_run ARCHITECT_INBOX_DIR=
	check "inbox: no location is a failure in the status" rec_has "alert-delivery --verdict failed --reason rc=20 inbox location missing"
	echo "$bb/inbox" >"$bb/perf/architect-inbox-dir"
	inbox_run ARCHITECT_INBOX_DIR=
	check "inbox: the location file is used" calls_are 2
	inbox_run ARCHITECT_INBOX_BIN= R3_BIN_DIR="$bb"
	check "inbox: no command is a failure in the status" rec_has "alert-delivery --verdict failed --reason rc=20 inbox command missing"

	# The timer's own changes of state, each once.
	drift_due() { jq -r '"\(.check) \(.change)"' "$bb/$due" 2>/dev/null | tr '\n' ';'; }
	drift_case in-drift 0.47 0.5 2
	r2b_run "$idle_p" 04 2033-05-19
	drift_stub "$bb/stub.sh" "$bb/ran" '{"metrics":{"search:as-called":{"recall10":0.87,"degraded_share":0.5}}}' 2
	r2b_run "$idle_p" 04 2033-05-20
	check "alerts: recall and degraded queue once, recall recovers alone" \
		test "$(drift_due)" = "drift-recall bad;drift-degraded bad;drift-recall recovered;"
	check "alerts: overdue results queued bad and recovered" \
		test "$(jq -r '"\(.check) \(.change)"' "$STATE/health/alerts-due.jsonl" | tr '\n' ';')" = \
		"stale-health-checks-memory bad;stale-health-checks-search bad;stale-health-checks-memory recovered;stale-health-checks-search recovered;stale-drift-daily bad;stale-drift-daily recovered;"
	check "alerts: an overdue result of both products names one in each alert" \
		one_product_each "$STATE/health/alerts-due.jsonl"

	# Two writers append at once, after a line cut by a kill.
	rm -f "$STATE/health/alerts-due.jsonl"
	printf '{"id":"cut' >"$STATE/health/alerts-due.jsonl"
	long="$(printf '%0900d' 0)"
	(for i in 1 2 3 4 5 6 7 8 9 10; do alert_state "a$i" bad "$long"; done) &
	for i in 1 2 3 4 5 6 7 8 9 10; do alert_state "b$i" bad "$long"; done
	wait $!
	check "alerts: two writers and a cut line leave 20 whole lines" test \
		"$(jq -Rrs '[split("\n")[] | fromjson? | select(.text | length == 600) | .id] | unique | length' "$STATE/health/alerts-due.jsonl")" = 20

	# PERF_REPO_ROOT wins over the walk up from the script (#12742): the
	# state dir is created under it before the usage check rejects the mode.
	bb_setup repo-root
	PERF_REPO_ROOT="$bb/root" "$sut4" --no-such-mode >/dev/null 2>&1
	check "repo root: PERF_REPO_ROOT overrides the derived root" test -d "$bb/root/.trusty-mpm/perf/timer-state"

	# R1 with stub commands and the real process counters (#12742). The stub
	# `ps` lists this shell (its true age, in a second run a false one), pid 1
	# (another user's) and a pid that cannot exist.
	bb_setup r1-footprint
	mkdir -p "$bb/bin"
	r1_ps() { # $1 etime of this shell
		printf '#!/bin/sh\necho "PID RSS ELAPSED COMMAND"\n' >"$bb/bin/ps"
		printf 'echo "%s 7000 %s trusty-memory serve --cwd /private/name"\n' "$$" "$1" >>"$bb/bin/ps"
		printf 'echo "1 900 01:00 trusty-search serve"\necho "9999999 800 01:00 trusty-search serve"\n' >>"$bb/bin/ps"
	}
	printf '#!/bin/sh\ncase "$*" in *swapusage*) echo "vm.swapusage: total = 0.00M  used = 0.00M";; *) echo 1;; esac\n' >"$bb/bin/sysctl"
	printf '#!/bin/sh\necho "System-wide memory free percentage: 90%%"\n' >"$bb/bin/memory_pressure"
	printf '#!/bin/sh\nexit 0\n' >"$bb/bin/launchctl"
	cp "$bb/bin/launchctl" "$bb/bin/vm_stat"
	r1_run() {
		chmod +x "$bb/bin"/*
		PATH="$bb/bin:$PATH" python3 -I "${R1_SUT:-$HERE/perf_proc_mem_sample.py}" --out-dir "$bb/out" >"$bb/r1.txt" 2>&1
		r1_rc=$?
	}
	r1_ps "$(ps -o etime= -p "$$" | tr -d ' ')"
	r1_run
	check "r1: exit 0, status line unchanged" test "$r1_rc:$(cat "$bb/r1.txt")" = "0:proc_mem_sample: rows=3 warn=0 alert=0"
	check "r1: role total holds the footprint" grep -Eq '"role": "memory-shim", "pid": null, "count": 1, .*"footprint_kb": [1-9]' "$bb/out"/20*.ndjson
	check "r1: unreadable and ended are counted, value null" \
		grep -q '"role": "search-shim".*"footprint_kb": null, "footprint_missing": {"denied": 1, "gone": 1}' "$bb/out"/20*.ndjson
	check "r1: one row per shim with pid, start and parent" \
		grep -Eq "\"pid\": $$, \"start_s\": [1-9][0-9]{9}, \"ppid\": $PPID, \"footprint_kb\": [1-9][0-9]*, \"footprint_peak_kb\": [1-9][0-9]*, \"rss_kb\": 7000}" "$bb/out"/shims-*.ndjson
	# shellcheck disable=SC2016 # $1 expands in the child shell
	check "r1: no argument or path in any row" bash -c 'ls "$1"/shims-* >/dev/null && ! grep -q "serve\|--cwd\|private" "$1"/*.ndjson' _ "$bb/out"
	rm -rf "$bb/out"
	r1_ps "09-01:00:00"
	r1_run
	check "r1: a reused pid is null and counted" grep -q '"role": "memory-shim".*"footprint_missing": {"reused": 1}' "$bb/out"/20*.ndjson

	# Pruning.
	mkdir -p "$PERF/proc-mem" "$PERF/memory/sampler/timer-20200101T000000Z" \
		"$PERF/memory/sampler/timer-20990101T000000Z" "$PERF/memory/sampler/hand-run"
	for m in 01 02 03 04 05 06 07 08; do echo '{}' >"$PERF/proc-mem/2026-$m.ndjson"; done
	for d in 01 02 03 04 05 06 07 08 09 10 11 12 13 14 15 16; do echo '{}' >"$PERF/proc-mem/shims-2026-12-$d.ndjson"; done
	i=0
	while [ "$i" -lt 3000 ]; do echo '{"ts":"x"}'; i=$((i + 1)); done >"$PERF/proc-mem/findings.ndjson"
	touch -t 202001010000 "$PERF/memory/sampler/timer-20200101T000000Z" "$PERF/memory/sampler/hand-run"
	FINDINGS_MAX_BYTES=1000
	prune_outputs >/dev/null
	set -- "$PERF"/proc-mem/2026-*.ndjson
	check "prune: keeps newest 6 months" test "$#" -eq 6
	check "prune: oldest month removed" test ! -e "$PERF/proc-mem/2026-02.ndjson"
	set -- "$PERF"/proc-mem/shims-*.ndjson
	check "prune: keeps newest 14 daily shim files" test "$#" -eq 14
	check "prune: oldest shim days removed" test ! -e "$PERF/proc-mem/shims-2026-12-02.ndjson" -a -e "$PERF/proc-mem/shims-2026-12-03.ndjson"
	check "prune: findings capped" test "$(wc -l <"$PERF/proc-mem/findings.ndjson" | tr -d ' ')" -eq "$FINDINGS_KEEP_LINES"
	check "prune: old timer- sampler dir removed" test ! -e "$PERF/memory/sampler/timer-20200101T000000Z"
	check "prune: new timer- sampler dir kept" test -d "$PERF/memory/sampler/timer-20990101T000000Z"
	check "prune: non-timer dir kept even when old" test -d "$PERF/memory/sampler/hand-run"

	rm -rf "$(dirname "$PERF")"
	echo "selftest: $fails failure(s)"
	[ "$fails" -eq 0 ]
}

selftest
exit $?
