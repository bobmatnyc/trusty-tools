#!/usr/bin/env bash
#
# deploy-ta-chat_selftest.sh — self-test for scripts/deploy-ta-chat.sh (#12453).
#
# Why: the deploy script runs `rsync --delete` into the live ta-chat folder and
#   restarts its LaunchAgent; a wrong exclusion deletes the server's state and
#   a loose sha check deploys the wrong tree. Neither may be found on the live
#   deploy.
# What: builds a temp git repo holding a fake chat folder with the real
#   design_assets.py and one file in each tree it serves (one commit, a second
#   commit missing the last tree, then a dirty working tree), a temp src-root
#   seeded with the server's state and stale served trees,
#   and a stub `launchctl` first on PATH that records its argv. TMPDIR points
#   into the test dir, so a leftover temp dir is seen. Cases:
#     usage      no --git-rev, a short sha, an uppercase sha and an unknown
#                argument exit 2
#     refusals   a 40-hex sha not in the repo, a destination with no
#                server.py, a missing destination, a destination not ending
#                in the chat path, a commit missing a served tree, a commit
#                from before #13227 (no served-trees header) and a src-root
#                inside a git work tree exit 1; nothing changed
#     dry-run    prints the plan, naming each served tree; the destination
#                and SOURCE_SHA unchanged; launchctl not called
#     deploy     the commit's files copied, not the dirty working tree; a
#                stale file deleted; test_*.py and __pycache__ not copied;
#                .run/, __pycache__/, SOURCE_SHA backups and other *.bak-*
#                files kept; SOURCE_SHA is the sha and a newline; every
#                tree design_assets.served_trees() names is refreshed and its
#                stale file deleted (#13227)
#     restart    (#14797) the stub reports a pid through `launchctl print`:
#                running -> kill TERM, then kickstart (no -k), new pid named;
#                hung (pid stays) -> HUNG pid=<pid>, exit 1, no kickstart;
#                KeepAlive restart during the wait -> no kickstart, new pid
#                named; not running -> kickstart only; the script holds no
#                kickstart -k, kill -9, KILL or bootout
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
# #13227: the trees ta-chat serves, read from the allow-list the deploy reads.
SERVED="$(python3 -I "$SCRIPT_DIR/../$CHAT/design_assets.py" --served-trees | sed 1d)"
[ -n "$SERVED" ] || { echo "FAIL setup: design_assets.py names no served tree"; exit 1; }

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
cp "$SCRIPT_DIR/../$CHAT/design_assets.py" "$REPO/$CHAT/design_assets.py"
LAST_TREE=""
while IFS= read -r tree; do
  mkdir -p "$REPO/$tree"
  echo "asset v1" > "$REPO/$tree/asset.txt"
  LAST_TREE="$tree"
done <<< "$SERVED"
GIT=(git -C "$REPO" -c user.name=t -c user.email=t@example.com)
"${GIT[@]}" add -f .
"${GIT[@]}" commit -q -m v1
SHA="$(git -C "$REPO" rev-parse HEAD)"
"${GIT[@]}" rm -r -q --cached "$LAST_TREE"
"${GIT[@]}" commit -q -m "no $LAST_TREE"
SHA_NOTREE="$(git -C "$REPO" rev-parse HEAD)"
"${GIT[@]}" reset -q "$SHA"   # index back to v1; the working tree keeps every file
# #13227: a pre-#13227 design_assets.py is the module with no __main__ block; it prints nothing.
sed '/^if __name__ == "__main__":/,$d' "$SCRIPT_DIR/../$CHAT/design_assets.py" > "$REPO/$CHAT/design_assets.py"
"${GIT[@]}" commit -q -m "pre-13227 design_assets" -- "$CHAT/design_assets.py"
SHA_OLD="$(git -C "$REPO" rev-parse HEAD)"
"${GIT[@]}" reset -q "$SHA"
cp "$SCRIPT_DIR/../$CHAT/design_assets.py" "$REPO/$CHAT/design_assets.py"
echo "print('dirty')" > "$REPO/$CHAT/server.py"   # uncommitted: must never deploy

ROOTD="$T/srcroot"
DEST="$ROOTD/$CHAT"
seed_dest() {
  rm -rf "$ROOTD"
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
  while IFS= read -r tree; do
    mkdir -p "$ROOTD/$tree"
    echo "asset old" > "$ROOTD/$tree/asset.txt"
    echo "stale" > "$ROOTD/$tree/stale.txt"
  done <<< "$SERVED"
}

