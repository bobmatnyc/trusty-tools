#!/usr/bin/env bash
#
# install_ta_mac_app_selftest.sh — self-test for scripts/install-ta-mac-app.sh
# and for the --install option of assistants-app-native/NativeSession/build-app.sh.
#
# Why: a wrong install replaces the app the owner works with. Each refusal must
#   change nothing, and an interruption must leave a complete app.
# What: every case has its own folder with throwaway bundles: a real compiled
#   program, a real ad-hoc signature. Stubs on PATH:
#     codesign  the real one; only the signing team is made up (an ad-hoc
#               signature has none), from the bundle's TestTeam key
#     gh, git   answer from files of the case; gh runs the script's own --jq
#     ditto, python3  the real ones, plus the interruption a case asks for
#   Nothing outside the temp folder is written; no real app, Dock or key is used.
#   "Red when" beside a case names the change of the script that it catches.
# Usage: ./scripts/install_ta_mac_app_selftest.sh
#        INSTALL_TA_MAC_APP_SUT=<copy> and BUILD_APP_SUT=<copy> run the cases
#        against changed copies of the two scripts.
# Exit:  0 when every case behaves (or skipped off macOS); 1 naming each failure.
# Portability: macOS, bash 3.2.

# #7812: re-exec under bash when started from zsh.
if [ -z "${BASH_VERSION:-}" ]; then exec bash "$0" "$@"; fi
set -euo pipefail

if [ "$(uname -s)" != "Darwin" ]; then
  echo "install_ta_mac_app_selftest: skipped (the script is macOS-only)"
  exit 0
fi

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
SUT="${INSTALL_TA_MAC_APP_SUT:-$SCRIPT_DIR/install-ta-mac-app.sh}"
WORK="$(mktemp -d /tmp/tamac.XXXXXX)"
WORK="$(cd "$WORK" && pwd -P)"
APP_PIDS=""
finish() {
  local pid
  for pid in $APP_PIDS; do
    kill "$pid" 2> /dev/null || true
    wait "$pid" 2> /dev/null || true # bash would report the end after the last line
  done
  rm -rf -- "${WORK:?}"
}
trap finish EXIT

FAILED=""
PASSED=0
fail() {
  echo "FAIL: $CASE: $1" >&2
  if [ -f "$WORK/$CASE/out" ]; then sed 's/^/    | /' "$WORK/$CASE/out" >&2; fi
  FAILED="$FAILED $CASE"
}
# check <text> <command...>: count one assertion.
check() {
  local text="$1"
  shift
  if "$@"; then PASSED=$((PASSED + 1)); else fail "$text"; fi
}
says() { grep -qF -- "$1" "$C/out"; }
is() { [ "$1" = "$2" ]; }
absent() { [ ! -e "$1" ]; }

commit_of() { printf "%040d" "$1"; }
readonly TEAM_A="AAAAAAAAAA" TEAM_B="BBBBBBBBBB"
readonly APP_IDENTIFIER="org.example.app"
# The bundle id of an app that is not this one, to the installer.
readonly OTHER_APP_IDENTIFIER="com.trusty.trusty-assistants.gui"

# ---- stubs ----------------------------------------------------------------

STUBS="$WORK/stubs"
mkdir -p "$STUBS"
REAL_PYTHON="$(python3 -c 'import sys; print(sys.executable)')"
export REAL_PYTHON
cat > "$STUBS/codesign" <<'STUB'
#!/bin/bash
for bundle in "$@"; do :; done
team="$(plutil -extract TestTeam raw -o - "$bundle/Contents/Info.plist" 2> /dev/null)" || team="not set"
case "$*" in
  *"-R="*)
    case "$*" in *"-R=anchor apple generic and certificate leaf[subject.OU] = \"$team\" "*) exit 0 ;; esac
    exit 3 ;;
  "-dvvv "*) /usr/bin/codesign "$@" 2>&1 | sed "s/^TeamIdentifier=.*/TeamIdentifier=$team/" >&2 ;;
  *) exec /usr/bin/codesign "$@" ;;
esac
STUB
cat > "$STUBS/git" <<'STUB'
#!/bin/bash
echo "https://github.com/example/tools.git"
STUB
cat > "$STUBS/gh" <<'STUB'
#!/bin/bash
echo "$*" >> "$CASE_DIR/gh.log"
case "$*" in
  *"/compare/"*) [ -f "$CASE_DIR/compare" ] && cat "$CASE_DIR/compare" ;;
  *"/check-runs"*)
    while [ "$1" != "--jq" ]; do shift; done
    [ -f "$CASE_DIR/checks.json" ] && jq -r "$2" "$CASE_DIR/checks.json" ;;
  *) exit 1 ;;
esac
STUB
# STUB_AT names the point, STUB_DO what happens there.
cat > "$STUBS/ditto" <<'STUB'
#!/bin/bash
echo x >> "$CASE_DIR/ditto.count"
at="ditto-$(($(wc -l < "$CASE_DIR/ditto.count")))"
if [ "$at" = "${STUB_AT:-}" ]; then
  if [ "$STUB_DO" = "start-app" ]; then
    "$CASE_TARGET/Contents/MacOS/Program" > /dev/null 2>&1 9<&- &
    echo "$!" > "$CASE_DIR/started.pid"
  else
    mkdir -p "$2"
    cp "$1/Info.plist" "$2/" # half a copy
    kill "-$STUB_DO" "$PPID"
    exit 0
  fi
