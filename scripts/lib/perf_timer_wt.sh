# shellcheck shell=bash
#
# perf_timer_wt.sh - daily refresh of the timer's detached origin/main worktree
#
# What: wt_present, wt_sha, wt_refresh_due, wt_refresh_steps (the
#   `--wt-refresh` child) and run_wt_refresh.
#   Sourced by scripts/perf_timer.sh after its configuration block; it
#   relies on that block's variables (PERF, STATE, LOCK, limits) and on
#   log() and the clock functions defined there.
# Test: `perf_timer_selftest.sh`

# ---- timer checkout ---------------------------------------------------------
wt_present() { [ -e "$TIMER_CHECKOUT/.git" ] && [ -d "$TIMER_CHECKOUT/scripts" ]; }
wt_sha() { git -C "$TIMER_CHECKOUT" rev-parse --short=12 HEAD 2>/dev/null || echo unknown; }
wt_refresh_due() { in_r2_window && [ "$(cat "$STATE/wt-day" 2>/dev/null)" != "$(local_day)" ]; }

# Child of run_wt_refresh (`--wt-refresh`, under bounded_run). Touches only
# the worktree: the fetch updates the shared refs/remotes/origin/main.
wt_refresh_steps() {
	git -C "$TIMER_CHECKOUT" fetch -q origin main || { echo "fetch failed"; return 3; }
	dirty="$(git -C "$TIMER_CHECKOUT" status --porcelain)" || { echo "status failed"; return 4; }
	[ -z "$dirty" ] || { echo "worktree dirty; checkout skipped"; return 5; }
	# The checkout --force must land on this worktree's own root, nothing else.
	top="$(git -C "$TIMER_CHECKOUT" rev-parse --show-toplevel 2>/dev/null)"
	want="$(cd "$TIMER_CHECKOUT" && pwd -P)"
	[ -n "$top" ] && [ "$top" = "$want" ] || { echo "toplevel '$top' is not '$want'; checkout skipped"; return 7; }
	git -C "$TIMER_CHECKOUT" checkout -q --detach --force origin/main || { echo "checkout failed"; return 6; }
}

run_wt_refresh() {
	local_day >"$STATE/wt-day" # once a day, success or not
	if ! wt_present; then
		log error "timer-checkout missing: $TIMER_CHECKOUT; R2/R2b/R3 will not run"
		write_status timer-checkout failed "missing: $TIMER_CHECKOUT" timer-wt
		return 0
	fi
	before="$(wt_sha)"
	wt_out="$(bounded_run "$WT_REFRESH_S" "$BASH" "$HERE/$(basename "$SELF_PATH")" --wt-refresh 2>&1)"
	wt_rc=$?
	after="$(wt_sha)"
	if [ "$wt_rc" = 0 ]; then
		log info "timer-checkout refreshed: $before -> $after"
		write_status timer-checkout ok "origin/main at $after (was $before)" timer-wt
	else
		wt_out="$(printf '%s' "$wt_out" | tr '\n' ' ')"
		log error "timer-checkout refresh failed rc=$wt_rc: $wt_out; routines use $after"
		write_status timer-checkout failed "refresh rc=$wt_rc: $wt_out; using $after" timer-wt
	fi
}
