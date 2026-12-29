#!/usr/bin/env bash
#
# sandbox_search_daemon_selftest.sh — self-test for
# scripts/sandbox_search_daemon.sh (issues #8275, #9121).
#
# Why: the launcher's whole job is what it does NOT pass and what it will NOT
#   kill. A launcher that forwarded one inherited credential, or signalled a
#   pid it did not spawn, would look exactly like a working one.
# What: runs the launcher with a stub `--bin` (a shell script that records its
#   environment names and argv; no real trusty-search starts) from a caller
#   environment polluted with fake secrets. Cases:
#     allowlist   a dry run and a real (stubbed) run show only the allowlisted
#                 names; the fake GITHUB_TOKEN / OPENROUTER_API_KEY and a
#                 *_KEY lookalike never reach the stub or the output
#     argv        exactly --foreground, --no-auto-discover and a --data-dir
#                 under the sandbox dir; no --port (#9214)
#     no-port     `--port` is refused as an unknown argument (#9214)
#     stop-owned  `--stop DIR` kills the recorded pid when its argv holds DIR
#     stop-decoy  `--stop DIR` refuses a recorded pid whose argv lacks DIR and
#                 leaves that process alive
#     stop-bad    a non-numeric or group-shaped pid refuses
#     stop-sibling a decoy whose argv names `<dir>-other` or `<dir>/data-old`
#                 is refused and survives (the match is a whole token)
#     signal      TERM to the launcher kills the child it spawned, removes
#                 sandbox.pid, and the launcher reported the socket the daemon
#                 bound at <dir>/data/trusty-search/trusty-search.sock
#     ignore-term a child that ignores TERM is ended by KILL, and a socket file
#                 an earlier run left is removed first, so a child that binds
#                 nothing is reported as not serving
#     cwd         the child runs under <dir>/home, never the caller's cwd, and
#                 no ancestor of that cwd holds a `.env.local`; a --dir under
#                 an ancestor `.env.local` refuses
#                 a symlinked <dir>/home into a tree under a `.env.local`, and a
#                 <dir>/home/.env.local itself, refuse
#                 a --dir under an ancestor whose name ends in a newline and holds
#                 `.env.local` refuses; a <dir>/home that exists but cannot be
#                 resolved (a dangling symlink) dies
#     stop-dead   --stop on a pid already dead says so and removes sandbox.pid
#     live-dir    a start refuses while sandbox.pid names a live daemon of the
#                 same dir, and leaves that daemon and its socket alone
#     live-socket a start refuses while <dir>/data's socket accepts a
#                 connection that sandbox.pid does not record, and leaves the
#                 listener and its socket alone (#9214)
#     no-python3  with no python3 on PATH, a start refuses on a stale socket
#                 file ("cannot tell") and leaves that file alone (#9214)
#     model-cache --model-cache is forwarded as FASTEMBED_CACHE_DIR; a missing
#                 directory refuses
#     embedder-knobs the embedder names (#9828) reach the stub with the
#                 caller's value; a credential-shaped name under their
#                 prefixes, a near-miss prefix and an exported empty value do not
#     perf-knobs  the idle-evict, rehydrate, query-timeout and sidecar
#                 idle/startup knobs (#10192) reach the stub with the caller's value
#     ram-probe   the daemon's RAM probe succeeds on the launcher's PATH: the
#                 output carries no RAM-detection fallback line and the stub
#                 reads the host's RAM (#13570)
#     standby     (#13505) with a live stub first daemon, a plain start is still
#                 refused; --standby passes only the supervision seam beyond the
#                 allowlist and the default argv, records sandbox.second.pid,
#                 and leaves the first daemon, its pidfile and socket alone;
#                 one second daemon at a time; `--stop DIR --standby` stops
#                 only it; --standby with no live first daemon refuses
#     console     (#13505) --console-socket passes only the production-dir seam
#                 beyond the allowlist and appends `--socket PATH`; a socket
#                 outside --dir, through a symlink out, relative, with `..`,
#                 present already, or in a production location refuses, as
#                 does --dir inside one; both modes need --dir and exclude
#                 each other
#
# Usage: ./scripts/sandbox_search_daemon_selftest.sh
# Exit:  0 when every case behaves; 1 naming each case that does not.
# Portability: bash 3.2 (macOS) and bash 5 (Linux CI).

# #7812: re-exec under bash when started from zsh (the harness shell).
if [ -z "${BASH_VERSION:-}" ]; then exec bash "$0" "$@"; fi
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# A holder stub binds a socket under $TRUSTY_DATA_DIR; never the caller's.
unset TRUSTY_DATA_DIR
# #9214: the holder stub stands in for a daemon by binding a real Unix socket.
PYTHON="$(command -v python3 || true)"
if [ -z "$PYTHON" ]; then
  echo "sandbox_search_daemon selftest: python3 is required to bind a stub socket" >&2
  exit 1
fi
LAUNCHER="$SCRIPT_DIR/sandbox_search_daemon.sh"
PASSED=0
FAILED=0
# #10989: a short root, since the socket now sits one directory deeper and macOS
# $TMPDIR (/var/folders/..) would push it past the 103-byte sun_path limit.
TMP_ROOT="$(cd "$(mktemp -d /tmp/sbsd.XXXXXX)" && pwd -P)"
DECOY_PID=""
cleanup() {
  [ -z "$DECOY_PID" ] || kill "$DECOY_PID" 2>/dev/null || true
  rm -rf "$TMP_ROOT"
}
trap cleanup EXIT

FAKE_TOKEN="9121-selftest-fake-token-value"
FAKE_KEY="9121-selftest-fake-key-value"

pass() { echo "ok   $1"; PASSED=$((PASSED + 1)); }
fail() { echo "FAIL $1: $2"; FAILED=$((FAILED + 1)); }

# One-shot stub: records env names and argv under the HOME it was given.
STUB="$TMP_ROOT/stub-ts"
cat > "$STUB" <<'STUB_EOF'
#!/bin/sh
env | cut -d= -f1 | sort > "$HOME/stub-env-names"
printf '%s\n' "$@" > "$HOME/stub-args"
pwd -P > "$HOME/stub-pwd"
STUB_EOF
chmod +x "$STUB"

# Long-lived stub: the same record, binds the daemon's socket, then stays up
# until signalled.
HOLD="$TMP_ROOT/stub-ts-hold"
cat > "$HOLD" <<STUB_EOF
#!/bin/sh
env | cut -d= -f1 | sort > "\$HOME/stub-env-names"
[ -z "\${TRUSTY_DATA_DIR:-}" ] || "$PYTHON" -c 'import socket, sys; socket.socket(socket.AF_UNIX).bind(sys.argv[1])' "\$TRUSTY_DATA_DIR/trusty-search.sock"
while :; do sleep 1; done
STUB_EOF
chmod +x "$HOLD"

# Long-lived stub that ignores TERM and never binds a socket.
IGNORE="$TMP_ROOT/stub-ts-ignore"
cat > "$IGNORE" <<'STUB_EOF'
#!/bin/sh
trap '' TERM
while :; do sleep 1; done
STUB_EOF
chmod +x "$IGNORE"