fi
exec /usr/bin/ditto "$@"
STUB
cat > "$STUBS/python3" <<'STUB'
#!/bin/bash
if { [ "${3:-}" = "swap" ] || [ "${3:-}" = "create" ]; } && [ ! -e "$CASE_DIR/swapped" ]; then
  : > "$CASE_DIR/swapped"
  case "${STUB_AT:-}" in
    before-swap) kill "-$STUB_DO" "$PPID"; exit 0 ;;
    fail-swap) exit 1 ;;
    after-swap) "$REAL_PYTHON" "$@"; kill "-$STUB_DO" "$PPID"; exit 0 ;;
    damage) "$REAL_PYTHON" "$@"; echo x >> "${5%/Contents}/Contents/Resources/enrollment.json"; exit 0 ;;
  esac
fi
exec "$REAL_PYTHON" "$@"
STUB
# STUB_PS names the format whose list has nothing of this script in it.
cat > "$STUBS/ps" <<'STUB'
#!/bin/bash
case "$*" in *"${STUB_PS:-never}"*) echo "1 /sbin/launchd"; exit 0 ;; esac
exec /bin/ps "$@"
STUB
chmod +x "$STUBS"/*

# ---- throwaway bundles ----------------------------------------------------

echo 'int pause(void); int main(void) { return pause(); }' > "$WORK/program.c"
cc -o "$WORK/program" "$WORK/program.c"

# #14939: the installer parses both files, so they are JSON, in enroll.swift's sorted order.
readonly ENROLLMENT='{"publicKey":"one","uid":"501","user":"t"}'
readonly MAC_UNLOCK='{"publicKey":"two","uid":"501","user":"t"}'
# mkapp <bundle> <commit number or ""> [id] [team] [enrollment] [mac-unlock]
mkapp() {
  local contents="$1/Contents"
  mkdir -p "$contents/MacOS" "$contents/Resources"
  cp "$WORK/program" "$contents/MacOS/Program"
  printf '%s' "${5:-$ENROLLMENT}" > "$contents/Resources/enrollment.json"
  printf '%s' "${6:-$MAC_UNLOCK}" > "$contents/Resources/mac-unlock.json"
  plutil -create xml1 "$contents/Info.plist"
  plutil -insert CFBundleExecutable -string Program "$contents/Info.plist"
  plutil -insert CFBundlePackageType -string APPL "$contents/Info.plist"
  plutil -insert CFBundleIdentifier -string "${3:-$APP_IDENTIFIER}" "$contents/Info.plist"
  if [ "${4:-$TEAM_A}" != "none" ]; then
    plutil -insert TestTeam -string "${4:-$TEAM_A}" "$contents/Info.plist"
  fi
  if [ -n "$2" ]; then
    plutil -insert TrustySourceCommit -string "$(commit_of "$2")" "$contents/Info.plist"
  fi
  /usr/bin/codesign --force --sign - "$1" 2> /dev/null
}
rebuild() { rm -rf -- "${B:?}"; mkapp "$B" "$@"; }

checks_json() { # <gate conclusion> [<other name> <status> <conclusion>]; TOTAL=<count>
  printf '{"total_count":%s,"check_runs":[{"name":"CI gate","status":"completed","conclusion":"%s","app":{"slug":"github-actions"}},' "${TOTAL:-4}" "$1"
  printf '{"name":"Notify on red main (x)","status":"completed","conclusion":"failure","app":{"slug":"github-actions"}},'
  printf '{"name":"Review bot","status":"completed","conclusion":"failure","app":{"slug":"other"}},'
  printf '{"name":"%s","status":"%s","conclusion":%s,"app":{"slug":"github-actions"}}]}\n' \
    "${2:-Skipped job}" "${3:-completed}" "${4:-\"skipped\"}"
}

# A case: commit 1 is installed, commit 2 is built, on main and green.
new_case() {
  CASE="$1" C="$WORK/$1"
  T="$C/Apps/Trusty Native.app" B="$C/build/Trusty Assistants.app" R="$C/rollback"
  mkdir -p "$C/Apps" "$C/build"
  mkapp "$T" 1
  mkapp "$B" 2
  echo ahead > "$C/compare"
  checks_json success > "$C/checks.json"
}
run() {
  RC=0
  rm -f "$C/ditto.count" "$C/swapped"
  CASE_DIR="$C" CASE_TARGET="$T" PATH="$STUBS:$PATH" STUB_AT="${STUB_AT:-}" STUB_DO="${STUB_DO:-}" \
    /bin/bash "$SUT" --target "$T" --rollback-dir "$R" "$@" > "$C/out" 2>&1 || RC=$?
}
install_build() { run --source "$B" "$@"; }

# Everything a run may touch: names, inodes, times, sizes, sums.
snapshot() {
  (set +e
    cd "$C" && find Apps build rollback -exec stat -f '%N %i %m %z' {} + 2> /dev/null | sort
    find Apps build rollback -type f -exec shasum -a 256 {} + 2> /dev/null | sort) || true # no rollback folder yet
}
inode() { stat -f %i "$1"; }
installed_commit() { plutil -extract TrustySourceCommit raw -o - "$T/Contents/Info.plist"; }
complete() { /usr/bin/codesign --verify --strict --deep "$1" 2> /dev/null; }
copies() { find "$R" -mindepth 1 -maxdepth 1 2> /dev/null | wc -l | tr -d ' '; }
copy_commits() {
  local copy
  for copy in "$R"/*; do plutil -extract TrustySourceCommit raw -o - "$copy/Contents/Info.plist"; done | sed 's/^0*//' | xargs
}
# in_place <text>: the last line names the app at the target.
in_place() { check "ends with: IN PLACE: $1" is "$(tail -n 1 "$C/out")" "IN PLACE: $1"; }
# holds <commit number>: the target is that complete app.
holds() {
  check "the target verifies" complete "$T"
  check "the target is commit $1" is "$(installed_commit)" "$(commit_of "$1")"
}
# refuses <text> <run arguments...>: exit 1, the reason, nothing changed.
refuses() {
  local text="$1" before
  shift
  before="$(snapshot)"
  run "$@"
  check "exits 1, not $RC" is "$RC" 1
  check "says: $text" says "$text"
  check "changes nothing" is "$(snapshot)" "$before"
}

