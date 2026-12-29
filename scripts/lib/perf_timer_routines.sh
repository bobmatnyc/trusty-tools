# shellcheck shell=bash
#
# perf_timer_routines.sh - the R1, R2, R2b and R3 routines
#
# What: run_r1; r2_due, r2_try, r2_try_save, r2_done, sampler_verdict,
#   run_r2, r2_window_check;
#   in_r2_window, r2b_due, r2b_window_check, run_r2b; r3_due, r3_overdue,
#   run_r3. Schedules and exit mapping are in perf_timer.sh's header.
#   Sourced by scripts/perf_timer.sh after its configuration block; it
#   relies on that block's variables (PERF, STATE, LOCK, limits) and on
#   log() and the clock functions defined there.
# Test: `perf_timer_selftest.sh`


# ---- R1 ---------------------------------------------------------------------
# A missing binary makes perf_proc_mem_sample.py exit 20 (no row written) or the
# shell exit 127: both land in the `failed` branch.
run_r1() {
	summary="$(bounded_run "$R1_LIMIT_S" python3 -I "$HERE/perf_proc_mem_sample.py" 2>&1)"
	rc=$?
	log info "R1 rc=$rc $summary"
	case "$rc" in
	0) write_status proc-mem ok "$summary" timer-r1 ;;
	10) write_status proc-mem warn "$summary" timer-r1 ;;
	11) write_status proc-mem alert "$summary" timer-r1 ;;
	124) write_status proc-mem failed "exceeded the ${R1_LIMIT_S}s limit; terminated" timer-r1 ;;
	*) write_status proc-mem failed "rc=$rc $summary" timer-r1 ;;
	esac
}