# The launcher, run from a cleared environment carrying fake secrets, three
# allowlisted knobs, and a lookalike name.
run_launcher() {
  env -i PATH="$PATH" RUST_LOG=warn TRUSTY_REDB_CACHE_MB=64 TRUSTY_EMBED_INFLIGHT=2 \
    GITHUB_TOKEN="$FAKE_TOKEN" OPENROUTER_API_KEY="$FAKE_KEY" ANTHROPIC_API_KEY="$FAKE_KEY" \
    SLACK_BOT_TOKEN="$FAKE_TOKEN" SELFTEST_SECRET_KEY="$FAKE_KEY" bash "$LAUNCHER" "$@"
}

leaks() {
  case "$1" in
    *"$FAKE_TOKEN"*|*"$FAKE_KEY"*) return 0 ;;
    *) return 1 ;;
  esac
}

# expect_refusal <name> <want-exit> <needle> <launcher args...>
expect_refusal() {
  local name="$1" want="$2" needle="$3" out status
  shift 3
  set +e
  out="$(run_launcher "$@" 2>&1)"
  status=$?
  set -e
  if [ "$status" -eq "$want" ] && printf '%s' "$out" | grep -qF -- "$needle"; then
    pass "$name"
  else
    fail "$name" "exit $status, want $want with '$needle': $out"
  fi
}

# 1. allowlist (dry run): the printed env words are exactly the allowlist.
DIR1="$TMP_ROOT/case1"
mkdir -p "$DIR1"
set +e
OUT1="$(run_launcher --bin "$STUB" --dir "$DIR1" --dry-run 2>&1)"
STATUS1=$?
set -e
GOT1="$(printf '%s\n' "$OUT1" | sed -n 's/^  \([A-Z_]*\)=.*/\1/p' | tr '\n' ' ')"
WANT1="HOME PATH TRUSTY_DATA_DIR TRUSTY_SANDBOX TRUSTY_DATA_DIR_OVERRIDE TRUSTY_REDB_CACHE_MB TRUSTY_EMBED_INFLIGHT RUST_LOG "
if [ "$STATUS1" -ne 0 ]; then
  fail allowlist "dry run exit $STATUS1"
elif [ "$GOT1" != "$WANT1" ]; then
  fail allowlist "dry run env [$GOT1], want [$WANT1]"
elif leaks "$OUT1"; then
  fail allowlist "a fake secret value reached the dry-run output"
elif [ -e "$DIR1/home" ]; then
  fail allowlist "a dry run created $DIR1/home"
else
  pass allowlist-dry-run
fi

# 2. allowlist (real run) + argv: a stubbed start.
DIR2="$TMP_ROOT/case2"
mkdir -p "$DIR2"
set +e
OUT2="$(run_launcher --bin "$STUB" --dir "$DIR2" 2>&1)"
STATUS2=$?
set -e
if [ "$STATUS2" -ne 0 ] || [ ! -f "$DIR2/home/stub-env-names" ]; then
  fail allowlist "real run exit $STATUS2 or the stub never ran"
  printf '%s\n' "$OUT2" | sed 's/^/    /'
else
  GOT2="$(grep -vxE 'PWD|OLDPWD|SHLVL|_' "$DIR2/home/stub-env-names" | tr '\n' ' ')"
  WANT2="HOME PATH RUST_LOG TRUSTY_DATA_DIR TRUSTY_DATA_DIR_OVERRIDE TRUSTY_EMBED_INFLIGHT TRUSTY_REDB_CACHE_MB TRUSTY_SANDBOX "
  if [ "$GOT2" != "$WANT2" ]; then
    fail allowlist "stub saw [$GOT2], want [$WANT2]"
  elif leaks "$OUT2"; then
    fail allowlist "a fake secret value reached the output"
  else
    pass allowlist-real-run
  fi
  ARGS2="$(tr '\n' ' ' < "$DIR2/home/stub-args" 2>/dev/null || true)"
  if [ "$ARGS2" = "start --foreground --no-auto-discover --data-dir $DIR2/data/trusty-search " ]; then
    pass argv
  else
    fail argv "stub argv was [$ARGS2]"
  fi
fi

# 3. no-port (#9214): the daemon binds no TCP port, so `--port` is unknown.
expect_refusal no-port 2 "unknown argument: --port" \
  --bin "$STUB" --dir "$DIR1" --port 17999 --dry-run

# 4. stop-owned: --stop kills the recorded pid when its argv holds DIR.
DIR4="$TMP_ROOT/case4"
mkdir -p "$DIR4"
cp "$HOLD" "$DIR4/holder"
"$DIR4/holder" --data-dir "$DIR4/data/trusty-search" &
OWNED_PID=$!
sleep 0.3
echo "$OWNED_PID" > "$DIR4/sandbox.pid"
set +e
OUT4="$(run_launcher --stop "$DIR4" 2>&1)"
STATUS4=$?
set -e
sleep 0.3
if [ "$STATUS4" -eq 0 ] && ! kill -0 "$OWNED_PID" 2>/dev/null && [ ! -e "$DIR4/sandbox.pid" ]; then
  pass stop-owned
else
  kill "$OWNED_PID" 2>/dev/null || true
  fail stop-owned "exit $STATUS4; $OUT4"
fi

# 5. stop-decoy: a pid whose argv lacks DIR is refused and survives.
DIR5="$TMP_ROOT/case5"
mkdir -p "$DIR5"
sleep 120 &
DECOY_PID=$!
echo "$DECOY_PID" > "$DIR5/sandbox.pid"
set +e
OUT5="$(run_launcher --stop "$DIR5" 2>&1)"
STATUS5=$?
set -e
if [ "$STATUS5" -eq 1 ] && kill -0 "$DECOY_PID" 2>/dev/null \
    && printf '%s' "$OUT5" | grep -qF "nothing signalled"; then
  pass stop-decoy
else
  fail stop-decoy "exit $STATUS5, decoy alive: $(kill -0 "$DECOY_PID" 2>/dev/null && echo yes || echo no)"
fi
kill "$DECOY_PID" 2>/dev/null || true
DECOY_PID=""

# 6. stop-bad: pids that are not a plain process id refuse.
for bad in "-1" "0" "1" "abc" "12 34"; do
  echo "$bad" > "$DIR5/sandbox.pid"
  set +e
  run_launcher --stop "$DIR5" > /dev/null 2>&1
  S=$?
  set -e
  if [ "$S" -eq 1 ]; then pass "stop-bad[$bad]"; else fail stop-bad "pid [$bad] exit $S"; fi
done

# 7. signal: TERM to the launcher kills the child it spawned.
DIR7="$TMP_ROOT/case7"
mkdir -p "$DIR7"
# `exec` in the subshell makes $! the launcher's own pid, not a wrapper's.
(exec env -i PATH="$PATH" GITHUB_TOKEN="$FAKE_TOKEN" bash "$LAUNCHER" \
  --bin "$HOLD" --dir "$DIR7") > "$TMP_ROOT/case7.out" 2>&1 &