# ---- refusals -------------------------------------------------------------

# Red when: the `status` case accepts any answer.
new_case not-on-main
echo diverged > "$C/compare"
refuses "is not on origin/main" --source "$B"
new_case main-unknown
rm "$C/compare"
refuses "did not answer" --source "$B"

# Red when: the loop over the checks ignores a bad row, or the gate is not required.
new_case ci-gate-red
checks_json failure > "$C/checks.json"
refuses '"CI gate" is completed/failure' --source "$B"
new_case ci-other-red
checks_json success Lint completed '"failure"' > "$C/checks.json"
refuses '"Lint" is completed/failure' --source "$B"
new_case ci-pending
checks_json success Lint in_progress null > "$C/checks.json"
refuses '"Lint" is in_progress/none' --source "$B"
new_case ci-none
echo '{"total_count":0,"check_runs":[]}' > "$C/checks.json"
refuses 'no successful "CI gate"' --source "$B"
# Red when: the total that GitHub names is not compared with the rows.
new_case ci-list-cut
TOTAL=5 checks_json success > "$C/checks.json"
refuses "GitHub sent 4 of 5 checks" --source "$B"

# Red when: a build without a recorded commit is accepted.
new_case no-commit
rebuild ""
refuses "records no commit" --source "$B"
refuses "records no commit" --source "$B" --branch-build "$(commit_of 2)"

# Red when: `codesign --verify` is not called or its result is ignored.
new_case bad-signature
echo x >> "$B/Contents/Resources/enrollment.json"
refuses "signature does not verify" --source "$B"
new_case ad-hoc
rebuild 2 "" none
refuses "not signed by an Apple-issued signing team" --source "$B"
new_case installed-damaged
echo x >> "$T/Contents/Resources/enrollment.json"
refuses "the installed app is damaged" --source "$B"

# Red when: one of the comparisons with the installed app is removed.
new_case other-id
rebuild 2 org.example.other
refuses "the bundle id differs" --source "$B"
new_case other-team
rebuild 2 "" "$TEAM_B"
refuses "the signing team differs" --source "$B"
new_case other-enrollment
rebuild 2 "" "" '{"publicKey":"other-key","uid":"501","user":"t"}'
refuses "enrollment.json differs from the installed one in publicKey" --source "$B"
check "prints no enrollment text" is "$(grep other-key "$C/out" || true)" ""
new_case other-unlock
rebuild 2 "" "" "" '{"publicKey":"other-key","uid":"501","user":"t"}'
refuses "mac-unlock.json differs from the installed one in publicKey" --source "$B"
# #14939: Red when: the files are compared by bytes, or a field is not compared.
new_case enrollment-reordered
rebuild 2 "" "" '{"user":"t","publicKey":"one","uid":"501"}' '{"uid":"501","user":"t","publicKey":"two"}'
install_build --dry-run
check "exits 0, not $RC" is "$RC" 0
check "says so" says "DRY RUN: all checks passed"
new_case other-uid
rebuild 2 "" "" '{"publicKey":"one","uid":"502","user":"t"}'
refuses "enrollment.json differs from the installed one in uid" --source "$B"
new_case enrollment-field-missing
rebuild 2 "" "" '{"publicKey":"one","uid":"501"}'
refuses "enrollment.json of the new app has no user" --source "$B"
new_case unlock-field-missing-installed
rm -rf -- "${T:?}"
mkapp "$T" 1 "" "" "" '{"publicKey":"two","user":"t"}'
refuses "mac-unlock.json of the installed app has no uid" --source "$B"
new_case enrollment-unparsable
rebuild 2 "" "" '{"publicKey":"one",'
refuses "enrollment.json of the new app is not a JSON object" --source "$B"
new_case enrollment-not-object
rebuild 2 "" "" '["one","501","t"]'
refuses "enrollment.json of the new app is not a JSON object" --source "$B"