# ---- R2 ---------------------------------------------------------------------
# True inside the local window until r2-day holds today: both tools are done,
# or R2 could not run at all (no worktree, missing binaries).
r2_due() {
	hour=$((10#$(local_hour)))
	[ "$hour" -ge "$R2_FIRST_HOUR" ] && [ "$hour" -le "$R2_LAST_HOUR" ] || return 1
	[ "$(cat "$STATE/r2-day" 2>/dev/null)" != "$(local_day)" ]
}

# Day record of one tool, timer-state/r2-try-<tool>, one value per line:
# 1 local day, 2 attempts, 3 attempts stopped early (partial data),
# 4 open|done, 5 last stop reason, 6 busy skips (rc=30). Attempts in neither
# 3 nor 6 were killed or not recorded, so they may have left partial data.
r2_try() { # $1 tool, $2 line; prints nothing unless the record is today's
	[ "$(sed -n 1p "$STATE/r2-try-$1" 2>/dev/null)" = "$(local_day)" ] || return 0
	sed -n "${2}p" "$STATE/r2-try-$1"
}
r2_try_save() { # $1 tool, $2..$6 lines 2-6; fails unless it reads back
	local f="$STATE/r2-try-$1" want
	want="$(printf '%s\n' "$(local_day)" "$2" "$3" "$4" "$5" "$6")"
	printf '%s\n' "$want" >"$f.tmp" && mv -f "$f.tmp" "$f" && [ "$(cat "$f" 2>/dev/null)" = "$want" ]
}
r2_done() { # $1 tool; the record's `done` covers a failed r2-done write
	[ "$(cat "$STATE/r2-done-$1" 2>/dev/null)" = "$(local_day)" ] || [ "$(r2_try "$1" 4)" = "done" ]
}

sampler_verdict() { # $1 tool
	local try_n try_p try_b why
	tool="$1"
	try_n="$(r2_try "$tool" 2)"
	try_n=$((${try_n:-0} + 1))
	try_p="$(r2_try "$tool" 3)"
	try_p="${try_p:-0}"
	try_b="$(r2_try "$tool" 6)"
	try_b="${try_b:-0}"
	# #10210: recorded before the run, so attempts that cannot be counted do not run.
	if ! r2_try_save "$tool" "$try_n" "$try_p" open "no result recorded for attempt $try_n" "$try_b"; then
		log error "R2 $tool not run: timer-state/r2-try-$tool write failed"
		local_day >"$STATE/r2-done-$tool" # if this fails too, the next tick reports again
		write_status "sampler-$tool" failed "not run: timer-state/r2-try-$tool write failed" timer-r2
		return 0
	fi
	stamp="$(date -u +%Y%m%dT%H%M%SZ)"
	while [ -e "$PERF/$tool/sampler/timer-$stamp" ]; do # #10210: one dir per attempt
		sleep 1
		stamp="$(date -u +%Y%m%dT%H%M%SZ)"
	done
	sampler="$TIMER_CHECKOUT/scripts/perf_sampler.sh"
	# shellcheck disable=SC2153 # R2_STUB: env, checked by perf_timer.sh
	[ "$MODE" = "--dry-run-r2" ] && sampler="$R2_STUB"
	bounded_run "$R2_LIMIT_S" "$sampler" --tool "$tool" \
		--duration-s "$R2_DURATION_S" --out-dir "$PERF/$tool/sampler/timer-$stamp"
	s_rc=$? # not rc: write_status sets that global, and the log below needs this one
	if [ "$s_rc" = 30 ]; then # busy skip: no status, not done; retried next tick
		why="sampler stop L1 > 8; load(L1/L5/L15)=$(loadavg)"
		r2_try_save "$tool" "$try_n" "$try_p" open "$why" "$((try_b + 1))" || log error "R2 $tool: r2-try write failed after rc=30"
		log info "R2 $tool busy skip (rc=30): $why; retry next tick in window"
		return 0
	fi
	if [ "$s_rc" = 31 ]; then # #10210: partial data is not a run; retried next tick
		why="host load rose above L1 8 during the run; load(L1/L5/L15)=$(loadavg); partial data in timer-$stamp"
		log info "R2 $tool stopped early (rc=31), attempt $try_n: $why; retry next tick in window"
		if r2_try_save "$tool" "$try_n" "$((try_p + 1))" open "$why" "$try_b"; then
			write_status "sampler-$tool" warn "stopped early on $(local_day), attempt $try_n; will be retried on the next tick until $R2_LAST_HOUR:59; $why" timer-r2
		else
			log error "R2 $tool: r2-try write failed after rc=31"
			write_status "sampler-$tool" failed "stopped early on $(local_day), attempt $try_n; timer-state/r2-try-$tool write failed; $why" timer-r2
		fi
		return 0
	fi
	d="$(local_day)"
	if ! { printf '%s\n' "$d" >"$STATE/r2-done-$tool" && [ "$(cat "$STATE/r2-done-$tool" 2>/dev/null)" = "$d" ]; }; then
		log error "R2 $tool: r2-done stamp write failed; marking r2-try-$tool done instead"
		r2_try_save "$tool" "$try_n" "$try_p" "done" "rc=$s_rc" "$try_b" ||
			log error "R2 $tool: r2-try write failed too; the next tick may run it again"
	fi
	case "$s_rc" in
	0) write_status "sampler-$tool" ok "daily sampler complete" timer-r2 ;;
	124) write_status "sampler-$tool" failed "exceeded the ${R2_LIMIT_S}s limit; terminated" timer-r2 ;;
	*) write_status "sampler-$tool" failed "perf_sampler.sh exit $s_rc" timer-r2 ;;
	esac
	log info "R2 $1 rc=$s_rc" # $1, not $tool: write_status sets that global
}

run_r2() {
	if [ "$MODE" != "--dry-run-r2" ] && ! wt_present; then
		log error "R2 not run: timer-checkout missing: $TIMER_CHECKOUT"
		local_day >"$STATE/r2-day"
		for t in memory search; do
			local_day >"$STATE/r2-done-$t"
			write_status "sampler-$t" failed "timer-checkout missing: $TIMER_CHECKOUT" timer-r2
		done
		return 0
	fi
	missing=""
	for b in jq perl awk ps lsof; do
		command -v "$b" >/dev/null 2>&1 || missing="$missing $b"
	done
	if [ -n "$missing" ]; then
		log error "R2 missing binaries:$missing (PATH=$PATH)"
		local_day >"$STATE/r2-day" # not a busy skip: do not retry every tick
		# Done stamps too, or r2_window_check overwrites the failed status.
		for t in memory search; do local_day >"$STATE/r2-done-$t"; done
		for t in memory search; do
			write_status "sampler-$t" failed "missing binaries:$missing" timer-r2
		done
		return 0
	fi
	log info "R2 start commit=$(wt_sha) load(L1/L5/L15)=$(loadavg)"
	for t in memory search; do
		r2_done "$t" || sampler_verdict "$t"
	done
	if r2_done memory && r2_done search; then local_day >"$STATE/r2-day"; fi
	log info "R2 end load(L1/L5/L15)=$(loadavg)"
}