LAUNCH_PID=$!
i=0
while [ "$i" -lt 50 ] && [ ! -s "$DIR7/sandbox.pid" ]; do sleep 0.2; i=$((i + 1)); done
i=0
while [ "$i" -lt 50 ] && ! grep -qF "serving socket: $DIR7/data/trusty-search/trusty-search.sock" "$TMP_ROOT/case7.out" 2>/dev/null; do
  sleep 0.2; i=$((i + 1))
done
if grep -qF "serving socket: $DIR7/data/trusty-search/trusty-search.sock" "$TMP_ROOT/case7.out"; then
  pass socket-reported
else
  fail socket-reported "no 'serving socket: $DIR7/data/trusty-search/trusty-search.sock' in: $(cat "$TMP_ROOT/case7.out")"
fi
# #10989: the socket sits where tm resolves it, <dir>/data/trusty-search/
# trusty-search.sock (daemon_socket_path under TRUSTY_DATA_DIR_OVERRIDE=<dir>/data),
# in a real directory (no symlink) of mode 0700.
TM_DIR7="$DIR7/data/trusty-search"
MODE7="$(stat -c '%a' "$TM_DIR7" 2>/dev/null || stat -f '%Lp' "$TM_DIR7" 2>/dev/null || true)"
if [ -S "$TM_DIR7/trusty-search.sock" ] && [ -d "$TM_DIR7" ] && [ ! -L "$TM_DIR7" ] && [ "$MODE7" = "700" ]; then
  pass tm-socket-layout
else
  fail tm-socket-layout "socket at $TM_DIR7/trusty-search.sock: $([ -S "$TM_DIR7/trusty-search.sock" ] && echo yes || echo no), mode [$MODE7], symlink: $([ -L "$TM_DIR7" ] && echo yes || echo no)"
fi
CHILD7="$(tr -d ' \n' < "$DIR7/sandbox.pid" 2>/dev/null || true)"
if [ -z "$CHILD7" ] || ! kill -0 "$CHILD7" 2>/dev/null; then
  fail signal "the child never started"
else
  kill -TERM "$LAUNCH_PID"
  set +e
  wait "$LAUNCH_PID"
  set -e
  sleep 0.3
  if kill -0 "$CHILD7" 2>/dev/null; then
    kill "$CHILD7" 2>/dev/null || true
    fail signal "the child $CHILD7 survived TERM to the launcher"
  elif [ -e "$DIR7/sandbox.pid" ]; then
    fail signal "sandbox.pid was not removed"
  else
    pass signal
  fi
fi

# 8. model-cache: forwarded as FASTEMBED_CACHE_DIR; a missing directory refuses.
CACHE="$TMP_ROOT/model-cache"
mkdir -p "$CACHE"
set +e
OUT8="$(run_launcher --bin "$STUB" --dir "$DIR1" --model-cache "$CACHE" --dry-run 2>&1)"
S8=$?
OUT8B="$(run_launcher --bin "$STUB" --dir "$DIR1" --model-cache "$TMP_ROOT/nope" --dry-run 2>&1)"
S8B=$?
set -e
if [ "$S8" -eq 0 ] && printf '%s' "$OUT8" | grep -qF "  FASTEMBED_CACHE_DIR=$CACHE" \
    && [ "$S8B" -eq 1 ] && printf '%s' "$OUT8B" | grep -qF "not an existing directory"; then
  pass model-cache
else
  fail model-cache "forwarded exit $S8, missing-dir exit $S8B"
fi

# 9. stop-sibling: a decoy whose argv names a sibling of DIR is not killed.
DIR9="$TMP_ROOT/case9"
mkdir -p "$DIR9" "$DIR9-other"
for decoy_arg in "$DIR9-other/data/trusty-search" "$DIR9/data-old"; do
  cp "$HOLD" "$DIR9-other/decoy"
  "$DIR9-other/decoy" --data-dir "$decoy_arg" &
  DECOY_PID=$!
  sleep 0.3
  echo "$DECOY_PID" > "$DIR9/sandbox.pid"
  set +e
  OUT9="$(run_launcher --stop "$DIR9" 2>&1)"
  S9=$?
  set -e
  if [ "$S9" -eq 1 ] && kill -0 "$DECOY_PID" 2>/dev/null && [ -e "$DIR9/sandbox.pid" ]; then
    pass "stop-sibling[${decoy_arg#"$TMP_ROOT"/}]"
  else
    fail stop-sibling "[$decoy_arg] exit $S9: $OUT9"
  fi
  kill "$DECOY_PID" 2>/dev/null || true
  DECOY_PID=""
done

# 10. ignore-term: KILL ends a TERM-ignoring child; a stale socket file from an
# earlier run is removed first, so a child that binds nothing is not serving.
DIR10="$TMP_ROOT/case10"
mkdir -p "$DIR10/data/trusty-search"
"$PYTHON" -c 'import socket, sys; socket.socket(socket.AF_UNIX).bind(sys.argv[1])' \
  "$DIR10/data/trusty-search/trusty-search.sock"
(exec env -i PATH="$PATH" SANDBOX_SOCKET_WAIT_SECS=1 bash "$LAUNCHER" \
  --bin "$IGNORE" --dir "$DIR10") > "$TMP_ROOT/case10.out" 2>&1 &
LAUNCH10=$!
i=0
while [ "$i" -lt 50 ] && ! grep -q "no socket at" "$TMP_ROOT/case10.out" 2>/dev/null; do
  sleep 0.2; i=$((i + 1))
done
CHILD10="$(tr -d ' \n' < "$DIR10/sandbox.pid" 2>/dev/null || true)"
if ! grep -q "no socket at" "$TMP_ROOT/case10.out"; then
  fail ignore-term "no 'no socket at' report: $(cat "$TMP_ROOT/case10.out")"
elif grep -q "serving socket: " "$TMP_ROOT/case10.out"; then
  fail ignore-term "reported a stale socket file as serving"
fi
kill -TERM "$LAUNCH10" 2>/dev/null || true
set +e
wait "$LAUNCH10"
set -e
if [ -n "$CHILD10" ] && kill -0 "$CHILD10" 2>/dev/null; then
  kill -KILL "$CHILD10" 2>/dev/null || true
  fail ignore-term "the TERM-ignoring child $CHILD10 survived teardown"
elif [ -e "$DIR10/sandbox.pid" ]; then
  fail ignore-term "sandbox.pid was not removed after the child died"
else
  pass ignore-term
fi

# 11. cwd: the child runs under <dir>/home even when the caller sits beside a
# `.env.local`, and a --dir below an ancestor `.env.local` refuses.
LEAK="$TMP_ROOT/leak"
DIR11="$TMP_ROOT/case11"
mkdir -p "$LEAK" "$DIR11"
echo "OPENROUTER_API_KEY=$FAKE_KEY" > "$LEAK/.env.local"
set +e
(cd "$LEAK" && run_launcher --bin "$STUB" --dir "$DIR11" > /dev/null 2>&1)
S11=$?
set -e
CWD11="$(cat "$DIR11/home/stub-pwd" 2>/dev/null || true)"
ANCESTOR_HIT=""
a="$CWD11"
while [ -n "$a" ]; do
  [ ! -f "$a/.env.local" ] || ANCESTOR_HIT="$a"
  [ "$a" != "/" ] || break
  a="$(dirname "$a")"