# Red when: refuse_running is not called, or looks at one spelling only.
start_app() { # <program path>
  "$1" > /dev/null 2>&1 &
  APP_PID=$!
  APP_PIDS="$APP_PIDS $APP_PID"
  sleep 0.3
}
new_case running
start_app "$T/Contents/MacOS/Program"
refuses "the app is running (process $APP_PID)" --source "$B"
check "says that the build is kept" says "the build is kept at: $B"
refuses "the app is running" --source "$B" --dry-run
check "does not quit the app" kill -0 "$APP_PID"
kill "$APP_PID"
wait "$APP_PID" 2> /dev/null || true
install_build
check "installs after the app quit" is "$RC" 0
holds 2
new_case running-other-path
ln -s "$C/Apps" "$C/link"
start_app "$C/link/Trusty Native.app/Contents/MacOS/Program"
refuses "the app is running (process $APP_PID)" --source "$B"

# Red when: a list that was not read counts as "not running".
new_case process-list-unread
for format in command= comm=; do
  STUB_PS="$format" refuses "the process list cannot be read" --source "$B"
done

# Red when: the second refuse_running, just before the exchange, is removed.
new_case started-during-copy
STUB_AT=ditto-2 STUB_DO=start-app install_build
APP_PIDS="$APP_PIDS $(cat "$C/started.pid")"
check "exits 1" is "$RC" 1
check "says so" says "the app is running"
holds 1
in_place "the old app, commit $(commit_of 1)"

# Red when: the lock is not taken.
new_case locked
"$REAL_PYTHON" -c 'import fcntl, os, sys, time
fcntl.flock(os.open(sys.argv[1], 0), fcntl.LOCK_EX)
open(sys.argv[2], "w").close()
time.sleep(60)' "$C/Apps" "$C/held" &
APP_PIDS="$APP_PIDS $!"
while [ ! -e "$C/held" ]; do sleep 0.1; done
refuses "another install" --source "$B"

new_case usage
for args in "--branch-build abc" "--nonsense" "--source" "--rollback --first-install"; do
  # shellcheck disable=SC2086 # the words are separate arguments
  run $args
  check "exits 2 for $args" is "$RC" 2
done

# ---- install --------------------------------------------------------------

# Red when: the bundle folder is replaced instead of its Contents (inode), the
# rollback copy is skipped, or a line of the report is missing.
new_case install
before="$(inode "$T")"
old_sum="$(shasum -a 256 "$T/Contents/MacOS/Program" | cut -d ' ' -f 1)"
new_sum="$(shasum -a 256 "$B/Contents/MacOS/Program" | cut -d ' ' -f 1)"
install_build
check "exits 0" is "$RC" 0
holds 2
in_place "the new app, commit $(commit_of 2)"
check "keeps the bundle folder" is "$(inode "$T")" "$before"
check "keeps the build" complete "$B"
copy="$(echo "$R"/000001-*)"
check "the rollback copy verifies" complete "$copy"
check "the rollback copy is commit 1" is "$(copy_commits)" 1
check "no copy is named .app" is "$(find "$R" -name '*.app')" ""
check "leaves no stage" absent "$C/Apps/.ta-mac-app-stage"
for line in "Old commit:  $(commit_of 1)" "New commit:  $(commit_of 2)" "Old program: sha256 $old_sum" \
  "New program: sha256 $new_sum" "Rollback:    $copy" "newer chat server, console or gateway"; do
  check "prints: $line" says "$line"
done
check "asks for the build's commit" grep -q "repos/example/tools/compare/$(commit_of 2)\.\.\.main" "$C/gh.log"
check "asks for its checks" grep -q "repos/example/tools/commits/$(commit_of 2)/check-runs" "$C/gh.log"
before="$(snapshot)"
install_build
check "a second run is unchanged" says "UNCHANGED"
check "a second run changes nothing" is "$(snapshot)" "$before"

new_case branch-build
echo diverged > "$C/compare"
refuses "records commit $(commit_of 2), not $(commit_of 3)" --source "$B" --branch-build "$(commit_of 3)"
install_build --branch-build "$(commit_of 2)"
check "exits 0" is "$RC" 0
check "prints the note" says "NOTE: branch build"
holds 2

# Red when: an absent target is accepted without the option.
new_case first-install
rm -rf -- "${T:?}"
refuses "--first-install" --source "$B"
install_build --first-install
check "exits 0" is "$RC" 0
check "says that nothing was compared" says "NOT compared"
holds 2
check "keeps no rollback copy" absent "$R"
refuses "already installed" --source "$B" --first-install

# Red when: the dry run does not end before the first change.
new_case dry-run
before="$(snapshot)"
install_build --dry-run
check "exits 0" is "$RC" 0
check "says so" says "DRY RUN: all checks passed"
check "changes nothing" is "$(snapshot)" "$before"
echo diverged > "$C/compare"
refuses "is not on origin/main" --source "$B" --dry-run

