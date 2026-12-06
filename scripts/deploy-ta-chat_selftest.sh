#!/usr/bin/env bash
#
# deploy-ta-chat_selftest.sh — self-test for scripts/deploy-ta-chat.sh (#12453).
#
# Why: the deploy script runs `rsync --delete` into the live ta-chat folder and
#   restarts its LaunchAgent; a wrong exclusion deletes the server's state and
#   a loose sha check deploys the wrong tree. Neither may be found on the live
#   deploy.
# What: builds a temp git repo holding a fake chat folder (one commit, then a
#   dirty working tree), a temp destination seeded with the server's state,
#   and a stub `launchctl` first on PATH that records its argv. TMPDIR points
#   into the test dir, so a leftover temp dir is seen. Cases:
#     usage      no --git-rev, a short sha, an uppercase sha and an unknown
#                argument exit 2
#     refusals   a 40-hex sha not in the repo, a destination with no
#                server.py and a missing destination exit 1; nothing changed
#     dry-run    prints the plan; the destination and SOURCE_SHA unchanged;
#                launchctl not called
#     deploy     the commit's files copied, not the dirty working tree; a
#                stale file deleted; test_*.py and __pycache__ not copied;
#                .run/, __pycache__/, SOURCE_SHA backups and other *.bak-*
#                files kept; SOURCE_SHA is the sha and a newline; kickstart
#                called once with -k gui/<uid>/com.bobmatnyc.ta-chat
#     no-restart SOURCE_SHA written, launchctl not called
#     cleanup    no deploy-ta-chat.* temp dir left
#
# Usage: ./scripts/deploy-ta-chat_selftest.sh
# Exit:  0 when every case behaves; 1 naming each case that does not.
# Portability: bash 3.2 (macOS) and bash 5 (Linux); git and rsync.

# #7812: re-exec under bash when started from zsh (the harness shell).
if [ -z "${BASH_VERSION:-}" ]; then exec bash "$0" "$@"; fi
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
DEPLOY="$SCRIPT_DIR/deploy-ta-chat.sh"
CHAT="crates/trusty-assistants/prototype/chat"

PASSED=0
FAILED=0
pass() { echo "ok   $1"; PASSED=$((PASSED + 1)); }
fail() { echo "FAIL $1: $2"; FAILED=$((FAILED + 1)); }
expect_eq() {
  if [ "$2" = "$3" ]; then pass "$1"; else fail "$1" "saw [$2], want [$3]"; fi
}
expect_file() { if [ -e "$2" ]; then pass "$1"; else fail "$1" "missing $2"; fi; }
expect_gone() { if [ -e "$2" ]; then fail "$1" "still present: $2"; else pass "$1"; fi; }

T="$(cd "$(mktemp -d /tmp/ta-deploy-st.XXXXXX)" && pwd -P)"
# shellcheck disable=SC2329  # invoked through the trap below
cleanup() { rm -rf "$T"; }
trap cleanup EXIT

# ── fixtures: repo, destination, launchctl stub ─────────────────────────
REPO="$T/repo"
mkdir -p "$REPO/$CHAT/static" "$REPO/$CHAT/__pycache__"
git -C "$REPO" init -q
echo "print('v1')" > "$REPO/$CHAT/server.py"
echo "page v1" > "$REPO/$CHAT/static/index.html"
echo "test" > "$REPO/$CHAT/test_server.py"
echo "bytecode" > "$REPO/$CHAT/__pycache__/server.cpython.pyc"
git -C "$REPO" add -f .
git -C "$REPO" -c user.name=t -c user.email=t@example.invalid commit -q -m v1
SHA="$(git -C "$REPO" rev-parse HEAD)"
echo "print('dirty')" > "$REPO/$CHAT/server.py"   # uncommitted: must never deploy

DEST="$T/dest"
seed_dest() {
  rm -rf "$DEST"
  mkdir -p "$DEST/.run/attachments" "$DEST/__pycache__" "$DEST/static"
  echo "print('old')" > "$DEST/server.py"
  echo "stale" > "$DEST/stale.py"
  echo "ledger" > "$DEST/.run/ledger.jsonl"
  echo "123" > "$DEST/.run/server.pid"
  echo "att" > "$DEST/.run/attachments/att_x.txt"
  echo "old pyc" > "$DEST/__pycache__/old.cpython.pyc"
  printf '%s\n' "0000000000000000000000000000000000000000" > "$DEST/SOURCE_SHA"
  echo "bak" > "$DEST/SOURCE_SHA.bak-20261204T1658Z"
  echo "bak" > "$DEST/static/index.html.bak-20261204T1655Z"
}

STUB="$T/bin"
mkdir -p "$STUB"
CALLS="$T/launchctl.calls"
cat > "$STUB/launchctl" <<EOF
#!/bin/sh
echo "\$*" >> "$CALLS"
EOF
chmod +x "$STUB/launchctl"
mkdir -p "$T/tmp"

# run NAME ARGS...: the deploy script's output to $T/NAME.out; sets RC.
run() {
  local name="$1"
  shift
  rm -f "$CALLS"
  (PATH="$STUB:$PATH" TMPDIR="$T/tmp" bash "$DEPLOY" "$@") > "$T/$name.out" 2>&1 && RC=0 || RC=$?
}
calls() { if [ -f "$CALLS" ]; then wc -l < "$CALLS" | tr -d ' '; else echo 0; fi; }
listing() { (cd "$DEST" && find . -type f | sort | xargs cksum); }