# After today's window, once per tool: a tool not done today gets one final
# status. `failed` = the last attempt left no result, or no partial data is
# recorded but some attempt left no result; `warn` = partial data; `skipped` =
# every attempt was a busy skip (rc=30), so there is no sample. A day with no attempt follows the rule of
# r2b_window_check, with its own r2-since file.
r2_window_check() {
	local tries partial busy unknown last final why
	today="$(local_day)"
	[ -s "$STATE/r2-since" ] || echo "$today" >"$STATE/r2-since"
	[ $((10#$(local_hour))) -gt "$R2_LAST_HOUR" ] || return 0
	for t in memory search; do
		r2_done "$t" && continue
		[ "$(cat "$STATE/r2-missed-$t" 2>/dev/null)" != "$today" ] || continue
		tries="$(r2_try "$t" 2)"
		partial="$(r2_try "$t" 3)"
		last="$(r2_try "$t" 5)"
		busy="$(r2_try "$t" 6)"
		unknown=$((${tries:-0} - ${partial:-0} - ${busy:-0})) # #10210: killed mid-run
		[ -n "$tries" ] || [[ "$today" > "$(cat "$STATE/r2-since")" ]] || continue
		final=skipped
		if [ -z "$tries" ]; then
			why="window closed without a run on $today; no tick in window"
		elif [ "$((partial + unknown))" -gt 0 ]; then # #10210
			final=warn
			[ "$partial" -gt 0 ] || final=failed
			case "$last" in "no result recorded"*) final=failed ;; esac
			why="window closed without a complete run on $today; attempts: $tries, with partial data: $partial"
			[ "$unknown" = 0 ] || why="$why, result unknown (possibly partial data): $unknown"
			why="$why; last stop reason: $last"
		else
			why="window closed without a run on $today; attempts: $tries, no sample recorded; last busy reason: $last"
		fi
		# Unstamped, this repeats every tick: `failed` keeps skipped_streak at 0.
		if ! { echo "$today" >"$STATE/r2-missed-$t" && [ "$(cat "$STATE/r2-missed-$t" 2>/dev/null)" = "$today" ]; }; then
			log error "R2 $t: r2-missed stamp write failed; the final status repeats each tick"
			final=failed
			why="$why; timer-state/r2-missed-$t write failed"
		fi
		log warn "R2 $t missed $today: $why"
		write_status "sampler-$t" "$final" "$why" timer-r2
	done
}

# ---- R2b ---------------------------------------------------------------------
R2B_PGID_FILE="$STATE/r2b.pgid"
in_r2_window() {
	hour=$((10#$(local_hour)))
	[ "$hour" -ge "$R2_FIRST_HOUR" ] && [ "$hour" -le "$R2_LAST_HOUR" ]
}
r2b_due() { in_r2_window && [ "$(cat "$STATE/r2b-day" 2>/dev/null)" != "$(local_day)" ]; }

# After today's window, once: a day with no R2b run is a `skipped` status.
r2b_window_check() {
	today="$(local_day)"
	[ -s "$STATE/r2b-since" ] || echo "$today" >"$STATE/r2b-since"
	[ $((10#$(local_hour))) -gt "$R2_LAST_HOUR" ] || return 0
	# YYYY-MM-DD sorts as text; the first day this job saw is never reported.
	[[ "$today" > "$(cat "$STATE/r2b-since")" ]] || return 0
	[ "$(cat "$STATE/r2b-day" 2>/dev/null)" != "$today" ] || return 0
	[ "$(cat "$STATE/r2b-missed" 2>/dev/null)" != "$today" ] || return 0
	echo "$today" >"$STATE/r2b-missed"
	why="no tick in window"
	if [ "$(sed -n 1p "$STATE/r2b-busy" 2>/dev/null)" = "$today" ]; then
		why="last busy reason:$(sed -n 2p "$STATE/r2b-busy")"
	fi
	log warn "R2b missed $today: window closed; $why"
	write_status drift-daily skipped "window closed without a run on $today; $why" timer-r2b
}

run_r2b() {
	probe="$(r3_probe)"
	busy="$(r3_busy_reason "$probe")"
	if [ -n "$busy" ]; then
		printf '%s\n%s\n' "$(local_day)" "$busy" >"$STATE/r2b-busy"
		log info "R2b due, skipped: busy:$busy measured: $probe"
		return 0
	fi
	if { [ "$MODE" = "--dry-run-r2b" ] || [ "$MODE" = "--dry-run-r2" ]; } && [ -n "${R2B_STUB:-}" ]; then
		set -- "$R2B_STUB"
	else
		if ! wt_present; then
			log error "R2b not run: timer-checkout missing: $TIMER_CHECKOUT"
			write_status drift-daily failed "timer-checkout missing: $TIMER_CHECKOUT" timer-r2b
			local_day >"$STATE/r2b-day"
			return 0
		fi
		missing=""
		for b in "$R3_BIN_DIR/trusty-search" "$TIMER_CHECKOUT/scripts/drift_test_mem_search.py" "$R2B_BASELINE"; do
			[ -e "$b" ] || missing="$missing $b"
		done
		if [ -n "$missing" ]; then
			log error "R2b missing:$missing"
			write_status drift-daily failed "missing:$missing" timer-r2b
			local_day >"$STATE/r2b-day"
			return 0
		fi
		set -- env PATH="$R3_BIN_DIR:$PATH" python3 -I "$TIMER_CHECKOUT/scripts/drift_test_mem_search.py" \
			--lanes search --baseline "$R2B_BASELINE" --results "$PERF/drift-daily/runs.jsonl"
	fi
	day_v="$(local_day)"
	if ! { printf '%s\n' "$day_v" >"$STATE/r2b-day.tmp" && mv -f "$STATE/r2b-day.tmp" "$STATE/r2b-day" &&
		[ "$(cat "$STATE/r2b-day" 2>/dev/null)" = "$day_v" ]; }; then
		log error "R2b not run: timer-state/r2b-day stamp write failed"
		write_status drift-daily failed "not run: r2b-day stamp write failed" timer-r2b
		return 0
	fi
	rm -f "$STATE/r2b-busy"
	mkdir -p "$PERF/drift-daily"
	r2b_out="drift-daily/timer-$(date -u +%Y%m%dT%H%M%SZ).log"
	write_status drift-daily failed "started $r2b_out; no result recorded" timer-r2b
	log info "R2b start commit=$(wt_sha) measured: $probe"
	grouped_run "$R2B_LIMIT_S" "$R2B_PGID_FILE" "$PERF/$r2b_out" "$@"
	# shellcheck disable=SC2154 # g_rc: set by grouped_run
	r2b_rc=$g_rc
	# Exit 2 is also a refused install.toml (no --golden-private): not a grade.
	if [ "$r2b_rc" = 2 ] && grep -q 'refused:' "$PERF/$r2b_out" 2>/dev/null; then
		r2b_rc=refused
	fi
	case "$r2b_rc" in
	0) write_status drift-daily ok "no findings vs 2026-11-16 baseline; $r2b_out" timer-r2b ;;
	2) write_status drift-daily warn "findings (exit 2; #12374: latency findings too); $r2b_out" timer-r2b ;;
	refused) write_status drift-daily failed "refused (exit 2, install paths); $r2b_out" timer-r2b ;;
	124) write_status drift-daily failed "exceeded the ${R2B_LIMIT_S}s limit; group terminated; $r2b_out" timer-r2b ;;
	*) write_status drift-daily failed "exit $r2b_rc; $r2b_out" timer-r2b ;;
	esac
	log info "R2b rc=$r2b_rc log=$r2b_out load(L1/L5/L15)=$(loadavg)"
}

# ---- R3 ---------------------------------------------------------------------
# Due 14 days after the last start; at once with no stamp, an unparseable one,
# or one more than a day in the future (clock reset).
r3_due() {
	last="$(cat "$STATE/r3-last" 2>/dev/null)"
	case "$last" in '' | *[!0-9]*) return 0 ;; esac
	now="$(now_epoch)"
	[ "$last" -gt $((now + 86400)) ] && return 0
	[ $((now - last)) -ge "$R3_PERIOD_S" ]
}

# Prints how late R3 is and succeeds once it is past R3_OVERDUE_S since the
# last start; with no valid stamp, once a day has passed since the first tick
# that found it due (timer-state/r3-first-due, set here, cleared at start).
r3_overdue() {
	now="$(now_epoch)"
	last="$(cat "$STATE/r3-last" 2>/dev/null)"
	case "$last" in '' | *[!0-9]*) last="" ;; esac
	if [ -n "$last" ] && [ "$last" -le $((now + 86400)) ]; then
		[ $((now - last)) -ge "$R3_OVERDUE_S" ] || return 1
		echo "$(((now - last) / 86400))d since last start"
		return 0
	fi
	first="$(cat "$STATE/r3-first-due" 2>/dev/null)"
	case "$first" in '' | *[!0-9]*)
		echo "$now" >"$STATE/r3-first-due"
		return 1
		;;
	esac
	[ $((now - first)) -ge 86400 ] || return 1
	echo "no valid stamp; due for $(((now - first) / 3600))h"
}