STUB="$T/bin"
mkdir -p "$STUB"
CALLS="$T/launchctl.calls"
PIDF="$T/launchctl.pid"     # the job's pid; empty when not running
SCENF="$T/launchctl.scen"   # what `kill TERM` does: stop, hung or keepalive
PRINTN="$T/launchctl.printn" # print calls so far
FAILF="$T/launchctl.fail"   # PRINT_FAIL as N:CODE, or empty
# #14797: a stub launchd: print reports the pid; kill and kickstart change it.
cat > "$STUB/launchctl" <<EOF
#!/bin/sh
echo "\$*" >> "$CALLS"
case "\$1" in
  print) n=\$(( \$(cat "$PRINTN" 2>/dev/null || echo 0) + 1 )); echo "\$n" > "$PRINTN"
         # PRINT_FAIL N:CODE: the Nth print exits CODE (113 is launchd's not-found).
         if [ "\$n" = "\$(cut -d: -f1 "$FAILF")" ]; then echo "stub print failure" >&2; exit "\$(cut -d: -f2 "$FAILF")"; fi
         p="\$(cat "$PIDF" 2>/dev/null)"
         if [ -n "\$p" ]; then printf '\tpid = %s\n\tstate = running\n' "\$p"; else printf '\tstate = not running\n'; fi ;;
  kill) case "\$(cat "$SCENF")" in
          stop) : > "$PIDF" ;;
          keepalive) echo 2002 > "$PIDF" ;;
        esac ;;
  kickstart) echo 3003 > "$PIDF" ;;
esac
exit 0
EOF
chmod +x "$STUB/launchctl"
mkdir -p "$T/tmp"

# run NAME ARGS...: the deploy script's output to $T/NAME.out; sets RC.
# The stub job starts as OLD_PID (empty: not running) and acts as SCENARIO.
OLD_PID=1001
SCENARIO=stop
PRINT_FAIL=""
run() {
  local name="$1"
  shift
  rm -f "$CALLS"
  printf '%s\n' "$OLD_PID" > "$PIDF"
  printf '%s\n' "$SCENARIO" > "$SCENF"
  printf '%s\n' "$PRINT_FAIL" > "$FAILF"
  rm -f "$PRINTN"
  (PATH="$STUB:$PATH" TMPDIR="$T/tmp" bash "$DEPLOY" "$@") > "$T/$name.out" 2>&1 && RC=0 || RC=$?
}
calls() { if [ -f "$CALLS" ]; then wc -l < "$CALLS" | tr -d ' '; else echo 0; fi; }
# actions: the launchctl calls that change the job, `;`-joined (print omitted).
actions() { if [ -f "$CALLS" ]; then grep -v '^print ' "$CALLS" | tr '\n' ';'; fi; }
listing() { (cd "$ROOTD" && find . -type f | sort | xargs cksum); }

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
mkdir -p "$T/empty/$CHAT"
run noserver --git-rev "$SHA" --repo "$REPO" --dest "$T/empty/$CHAT"
expect_eq "refusal: a destination with no server.py exits 1" "$RC" 1
run nodest --git-rev "$SHA" --repo "$REPO" --dest "$T/missing"
expect_eq "refusal: a missing destination exits 1" "$RC" 1
mkdir -p "$T/flat"
echo "print('old')" > "$T/flat/server.py"
run flat --git-rev "$SHA" --repo "$REPO" --dest "$T/flat"
expect_eq "refusal: a destination not ending in the chat path exits 1" "$RC" 1
expect_eq "refusal: a destination not ending in the chat path names the reason" "$(grep -c "does not end in" "$T/flat.out")" 1
expect_eq "refusal: the flat destination is unchanged" "$(ls "$T/flat")" "server.py"
run old --git-rev "$SHA_OLD" --repo "$REPO" --dest "$DEST"
expect_eq "refusal: a commit from before #13227 exits 1" "$RC" 1
expect_eq "refusal: a commit from before #13227 names the reason" "$(grep -c "predates #13227" "$T/old.out")" 1
expect_eq "refusal: a commit from before #13227 leaves SOURCE_SHA" "$(cat "$DEST/SOURCE_SHA")" "0000000000000000000000000000000000000000"
REPO_BEFORE="$( (cd "$REPO" && find . -path ./.git -prune -o -type f -print | sort | xargs cksum) )"
run checkout --git-rev "$SHA" --repo "$REPO" --dest "$REPO/$CHAT"
expect_eq "refusal: a src-root inside a git work tree exits 1" "$RC" 1
expect_eq "refusal: a src-root inside a git work tree names the reason" "$(grep -c "inside a git work tree" "$T/checkout.out")" 1
expect_eq "refusal: the checkout is unchanged" "$( (cd "$REPO" && find . -path ./.git -prune -o -type f -print | sort | xargs cksum) )" "$REPO_BEFORE"
run notree --git-rev "$SHA_NOTREE" --repo "$REPO" --dest "$DEST"
expect_eq "refusal: a commit missing a served tree exits 1" "$RC" 1
expect_eq "refusal: a commit missing a served tree names the reason" "$(grep -c "has no served tree" "$T/notree.out")" 1
expect_eq "refusal: the destination is unchanged" "$(listing)" "$BEFORE"
expect_eq "refusal: launchctl not called" "$(calls)" 0