# ── usage ────────────────────────────────────────────────────────────────
seed_dest
run no_rev --repo "$REPO" --dest "$DEST"
expect_eq "usage: no --git-rev exits 2" "$RC" 2
run short --git-rev "${SHA:0:12}" --repo "$REPO" --dest "$DEST"
expect_eq "usage: a short sha exits 2" "$RC" 2
UPPER="$(printf '%s' "$SHA" | tr 'a-f' 'A-F')"
run upper --git-rev "$UPPER" --repo "$REPO" --dest "$DEST"
expect_eq "usage: an uppercase sha exits 2" "$RC" 2
run unknown --git-rev "$SHA" --repo "$REPO" --dest "$DEST" --bogus
expect_eq "usage: an unknown argument exits 2" "$RC" 2

# ── refusals ─────────────────────────────────────────────────────────────
BEFORE="$(listing)"
run absent --git-rev "$(printf 'a%.0s' $(seq 40))" --repo "$REPO" --dest "$DEST"
expect_eq "refusal: a sha not in the repo exits 1" "$RC" 1
mkdir -p "$T/empty"
run noserver --git-rev "$SHA" --repo "$REPO" --dest "$T/empty"
expect_eq "refusal: a destination with no server.py exits 1" "$RC" 1
run nodest --git-rev "$SHA" --repo "$REPO" --dest "$T/missing"
expect_eq "refusal: a missing destination exits 1" "$RC" 1
expect_eq "refusal: the destination is unchanged" "$(listing)" "$BEFORE"
expect_eq "refusal: launchctl not called" "$(calls)" 0

# ── dry run ──────────────────────────────────────────────────────────────
run dry --git-rev "$SHA" --repo "$REPO" --dest "$DEST" --dry-run
expect_eq "dry-run: exits 0" "$RC" 0
expect_eq "dry-run: the destination is unchanged" "$(listing)" "$BEFORE"
expect_eq "dry-run: launchctl not called" "$(calls)" 0
if grep -q 'stale.py' "$T/dry.out" && grep -q "would run: launchctl kickstart -k" "$T/dry.out"; then
  pass "dry-run: prints the rsync plan and the restart"
else
  fail "dry-run: prints the rsync plan and the restart" "$(cat "$T/dry.out")"
fi

# ── deploy ───────────────────────────────────────────────────────────────
run deploy --git-rev "$SHA" --repo "$REPO" --dest "$DEST"
expect_eq "deploy: exits 0" "$RC" 0
expect_eq "deploy: server.py is the commit's, not the dirty tree's" "$(cat "$DEST/server.py")" "print('v1')"
expect_eq "deploy: static/ copied" "$(cat "$DEST/static/index.html")" "page v1"
expect_gone "deploy: a stale file is deleted" "$DEST/stale.py"
expect_gone "deploy: test_*.py not copied" "$DEST/test_server.py"
expect_gone "deploy: the source __pycache__ not copied" "$DEST/__pycache__/server.cpython.pyc"
expect_file "deploy: .run/ledger.jsonl kept" "$DEST/.run/ledger.jsonl"
expect_file "deploy: .run/server.pid kept" "$DEST/.run/server.pid"
expect_file "deploy: .run/attachments kept" "$DEST/.run/attachments/att_x.txt"
expect_file "deploy: __pycache__ kept" "$DEST/__pycache__/old.cpython.pyc"
expect_file "deploy: SOURCE_SHA backup kept" "$DEST/SOURCE_SHA.bak-20261204T1658Z"
expect_file "deploy: a nested *.bak-* kept" "$DEST/static/index.html.bak-20261204T1655Z"
expect_eq "deploy: SOURCE_SHA is the sha" "$(cat "$DEST/SOURCE_SHA")" "$SHA"
expect_eq "deploy: SOURCE_SHA is 41 bytes (sha and newline)" "$(wc -c < "$DEST/SOURCE_SHA" | tr -d ' ')" 41
expect_gone "deploy: no SOURCE_SHA temp file left" "$DEST/.SOURCE_SHA.tmp"
expect_eq "deploy: kickstart called once" "$(cat "$CALLS" 2>/dev/null)" "kickstart -k gui/$(id -u)/com.bobmatnyc.ta-chat"

# ── no restart ───────────────────────────────────────────────────────────
seed_dest
run norestart --git-rev "$SHA" --repo "$REPO" --dest "$DEST" --no-restart
expect_eq "no-restart: exits 0" "$RC" 0
expect_eq "no-restart: SOURCE_SHA written" "$(cat "$DEST/SOURCE_SHA")" "$SHA"
expect_eq "no-restart: launchctl not called" "$(calls)" 0

# ── cleanup ──────────────────────────────────────────────────────────────
expect_eq "cleanup: no temp dir left" "$(find "$T/tmp" -mindepth 1 -maxdepth 1 | wc -l | tr -d ' ')" 0

echo "passed: $PASSED  failed: $FAILED"
[ "$FAILED" -eq 0 ]