done
case "$CWD11" in
  "$DIR11"/home)
    if [ "$S11" -eq 0 ] && [ -z "$ANCESTOR_HIT" ]; then pass cwd
    else fail cwd "exit $S11, .env.local at [$ANCESTOR_HIT]"; fi ;;
  *) fail cwd "child cwd was [$CWD11], want $DIR11/home" ;;
esac
mkdir -p "$LEAK/sb"
expect_refusal cwd-env-local 1 ".env.local would be loaded" \
  --bin "$STUB" --dir "$LEAK/sb" --dry-run

# 11b. a home symlinked into a tree whose ancestor holds `.env.local` refuses
# (the daemon's cwd is the physical path); so does <dir>/home/.env.local itself.
LEAK2="$TMP_ROOT/leak2"
DIR13="$TMP_ROOT/case13"
mkdir -p "$LEAK2/real" "$DIR13"
touch "$LEAK2/.env.local"
ln -s "$LEAK2/real" "$DIR13/home"
expect_refusal cwd-symlinked-home 1 ".env.local would be loaded" \
  --bin "$STUB" --dir "$DIR13" --dry-run
DIR14="$TMP_ROOT/case14"
mkdir -p "$DIR14/home"
touch "$DIR14/home/.env.local"
expect_refusal cwd-home-env-local 1 "$DIR14/home/.env.local would be loaded" \
  --bin "$STUB" --dir "$DIR14" --dry-run

# 11d. an ancestor whose name ends in a newline: `$(dirname ...)` would strip
# it and miss the `.env.local` inside.
NL_ANC="$TMP_ROOT/nl
"
DIR16="$NL_ANC/case16"
mkdir -p "$DIR16"
touch "$NL_ANC/.env.local"
expect_refusal cwd-newline-ancestor 1 ".env.local would be loaded" \
  --bin "$STUB" --dir "$DIR16" --dry-run

# 11e. a <dir>/home that exists but does not resolve dies (a dangling symlink
# would otherwise leave <dir>/home/.env.local unchecked).
DIR17="$TMP_ROOT/case17"
mkdir -p "$DIR17"
ln -s "$TMP_ROOT/no-such-target" "$DIR17/home"
expect_refusal cwd-unresolvable-home 1 "cannot be resolved" \
  --bin "$STUB" --dir "$DIR17" --dry-run

# 11c. stop-dead: a pid already dead on entry is reported as such.
DIR15="$TMP_ROOT/case15"
mkdir -p "$DIR15"
sh -c 'exit 0' &
DEAD_PID=$!
wait "$DEAD_PID" || true
echo "$DEAD_PID" > "$DIR15/sandbox.pid"
set +e
OUT15="$(run_launcher --stop "$DIR15" 2>&1)"
S15=$?
set -e
if [ "$S15" -eq 0 ] && [ ! -e "$DIR15/sandbox.pid" ] \
    && printf '%s' "$OUT15" | grep -qF "pid $DEAD_PID already dead; removed sandbox.pid"; then
  pass stop-dead
else
  fail stop-dead "exit $S15: $OUT15"
fi

# 12. live-dir (#9214): a start refuses while sandbox.pid names a live daemon
# of this dir, and leaves that daemon and its socket in place.
DIR12="$TMP_ROOT/case12"
mkdir -p "$DIR12/data/trusty-search"
cp "$HOLD" "$DIR12/holder"
"$DIR12/holder" --data-dir "$DIR12/data/trusty-search" &
DECOY_PID=$!
sleep 0.3
echo "$DECOY_PID" > "$DIR12/sandbox.pid"
touch "$DIR12/data/trusty-search/trusty-search.sock"
set +e
OUT12="$(run_launcher --bin "$STUB" --dir "$DIR12" 2>&1)"
S12=$?
set -e
if [ "$S12" -eq 1 ] && printf '%s' "$OUT12" | grep -qF "running sandbox daemon of this dir" \
    && kill -0 "$DECOY_PID" 2>/dev/null && [ -e "$DIR12/data/trusty-search/trusty-search.sock" ]; then
  pass live-dir
else
  fail live-dir "exit $S12: $OUT12"
fi
kill "$DECOY_PID" 2>/dev/null || true
DECOY_PID=""

# 13. live-socket (#9214): no sandbox.pid, but a listener accepts on
# <dir>/data's socket. The start refuses and unlinks nothing.
DIR18="$TMP_ROOT/case18"
SOCK18="$DIR18/data/trusty-search/trusty-search.sock"
mkdir -p "$DIR18/data/trusty-search"
"$PYTHON" -c 'import socket, sys, time
s = socket.socket(socket.AF_UNIX)
s.bind(sys.argv[1])
s.listen(8)
open(sys.argv[2], "w").close()
time.sleep(120)' "$SOCK18" "$DIR18/listening" &
DECOY_PID=$!
i=0
while [ "$i" -lt 50 ] && [ ! -e "$DIR18/listening" ]; do sleep 0.1; i=$((i + 1)); done
set +e
OUT18="$(run_launcher --bin "$STUB" --dir "$DIR18" 2>&1)"
S18=$?
set -e
if [ ! -e "$DIR18/listening" ]; then
  fail live-socket "the listener never bound $SOCK18"
elif [ "$S18" -eq 1 ] && printf '%s' "$OUT18" | grep -qF "$SOCK18 accepts connections" \
    && [ -S "$SOCK18" ] && kill -0 "$DECOY_PID" 2>/dev/null && [ ! -e "$DIR18/home/stub-args" ]; then
  pass live-socket
else
  fail live-socket "exit $S18, socket kept: $([ -S "$SOCK18" ] && echo yes || echo no): $OUT18"
fi
kill "$DECOY_PID" 2>/dev/null || true
DECOY_PID=""

# 14. no-python3 (#9214): with no python3 on PATH the launcher cannot tell a
# stale socket from a live one. It refuses and leaves the socket file alone.
# NOPY holds links to every other tool the launcher runs before that check.
DIR19="$TMP_ROOT/case19"
SOCK19="$DIR19/data/trusty-search/trusty-search.sock"
NOPY="$TMP_ROOT/nopy-bin"
mkdir -p "$DIR19/data/trusty-search" "$NOPY"
for tool in bash env id uname dscl getent cut sed tr ps mkdir chmod rm; do
  t="$(command -v "$tool" || true)"
  [ -z "$t" ] || ln -s "$t" "$NOPY/$tool"
done
"$PYTHON" -c 'import socket, sys; socket.socket(socket.AF_UNIX).bind(sys.argv[1])' "$SOCK19"
set +e
OUT19="$(env -i PATH="$NOPY" "$NOPY/bash" "$LAUNCHER" --bin "$STUB" --dir "$DIR19" 2>&1)"
S19=$?
set -e
if [ -n "$(env -i PATH="$NOPY" "$NOPY/bash" -c 'command -v python3' || true)" ]; then
  fail no-python3 "python3 is reachable on the restricted PATH $NOPY"
elif [ "$S19" -eq 1 ] && printf '%s' "$OUT19" | grep -qF "cannot tell whether $SOCK19 is live" \
    && [ -S "$SOCK19" ] && [ ! -e "$DIR19/home/stub-args" ]; then
  pass no-python3
