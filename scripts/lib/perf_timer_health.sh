# shellcheck shell=bash
#
# perf_timer_health.sh - the tick checks: overdue results, the Memory and
# Search health checks, and R1; and their repeat during a long tick (#14231)
#
# What: check_stale, run_health, tick_checks, ticker_start, ticker_stop.
#   launchd never starts a second instance of a running job, so while R2, R2b
#   or R3 runs there is no other tick. The ticker, a background subshell of
#   the running tick, repeats the tick checks every TICK_S meanwhile.
#   Sourced by scripts/perf_timer.sh after its configuration block; it
#   relies on that block's variables (PERF, STATE, LOCK, limits) and on
#   log() and the clock functions defined there.
# Test: `perf_timer_selftest.sh`

# One `stale-results` status: alert, naming each routine whose last result
# (write_status: ok, warn or alert; a skipped or failed run is not a result)
# is older than its limit. A routine with no result yet counts from the first
# time it is seen. Runs before the other checks, so a gap in the ticks shows.
check_stale() {
	late=""
	for spec in "health-checks $STALE_TICK_S" "proc-mem $STALE_TICK_S" \
		"sampler-memory $STALE_DAILY_S" "sampler-search $STALE_DAILY_S" \
		"drift-daily $STALE_DAILY_S" "timer-checkout $STALE_DAILY_S"; do
		s_tool="${spec% *}"
		s_max="${spec#* }"
		s_now="$(now_epoch)"
		s_last="$(cat "$STATE/result-$s_tool" 2>/dev/null)"
		case "$s_last" in '' | *[!0-9]*) s_last="" ;; esac
		if [ -z "$s_last" ] || [ "$s_last" -gt "$s_now" ]; then
			echo "$s_now" >"$STATE/result-$s_tool"
			continue
		fi
		s_age=$((s_now - s_last))
		[ "$s_age" -gt "$s_max" ] || continue
		late="$late $s_tool: no result for $((s_age / 60)) min (limit $((s_max / 60)));"
		if [ "$s_tool" = drift-daily ] && [ -s "$STATE/r2b-busy" ]; then
			late="$late last busy reason:$(sed -n 2p "$STATE/r2b-busy")"
		fi
	done
	if [ -n "$late" ]; then
		log warn "overdue results:$late"
		write_status stale-results alert "overdue:$late" timer-stale
	else
		write_status stale-results ok "every result is inside its limit" timer-stale
	fi
}

# Known-answer checks from the timer checkout; no load limit. PATH gets
# R3_BIN_DIR for this command only, as in R2b.
run_health() {
	wt_resolve
	h_script="$TIMER_CHECKOUT/scripts/perf_health_checks.py"
	if [ ! -f "$h_script" ]; then
		log error "health checks not run: missing $h_script"
		write_status health-checks failed "missing: $h_script" timer-health
		return 0
	fi
	mkdir -p "$STATE/health"
	h_out="$(bounded_run "$HEALTH_LIMIT_S" env PATH="$R3_BIN_DIR:$PATH" python3 -I "$h_script" tick \
		--data "$TIMER_CHECKOUT/$HEALTH_DATA" --state-dir "$STATE/health")"
	h_rc=$?
	h_sum="$(printf '%s\n' "$h_out" | tail -n 1)"
	log info "health rc=$h_rc load(L1/L5/L15)=$(loadavg) $h_sum"
	case "$h_rc" in
	0) write_status health-checks ok "$h_sum" timer-health ;;
	10) write_status health-checks warn "$h_sum" timer-health ;;
	11) write_status health-checks alert "$h_sum" timer-health ;;
	124) write_status health-checks failed "exceeded the ${HEALTH_LIMIT_S}s limit; terminated" timer-health ;;
	*) write_status health-checks failed "rc=$h_rc $h_sum" timer-health ;;
	esac
}

tick_checks() {
	check_stale
	run_health
	run_r1
}

# Ends with the tick (ticker_stop, or the EXIT trap), or by itself within 5 s
# when the tick's shell is gone.
ticker_pid=""
ticker_start() {
	(
		quit=""
		trap 'quit=1' TERM # after the check in flight, so no lock is left behind
		next=$(($(now_epoch) + TICK_S))
		while :; do
			while [ "$(now_epoch)" -lt "$next" ]; do
				[ -z "$quit" ] && kill -0 "$$" 2>/dev/null || exit 0
				nap=$((next - $(now_epoch)))
				[ "$nap" -le 5 ] || nap=5
				[ "$nap" -ge 1 ] || nap=1
				sleep "$nap" &
				wait $!
			done
			next=$(($(now_epoch) + TICK_S))
			log info "tick checks during a long tick"
			tick_checks
		done
	) &
	ticker_pid=$!
}
ticker_stop() {
	[ -n "$ticker_pid" ] || return 0
	kill -TERM "$ticker_pid" 2>/dev/null
	[ "${1:-}" = nowait ] || wait "$ticker_pid" 2>/dev/null
	ticker_pid=""
}
