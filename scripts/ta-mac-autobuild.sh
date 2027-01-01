#!/usr/bin/env bash
#
# ta-mac-autobuild.sh — build and install the Mac app once for each new
# origin/main revision that changes assistants-app-native/ (#14911).
#
# Why: the app in /Applications stays on an old build until someone runs
#   build-app.sh and install-ta-mac-app.sh by hand.
# What: one run, started by the LaunchAgent every 600 s
#   (scripts/launchd/com.trusty.ta-mac-autobuild.plist):
#   1. Fetch origin/main. Compare it with the stamped revision; no change
#      under assistants-app-native/ ends the run without output.
#   2. Build only when the 15-minute load average is below 16 and the build
#      lease census has a free slot. Otherwise print one line and exit 0; the
#      next interval tries again.
#   3. Stamp the revision "building", then build it with
#      NativeSession/build-app.sh in a clean detached worktree under the state
#      directory. Move the app to <state>/staged/ and remove the worktree.
#   4. Install only with scripts/install-ta-mac-app.sh, which verifies the
#      signature, team, bundle id and enrollment before the swap. While the app
#      runs, or while CI of the revision is not finished, the build stays
#      staged; each later run tries the install again. The app is never quit.
#      Installer exit 3 (installed and verified, clean-up failed) counts as
#      installed.
#   5. A failed step stamps the revision "failed": the installed app stays, and
#      the revision is not built again. Each failed revision owes one notice to
#      the Architect inbox (`trusty-architect-inbox notify`, as
#      scripts/perf_alert_deliver.py does), kept in notices-due/ apart from the
#      stamp. Every run retries the owed ones; a delivered one is recorded in
#      notified and its due file deleted, so a newer stamp never loses one.
#   Fetch and build each run in their own process group under a time limit;
#   at the limit the group gets TERM, then KILL 10 s later. A timed-out build
#   fails; a timed-out fetch defers and leaves the stamp.
#   Lock: an flock on <state>/run.lock, held on descriptor 9 for the run. The
#   kernel drops it when the run ends, so no lock is ever stale and no pid is
#   read. Steps run with descriptor 9 closed, so a left-over child holds none.
#   A run that finds the stamp "building" holds the lock, so the run that
#   stamped it has ended: that revision fails. The first run of all only
#   records origin/main.
# Test: scripts/tests/test_ta_mac_autobuild.py
#
# Switch the service off, and on again (the plist is rendered once, see
# assistants-app-native/README.md "Automatic rebuild on this Mac"):
#   launchctl bootout gui/$(id -u)/com.trusty.ta-mac-autobuild
#   launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/com.trusty.ta-mac-autobuild.plist
#
# Environment:
#   TRUSTY_MAC_SIGN_IDENTITY  codesign identity, read by build-app.sh (required)
#   TA_AUTOBUILD_REPO         checkout to fetch in (default: this script's repo)
#   State directory: always ~/.local/state/ta-mac-autobuild; the Mac app reads
#   staged builds there and gets no LaunchAgent environment.
#   TA_AUTOBUILD_TEST_ONLY_STATE_DIR, TA_AUTOBUILD_TEST_ONLY_BUILD_LIMIT_S
#   (default 5400), TA_AUTOBUILD_TEST_ONLY_FETCH_LIMIT_S (default 300): tests
#   only; the plist never sets them
#   TA_AUTOBUILD_LOCAL_XCCONFIG  optional Config/Local.xcconfig copied into
#                             each build worktree; TA_APP_ID_PREFIX and the
#                             other local_ids.py variables work too
#   ARCHITECT_INBOX_BIN       notice command (default trusty-architect-inbox)
#   ARCHITECT_INBOX_DIR       Architect inbox directory for the notice
#   TM_BIN                    tm, for `tm build-lease --census` (default tm)
# State files: stamp ("<sha> <baseline|building|staged|installed|failed>"),
#   notices-due/<sha> (reason of an owed notice), notified (one sha per
#   delivered notice), run.lock, fetch.log, build-<sha>.log, install-<sha>.log.
# Exit: 0 nothing to do, deferred, staged or installed; 1 a step failed.
# Portability: macOS, bash 3.2.