else
  fail no-python3 "exit $S19, socket kept: $([ -S "$SOCK19" ] && echo yes || echo no): $OUT19"
fi

# 15. embedder-knobs (#9828): TRUSTY_EMBEDDER, TRUSTY_DEVICE, TRUSTY_UV_BIN and
# every TRUSTY_EMBEDDERD_PY_* / TRUSTY_EMBEDDERD_RECYCLE_* name reach the
# daemon with the caller's value. A credential-shaped name under those
# prefixes, a near-miss prefix, and an exported empty value do not.
STUBV="$TMP_ROOT/stub-ts-env"
cat > "$STUBV" <<'STUB_EOF'
#!/bin/sh
env | sort > "$HOME/stub-env"
STUB_EOF
chmod +x "$STUBV"
EMBED_SET="TRUSTY_EMBEDDER=python TRUSTY_DEVICE=mps TRUSTY_UV_BIN=/opt/fake/uv
TRUSTY_EMBEDDERD_PY_BIN=/opt/fake/trusty-embedderd-py TRUSTY_EMBEDDERD_PY_IDLE_SHUTDOWN_SECS=0
TRUSTY_EMBEDDERD_RECYCLE_FOOTPRINT_MB=1500 TRUSTY_EMBEDDERD_RECYCLE_MAX_AGE_SECS=3600
TRUSTY_EMBEDDERD_RECYCLE_MAX_CALLS=5000 TRUSTY_EMBEDDERD_RECYCLE_CHECK_SECS=30
TRUSTY_EMBEDDERD_RECYCLE_DRAIN_SECS=10"
DIR20="$TMP_ROOT/case20"
DIR21="$TMP_ROOT/case21"
mkdir -p "$DIR20" "$DIR21"
set +e
# shellcheck disable=SC2086  # EMBED_SET is NAME=value words, split on purpose
OUT20="$(env -i PATH="$PATH" GITHUB_TOKEN="$FAKE_TOKEN" OPENROUTER_API_KEY="$FAKE_KEY" \
  TRUSTY_EMBEDDERD_PY_FAKE_TOKEN="$FAKE_TOKEN" TRUSTY_EMBEDDERD_RECYCLE_API_KEY="$FAKE_KEY" \
  TRUSTY_EMBEDDERX=1 $EMBED_SET bash "$LAUNCHER" --bin "$STUBV" --dir "$DIR20" 2>&1)"
S20=$?
OUT21="$(env -i PATH="$PATH" TRUSTY_EMBEDDER= TRUSTY_DEVICE= TRUSTY_UV_BIN= \
  TRUSTY_EMBEDDERD_PY_BIN= TRUSTY_EMBEDDERD_RECYCLE_MAX_CALLS= \
  bash "$LAUNCHER" --bin "$STUBV" --dir "$DIR21" 2>&1)"
S21=$?
set -e
MISSING20=""
for word in $EMBED_SET; do
  grep -qxF -- "$word" "$DIR20/home/stub-env" 2>/dev/null || MISSING20="$MISSING20 $word"
done
if [ "$S20" -ne 0 ] || [ ! -f "$DIR20/home/stub-env" ]; then
  fail embedder-knobs "exit $S20 or the stub never ran: $OUT20"
elif [ -n "$MISSING20" ]; then
  fail embedder-knobs "the daemon did not receive:$MISSING20"
elif leaks "$OUT20" || leaks "$(cat "$DIR20/home/stub-env")"; then
  fail embedder-knobs "a fake secret value reached the daemon or the output"
elif grep -qE '^(TRUSTY_EMBEDDERD_PY_FAKE_TOKEN|TRUSTY_EMBEDDERD_RECYCLE_API_KEY|TRUSTY_EMBEDDERX)=' "$DIR20/home/stub-env"; then
  fail embedder-knobs "a credential-shaped or near-miss name reached the daemon"
else
  pass embedder-knobs
fi
if [ "$S21" -ne 0 ] || [ ! -f "$DIR21/home/stub-env" ]; then
  fail embedder-knobs-empty "exit $S21 or the stub never ran: $OUT21"
elif grep -qE '^TRUSTY_(EMBEDDER|DEVICE|UV_BIN|EMBEDDERD_PY_BIN|EMBEDDERD_RECYCLE_MAX_CALLS)=' "$DIR21/home/stub-env"; then
  fail embedder-knobs-empty "an exported empty value reached the daemon: $(grep '^TRUSTY_' "$DIR21/home/stub-env" | tr '\n' ' ')"
else
  pass embedder-knobs-empty
fi

# 16. perf-knobs (#10192): the perf-probe knobs reach the daemon with the
# caller's value, beside a fake secret that does not.
PERF_SET="TRUSTY_CHUNKS_IDLE_EVICT_SECS=5 TRUSTY_REHYDRATE_COST_SCALE_UNIT_MS=0
TRUSTY_REHYDRATE_WAIT_MS=20000 TRUSTY_QUERY_TIMEOUT_SECS=60 TRUSTY_QUERY_EMBED_DEADLINE_MS=5000
TRUSTY_EMBEDDERD_IDLE_SHUTDOWN_SECS=300 TRUSTY_EMBEDDERD_STARTUP_TIMEOUT_SECS=45
TRUSTY_QUERY_IDLE_EVICT_SECS=120 TRUSTY_RESIDENT_INDEX_BUDGET_MB=2048"
DIR22="$TMP_ROOT/case22"
mkdir -p "$DIR22"
set +e
# shellcheck disable=SC2086  # PERF_SET is NAME=value words, split on purpose
OUT22="$(env -i PATH="$PATH" GITHUB_TOKEN="$FAKE_TOKEN" $PERF_SET \
  bash "$LAUNCHER" --bin "$STUBV" --dir "$DIR22" 2>&1)"
S22=$?
set -e
MISSING22=""
for word in $PERF_SET; do
  grep -qxF -- "$word" "$DIR22/home/stub-env" 2>/dev/null || MISSING22="$MISSING22 $word"
done
if [ "$S22" -ne 0 ] || [ ! -f "$DIR22/home/stub-env" ]; then
  fail perf-knobs "exit $S22 or the stub never ran: $OUT22"
elif [ -n "$MISSING22" ]; then
  fail perf-knobs "the daemon did not receive:$MISSING22"
elif leaks "$OUT22" || leaks "$(cat "$DIR22/home/stub-env")"; then
  fail perf-knobs "a fake secret value reached the daemon or the output"
else
  pass perf-knobs
fi

# 17. symlinked-socket-dir (#10989): a <dir>/data/trusty-search symlink refuses
# and the launcher starts nothing.
DIR23="$TMP_ROOT/case23"
mkdir -p "$DIR23/data" "$DIR23/elsewhere"
ln -s "$DIR23/elsewhere" "$DIR23/data/trusty-search"
set +e
OUT23="$(run_launcher --bin "$STUB" --dir "$DIR23" 2>&1)"
S23=$?
set -e
if [ "$S23" -eq 1 ] && printf '%s' "$OUT23" | grep -qF "is a symlink" && [ ! -e "$DIR23/sandbox.pid" ]; then
  pass symlinked-socket-dir