# Red when: old copies are not deleted, or the wrong ones are.
new_case keep-three
for number in 2 3 4 5 6; do
  rebuild "$number"
  install_build
done
check "keeps 3" is "$(copies)" 3
check "keeps the last 3" is "$(copy_commits)" "3 4 5"
rebuild 5
install_build
rebuild 6
install_build
check "the same app counts once" is "$(copy_commits)" "4 6 5"

# Red when: an error of the clean-up ends the run, or counts as success.
new_case clean-up-fails
for number in 2 3 4; do
  rebuild "$number"
  install_build
done
oldest="$(echo "$R"/000001-*)"
chmod 500 "$oldest"
rebuild 5
install_build
chmod 700 "$oldest"
check "exits 3" is "$RC" 3
check "says so" says "Installed, clean-up failed"
holds 5
in_place "the new app, commit $(commit_of 5)"
newest="$(echo "$R"/000004-*)"
chmod 500 "$newest"
run --rollback
chmod 700 "$newest"
check "a rollback exits 3" is "$RC" 3
check "a rollback says so" says "Installed, clean-up failed"
holds 4
in_place "the restored app, commit $(commit_of 4)"

# ---- interruption ---------------------------------------------------------

# Red when: the exchange is two steps, a copy is made in the target, a signal
# ends the run without clearing the stage, or the last line does not say which
# app is in place.
for signal in TERM KILL; do
  for point in ditto-1 ditto-2 before-swap after-swap; do
    new_case "interrupt-$signal-$point"
    before="$(inode "$T")"
    STUB_AT="$point" STUB_DO="$signal" install_build 2> /dev/null
    check "the run was ended" [ "$RC" -gt 128 ]
    if [ "$point" = "after-swap" ]; then holds 2; else holds 1; fi
    check "keeps the bundle folder" is "$(inode "$T")" "$before"
    if [ "$signal" = "TERM" ]; then
      check "leaves no stage" absent "$C/Apps/.ta-mac-app-stage"
      if [ "$point" = "after-swap" ]; then
        in_place "the new app, commit $(commit_of 2)"
      else
        in_place "the old app, commit $(commit_of 1)"
      fi
    fi
    install_build
    check "the next run works" is "$RC" 0
    holds 2
    check "the next run leaves no stage" absent "$C/Apps/.ta-mac-app-stage"
    check "one rollback copy" is "$(copy_commits)" 1
  done
done

for point in ditto-1 before-swap after-swap; do
  new_case "interrupt-first-install-$point"
  rm -rf -- "${T:?}"
  STUB_AT="$point" STUB_DO=TERM install_build --first-install 2> /dev/null
  check "exits 143" is "$RC" 143
  if [ "$point" = "after-swap" ]; then
    holds 2
    in_place "the new app, commit $(commit_of 2)"
  else
    check "installs nothing" absent "$T"
    in_place "none, no app is installed at $T"
  fi
done
for point in ditto-1 before-swap after-swap; do
  new_case "interrupt-rollback-$point"
  install_build
  STUB_AT="$point" STUB_DO=TERM run --rollback 2> /dev/null
  check "exits 143" is "$RC" 143
  if [ "$point" = "after-swap" ]; then
    holds 1
    in_place "the restored app, commit $(commit_of 1)"
  else
    holds 2
    in_place "the old app, commit $(commit_of 2)"
  fi
  check "keeps the rollback copy" is "$(copy_commits)" 1
done

new_case exchange-fails
STUB_AT=fail-swap install_build
check "exits 1" is "$RC" 1
check "says so" says "the exchange failed"
holds 1
in_place "the old app, commit $(commit_of 1)"

# Red when: the installed app is not verified after the exchange.
new_case damaged-after-exchange
STUB_AT=damage install_build
check "exits 1" is "$RC" 1
check "says so" says "so the exchange was undone"
holds 1
in_place "the old app, commit $(commit_of 1)"
# Red when: a first install that does not verify stays in place.
new_case damaged-first-install
rm -rf -- "${T:?}"
STUB_AT=damage install_build --first-install
check "exits 1" is "$RC" 1
check "says so" says "so it was removed"
check "removes the app" absent "$T"
in_place "none, no app is installed at $T"

# ---- rollback -------------------------------------------------------------

# Red when: the oldest copy is used, or the used one is kept.
new_case rollback
before="$(inode "$T")"
install_build
rebuild 3
install_build
dry="$(snapshot)"
run --rollback --dry-run
check "a dry run passes" is "$RC" 0
check "a dry run changes nothing" is "$(snapshot)" "$dry"
run --rollback
check "exits 0" is "$RC" 0
holds 2
check "keeps the bundle folder" is "$(inode "$T")" "$before"
check "asks GitHub nothing" is "$(grep -c '^api' "$C/gh.log")" 4
start_app "$T/Contents/MacOS/Program"
refuses "the app is running" --rollback
kill "$APP_PID"
wait "$APP_PID" 2> /dev/null || true
run --rollback
holds 1
refuses "there is no older app" --rollback

new_case rollback-bad-copy
install_build
echo x >> "$(echo "$R"/000001-*)/Contents/Resources/enrollment.json"
refuses "signature does not verify" --rollback

