# shellcheck shell=bash
#
# perf_timer_status.sh - status writes, log trimming and output pruning
#
# What: write_status (bounded, behind a short lock), loadavg, trim_file,
#   rotate_logs, prune_outputs and prune_bounded.
#   Sourced by scripts/perf_timer.sh after its configuration block; it
#   relies on that block's variables (PERF, STATE, LOCK, limits) and on
#   log() and the clock functions defined there.
# Test: `perf_timer_selftest.sh`

# ---- logs and pruning -------------------------------------------------------
# Truncate in place, newest lines kept. Writers use `>>`, so this is safe.
trim_file() { # $1 file, $2 max bytes, $3 keep lines
	[ -f "$1" ] || return 1
	size="$(wc -c <"$1" | tr -d ' ')"
	[ "${size:-0}" -gt "$2" ] || return 1
	tmp="$STATE/trim.tmp.$$"
	tail -n "$3" "$1" >"$tmp" && cat "$tmp" >"$1"
	rm -f "$tmp"
	log info "trimmed $(basename "$1") (was ${size} bytes)"
}

rotate_logs() {
	trim_file "$LOG" "$LOG_MAX_BYTES" "$LOG_KEEP_LINES"
	if [ -f "$LAUNCHD_LOG" ] &&
		[ "$(wc -c <"$LAUNCHD_LOG" | tr -d ' ')" -gt "$LAUNCHD_LOG_MAX_BYTES" ]; then
		: >"$LAUNCHD_LOG"
	fi
	return 0
}

prune_outputs() {
	pm="$PERF/proc-mem"
	if [ -d "$pm" ]; then
		# Monthly files sort by name; drop all but the newest PRUNE_MONTHS.
		for f in "$pm"/[0-9][0-9][0-9][0-9]-[0-9][0-9].ndjson; do
			[ -e "$f" ] && printf '%s\n' "$f"
		done | sort -r | tail -n +$((PRUNE_MONTHS + 1)) | while IFS= read -r f; do
			rm -f "$f" && log info "pruned proc-mem/$(basename "$f")"
		done
		# #12742: the same for the daily shim files, by PRUNE_SHIM_DAYS.
		for f in "$pm"/shims-[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9].ndjson; do
			[ -e "$f" ] && printf '%s\n' "$f"
		done | sort -r | tail -n +$((PRUNE_SHIM_DAYS + 1)) | while IFS= read -r f; do
			rm -f "$f" && log info "pruned proc-mem/$(basename "$f")"
		done
		trim_file "$pm/findings.ndjson" "$FINDINGS_MAX_BYTES" "$FINDINGS_KEEP_LINES"
	fi
	for dd in drift-checkup drift-daily; do
		[ -d "$PERF/$dd" ] || continue
		find "$PERF/$dd" -mindepth 1 -maxdepth 1 -type f -name 'timer-[0-9]*T[0-9]*Z.log' \
			-mtime "+$PRUNE_SAMPLER_DAYS" 2>/dev/null | while IFS= read -r old; do
			rm -f "$old" && log info "pruned $dd/$(basename "$old")"
		done
	done
	for t in memory search; do
		d="$PERF/$t/sampler"
		[ -d "$d" ] || continue
		# Only this job's dirs (timer- prefix), by age; never follows symlinks.
		find "$d" -mindepth 1 -maxdepth 1 -type d -name 'timer-[0-9]*T[0-9]*Z' \
			-mtime "+$PRUNE_SAMPLER_DAYS" 2>/dev/null | while IFS= read -r old; do
			rm -rf "$old" && log info "pruned $t/sampler/$(basename "$old")"
		done
	done
	return 0
}

# prune_outputs under a time bound, as a child `perf_timer.sh --prune`
# (bounded_run needs a program, not a shell function). A timeout is logged;
# the next tick prunes again.
prune_bounded() {
	bounded_run "$PRUNE_LIMIT_S" "$BASH" "$HERE/$(basename "$SELF_PATH")" --prune
	log_bound_rc "prune" "$PRUNE_LIMIT_S" "$?"
	return 0
}

# ---- status ---------------------------------------------------------------
# Record one status line via perf_status_write.sh, serialized by a short lock
# because the script does read-modify-write on status.json.
# A graded run (ok, warn, alert) that was written also stamps
# timer-state/result-<tool>, which check_stale reads.
# $1 tool, $2 verdict, $3 reason, $4 job
write_status() {
	tool="$1"
	verdict="$2"
	reason="$3"
	job="$4"
	n=0
	until mkdir "$STATUS_LOCK" 2>/dev/null; do
		n=$((n + 1))
		if [ "$n" -gt 20 ]; then
			if [ -n "$(find "$STATUS_LOCK" -maxdepth 0 -mmin +2 2>/dev/null)" ]; then
				rm -rf "$STATUS_LOCK"
				continue
			fi
			log warn "status lock busy; $tool $verdict not recorded"
			return 0
		fi
		sleep 0.5
	done
	# Bounded: a hung writer must not hold the tick lock or the status lock.
	out="$(bounded_run "$STATUS_WRITE_LIMIT_S" "$STATUS_WRITER" --tool "$tool" \
		--verdict "$verdict" --reason "$reason" --job "$job" \
		--status-file "$STATUS_FILE" 2>&1)"
	rc=$?
	if [ -n "$out" ]; then
		printf '%s\n' "$out" | while IFS= read -r line; do log info "$line"; done
	fi
	case "$rc:$verdict" in 0:ok | 0:warn | 0:alert) now_epoch >"$STATE/result-$tool" ;; esac
	log_bound_rc "status write ($tool $verdict)" "$STATUS_WRITE_LIMIT_S" "$rc"
	rm -rf "$STATUS_LOCK"
	return 0
}

loadavg() { sysctl -n vm.loadavg 2>/dev/null | tr -d '{}' | awk '{printf "%s/%s/%s", $1, $2, $3}'; }