else
  fail symlinked-socket-dir "exit $S23: $OUT23"
fi

# 18. default-dir-short (#10989): with no --dir and a long $TMPDIR the sandbox
# dir still lands under /tmp, so the socket path fits sun_path.
LONGTMP="$TMP_ROOT/$(printf 'long%.0s' 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15)"
mkdir -p "$LONGTMP"
set +e
OUT24="$(env -i PATH="$PATH" TMPDIR="$LONGTMP/" bash "$LAUNCHER" --bin "$STUB" 2>&1)"
S24=$?
set -e
DIR24="$(printf '%s\n' "$OUT24" | sed -n 's/^sandbox_search_daemon: sandbox dir: //p' | head -n 1)"
SOCK24="$(printf '%s\n' "$OUT24" | sed -n 's/^sandbox_search_daemon: socket: //p' | head -n 1)"
case "$DIR24" in
  "$LONGTMP"/*) OK24=0 ;;
  /tmp/ts-sandbox.*|/private/tmp/ts-sandbox.*) OK24=1 ;;
  *) OK24=0 ;;
esac
if [ "$S24" -eq 0 ] && [ "$OK24" -eq 1 ] && [ "${#SOCK24}" -le 103 ]; then
  pass default-dir-short
else
  fail default-dir-short "exit $S24, dir [$DIR24], socket length ${#SOCK24}: $OUT24"
fi
[ -z "$DIR24" ] || rm -rf "$DIR24"

# 19. socket-path-too-long (#10989): an explicit --dir that pushes the socket
# path over the limit dies, names --dir, and starts nothing.
DIR25="$TMP_ROOT/$(printf 'deep%.0s' 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15)"
mkdir -p "$DIR25"
set +e
OUT25="$(run_launcher --bin "$STUB" --dir "$DIR25" 2>&1)"
S25=$?
set -e
if [ "$S25" -eq 1 ] && printf '%s' "$OUT25" | grep -qF "unix-socket limit" \
  && printf '%s' "$OUT25" | grep -qF -- "--dir" && [ ! -e "$DIR25/sandbox.pid" ] && [ ! -e "$DIR25/home" ]; then
  pass socket-path-too-long
else
  fail socket-path-too-long "exit $S25: $OUT25"
fi

# 20. ram-probe (#13570): the daemon resolves `sysctl` on its PATH to read RAM
# on macOS (detect_macos_ram_mb, crates/trusty-common/src/machine_tier/detect.rs).
# The stub runs the same probe on the PATH the launcher gave it and, when the
# probe fails, prints the daemon's own fallback line (MachineBudget::detect,
# budget.rs). The launcher output must not carry that line, and the stub must
# read the RAM the host reads, so the sandbox resolves the host's memory tier.
STUBR="$TMP_ROOT/stub-ts-ram"
cat > "$STUBR" <<'STUB_EOF'
#!/bin/sh
case "$(uname -s)" in
  Darwin) ram="$(sysctl -n hw.memsize 2>/dev/null || true)" ;;
  *) ram="$(sed -n 's/^MemTotal:[[:space:]]*\([0-9]*\).*/\1/p' /proc/meminfo 2>/dev/null || true)" ;;
esac
if [ -z "$ram" ]; then
  echo "WARN machine_tier: could not detect total system RAM — falling back to 8192 MB (Degraded tier)" >&2
fi
printf '%s\n' "$ram" > "$HOME/stub-ram"
STUB_EOF
chmod +x "$STUBR"
case "$(uname -s)" in
  Darwin) HOST_RAM="$(/usr/sbin/sysctl -n hw.memsize 2>/dev/null || true)" ;;
  *) HOST_RAM="$(sed -n 's/^MemTotal:[[:space:]]*\([0-9]*\).*/\1/p' /proc/meminfo 2>/dev/null || true)" ;;
esac
DIR26="$TMP_ROOT/case26"
mkdir -p "$DIR26"
set +e
OUT26="$(run_launcher --bin "$STUBR" --dir "$DIR26" 2>&1)"
S26=$?
set -e
# The launcher pins HOME to <dir>/home; the stub writes its reading there.
HOME26="$DIR26/home"
RAM26="$(cat "$HOME26/stub-ram" 2>/dev/null || true)"
if [ -z "$HOST_RAM" ]; then
  fail ram-probe "the selftest itself could not read host RAM"
elif [ "$S26" -ne 0 ] || [ ! -f "$HOME26/stub-ram" ]; then
  fail ram-probe "exit $S26 or the stub never ran: $OUT26"
elif printf '%s' "$OUT26" | grep -qF "could not detect total system RAM"; then
  fail ram-probe "the sandboxed daemon logged the RAM-detection fallback: $(printf '%s\n' "$OUT26" | grep -F "could not detect total system RAM")"
elif [ "$RAM26" != "$HOST_RAM" ]; then
  fail ram-probe "the sandbox read RAM [$RAM26], the host reads [$HOST_RAM]"
else
  pass ram-probe
fi

# 21-24 (#13505): the two Second start modes, against a live stub first daemon.
# start_holder DIR: a HOLD stub as DIR's first daemon, recorded in sandbox.pid,
# bound to DIR's socket; its HOME is under DIR, never the caller's.
start_holder() {
  mkdir -p "$1/data/trusty-search" "$1/hold-home"
  cp "$HOLD" "$1/holder"
  HOME="$1/hold-home" TRUSTY_DATA_DIR="$1/data/trusty-search" "$1/holder" --data-dir "$1/data/trusty-search" &
  DECOY_PID=$!
  sleep 0.3
  echo "$DECOY_PID" > "$1/sandbox.pid"
}
# dry_env OUT: the env names a dry run printed, space-separated.
dry_env() { printf '%s\n' "$1" | sed -n 's/^  \([A-Z_]*\)=.*/\1/p' | tr '\n' ' '; }
stub_env() { grep -vxE 'PWD|OLDPWD|SHLVL|_' "$1/home"/stub-env-names | tr '\n' ' '; }

# 21. standby: a plain second start is still refused; --standby passes the
# supervision seam and the default argv, records sandbox.second.pid, and leaves
# the first daemon, its pidfile and its socket alone.
DIR27="$TMP_ROOT/case27"
start_holder "$DIR27"
SOCK27="$DIR27/data/trusty-search/trusty-search.sock"
expect_refusal plain-second-refused 1 "pid $DECOY_PID is a running sandbox daemon of this dir" \
  --bin "$STUB" --dir "$DIR27"
set +e
OUT27D="$(run_launcher --bin "$STUB" --dir "$DIR27" --standby --dry-run 2>&1)"
S27D=$?
OUT27="$(run_launcher --bin "$STUB" --dir "$DIR27" --standby 2>&1)"
S27=$?
set -e
WANT27D="${WANT1}TRUSTY_SEARCH_TEST_ASSUME_LAUNCHD_SUPERVISED "
WANT27="HOME PATH RUST_LOG TRUSTY_DATA_DIR TRUSTY_DATA_DIR_OVERRIDE TRUSTY_EMBED_INFLIGHT TRUSTY_REDB_CACHE_MB TRUSTY_SANDBOX TRUSTY_SEARCH_TEST_ASSUME_LAUNCHD_SUPERVISED "
ARGS27="$(tr '\n' ' ' < "$DIR27/home"/stub-args 2>/dev/null || true)"
if [ "$S27D" -ne 0 ] || [ "$(dry_env "$OUT27D")" != "$WANT27D" ]; then
  fail standby-env "dry run exit $S27D, env [$(dry_env "$OUT27D")], want [$WANT27D]"