new_case rollback-over-damaged
install_build
echo x >> "$T/Contents/Resources/enrollment.json"
run --rollback
check "exits 0" is "$RC" 0
holds 1

# Red when: a copy of the app that is still installed counts as the last one.
new_case rollback-after-interruption
install_build
rebuild 3
STUB_AT=ditto-2 STUB_DO=KILL install_build 2> /dev/null
check "a copy of the installed app is left" is "$(copy_commits)" "1 2"
run --rollback
holds 1

# ---- rename (#14907) ------------------------------------------------------

# Red when: the old bundle is copied or replaced instead of renamed (inode), a
# dry run renames, or a rollback does not use the new name.
new_case rename
OLD="$T" T="$C/Apps/Trusty Assistants.app"
before="$(inode "$OLD")"
dry="$(snapshot)"
install_build --rename-from "$OLD" --dry-run
check "a dry run passes" is "$RC" 0
check "a dry run names the rename" says "Rename:      $OLD"
check "a dry run changes nothing" is "$(snapshot)" "$dry"
install_build --rename-from "$OLD"
check "exits 0" is "$RC" 0
check "says the rename" says "Renamed:     $OLD to $T"
holds 2
check "the old path is gone" absent "$OLD"
check "keeps the bundle folder" is "$(inode "$T")" "$before"
check "the rollback copy is commit 1" is "$(copy_commits)" 1
run --rollback --rename-from "$OLD"
check "rolls back under the new name" is "$RC" 0
holds 1
check "a rollback makes no old path" absent "$OLD"

# Red when: an app with another bundle id at the old path is renamed.
new_case rename-other-app
OLD="$T" T="$C/Apps/Trusty Assistants.app"
rm -rf -- "${OLD:?}"
mkapp "$OLD" 1 com.example.other
refuses "is another app, so it is not replaced" --source "$B" --rename-from "$OLD"
check "the other app stays" complete "$OLD"
check "nothing is at the new path" absent "$T"

# Red when: --rollback replaces a damaged app of another bundle id at the target.
new_case other-app-at-target
install_build
rm -rf -- "${T:?}"
mkapp "$T" 1 "$OTHER_APP_IDENTIFIER"
echo x >> "$T/Contents/Resources/enrollment.json"
refuses "is another app, so it is not replaced" --rollback

# ---- build-app.sh ---------------------------------------------------------

# A small git checkout with the real build-app.sh. Its fixed Python path is
# replaced, so that the case needs none of the gateway's Python packages.
new_case build-app
SRC="${BUILD_APP_SUT:-$SCRIPT_DIR/../assistants-app-native/NativeSession/build-app.sh}"
N="$C/repo/assistants-app-native"
TOOLS="$C/tools"
mkdir -p "$TOOLS" "$C/repo/scripts" "$N/NativeSession" "$N/Artwork" "$N/Sources/TrustyDesktop/Resources/Fonts" \
  "$N/TrustyVoiceParakeet/Licenses"
sed "s#/opt/homebrew/bin/python3#$TOOLS/buildpython#g" "$SRC" > "$N/NativeSession/build-app.sh"
cat > "$TOOLS/buildpython" <<'STUB'
#!/bin/bash
case "$*" in
  *"local_ids.py TA_PASSKEY_DOMAIN"*) echo "${STUB_PASSKEY_DOMAIN:-}" ;;
  *local_ids.py*) echo org.example ;;
  "-I -c "*) ;;
  *) exec "$REAL_PYTHON" "$@" ;;
esac
STUB
cat > "$TOOLS/swift" <<'STUB'
#!/bin/bash
if [ "$1" != "build" ]; then echo '{}'; exit 0; fi
echo built >> "$CASE_DIR/swift.log"
if [ "${BUILD_DOES:-}" = "fail" ]; then exit 1; fi
if [ "${BUILD_DOES:-}" = "edit" ]; then echo edit >> Artwork/TrustyAssistants.icns; fi
mkdir -p .build/release
cp "$CASE_DIR/../program" .build/release/TrustyDesktop
STUB
cat > "$C/repo/scripts/install-ta-mac-app.sh" <<'STUB'
#!/bin/bash
printf '%s\n' "$@" > "$CASE_DIR/install.args"
exit "${INSTALL_EXIT:-0}"
STUB
# shellcheck disable=SC2016 # the stub expands $1
printf '#!/bin/bash\ntouch "$1"\n' > "$N/NativeSession/build-icon.sh"
cp "$SCRIPT_DIR/../assistants-app-native/.gitignore" "$N/"
# #14837: the gateway modules come from the build's own copy line, so a module added there is provided here
# and checked in the built app below; a copy line this cannot read ends the selftest.
MODULES="$(sed -n 's#^cp NativeSession/[{]\([a-z_,]*\)[}]\.py .*#\1#p' "$SRC" | tr ',' ' ')"
if [ -z "$MODULES" ]; then
  echo "install_ta_mac_app_selftest: no NativeSession module copy line in $SRC"
  exit 1
