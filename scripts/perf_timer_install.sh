#!/usr/bin/env bash
#
# perf_timer_install.sh - install the perf-monitoring timer's code into a
# stable directory and render its launchd plist (#12742).
#
# Why: launchd must not run scripts/perf_timer.sh from the main checkout (a
#   detached HEAD the timer cannot move) or from the timer worktree (it moves
#   every day). The job runs a pinned install copy instead, upgraded only by
#   this script.
# What: takes the dispatcher, scripts/lib/perf_timer_*.sh, the R1 sampler and
#   the self-test from the commit HEAD of the checkout this script sits in
#   (`git show <sha>:<path>`, so uncommitted edits are never installed), writes
#   them and SOURCE_COMMIT (the sha) to a temp dir beside DEST, then renames
#   it over DEST. The previous copy is kept as DEST.prev for rollback. With
#   --plist-out it renders scripts/launchd/com.trusty.perf-monitoring.plist
#   from the same commit, replacing __REPO__ and __BIN__. It never runs
#   launchctl and never writes to ~/Library/LaunchAgents; it prints the
#   commands for the operator instead. It refuses, exit 1 and nothing changed,
#   when REPO/.trusty-mpm/perf/architect-inbox-dir names no existing directory.
#   REPO (default: the main checkout of this repository, from
#   `git rev-parse --git-common-dir`) is where .trusty-mpm/perf lives; DEST
#   defaults to REPO/.trusty-mpm/perf/timer-bin.
# Test: `perf_timer_install_selftest.sh`
#
# Usage: scripts/perf_timer_install.sh [--repo DIR] [--dest DIR] [--plist-out FILE]
#
# Portability: bash 3.2 (macOS); needs git.

if [ -z "${BASH_VERSION:-}" ]; then exec bash "$0" "$@"; fi
set -euo pipefail

SRC="$(git -C "$(dirname "${BASH_SOURCE[0]}")" rev-parse --show-toplevel)"
common="$(cd "$SRC" && cd "$(git rev-parse --git-common-dir)" && pwd)"
REPO="$(dirname "$common")"
DEST=""
PLIST_OUT=""
while [ $# -gt 0 ]; do
	case "$1" in
	--repo) REPO="$2"; shift 2 ;;
	--dest) DEST="$2"; shift 2 ;;
	--plist-out) PLIST_OUT="$2"; shift 2 ;;
	*)
		echo "usage: perf_timer_install.sh [--repo DIR] [--dest DIR] [--plist-out FILE]" >&2
		exit 2
		;;
	esac
done
REPO="$(cd "$REPO" && pwd)"
DEST="${DEST:-$REPO/.trusty-mpm/perf/timer-bin}"
case "$DEST" in /*) ;; *) DEST="$PWD/$DEST" ;; esac

# #14231: without a usable inbox location every alert is undeliverable, and the
# only sign would be a status nobody reads. Refuse before anything changes.
inbox_file="$REPO/.trusty-mpm/perf/architect-inbox-dir"
inbox="$(head -n 1 "$inbox_file" 2>/dev/null || true)"
case "$inbox" in /*) ;; *) inbox="" ;; esac
if [ -z "$inbox" ] || [ ! -d "$inbox" ]; then
	{
		echo "ERROR: NOT INSTALLED. The timer could not deliver any alert."
		echo "  $inbox_file must hold the absolute path of the existing Architect inbox directory."
		echo "  Write it, then run this again."
	} >&2
	exit 1
fi

SHA="$(git -C "$SRC" rev-parse HEAD)"
FILES="perf_timer.sh perf_timer_selftest.sh perf_proc_mem_sample.py perf_alert_deliver.py
lib/perf_timer_gate.sh lib/perf_timer_status.sh lib/perf_timer_wt.sh lib/perf_timer_routines.sh
lib/perf_timer_health.sh"

FILES="$FILES lib/perf_proc_footprint.py" # #12742: R1 imports it

mkdir -p "$(dirname "$DEST")"
stage="$(mktemp -d "$(dirname "$DEST")/.timer-bin.XXXXXX")"
trap 'rm -rf "$stage"' EXIT
mkdir -p "$stage/lib"
for f in $FILES; do
	git -C "$SRC" show "$SHA:scripts/$f" >"$stage/$f"
done
chmod 755 "$stage"/*.sh "$stage"/*.py
chmod 644 "$stage"/lib/*.sh
printf '%s\n' "$SHA" >"$stage/SOURCE_COMMIT"
chmod 755 "$stage"

if [ -e "$DEST" ]; then
	rm -rf "$DEST.prev"
	mv "$DEST" "$DEST.prev"
fi
mv "$stage" "$DEST"
trap - EXIT
echo "installed $SHA into $DEST"
[ -e "$DEST.prev" ] && echo "previous copy: $DEST.prev"

if [ -n "$PLIST_OUT" ]; then
	git -C "$SRC" show "$SHA:scripts/launchd/com.trusty.perf-monitoring.plist" |
		sed -e "s|__REPO__|$REPO|g" -e "s|__BIN__|$DEST|g" >"$PLIST_OUT.tmp"
	mv "$PLIST_OUT.tmp" "$PLIST_OUT"
	echo "rendered $PLIST_OUT"
	echo "next (operator): cp \"$PLIST_OUT\" ~/Library/LaunchAgents/com.trusty.perf-monitoring.plist"
	echo "  launchctl bootout gui/\$(id -u)/com.trusty.perf-monitoring 2>/dev/null"
	echo "  launchctl bootstrap gui/\$(id -u) ~/Library/LaunchAgents/com.trusty.perf-monitoring.plist"
fi
