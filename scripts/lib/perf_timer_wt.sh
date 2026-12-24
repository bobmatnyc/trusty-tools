# shellcheck shell=bash
#
# perf_timer_wt.sh - the timer's checkouts of origin/main and their daily update
#
# What: wt_resolve, wt_present, wt_sha, wt_refresh_due, wt_refresh_steps and
#   wt_dirty_steps (the `--wt-refresh` and `--wt-dirty` children) and
#   run_wt_refresh.
#   #14231: an update never touches the checkout in use. It builds a new
#   detached worktree, WT_SETS/<sha12>-<UTC stamp>, marks it complete (a
#   `<dir>.ok` file beside it), then renames a file over WT_SETS/current that
#   names it. A kill at any point leaves `current` on the old checkout or on
#   the new one, both complete; a directory without its .ok marker is a
#   stopped build and the next update removes it. Only scripts/, testdata/ and
#   the root files are written (sparse checkout, ~600 of 16,000 files).
#   WT_BASE is the first, hand-made checkout. It is used until the first
#   update succeeds, and never changed or removed.
#   Sourced by scripts/perf_timer.sh after its configuration block; it
#   relies on that block's variables (PERF, STATE, LOCK, limits) and on
#   log() and the clock functions defined there.
# Test: `perf_timer_selftest.sh`

# ---- timer checkout ---------------------------------------------------------
# Sets TIMER_CHECKOUT and the paths that come from it. Called at start, before
# each health run and after an update.
wt_resolve() {
	TIMER_CHECKOUT="$WT_BASE"
	wt_cur="$(cat "$WT_SETS/current" 2>/dev/null)"
	case "$wt_cur" in
	'' | */*) ;;
	*) [ -e "$WT_SETS/$wt_cur/.git" ] && TIMER_CHECKOUT="$WT_SETS/$wt_cur" ;;
	esac
	# shellcheck disable=SC2034 # read by run_r2b
	R2B_BASELINE="$TIMER_CHECKOUT/testdata/drift/mem-search/baseline.json" # the 2026-11-16 baseline
	[ -z "$STATUS_WRITER_FIXED" ] || return 0
	STATUS_WRITER="$TIMER_CHECKOUT/scripts/perf_status_write.sh"
	STATUS_WRITER_FALLBACK=""
	if [ ! -x "$STATUS_WRITER" ]; then # status only; see perf_timer.sh "Scripts"
		STATUS_WRITER="$REPO/scripts/perf_status_write.sh"
		# shellcheck disable=SC2034 # read by perf_timer.sh
		STATUS_WRITER_FALLBACK=1
	fi
}
wt_present() { [ -e "$TIMER_CHECKOUT/.git" ] && [ -d "$TIMER_CHECKOUT/scripts" ]; }
wt_sha() { git -C "$TIMER_CHECKOUT" rev-parse --short=12 HEAD 2>/dev/null || echo unknown; }
wt_refresh_due() { [ "$(cat "$STATE/wt-day" 2>/dev/null)" != "$(local_day)" ]; }
wt_clean() { wt_st="$(git -C "$1" status --porcelain 2>/dev/null)" && [ -z "$wt_st" ]; }

# Remove every directory under WT_SETS except the one in use: stopped builds,
# and complete checkouts that are clean. A dirty one stays (wt_dirty_steps
# reports it). The marker goes first, so a kill here leaves a stopped build.
wt_prune_old() {
	for d in "$WT_SETS"/*/; do
		d="${d%/}"
		[ -d "$d" ] && [ "$d" != "$TIMER_CHECKOUT" ] || continue
		if [ -e "$d.ok" ]; then
			wt_clean "$d" || continue
			rm -f "$d.ok"
		fi
		git -C "$REPO" worktree remove --force --force "$d" 2>/dev/null
		rm -rf "$d"
		echo "removed old checkout $(basename "$d");"
	done
}