# ── dry run ──────────────────────────────────────────────────────────────
run dry --git-rev "$SHA" --repo "$REPO" --dest "$DEST" --dry-run
expect_eq "dry-run: exits 0" "$RC" 0
expect_eq "dry-run: the destination is unchanged" "$(listing)" "$BEFORE"
expect_eq "dry-run: launchctl not called" "$(calls)" 0
if grep -q 'stale.py' "$T/dry.out" && grep -q "would run: launchctl kill TERM gui/" "$T/dry.out" \
  && grep -q "would run: launchctl kickstart gui/" "$T/dry.out"; then
  pass "dry-run: prints the rsync plan and the restart"
else
  fail "dry-run: prints the rsync plan and the restart" "$(cat "$T/dry.out")"
fi
while IFS= read -r tree; do
  if grep -qx "tree $tree:" "$T/dry.out"; then pass "dry-run: plans served tree $tree"; else fail "dry-run: plans served tree $tree" "not in the plan"; fi
done <<< "$SERVED"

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
while IFS= read -r tree; do
  expect_eq "deploy: served tree $tree refreshed" "$(cat "$ROOTD/$tree/asset.txt")" "asset v1"
  expect_gone "deploy: a stale file in $tree is deleted" "$ROOTD/$tree/stale.txt"
done <<< "$SERVED"

# ── restart (#14797) ─────────────────────────────────────────────────────
J="gui/$(id -u)/com.bobmatnyc.ta-chat"
expect_eq "restart: a running job gets TERM, then kickstart without -k" "$(actions)" "kill TERM $J;kickstart $J;"
expect_eq "restart: names the new pid" "$(grep -c 'pid 1001 -> 3003' "$T/deploy.out")" 1
seed_dest
SCENARIO=hung
TA_CHAT_STOP_WAIT_SECS=1 run hung --git-rev "$SHA" --repo "$REPO" --dest "$DEST"
expect_eq "restart: a hung pid exits 1" "$RC" 1
expect_eq "restart: a hung pid prints HUNG pid=<pid>" "$(grep -c '^HUNG pid=1001$' "$T/hung.out")" 1
expect_eq "restart: a hung pid gets no further signal and no kickstart" "$(actions)" "kill TERM $J;"
seed_dest
SCENARIO=keepalive
run keepalive --git-rev "$SHA" --repo "$REPO" --dest "$DEST"
expect_eq "restart: a KeepAlive restart exits 0" "$RC" 0
expect_eq "restart: a KeepAlive restart needs no kickstart" "$(actions)" "kill TERM $J;"
expect_eq "restart: a KeepAlive restart names the new pid" "$(grep -c 'pid 1001 -> 2002' "$T/keepalive.out")" 1
seed_dest
SCENARIO=stop
OLD_PID=""
run notrunning --git-rev "$SHA" --repo "$REPO" --dest "$DEST"
expect_eq "restart: a job not running exits 0" "$RC" 0
expect_eq "restart: a job not running gets kickstart only" "$(actions)" "kickstart $J;"
OLD_PID=1001
# A failed print is an error, never "not running"; only exit 113 (not found) is.
seed_dest
PRINT_FAIL=1:1
run pfail1 --git-rev "$SHA" --repo "$REPO" --dest "$DEST"
expect_eq "restart: a print failing before TERM exits 1" "$RC" 1
expect_eq "restart: a print failing before TERM sends nothing" "$(actions)" ""
expect_eq "restart: a print failing before TERM names it" "$(grep -c 'launchctl print' "$T/pfail1.out")" 1
seed_dest
PRINT_FAIL=2:1
run pfail2 --git-rev "$SHA" --repo "$REPO" --dest "$DEST"
expect_eq "restart: a print failing in the wait exits 1" "$RC" 1
expect_eq "restart: a print failing in the wait sends no kickstart" "$(actions)" "kill TERM $J;"
seed_dest
PRINT_FAIL=3:1
run pfail3 --git-rev "$SHA" --repo "$REPO" --dest "$DEST"
expect_eq "restart: a print failing after kickstart exits 1" "$RC" 1
expect_eq "restart: a print failing after kickstart reports no restart" "$(grep -c '^restarted' "$T/pfail3.out")" 0
expect_eq "restart: a print failing after kickstart sends nothing more" "$(actions)" "kill TERM $J;kickstart $J;"
seed_dest
PRINT_FAIL=1:113
run notfound --git-rev "$SHA" --repo "$REPO" --dest "$DEST"
expect_eq "restart: a job not found (exit 113) exits 0" "$RC" 0
expect_eq "restart: a job not found gets kickstart only" "$(actions)" "kickstart $J;"
PRINT_FAIL=""
HITS="$(grep -nE -e 'kickstart[[:space:]]+-k' -e 'kill[[:space:]]+-9' -e 'bootout' -e '(^|[^A-Za-z])KILL([^A-Za-z]|$)' "$DEPLOY" || true)"
expect_eq "restart: the script holds no kickstart -k, kill -9, KILL or bootout" "$HITS" ""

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
