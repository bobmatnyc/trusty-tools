# shellcheck shell=bash
#
# perf_timer_health.sh - the tick checks: overdue results, the Memory and
# Search health checks, and R1; their repeat during a long tick; and the
# delivery of alerts to the Architect inbox (#14231)
#
# What: alert_state, alert_products, deliver_alerts, check_stale, health_init,
#   health_first_wait, run_health, tick_checks,
#   ticker_start, ticker_stop.
#   launchd never starts a second instance of a running job, so while R2, R2b
#   or R3 runs there is no other tick. The ticker, a background subshell of
#   the running tick, repeats the tick checks every TICK_S meanwhile.
#   Sourced by scripts/perf_timer.sh after its configuration block; it
#   relies on that block's variables (PERF, STATE, LOCK, limits) and on
#   log() and the clock functions defined there.
# Test: `perf_timer_selftest.sh`

# alert_state CHECK bad|good TEXT: on a change of state only, append one line
# to health/alerts-due.jsonl, the file the health checks append to as well.
# The state of CHECK is the last `timer-` line for it in that file, so the
# append is the whole change and a kill cannot leave half of it. One printf,
# one O_APPEND write: two writers cannot mix lines. A line cut by a kill is
# closed first. No line is ever removed.
alert_state() {
	a_due="$STATE/health/alerts-due.jsonl"
	a_change=bad
	[ "$2" = bad ] || a_change=recovered
	mkdir -p "$STATE/health"
	a_old="$(cat "$a_due" 2>/dev/null | jq -Rrs --arg c "$1" '[split("\n")[] | fromjson?
		| select(type == "object" and .check == $c and (.id | tostring | startswith("timer-")))]
		| last | .change // "recovered"')"
	[ "$a_old" != "$a_change" ] || return 0
	a_line="$(jq -cn --arg id "timer-$1-$a_change-$(date -u +%s)" --arg ts "$(date -u +%Y-%m-%dT%H:%M:%SZ)" \
		--arg check "$1" --arg change "$a_change" --arg text "$3" \
		'{id: $id, ts: $ts, check: $check, change: $change, text: $text[:600]}')"
	a_cut=""
	if [ -s "$a_due" ] && [ -n "$(tail -c 1 "$a_due")" ]; then a_cut=$'\n'; fi
	if [ -z "$a_old" ] || [ -z "$a_line" ] || ! printf '%s%s\n' "$a_cut" "$a_line" >>"$a_due"; then
		log error "alert $1 $a_change not queued; retried at the next check"
	fi
}

# alert_products CHECK bad|good TEXT: one alert for each product, for a fault
# that hides both. An alert names one product only (#14231), so TEXT never
# quotes another program's output, which can name either.
alert_products() {
	for a_product in memory:Memory search:Search; do
		alert_state "$1-${a_product%:*}" "$2" "Trusty ${a_product#*:}: $3"
	done
}

# Send what is due. INBOX_DIR and INBOX_BIN: see perf_timer.sh's header.
deliver_alerts() {
	mkdir -p "$STATE/health"
	inbox="$INBOX_DIR"
	[ -n "$inbox" ] || inbox="$(head -n 1 "$PERF/architect-inbox-dir" 2>/dev/null)"
	d_out="$(bounded_run "$DELIVER_LIMIT_S" python3 -I "$HERE/perf_alert_deliver.py" \
		--state-dir "$STATE/health" --bin "$INBOX_BIN" --inbox "$inbox")"
	d_rc=$?
	d_out="$(printf '%s\n' "$d_out" | tail -n 1)"
	case "$d_rc" in
	0) write_status alert-delivery ok "$d_out" timer-alerts ;;
	10) write_status alert-delivery warn "$d_out" timer-alerts ;;
	*) log error "alert delivery rc=$d_rc: $d_out"
		write_status alert-delivery failed "rc=$d_rc $d_out" timer-alerts ;;
	esac
}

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
		s_alert=alert_state
		case "$s_tool" in health-checks | proc-mem) s_alert=alert_products ;; esac
		if [ "$s_age" -le "$s_max" ]; then
			"$s_alert" "stale-$s_tool" good "$s_tool has a new result"
			continue
		fi
		"$s_alert" "stale-$s_tool" bad "$s_tool: no result for $((s_age / 60)) min (limit $((s_max / 60)))"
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

# The engine alerts on a missing state file unless `init` ran. `init` runs once
# per installation: HEALTH_SEEN, outside timer-state/, says it did. With that
# file present a missing state file is a lost one, and the engine alerts. An
# engine state without HEALTH_SEEN is an installation from before it.
health_init() { # $1 script
	[ ! -e "$HEALTH_SEEN" ] || return 0
	if [ ! -e "$STATE/health/state.json" ]; then
		i_out="$(bounded_run "$HEALTH_LIMIT_S" python3 -I "$1" init --state-dir "$STATE/health")" || {
			log error "health init failed: $i_out"
			return 0
		}
		log info "health checks: new installation; $i_out"
	fi
	date -u +%Y-%m-%dT%H:%M:%SZ >"$HEALTH_SEEN"
}

# True once per installation: the health script is missing, the checks never ran
# here (no HEALTH_SEEN), and the checkout may only be older than the install.
# Makes the update due again, so this tick runs it and the next one decides.
health_first_wait() {
	[ ! -e "$HEALTH_SEEN" ] && [ ! -e "$STATE/health-wait" ] || return 1
	: >"$STATE/health-wait" || return 1
	rm -f "$STATE/wt-day"
}

# Known-answer checks from the timer checkout; no load limit. PATH gets
# R3_BIN_DIR for this command only, as in R2b.
run_health() {
	wt_resolve
	h_script="$TIMER_CHECKOUT/scripts/perf_health_checks.py"
	if [ ! -f "$h_script" ]; then
		if health_first_wait; then
			log info "health checks: waiting for the first update of the timer checkout"
			write_status health-checks skipped "waiting for the first update of the timer checkout" timer-health
			return 0
		fi
		log error "health checks not run: missing $h_script"
		write_status health-checks failed "missing: $h_script" timer-health
		alert_products health-run bad "health checks did not run: the script is missing from the timer checkout"
		return 0
	fi
	mkdir -p "$STATE/health"
	health_init "$h_script"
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
	case "$h_rc" in
	0 | 10 | 11) alert_products health-run good "health checks run again" ;;
	*) alert_products health-run bad "health checks failed (rc=$h_rc), reason: health-checks in status.json" ;;
	esac
}

tick_checks() {
	check_stale
	run_health
	deliver_alerts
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