# #7812: re-exec under bash when started from zsh.
if [ -z "${BASH_VERSION:-}" ]; then exec bash "$0" "$@"; fi
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
REPO="${TA_AUTOBUILD_REPO:-$(cd "$SCRIPT_DIR/.." && pwd -P)}"
STATE="${TA_AUTOBUILD_TEST_ONLY_STATE_DIR:-$HOME/.local/state/ta-mac-autobuild}"
INBOX_BIN="${ARCHITECT_INBOX_BIN:-trusty-architect-inbox}"
TM_BIN="${TM_BIN:-tm}"
readonly APP_DIR="assistants-app-native"
readonly APP_NAME="Trusty Assistants.app"
readonly LOAD_MAX=16
readonly SESSION="ta-mac-autobuild"
BUILD_LIMIT_S="${TA_AUTOBUILD_TEST_ONLY_BUILD_LIMIT_S:-5400}"
FETCH_LIMIT_S="${TA_AUTOBUILD_TEST_ONLY_FETCH_LIMIT_S:-300}"
readonly TIMED_OUT=124

say() { printf '%s ta-mac-autobuild: %s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$*"; }
git_repo() { git -C "$REPO" "$@"; }

mkdir -p "$STATE/staged" "$STATE/work" "$STATE/notices-due"

# ---- one run at a time ----------------------------------------------------

worktree="" step_pid=""
cleanup() {
  # A step has its own group, so ending this run (launchctl bootout) ends it too.
  if [ -n "$step_pid" ]; then kill -TERM -- "-$step_pid" 2> /dev/null || true; fi
  if [ -n "$worktree" ] && [ -e "$worktree" ]; then
    git_repo worktree remove --force "$worktree" > /dev/null 2>&1 || rm -rf -- "${worktree:?}"
    git_repo worktree prune > /dev/null 2>&1 || true
  fi
}
# The open file on descriptor 9 carries the lock; perl only takes it.
exec 9>> "$STATE/run.lock"
perl -MFcntl=:flock -e 'open(my $fd, ">&=", 9) or exit 2; flock($fd, LOCK_EX | LOCK_NB) or exit 1' \
  || exit 0
trap cleanup EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM

# Run a step in its own process group, with stdin and descriptor 9 closed.
# Its status, or TIMED_OUT after <limit> s; members left behind get TERM.
run_bounded() { # <limit s> <log> <command...>
  local limit="$1" log="$2" pid waited=0 rc=0
  shift 2
  perl -e 'setpgrp(0, 0); exec { $ARGV[0] } @ARGV or exit 127' "$@" >> "$log" 2>&1 < /dev/null 9>&- &
  pid=$!
  step_pid="$pid"
  while kill -0 "$pid" 2> /dev/null; do
    if [ "$waited" -ge "$limit" ]; then
      kill -TERM -- "-$pid" 2> /dev/null || true
      waited=0
      while kill -0 "$pid" 2> /dev/null && [ "$waited" -lt 10 ]; do sleep 1; waited=$((waited + 1)); done
      kill -KILL -- "-$pid" 2> /dev/null || true
      wait "$pid" 2> /dev/null || true
      step_pid=""
      return "$TIMED_OUT"
    fi
    sleep 1
    waited=$((waited + 1))
  done
  wait "$pid" || rc=$?
  kill -TERM -- "-$pid" 2> /dev/null || true
  step_pid=""
  return "$rc"
}

# ---- stamp and notices ----------------------------------------------------

STAMP_SHA="" STAMP_STATUS=""
if [ -f "$STATE/stamp" ]; then read -r STAMP_SHA STAMP_STATUS < "$STATE/stamp" || true; fi
stamp() { # <sha> <status>
  printf '%s %s\n' "$1" "$2" > "$STATE/stamp.next"
  mv "$STATE/stamp.next" "$STATE/stamp"
  STAMP_SHA="$1" STAMP_STATUS="$2"
}

delivered() { grep -qx "$1" "$STATE/notified" 2> /dev/null; }

# Send every owed notice once. A delivered sha is recorded before its due file
# goes, so a run that ends in between never sends it again.
deliver_notices() {
  local due sha why
  for due in "$STATE"/notices-due/*; do
    [ -f "$due" ] || continue
    sha="${due##*/}"
    if ! delivered "$sha"; then
      why="$(cat "$due")"
      if ! "$INBOX_BIN" notify --kind blocker --session "$SESSION" \
        "Mac app autobuild of ${sha:0:12} failed: $why. The installed app is unchanged; the next revision is built. [$SESSION $sha]" \
        > /dev/null 2>&1; then
        say "notice for $sha could not be sent; the next run tries again"
        continue
      fi
      echo "$sha" >> "$STATE/notified"
      say "notice sent for $sha"
    fi
    rm -f -- "$due"
  done
}