elif ! printf '%s' "$OUT27D" | grep -qxF "  TRUSTY_SEARCH_TEST_ASSUME_LAUNCHD_SUPERVISED=1"; then
  fail standby-env "the supervision seam is not =1: $OUT27D"
elif [ "$S27" -ne 0 ] || [ "$(stub_env "$DIR27")" != "$WANT27" ]; then
  fail standby-env "run exit $S27, stub saw [$(stub_env "$DIR27")], want [$WANT27]: $OUT27"
elif leaks "$OUT27D$OUT27"; then
  fail standby-env "a fake secret value reached the output"
else
  pass standby-env
fi
if [ "$ARGS27" = "start --foreground --no-auto-discover --data-dir $DIR27/data/trusty-search " ] \
    && printf '%s' "$OUT27" | grep -qF "recorded in $DIR27/sandbox.second.pid" \
    && [ ! -e "$DIR27/sandbox.second.pid" ] && [ "$(cat "$DIR27/sandbox.pid")" = "$DECOY_PID" ] \
    && kill -0 "$DECOY_PID" 2>/dev/null && [ -S "$SOCK27" ]; then
  pass standby-argv
else
  fail standby-argv "argv [$ARGS27], exit $S27: $OUT27"
fi

# 22. standby-guards: one live second daemon at a time; `--stop DIR --standby`
# stops it alone; --standby with no live first daemon refuses.
cp "$IGNORE" "$DIR27/second"
"$DIR27/second" --data-dir "$DIR27/data/trusty-search" &
SECOND_PID=$!
sleep 0.3
echo "$SECOND_PID" > "$DIR27/sandbox.second.pid"
expect_refusal standby-one-at-a-time 1 "pid $SECOND_PID is a running second daemon of this dir" \
  --bin "$STUB" --dir "$DIR27" --standby
cp "$HOLD" "$DIR27/second-hold"
kill -KILL "$SECOND_PID" 2>/dev/null || true
wait "$SECOND_PID" 2>/dev/null || true
HOME="$DIR27/hold-home" "$DIR27/second-hold" --data-dir "$DIR27/data/trusty-search" &
SECOND_PID=$!
sleep 0.3
echo "$SECOND_PID" > "$DIR27/sandbox.second.pid"
set +e
OUT28="$(run_launcher --stop "$DIR27" --standby 2>&1)"
S28=$?
set -e
if [ "$S28" -eq 0 ] && ! kill -0 "$SECOND_PID" 2>/dev/null && [ ! -e "$DIR27/sandbox.second.pid" ] \
    && kill -0 "$DECOY_PID" 2>/dev/null && [ -f "$DIR27/sandbox.pid" ]; then
  pass stop-standby-only
else
  fail stop-standby-only "exit $S28: $OUT28"
fi
kill "$SECOND_PID" 2>/dev/null || true
kill "$DECOY_PID" 2>/dev/null || true
DECOY_PID=""
DIR29="$TMP_ROOT/case29"
mkdir -p "$DIR29"
expect_refusal standby-needs-first 1 "--standby needs a running sandbox daemon of this dir" \
  --bin "$STUB" --dir "$DIR29" --standby

# 23. console: the production-dir seam names <dir>/data/trusty-search and
# --socket the given path (spelled through --dir, resolved); a live first
# daemon does not block it.
DIR30="$TMP_ROOT/case30"
start_holder "$DIR30"
CSOCK30="$DIR30/console/trusty-search.sock"
set +e
OUT30D="$(run_launcher --bin "$STUB" --dir "$DIR30" --console-socket "$CSOCK30" --dry-run 2>&1)"
S30D=$?
OUT30="$(run_launcher --bin "$STUB" --dir "$DIR30" --console-socket "$CSOCK30" 2>&1)"
S30=$?
set -e
WANT30D="${WANT1}TRUSTY_SEARCH_TEST_PRODUCTION_DATA_DIR "
WANT30="HOME PATH RUST_LOG TRUSTY_DATA_DIR TRUSTY_DATA_DIR_OVERRIDE TRUSTY_EMBED_INFLIGHT TRUSTY_REDB_CACHE_MB TRUSTY_SANDBOX TRUSTY_SEARCH_TEST_PRODUCTION_DATA_DIR "
ARGS30="$(tr '\n' ' ' < "$DIR30/home"/stub-args 2>/dev/null || true)"
if [ "$S30D" -ne 0 ] || [ "$(dry_env "$OUT30D")" != "$WANT30D" ] \
    || ! printf '%s' "$OUT30D" | grep -qxF "  TRUSTY_SEARCH_TEST_PRODUCTION_DATA_DIR=$DIR30/data/trusty-search"; then
  fail console-env "dry run exit $S30D, env [$(dry_env "$OUT30D")], want [$WANT30D]: $OUT30D"
elif [ "$S30" -ne 0 ] || [ "$(stub_env "$DIR30")" != "$WANT30" ]; then
  fail console-env "run exit $S30, stub saw [$(stub_env "$DIR30")], want [$WANT30]: $OUT30"
elif leaks "$OUT30D$OUT30"; then
  fail console-env "a fake secret value reached the output"
else
  pass console-env
fi
if [ "$ARGS30" = "start --foreground --no-auto-discover --data-dir $DIR30/data/trusty-search --socket $CSOCK30 " ] \
    && [ ! -e "$DIR30/sandbox.second.pid" ] && kill -0 "$DECOY_PID" 2>/dev/null \
    && [ -S "$DIR30/data/trusty-search/trusty-search.sock" ]; then
  pass console-argv
else
  fail console-argv "argv [$ARGS30], exit $S30: $OUT30"
fi
kill "$DECOY_PID" 2>/dev/null || true
DECOY_PID=""

# 24. console-refusals: a socket outside --dir, through a symlink out of it,
# relative, with `..`, already present, or in a production location, refuses
# before anything starts; so does --dir inside a production location. The
# production rule is shown through XDG_DATA_HOME (the real home's locations
# share it), and the real production socket path is refused whatever exists.
DIR31="$TMP_ROOT/case31"
mkdir -p "$DIR31" "$TMP_ROOT/outside"
ln -s "$TMP_ROOT/outside" "$DIR31/out"
: > "$DIR31/taken.sock"
expect_refusal console-outside-dir 1 "is not under --dir" \
  --bin "$STUB" --dir "$DIR31" --console-socket "$TMP_ROOT/outside/c.sock" --dry-run
expect_refusal console-symlink-out 1 "resolves outside --dir" \
  --bin "$STUB" --dir "$DIR31" --console-socket "$DIR31/out/c.sock" --dry-run
expect_refusal console-relative 1 "must be an absolute path" \
  --bin "$STUB" --dir "$DIR31" --console-socket "rel/c.sock" --dry-run