fi
for file in $MODULES; do : > "$N/NativeSession/$file.py"; done
for file in CC-BY-4.0 FluidAudio-LICENSE Parakeet-CREDITS fastcluster-LICENSE; do
  : > "$N/TrustyVoiceParakeet/Licenses/$file.txt"
done
: > "$N/Artwork/TrustyAssistants.icns"
: > "$N/Sources/TrustyDesktop/Resources/Fonts/font.ttf"
chmod +x "$TOOLS"/* "$N/NativeSession"/*.sh "$C/repo/scripts"/*.sh
repo_git() { git -C "$C/repo" -c user.name=t -c user.email=t@example.org -c commit.gpgsign=false "$@"; }
repo_git init -q
repo_git add .
repo_git commit -q -m one
HEAD_COMMIT="$(repo_git rev-parse HEAD)"
BUILT="$N/Trusty Assistants.app"
build() {
  RC=0
  rm -f "$C/install.args" "$C/swift.log"
  CASE_DIR="$C" PATH="$TOOLS:$PATH" TRUSTY_MAC_SIGN_IDENTITY=- \
    /bin/bash "$N/NativeSession/build-app.sh" "$@" > "$C/out" 2>&1 || RC=$?
}
built_commit() { plutil -extract TrustySourceCommit raw -o - "$BUILT/Contents/Info.plist" 2> /dev/null || true; }

build
check "exits 0" is "$RC" 0
check "the build verifies" complete "$BUILT"
check "records the commit" is "$(built_commit | head -n 1)" "$HEAD_COMMIT"
# #14910, #14907: the build number is the commit count; the app is named Trusty Assistants.
check "sets the build number" is "$(plutil -extract CFBundleVersion raw -o - "$BUILT/Contents/Info.plist")" \
  "$(repo_git rev-list --count HEAD)"
check "is named Trusty Assistants" is "$(plutil -extract CFBundleName raw -o - "$BUILT/Contents/Info.plist")" \
  "Trusty Assistants"
for file in $MODULES; do
  check "copies NativeSession/$file.py" is "$([ -f "$BUILT/Contents/Resources/$file.py" ] && echo copied)" copied
done
check "does not install without the option" absent "$C/install.args"
build --install --dry-run
check "exits 0 with --install" is "$RC" 0
check "hands over the build and the options" is "$(cat "$C/install.args")" "--source
$(cd "$N" && pwd)/Trusty Assistants.app
--dry-run"
INSTALL_EXIT=1 build --install
check "reports a refused install" is "$RC" 1
check "keeps the build" complete "$BUILT"
BUILD_DOES=fail build --install
check "a failed build fails" is "$RC" 1
check "a failed build installs nothing" absent "$C/install.args"
# Red when: the commit is written without a look at the working tree.
echo new > "$N/untracked.txt"
build
check "builds with changes" is "$RC" 0
no_commit() { ! plutil -extract TrustySourceCommit raw -o - "$BUILT/Contents/Info.plist" > /dev/null 2>&1; }
check "records no commit with changes" no_commit
build --install
check "--install refuses changes" is "$RC" 1
check "--install refuses before the build" absent "$C/swift.log"
rm "$N/untracked.txt"
# Red when: ignored files are not looked at, or everywhere.
for file in Sources/TrustyDesktop/build/Extra.swift TrustyVoiceParakeet/Sources/LocalSpeech/build/Extra.swift \
  Sources/TrustyDesktop/Resources/Fonts/.DS_Store Artwork/build/x TrustyVoice/Licenses/build/x; do
  mkdir -p "$(dirname "$N/$file")"
  : > "$N/$file"
  check "git status does not show $file" is "$(repo_git status --porcelain)" ""
  build
  check "builds with $file" is "$RC" 0
  check "records no commit with $file" no_commit
  build --install
  check "--install names $file" says "$file"
  check "--install refuses $file" absent "$C/swift.log"
  rm "$N/$file"
done
for file in Config/Local.xcconfig build/x DerivedData/x TrustyVoiceParakeet/.build/x NativeSession/__pycache__/x.pyc; do
  mkdir -p "$(dirname "$N/$file")"
  : > "$N/$file"
done
build
check "allows build output and local settings outside the sources" is "$(built_commit | head -n 1)" "$HEAD_COMMIT"
# Red when: Package.swift gets a local package that build-app.sh does not name.
APP_DIR="$SCRIPT_DIR/../assistants-app-native"
packages="$(sed -n 's/.*\.package(path: "\([^"]*\)".*/\1/p' "$APP_DIR/Package.swift" "$APP_DIR/TrustyVoiceParakeet/Package.swift")"
check "finds a local package" [ -n "$packages" ]
for package in $packages; do
  check "build-app.sh looks at $package" grep -q " $package/Sources" "$SRC"
done
BUILD_DOES=edit build
check "records no commit after a change during the build" no_commit
# Red when: a passkey domain is signed without the profile macOS needs for it.
STUB_PASSKEY_DOMAIN=passkeys.example.test build
check "a passkey domain without a profile stops" is "$RC" 1
check "a passkey domain without a profile names it" says TRUSTY_MAC_PROVISIONING_PROFILE