# Child of run_wt_refresh (`--wt-refresh`, under bounded_run). In the main
# checkout it only fetches and registers worktrees; its HEAD never moves.
wt_refresh_steps() {
	git -C "$REPO" fetch -q origin main || { echo "fetch failed"; return 3; }
	sha="$(git -C "$REPO" rev-parse --verify -q 'refs/remotes/origin/main^{commit}')" ||
		{ echo "origin/main unreadable"; return 4; }
	if wt_present && [ "$(git -C "$TIMER_CHECKOUT" rev-parse HEAD 2>/dev/null)" = "$sha" ] &&
		wt_clean "$TIMER_CHECKOUT"; then
		return 0
	fi
	wt_prune_old
	name="$(printf '%.12s' "$sha")-$(date -u +%Y%m%dT%H%M%SZ)"
	new="$WT_SETS/$name"
	mkdir -p "$WT_SETS" || return 6
	git -C "$REPO" worktree add -q --detach --no-checkout "$new" "$sha" &&
		git -C "$new" sparse-checkout set --cone scripts testdata &&
		git -C "$new" checkout -q --detach --force "$sha" ||
		{ echo "building $name failed"; return 6; }
	[ -d "$new/scripts" ] && wt_clean "$new" || { echo "$name is not clean; not used"; return 7; }
	: >"$new.ok" && printf '%s\n' "$name" >"$WT_SETS/current.tmp" &&
		mv -f "$WT_SETS/current.tmp" "$WT_SETS/current" || { echo "switch to $name failed"; return 8; }
}

# Child of run_wt_refresh (`--wt-dirty`): one line per complete checkout that
# has local changes. Exit 5 if any is dirty, 4 if one could not be read.
wt_dirty_steps() {
	d_rc=0
	for d in "$WT_BASE" "$WT_SETS"/*/; do
		d="${d%/}"
		[ -e "$d/.git" ] || continue
		[ "$d" = "$WT_BASE" ] || [ -e "$d.ok" ] || continue
		if ! d_st="$(git -C "$d" status --porcelain 2>/dev/null)"; then
			echo "$(basename "$d"): git status failed;"
			[ "$d_rc" = 5 ] || d_rc=4
		elif [ -n "$d_st" ]; then
			echo "$(basename "$d"): $(printf '%s\n' "$d_st" | wc -l | tr -d ' ') changed paths, kept as is;"
			d_rc=5
		fi
	done
	return "$d_rc"
}

run_wt_refresh() {
	local_day >"$STATE/wt-day" # once a day, success or not
	before="$(wt_sha)"
	self="$HERE/$(basename "$SELF_PATH")"
	wt_out="$(bounded_run "$WT_REFRESH_S" "$BASH" "$self" --wt-refresh 2>&1)"
	wt_rc=$?
	wt_resolve
	after="$(wt_sha)"
	wt_dirt="$(bounded_run "$WT_DIRTY_S" "$BASH" "$self" --wt-dirty 2>&1 | tr '\n' ' '; exit "${PIPESTATUS[0]}")"
	dirt_rc=$?
	wt_out="$(printf '%s' "$wt_out" | tr '\n' ' ')"
	if [ "$wt_rc" = 0 ]; then
		wt_verdict=ok
		why="origin/main at $after (was $before)"
		log info "timer-checkout refreshed: $before -> $after $wt_out"
	else
		wt_verdict=failed
		why="refresh rc=$wt_rc: $wt_out; using $after"
		log error "timer-checkout refresh failed rc=$wt_rc: $wt_out; routines use $after"
	fi
	if [ "$dirt_rc" = 5 ]; then # every day until someone repairs it
		# A failed update stays `failed`: `alert` would stamp a new result (write_status).
		[ "$wt_verdict" = failed ] || wt_verdict=alert
		why="dirty checkout: $wt_dirt $why"
	elif [ "$dirt_rc" != 0 ]; then
		[ "$wt_verdict" = failed ] || wt_verdict=warn
		why="dirt check rc=$dirt_rc: $wt_dirt $why"
	fi
	case "$dirt_rc" in
	5) alert_state dirty-checkout bad "timer checkout has local changes: $wt_dirt" ;;
	0) alert_state dirty-checkout good "no timer checkout has local changes" ;;
	esac
	[ "$dirt_rc" = 0 ] || log warn "timer-checkout: dirt check rc=$dirt_rc: $wt_dirt"
	write_status timer-checkout "$wt_verdict" "$why" timer-wt
}