fail() { # <sha> <why>
  if ! delivered "$1"; then
    printf '%s\n' "$2" > "$STATE/notices-due/.$1"
    mv "$STATE/notices-due/.$1" "$STATE/notices-due/$1"
  fi
  stamp "$1" failed
  say "FAILED $1: $2"
  deliver_notices
  exit 1
}

# ---- install --------------------------------------------------------------

staged_app() { printf '%s/staged/%s/%s' "$STATE" "$1" "$APP_NAME"; }

# Install the staged build of the stamped revision, or keep it staged.
try_install() {
  local sha="$STAMP_SHA" log out rc=0
  log="$STATE/install-$sha.log"
  [ -d "$(staged_app "$sha")" ] || fail "$sha" "the staged build is missing"
  out="$("$REPO/scripts/install-ta-mac-app.sh" --source "$(staged_app "$sha")" 2>&1)" || rc=$?
  printf '%s\n' "$out" > "$log"
  if [ "$rc" = 0 ] || [ "$rc" = 3 ]; then
    stamp "$sha" installed
    rm -rf -- "${STATE:?}/staged/$sha"
    if [ "$rc" = 3 ]; then
      say "installed $sha; the installer's clean-up failed: $(tail -n 1 <<< "$out"); log $log"
    else
      say "installed $sha"
    fi
    return 0
  fi
  case "$out" in
    *"REFUSED: the app is running"*)
      say "staged $sha: the app is running; it installs on a run after the app quits"
      return 0 ;;
    *"is not green: \""*"\" is queued/"* | *"is not green: \""*"\" is in_progress/"* \
      | *"is not green: \""*"\" is pending/"* | *"is not green: \""*"\" is waiting/"* \
      | *"is not green: no successful \"CI gate\""* | *"Run again later."* \
      | *"GitHub did not answer"* | *"GitHub did not list"*)
      say "staged $sha: CI of the revision is not finished; the next run tries again"
      return 0 ;;
  esac
  fail "$sha" "install-ta-mac-app.sh exited $rc ($(tail -n 1 <<< "$out")); log $log"
}

# ---- gates ----------------------------------------------------------------

load_ok() {
  local load
  load="$(sysctl -n vm.loadavg 2> /dev/null | awk '{ print $4 }')" || load=""
  if ! awk -v l="$load" -v m="$LOAD_MAX" 'BEGIN { exit !(l ~ /^[0-9.]+$/ && l + 0 < m) }'; then
    say "deferred: 15-minute load is ${load:-unreadable}, the limit is below $LOAD_MAX"
    return 1
  fi
}

# Free when the census counts fewer builds, leased or not, than its ceiling.
lease_ok() {
  local census counts
  census="$("$TM_BIN" build-lease --census 2> /dev/null)" || census=""
  counts="$(sed -nE 's/.*: ([0-9]+) build group\(s\) without a lease, ([0-9]+) lease\(s\) held, ceiling ([0-9]+).*/\1 \2 \3/p' \
    <<< "$census" | head -n 1)"
  if [ -z "$counts" ]; then
    say "deferred: the build lease census cannot be read"
    return 1
  fi
  # An unusable store lists no holders, which is not the same as none.
  if grep -q "lease store unusable" <<< "$census"; then
    say "deferred: the build lease store is unusable: $(grep -m 1 "lease store unusable" <<< "$census")"
    return 1
  fi
  # shellcheck disable=SC2086 # three numbers
  set -- $counts
  if [ $(($1 + $2)) -ge "$3" ]; then
    say "deferred: no build lease is free ($2 held, $1 unleased, ceiling $3)"
    return 1
  fi
}