expect_refusal console-dotdot 1 "has a . or .. segment" \
  --bin "$STUB" --dir "$DIR31" --console-socket "$DIR31/../outside/c.sock" --dry-run
expect_refusal console-exists 1 "already exists" \
  --bin "$STUB" --dir "$DIR31" --console-socket "$DIR31/taken.sock" --dry-run
expect_refusal second-needs-dir 2 "need --dir" --bin "$STUB" --standby --dry-run
expect_refusal second-exclusive 2 "are exclusive" \
  --bin "$STUB" --dir "$DIR31" --standby --console-socket "$DIR31/c.sock" --dry-run
expect_refusal console-real-production 1 "refused:" --bin "$STUB" --dir "$DIR31" \
  --console-socket "$HOME/Library/Application Support/trusty-search/trusty-search.sock" --dry-run
XDG31="$TMP_ROOT/xdg"
mkdir -p "$XDG31/trusty-search/sb"
# expect_xdg <name> <needle> <launcher args...>: a dry run with XDG_DATA_HOME=$XDG31.
expect_xdg() {
  local name="$1" needle="$2" out status
  shift 2
  set +e
  out="$(env -i PATH="$PATH" XDG_DATA_HOME="$XDG31" bash "$LAUNCHER" "$@" 2>&1)"
  status=$?
  set -e
  if [ "$status" -eq 1 ] && printf '%s' "$out" | grep -qF -- "$needle" \
      && ! printf '%s' "$out" | grep -qF "argv:"; then
    pass "$name"
  else
    fail "$name" "exit $status, want 1 with '$needle': $out"
  fi
}
expect_xdg console-production-socket "lies inside the production location $XDG31/trusty-search" \
  --bin "$STUB" --dir "$XDG31" --console-socket "$XDG31/trusty-search/trusty-search.sock" --dry-run
expect_xdg standby-production-dir "lies inside, the production location $XDG31/trusty-search" \
  --bin "$STUB" --dir "$XDG31/trusty-search/sb" --standby --dry-run

# 25. real-home-production (#13505): the launcher finds the real home through
# dscl (macOS) or getent (Linux). Stubs for both, first on PATH, name a home
# under the temp root, so the real-home production locations are exercised
# without reading or creating anything under the caller's home. A --dir inside
# each location, and a --console-socket inside each (with --dir the directory
# above the stub home), refuse with the production message; a --dir elsewhere
# in the stub home is the control that the stub is in effect.
FAKEHOME_ROOT="$TMP_ROOT/rh"
FAKEHOME="$FAKEHOME_ROOT/h2"
FAKEBIN="$TMP_ROOT/rh-bin"
mkdir -p "$FAKEHOME/elsewhere" "$FAKEBIN"
printf '#!/bin/sh\necho "NFSHomeDirectory: %s"\n' "$FAKEHOME" > "$FAKEBIN/dscl"
printf '#!/bin/sh\necho "stubuser:x:1:1::%s:/bin/sh"\n' "$FAKEHOME" > "$FAKEBIN/getent"
chmod +x "$FAKEBIN/dscl" "$FAKEBIN/getent"
# fakehome_run <launcher args...>: a launcher run whose real-home lookup names $FAKEHOME.
fakehome_run() { env -i PATH="$FAKEBIN:$PATH" bash "$LAUNCHER" "$@" 2>&1; }
RH_LOCS=("Library/Application Support/trusty-search" ".local/share/trusty-search" ".trusty-search")
set +e
RH_CTRL="$(fakehome_run --bin "$STUB" --dir "$FAKEHOME/elsewhere" --standby --dry-run)"
RH_CTRL_S=$?
set -e
if [ "$RH_CTRL_S" -ne 0 ] || ! printf '%s' "$RH_CTRL" | grep -qF "argv:"; then
  fail real-home-production "control: a --dir in the stub home outside the locations did not pass: exit $RH_CTRL_S: $RH_CTRL"
else
  RH_BAD=""
  for loc in "${RH_LOCS[@]}"; do
    mkdir -p "$FAKEHOME/$loc"
    set +e
    out="$(fakehome_run --bin "$STUB" --dir "$FAKEHOME/$loc" --standby --dry-run)"
    st=$?
    set -e
    if [ "$st" -ne 1 ] || ! printf '%s' "$out" | grep -qF "lies inside, the production location $FAKEHOME/$loc"; then
      RH_BAD="$RH_BAD dir[$loc]: exit $st: $out;"
    fi
    set +e
    out="$(fakehome_run --bin "$STUB" --dir "$FAKEHOME_ROOT" --console-socket "$FAKEHOME/$loc/c.sock" --dry-run)"
    st=$?
    set -e
    if [ "$st" -ne 1 ] || ! printf '%s' "$out" | grep -qF "lies inside the production location $FAKEHOME/$loc"; then
      RH_BAD="$RH_BAD socket[$loc]: exit $st: $out;"
    fi
  done
  if [ -z "$RH_BAD" ]; then
    pass real-home-production
  else
    fail real-home-production "$RH_BAD"
  fi
fi

# 26. stop-plain-second (#13505): a plain `--stop DIR` with a live first and a
# live second daemon recorded stops both, the second first, and removes both
# pidfiles.
DIR33="$TMP_ROOT/case33"
start_holder "$DIR33"
FIRST33="$DECOY_PID"
cp "$HOLD" "$DIR33/second-hold"
HOME="$DIR33/hold-home" "$DIR33/second-hold" --data-dir "$DIR33/data/trusty-search" &
SECOND33=$!
sleep 0.3
echo "$SECOND33" > "$DIR33/sandbox.second.pid"
set +e
OUT33="$(run_launcher --stop "$DIR33" 2>&1)"
S33=$?
set -e
sleep 0.3
DECOY_PID=""
L2_33="$(printf '%s\n' "$OUT33" | grep -nF "stopped pid $SECOND33" | head -1 | cut -d: -f1 || true)"
L1_33="$(printf '%s\n' "$OUT33" | grep -nF "stopped pid $FIRST33" | head -1 | cut -d: -f1 || true)"
if [ "$S33" -ne 0 ]; then
  fail stop-plain-second "exit $S33: $OUT33"
elif kill -0 "$FIRST33" 2>/dev/null || kill -0 "$SECOND33" 2>/dev/null; then
  fail stop-plain-second "a daemon is still alive after --stop: $OUT33"
elif [ -e "$DIR33/sandbox.pid" ] || [ -e "$DIR33/sandbox.second.pid" ]; then
  fail stop-plain-second "a pidfile is left behind: $OUT33"
elif [ -z "$L1_33" ] || [ -z "$L2_33" ] || [ "$L2_33" -ge "$L1_33" ]; then
  fail stop-plain-second "the second was not reported stopped before the first [$L2_33 / $L1_33]: $OUT33"
else
  pass stop-plain-second
fi
# A launcher that left a daemon running must not outlive the case.
kill -KILL "$FIRST33" "$SECOND33" 2>/dev/null || true

echo "sandbox_search_daemon selftest: $PASSED passed, $FAILED failed"
[ "$FAILED" -eq 0 ]