run_r3() {
	probe="$(r3_probe)"
	busy="$(r3_busy_reason "$probe")"
	if [ -n "$busy" ]; then
		if late="$(r3_overdue)"; then
			log warn "R3 overdue ($late), skipped: busy:$busy measured: $probe"
			write_status drift-checkup skipped "overdue ($late); busy:$busy" timer-r3
		else
			log info "R3 due, skipped: busy:$busy measured: $probe"
		fi
		return 0
	fi
	if [ "$MODE" = "--dry-run-r3" ]; then
		# shellcheck disable=SC2153 # R3_STUB: env, checked by perf_timer.sh
		set -- "$R3_STUB"
	else
		if ! wt_present; then
			log error "R3 not run: timer-checkout missing: $TIMER_CHECKOUT"
			write_status drift-checkup failed "timer-checkout missing: $TIMER_CHECKOUT" timer-r3
			return 0
		fi
		missing=""
		for b in "$R3_BIN_DIR/trusty-memory" "$R3_BIN_DIR/trusty-search" "$TIMER_CHECKOUT/scripts/drift_test_mem_search.py"; do
			[ -e "$b" ] || missing="$missing $b"
		done
		if [ -n "$missing" ]; then
			log error "R3 missing:$missing"
			write_status drift-checkup failed "missing:$missing" timer-r3
			return 0
		fi
		set -- env PATH="$R3_BIN_DIR:$PATH" python3 -I "$TIMER_CHECKOUT/scripts/drift_test_mem_search.py" --dream
	fi
	stamp_v="$(now_epoch)"
	if ! { printf '%s\n' "$stamp_v" >"$STATE/r3-last.tmp" && mv -f "$STATE/r3-last.tmp" "$STATE/r3-last" &&
		[ "$(cat "$STATE/r3-last" 2>/dev/null)" = "$stamp_v" ]; }; then
		log error "R3 not run: timer-state/r3-last stamp write failed"
		write_status drift-checkup failed "not run: r3-last stamp write failed" timer-r3
		return 0
	fi
	rm -f "$STATE/r3-first-due"
	mkdir -p "$PERF/drift-checkup"
	r3_out="drift-checkup/timer-$(date -u +%Y%m%dT%H%M%SZ).log"
	write_status drift-checkup failed "started $r3_out; no result recorded" timer-r3
	log info "R3 start commit=$(wt_sha) measured: $probe"
	# shellcheck disable=SC2153 # R3_PGID_FILE: set in perf_timer.sh
	grouped_run "$R3_LIMIT_S" "$R3_PGID_FILE" "$PERF/$r3_out" "$@"
	# shellcheck disable=SC2154 # g_rc: set by grouped_run
	r3_rc=$g_rc
	case "$r3_rc" in
	0) write_status drift-checkup ok "no findings; $r3_out" timer-r3 ;;
	2) write_status drift-checkup warn "findings or refused (exit 2); $r3_out" timer-r3 ;;
	3) write_status drift-checkup failed "aborted, nothing recorded (exit 3); $r3_out" timer-r3 ;;
	124) write_status drift-checkup failed "exceeded the ${R3_LIMIT_S}s limit; group terminated; $r3_out" timer-r3 ;;
	*) write_status drift-checkup failed "exit $r3_rc; $r3_out" timer-r3 ;;
	esac
	log info "R3 rc=$r3_rc log=$r3_out load(L1/L5/L15)=$(loadavg)"
}
