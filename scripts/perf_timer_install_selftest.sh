#!/usr/bin/env bash
#
# perf_timer_install_selftest.sh - cases for scripts/perf_timer_install.sh
# (#12742).
#
# Why: launchd runs the install copy, so a copy that cannot run, records the
#   wrong commit, or ships uncommitted edits would break the timer silently.
# What: commits the timer files (from PERF_TIMER_SCRIPTS, default this
#   directory) into a temp git repo, runs the installer from there into a temp
#   dest, and checks: SOURCE_COMMIT is that repo's HEAD; the installed
#   dispatcher runs --dry-run-r3 against a temp PERF_DIR with a stub and a
#   recording status writer; the rendered plist runs the install copy, sets
#   PERF_REPO_ROOT and has no placeholder left (plutil -lint when present); a
#   install without an inbox location is refused and changes nothing; a
#   reinstall ignores an uncommitted edit and keeps the previous copy.
#   Nothing is installed outside the temp dir and launchctl is never run.
# Test: this IS the test. Run `./scripts/perf_timer_install_selftest.sh`.
#
# Portability: bash 3.2 (macOS); needs git and python3.

if [ -z "${BASH_VERSION:-}" ]; then exec bash "$0" "$@"; fi
set -u

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SCRIPTS="${PERF_TIMER_SCRIPTS:-$HERE}"
work="$(mktemp -d "${TMPDIR:-/tmp}/perf_timer_install_selftest.XXXXXX")"
work="$(cd "$work" && pwd)" # one form of the path: the installer normalises --repo
trap 'rm -rf "$work"' EXIT

fails=0
check() { # $1 name, rest: command that must succeed
	name="$1"
	shift
	if "$@"; then echo "ok   $name"; else echo "FAIL $name"; fails=$((fails + 1)); fi
}
lacks() { ! grep -q "$1" "$2"; } # $1 pattern, $2 file
gitq() { git -c user.name=t -c user.email=perf-timer@example.com -c commit.gpgsign=false \
	-c init.defaultBranch=main -c core.hooksPath=/dev/null "$@"; }

src="$work/src"
main="$work/main"
dest="$main/.trusty-mpm/perf/timer-bin"
mkdir -p "$src/scripts/lib" "$src/scripts/launchd" "$main"
for f in perf_timer.sh perf_timer_selftest.sh perf_timer_install.sh perf_proc_mem_sample.py perf_alert_deliver.py \
	launchd/com.trusty.perf-monitoring.plist lib/perf_timer_gate.sh lib/perf_timer_status.sh \
	lib/perf_timer_wt.sh lib/perf_timer_routines.sh lib/perf_timer_health.sh; do
	[ -e "$SCRIPTS/$f" ] && cp -p "$SCRIPTS/$f" "$src/scripts/$f"
done
[ -e "$SCRIPTS/lib/perf_proc_footprint.py" ] && cp -p "$SCRIPTS/lib/perf_proc_footprint.py" "$src/scripts/lib/"
gitq init -q "$src"
gitq -C "$src" add -A
gitq -C "$src" commit -q -m seed
sha="$(git -C "$src" rev-parse HEAD)"

# #14231: with no usable inbox location no alert can be sent, so nothing is installed.
inbox_file="$main/.trusty-mpm/perf/architect-inbox-dir"
mkdir -p "$(dirname "$inbox_file")" "$work/inbox"
for bad in "" "$work/no-such-dir" relative; do
	[ -z "$bad" ] || printf '%s\n' "$bad" >"$inbox_file"
	out="$("$src/scripts/perf_timer_install.sh" --repo "$main" --dest "$dest" --plist-out "$work/out.plist" 2>&1)"
	check "no inbox (${bad##*/}): exits 1" test "$?" -eq 1
	check "no inbox (${bad##*/}): names the file to write" grep -qF "$inbox_file" <<<"$out"
	check "no inbox (${bad##*/}): nothing is installed or rendered" test ! -e "$dest" -a ! -e "$work/out.plist"
	rm -rf "$dest" "$work/out.plist"
done
printf '%s\n' "$work/inbox" >"$inbox_file"

out="$("$src/scripts/perf_timer_install.sh" --repo "$main" --dest "$dest" --plist-out "$work/out.plist" 2>&1)"
check "install: exits 0" test "$?" -eq 0
check "install: SOURCE_COMMIT is the source HEAD" test "$(cat "$dest/SOURCE_COMMIT" 2>/dev/null)" = "$sha"
check "install: dispatcher, libs and R1 present" test -x "$dest/perf_timer.sh" -a -x "$dest/perf_proc_mem_sample.py" \
	-a -f "$dest/lib/perf_timer_routines.sh" -a -f "$dest/lib/perf_timer_gate.sh"
# shellcheck disable=SC2016 # $1 expands in the child shell
check "install: prints the launchctl steps, runs none" bash -c 'printf "%s\n" "$1" | grep -q "launchctl bootstrap gui/"' _ "$out"

check "installed copy: the R1 sampler finds its module" python3 -I "$dest/perf_proc_mem_sample.py" --selftest

# The installed copy runs: R3 dry run against a temp PERF_DIR.
mkdir -p "$work/perf"
printf '#!/bin/sh\nprintf "%%s\\n" "$*" >>"%s/rec.txt"\n' "$work" >"$work/rec.sh"
printf '#!/bin/sh\necho ran >"%s/ran"\n' "$work" >"$work/stub.sh"
chmod +x "$work/rec.sh" "$work/stub.sh"
PERF_DIR="$work/perf" PERF_REPO_ROOT="$main" R3_STUB="$work/stub.sh" STATUS_WRITER="$work/rec.sh" \
	R3_FAKE_PROBE="ncpu=16 l1=1.0 l5=1.0 free_pct=70 level=1 power=AC memory_pid=1 search_pid=2" \
	"$dest/perf_timer.sh" --dry-run-r3 >/dev/null 2>&1
check "installed copy: --dry-run-r3 runs the stub" test -e "$work/ran"
check "installed copy: writes drift-checkup ok" grep -q -- "drift-checkup --verdict ok" "$work/rec.txt"

# Rendered plist: runs the install copy with PERF_REPO_ROOT, no placeholder.
pl="$work/out.plist"
check "plist: runs the install copy" grep -q "<string>$dest/perf_timer.sh</string>" "$pl"
# shellcheck disable=SC2016 # $1/$2 expand in the child shell
check "plist: sets PERF_REPO_ROOT to the main checkout" \
	bash -c 'grep -A1 "<key>PERF_REPO_ROOT</key>" "$1" | grep -q "<string>$2</string>"' _ "$pl" "$main"
check "plist: no placeholder left" lacks '__REPO__\|__BIN__' "$pl"
if command -v plutil >/dev/null 2>&1; then
	check "plist: plutil -lint" plutil -lint -s "$pl"
fi

# Reinstall: an uncommitted edit is not installed; the old copy is kept.
echo "# uncommitted-marker" >>"$src/scripts/perf_timer.sh"
"$src/scripts/perf_timer_install.sh" --repo "$main" --dest "$dest" >/dev/null 2>&1
check "reinstall: uncommitted edit not installed" lacks uncommitted-marker "$dest/perf_timer.sh"
check "reinstall: previous copy kept as .prev" test -f "$dest.prev/SOURCE_COMMIT"

echo "selftest: $fails failure(s)"
[ "$fails" -eq 0 ]