# #14911: --binary <path> --commit <sha> signs a binary built elsewhere. These cases
# stop before the build and the signing: no swift build runs and nothing is signed.
bin_build() {
  RC=0
  rm -f "$C/swift.log"
  CASE_DIR="$C" PATH="$TOOLS:$PATH" TRUSTY_MAC_SIGN_IDENTITY="" \
    /bin/bash "$N/NativeSession/build-app.sh" "$@" > "$C/out" 2>&1 || RC=$?
}
# bin_refuses <text> <args...>: exit 2 with the reason, and no build started.
bin_refuses() {
  local text="$1"
  shift
  bin_build "$@"
  check "--binary exits 2 for: $text (got $RC)" is "$RC" 2
  check "--binary says: $text" says "$text"
  check "--binary builds nothing for: $text" absent "$C/swift.log"
}
repo_git checkout -q -- . # the "edit" case above changed a tracked file of this temp repo
printf 'not a program\n' > "$C/fake-binary"
OTHER_COMMIT="$(printf '%040d' 7)"
# Red when: a check is missing, or it runs after the build.
bin_refuses "is not an arm64 Mach-O" --binary "$C/fake-binary" --commit "$HEAD_COMMIT"
bin_refuses "is not a file" --binary "$C/missing-binary" --commit "$HEAD_COMMIT"
bin_refuses "needs an absolute path" --binary fake-binary --commit "$HEAD_COMMIT"
bin_refuses "go together" --binary "$WORK/program"
bin_refuses "go together" --commit "$HEAD_COMMIT"
bin_refuses "--commit needs a value" --binary "$WORK/program" --commit
bin_refuses "needs the full 40-hex sha" --binary "$WORK/program" --commit abc123
bin_refuses "is not the HEAD of this checkout" --binary "$WORK/program" --commit "$OTHER_COMMIT"
echo new > "$N/untracked.txt"
bin_refuses "without uncommitted changes" --binary "$WORK/program" --commit "$HEAD_COMMIT"
rm "$N/untracked.txt"
# #14911: the binary's proof, "<binary>.provenance", in the format build-app.sh's header names.
PROOF="$WORK/program.provenance"
PROGRAM_SUM="$(shasum -a 256 "$WORK/program" | cut -d ' ' -f 1)"
prove() { printf 'trusty-binary-provenance 1\ncommit %s\nsha256 %s\n' "$1" "$2" > "$PROOF"; }
# Red when: a binary is signed with no proof that it is the build of --commit.
rm -f "$PROOF"
bin_refuses "has no provenance file" --binary "$WORK/program" --commit "$HEAD_COMMIT"
prove "$OTHER_COMMIT" "$PROGRAM_SUM"
bin_refuses "names commit $OTHER_COMMIT, not --commit $HEAD_COMMIT" --binary "$WORK/program" --commit "$HEAD_COMMIT"
prove "$HEAD_COMMIT" "$(printf '%064d' 1)"
bin_refuses "but $PROOF states $(printf '%064d' 1)" --binary "$WORK/program" --commit "$HEAD_COMMIT"
prove "$HEAD_COMMIT" "$PROGRAM_SUM"
printf 'built-by someone\n' >> "$PROOF"
bin_refuses "is not in the provenance format" --binary "$WORK/program" --commit "$HEAD_COMMIT"
prove "$HEAD_COMMIT" "$PROGRAM_SUM"
# Red when: the checks refuse a good binary. Without an identity it stops before signing.
bin_build --binary "$WORK/program" --commit "$HEAD_COMMIT"
check "a good binary passes the checks (exit 1 at the identity, got $RC)" is "$RC" 1
check "a good binary reaches the identity check" says "TRUSTY_MAC_SIGN_IDENTITY is not set"
check "a good binary builds nothing" absent "$C/swift.log"
rm -f "$PROOF"

# #14910: a shallow clone of a two-commit history counts 1, not 2.
# Red when: the build number comes from a shallow history.
: > "$N/second.txt"
repo_git add assistants-app-native/second.txt
repo_git commit -q -m two
git clone -q --depth 1 "file://$C/repo" "$C/shallow"
check "the clone is shallow" is "$(git -C "$C/shallow" rev-parse --is-shallow-repository)" true
RC=0
rm -f "$C/swift.log"
CASE_DIR="$C" PATH="$TOOLS:$PATH" TRUSTY_MAC_SIGN_IDENTITY=- \
  /bin/bash "$C/shallow/assistants-app-native/NativeSession/build-app.sh" > "$C/out" 2>&1 || RC=$?
check "a shallow checkout exits 2 (got $RC)" is "$RC" 2
check "a shallow checkout says why" says "this checkout is shallow"
check "a shallow checkout builds nothing" absent "$C/swift.log"
check "a shallow checkout makes no app" absent "$C/shallow/assistants-app-native/Trusty Assistants.app"

if [ -n "$FAILED" ]; then
  echo "install_ta_mac_app_selftest: FAILED: $(tr ' ' '\n' <<< "$FAILED" | uniq | xargs)" >&2
  exit 1
fi
echo "install_ta_mac_app_selftest: $PASSED checks"
echo "install_ta_mac_app_selftest: all cases passed"