# ---- build ----------------------------------------------------------------

build() { # <sha>
  local sha="$1" log="$STATE/build-$1.log" built
  worktree="$STATE/work/$sha"
  rm -rf -- "${worktree:?}"
  git_repo worktree prune > /dev/null 2>&1 || true
  git_repo worktree add --detach "$worktree" "$sha" > "$log" 2>&1 \
    || fail "$sha" "the worktree could not be made; log $log"
  if [ -n "${TA_AUTOBUILD_LOCAL_XCCONFIG:-}" ]; then
    cp "$TA_AUTOBUILD_LOCAL_XCCONFIG" "$worktree/$APP_DIR/Config/Local.xcconfig" \
      || fail "$sha" "TA_AUTOBUILD_LOCAL_XCCONFIG cannot be copied"
  fi
  say "building $sha"
  local rc=0
  run_bounded "$BUILD_LIMIT_S" "$log" "$worktree/$APP_DIR/NativeSession/build-app.sh" || rc=$?
  if [ "$rc" = "$TIMED_OUT" ]; then fail "$sha" "build-app.sh timed out after $BUILD_LIMIT_S s; log $log"; fi
  [ "$rc" = 0 ] || fail "$sha" "build-app.sh failed (exit $rc); log $log"
  built="$worktree/$APP_DIR/$APP_NAME"
  [ -d "$built/Contents" ] || fail "$sha" "build-app.sh left no app; log $log"
  mkdir -p "$STATE/staged/$sha"
  mv "$built" "$(staged_app "$sha")" || fail "$sha" "the build cannot be moved to $STATE/staged"
  git_repo worktree remove --force "$worktree" >> "$log" 2>&1 || say "the worktree $worktree was not removed"
  worktree=""
  stamp "$sha" staged
}

# ---- main -----------------------------------------------------------------

if [ "$STAMP_STATUS" = building ]; then
  # The lock is ours, so the run that stamped it has ended mid-build.
  fail "$STAMP_SHA" "the build run ended before it finished"
fi
deliver_notices

: > "$STATE/fetch.log"
rc=0
run_bounded "$FETCH_LIMIT_S" "$STATE/fetch.log" \
  git -C "$REPO" fetch --quiet origin "+refs/heads/main:refs/remotes/origin/main" || rc=$?
if [ "$rc" = "$TIMED_OUT" ]; then
  say "deferred: git fetch of origin main timed out after $FETCH_LIMIT_S s"
  exit 0
elif [ "$rc" != 0 ]; then
  say "deferred: git fetch of origin main failed (exit $rc); log $STATE/fetch.log"
  exit 0
fi
head="$(git_repo rev-parse --verify --quiet "refs/remotes/origin/main^{commit}")" \
  || { say "deferred: origin/main cannot be read"; exit 0; }

if [ -z "$STAMP_SHA" ]; then
  stamp "$head" baseline
  say "first run: recorded origin/main $head; the next app change is built"
  exit 0
fi
changed=1
if git_repo cat-file -e "$STAMP_SHA^{commit}" 2> /dev/null \
  && git_repo diff --quiet "$STAMP_SHA" "$head" -- "$APP_DIR"; then
  changed=0
fi
if [ "$changed" = 0 ]; then
  if [ "$STAMP_STATUS" = staged ]; then try_install; fi
  exit 0
fi

load_ok || exit 0
lease_ok || exit 0
if [ "$STAMP_STATUS" = staged ]; then
  rm -rf -- "${STATE:?}/staged/$STAMP_SHA"
  say "dropped the staged build of $STAMP_SHA; $head replaces it"
fi
stamp "$head" building
build "$head"
try_install
