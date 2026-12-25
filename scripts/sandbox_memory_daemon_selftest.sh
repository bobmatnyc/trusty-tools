#!/usr/bin/env bash
#
# sandbox_memory_daemon_selftest.sh — self-test for
# scripts/sandbox_memory_daemon.sh (issues #9121, #9161).
#
# Why: the launcher's whole job is what it does NOT pass, where it will NOT
#   run, and what it will NOT kill. A launcher that forwarded one inherited
#   credential, started under a `.env.local`, or pointed the daemon at the real
#   palace store would look exactly like a working one.
# What: most cases drive the launcher with a stub `--bin` (a shell script that
#   records its env names, argv and cwd) from a caller environment polluted
#   with fake secrets. Cases:
#     allowlist      dry run and real (stubbed) run show only HOME, PATH,
#                    TRUSTY_DATA_DIR_OVERRIDE, TRUSTY_SANDBOX and RUST_LOG; no
#                    fake secret value reaches the stub or the output
#     rust-log       RUST_LOG passes through when exported and is absent when not
#     rulings-knob   (#13551) TRUSTY_MEMORY_RULINGS_PALACES reaches the stub when
#                    exported (dry run and stubbed run), alongside the base env
#                    and RUST_LOG and nothing else; absent when not exported
#     exact-knob     (#14232) the same for TRUSTY_MEMORY_EXACT_LOOKUP, and a
#                    stubbed run without it never sees the name
#     argv           argv is `<dir>/bin/trusty-memory serve --foreground`, the
#                    data-dir override is <dir>/data, the cwd is <dir>/home
#     envlocal-red   a --dir under an ancestor `.env.local`, and a
#                    <dir>/home/.env.local, refuse with exit 1; the stub never runs
#     envlocal-green the same layout without the file starts the stub
#     stop-owned     `--stop DIR` ends a stubbed daemon started by the launcher,
#                    removes sandbox.pid, and the launcher exits
#     stop-no-false-error (#13893) a `--stop` during start-up prints no
#                    "exited before binding"; a daemon that dies on its own
#                    (exit 3) still prints it and the launcher exits 3
#     second-launcher a second start on a live sandbox refuses non-zero; the
#                    first daemon survives with sandbox.pid unchanged, then stops
#     stop-decoy     `--stop DIR` refuses a recorded pid whose argv lacks DIR and
#                    leaves it alive
#     live           with a real trusty-memory binary: start, socket under
#                    <dir>/data/trusty-memory, no open file under the real data
#                    dir, the real socket's inode unchanged, `--stop`, pid dead.
#                    The binary is $SELFTEST_TM_BIN, else the first non-shim
#                    `trusty-memory` on PATH; with neither, the case says `skip`.
#
# Usage: ./scripts/sandbox_memory_daemon_selftest.sh
# Exit:  0 when every case behaves; 1 naming each case that does not.
# Portability: bash 3.2 (macOS) and bash 5 (Linux CI).

# #7812: re-exec under bash when started from zsh (the harness shell).
if [ -z "${BASH_VERSION:-}" ]; then exec bash "$0" "$@"; fi
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
LAUNCHER="$SCRIPT_DIR/sandbox_memory_daemon.sh"
PASSED=0
FAILED=0
# /tmp keeps the live socket path under sun_path's limit.
TMP_ROOT="$(cd "$(mktemp -d /tmp/tmem-selftest.XXXXXX)" && pwd -P)"
DECOY_PID=""
LIVE_DIR=""
cleanup() {
  [ -z "$DECOY_PID" ] || kill "$DECOY_PID" 2>/dev/null || true
  if [ -n "$LIVE_DIR" ] && [ -f "$LIVE_DIR/sandbox.pid" ]; then
    bash "$LAUNCHER" --stop "$LIVE_DIR" >/dev/null 2>&1 || true
  fi
  rm -rf "$TMP_ROOT"
}
trap cleanup EXIT

FAKE_TOKEN="9121-selftest-fake-token-value"
FAKE_KEY="9121-selftest-fake-key-value"

pass() { echo "ok   $1"; PASSED=$((PASSED + 1)); }
fail() { echo "FAIL $1: $2"; FAILED=$((FAILED + 1)); }

# One-shot stub: records env names, argv[0], argv, cwd and the override value.
STUB="$TMP_ROOT/stub-tmem"
cat > "$STUB" <<'STUB_EOF'
#!/bin/sh
env | cut -d= -f1 | sort > "$HOME/stub-env-names"
env | cut -d= -f1 | sort > "${0%/*}/stub-env-names-bin"
printf '%s\n' "$0" > "$HOME/stub-argv0"
printf '%s\n' "$@" > "$HOME/stub-args"
pwd -P > "$HOME/stub-pwd"
printf '%s\n' "${TRUSTY_DATA_DIR_OVERRIDE:-}" > "$HOME/stub-override"
STUB_EOF
chmod +x "$STUB"

# Long-lived stub: stays up until signalled.
HOLD="$TMP_ROOT/stub-tmem-hold"
cat > "$HOLD" <<'STUB_EOF'
#!/bin/sh
while :; do sleep 1; done
STUB_EOF
chmod +x "$HOLD"

# The launcher, run from a cleared environment carrying fake secrets, RUST_LOG
# and a lookalike name. A 1 s socket wait keeps stubbed runs fast.
run_launcher() {
  env -i PATH="$PATH" RUST_LOG=warn SANDBOX_SOCKET_WAIT_SECS=1 ${EXTRA_ENV:+"$EXTRA_ENV"} \
    GITHUB_TOKEN="$FAKE_TOKEN" OPENROUTER_API_KEY="$FAKE_KEY" ANTHROPIC_API_KEY="$FAKE_KEY" \
    SLACK_BOT_TOKEN="$FAKE_TOKEN" TELEGRAM_BOT_TOKEN="$FAKE_TOKEN" \
    SELFTEST_SECRET_KEY="$FAKE_KEY" bash "$LAUNCHER" "$@"
}

leaks() {
  case "$1" in
    *"$FAKE_TOKEN"*|*"$FAKE_KEY"*) return 0 ;;
    *) return 1 ;;
  esac
}

# 1. allowlist (dry run) + rust-log set.
DIR1="$TMP_ROOT/case1"
mkdir -p "$DIR1"
set +e
OUT1="$(run_launcher --bin "$STUB" --dir "$DIR1" --dry-run 2>&1)"
STATUS1=$?
set -e
GOT1="$(printf '%s\n' "$OUT1" | sed -n 's/^  \([A-Z_]*\)=.*/\1/p' | tr '\n' ' ')"
WANT1="HOME PATH TRUSTY_DATA_DIR_OVERRIDE TRUSTY_SANDBOX RUST_LOG "
if [ "$STATUS1" -ne 0 ]; then
  fail allowlist-dry-run "exit $STATUS1: $OUT1"
elif [ "$GOT1" != "$WANT1" ]; then
  fail allowlist-dry-run "env [$GOT1], want [$WANT1]"
elif leaks "$OUT1"; then
  fail allowlist-dry-run "a fake secret value reached the output"
elif [ -e "$DIR1/home" ] || [ -e "$DIR1/bin" ]; then
  fail allowlist-dry-run "a dry run created files in $DIR1"
elif ! printf '%s\n' "$OUT1" | grep -qx '  RUST_LOG=warn'; then
  fail rust-log-set "RUST_LOG=warn not passed"
else
  pass allowlist-dry-run
  pass rust-log-set
fi

# 2. rust-log unset: not exported, not passed.
set +e
OUT2="$(env -i PATH="$PATH" bash "$LAUNCHER" --bin "$STUB" --dir "$DIR1" --dry-run 2>&1)"
set -e
if printf '%s' "$OUT2" | grep -q 'RUST_LOG'; then
  fail rust-log-unset "RUST_LOG appeared without being exported"
else
  pass rust-log-unset
fi

# 2b. rulings knob (#13551): exported -> forwarded, nothing else added.
set +e
OUT2B="$(EXTRA_ENV=TRUSTY_MEMORY_RULINGS_PALACES=supervisor run_launcher --bin "$STUB" --dir "$DIR1" --dry-run 2>&1)"
set -e
GOT2B="$(printf '%s\n' "$OUT2B" | sed -n 's/^  \([A-Z_]*\)=.*/\1/p' | tr '\n' ' ')"
if [ "$GOT2B" != "HOME PATH TRUSTY_DATA_DIR_OVERRIDE TRUSTY_SANDBOX RUST_LOG TRUSTY_MEMORY_RULINGS_PALACES " ]; then
  fail rulings-knob-set "env [$GOT2B]"
elif ! printf '%s\n' "$OUT2B" | grep -qx '  TRUSTY_MEMORY_RULINGS_PALACES=supervisor'; then
  fail rulings-knob-set "value supervisor not passed"
elif leaks "$OUT2B"; then
  fail rulings-knob-set "a fake secret value reached the output"
else
  pass rulings-knob-set
fi
DIR2B="$TMP_ROOT/case2b"
mkdir -p "$DIR2B"
ENV2B="$DIR2B/bin/stub-env-names-bin"
set +e
EXTRA_ENV=TRUSTY_MEMORY_RULINGS_PALACES=supervisor run_launcher --bin "$STUB" --dir "$DIR2B" >/dev/null 2>&1
set -e
if [ ! -f "$ENV2B" ]; then
  fail rulings-knob-stub "the stub never ran"
elif [ "$(grep -vxE 'PWD|OLDPWD|SHLVL|_' "$ENV2B" | tr '\n' ' ')" != "HOME PATH RUST_LOG TRUSTY_DATA_DIR_OVERRIDE TRUSTY_MEMORY_RULINGS_PALACES TRUSTY_SANDBOX " ]; then
  fail rulings-knob-stub "stub env: $(tr '\n' ' ' < "$ENV2B")"
else
  pass rulings-knob-stub
fi
# Unset: neither dry run (cases 1, 2) nor the stubbed run (case 3) shows it.
if printf '%s' "$OUT1$OUT2" | grep -q 'TRUSTY_MEMORY_RULINGS_PALACES'; then
  fail rulings-knob-unset "appeared without being exported"
else
  pass rulings-knob-unset
fi

# 2c. exact lookup knob (#14232): exported -> forwarded, nothing else added.
set +e
OUT2C="$(EXTRA_ENV=TRUSTY_MEMORY_EXACT_LOOKUP=on run_launcher --bin "$STUB" --dir "$DIR1" --dry-run 2>&1)"
set -e
GOT2C="$(printf '%s\n' "$OUT2C" | sed -n 's/^  \([A-Z_]*\)=.*/\1/p' | tr '\n' ' ')"
if [ "$GOT2C" != "HOME PATH TRUSTY_DATA_DIR_OVERRIDE TRUSTY_SANDBOX RUST_LOG TRUSTY_MEMORY_EXACT_LOOKUP " ]; then
  fail exact-knob-set "env [$GOT2C]"
elif ! printf '%s\n' "$OUT2C" | grep -qx '  TRUSTY_MEMORY_EXACT_LOOKUP=on'; then
  fail exact-knob-set "value on not passed"
elif leaks "$OUT2C"; then
  fail exact-knob-set "a fake secret value reached the output"
else
  pass exact-knob-set
fi
# The stubbed daemon's own environment, with the name exported and without it.
for mode in stub unset; do
  dir="$TMP_ROOT/case2c-$mode"
  mkdir -p "$dir"
  extra=""
  want="HOME PATH RUST_LOG TRUSTY_DATA_DIR_OVERRIDE TRUSTY_SANDBOX "
  if [ "$mode" = stub ]; then
    extra=TRUSTY_MEMORY_EXACT_LOOKUP=on
    want="HOME PATH RUST_LOG TRUSTY_DATA_DIR_OVERRIDE TRUSTY_MEMORY_EXACT_LOOKUP TRUSTY_SANDBOX "
  fi
  set +e
  EXTRA_ENV="$extra" run_launcher --bin "$STUB" --dir "$dir" >/dev/null 2>&1
  set -e
  names="$dir/bin/stub-env-names-bin"
  if [ ! -f "$names" ]; then
    fail "exact-knob-$mode" "the stub never ran"
  elif [ "$(grep -vxE 'PWD|OLDPWD|SHLVL|_' "$names" | tr '\n' ' ')" != "$want" ]; then
    fail "exact-knob-$mode" "stub env: $(tr '\n' ' ' < "$names")"
  else
    pass "exact-knob-$mode"
  fi
done

# 3. allowlist (real run) + argv + data dir + cwd.
DIR3="$TMP_ROOT/case3"
mkdir -p "$DIR3"
set +e
OUT3="$(run_launcher --bin "$STUB" --dir "$DIR3" 2>&1)"
STATUS3=$?
set -e
if [ "$STATUS3" -ne 0 ] || [ ! -f "$DIR3/home/stub-env-names" ]; then
  fail allowlist-real-run "exit $STATUS3 or the stub never ran: $OUT3"
else
  GOT3="$(grep -vxE 'PWD|OLDPWD|SHLVL|_' "$DIR3/home/stub-env-names" | tr '\n' ' ')"
  WANT3="HOME PATH RUST_LOG TRUSTY_DATA_DIR_OVERRIDE TRUSTY_SANDBOX "
  if [ "$GOT3" != "$WANT3" ]; then
    fail allowlist-real-run "stub saw [$GOT3], want [$WANT3]"
  elif leaks "$OUT3"; then
    fail allowlist-real-run "a fake secret value reached the output"
  else
    pass allowlist-real-run
  fi
  ARGV0="$(cat "$DIR3/home/stub-argv0")"
  ARGS3="$(tr '\n' ' ' < "$DIR3/home/stub-args")"
  if [ "$ARGV0" = "$DIR3/bin/trusty-memory" ] && [ "$ARGS3" = "serve --foreground " ]; then
    pass argv
  else
    fail argv "argv0 [$ARGV0] args [$ARGS3]"
  fi
  OVR="$(cat "$DIR3/home/stub-override")"
  PWD3="$(cat "$DIR3/home/stub-pwd")"
  if [ "$OVR" = "$DIR3/data" ] && [ "$PWD3" = "$DIR3/home" ]; then
    pass data-dir-and-cwd
  else
    fail data-dir-and-cwd "override [$OVR] cwd [$PWD3]"
  fi
fi

# expect_envlocal_refusal <name> <dir>: exit 1, the .env.local message, no stub run.
expect_envlocal_refusal() {
  local name="$1" dir="$2" out status
  set +e
  out="$(run_launcher --bin "$STUB" --dir "$dir" 2>&1)"
  status=$?
  set -e
  if [ "$status" -eq 1 ] && printf '%s' "$out" | grep -qF '.env.local would be loaded' \
    && [ ! -e "$dir/home/stub-env-names" ] && [ ! -e "$dir/sandbox.pid" ]; then
    pass "$name"
  else
    fail "$name" "exit $status, want 1 and no start: $out"
  fi
}

# 4. envlocal-red: an ancestor `.env.local`, then <dir>/home/.env.local.
PROJ="$TMP_ROOT/proj"
DIR4="$PROJ/sub/case4"
mkdir -p "$DIR4"
echo "GITHUB_TOKEN=$FAKE_TOKEN" > "$PROJ/.env.local"
expect_envlocal_refusal envlocal-red-ancestor "$DIR4"
DIR5="$TMP_ROOT/case5"
mkdir -p "$DIR5/home"
echo "GITHUB_TOKEN=$FAKE_TOKEN" > "$DIR5/home/.env.local"
expect_envlocal_refusal envlocal-red-home "$DIR5"

# 5. envlocal-green: the same layouts without the file start the stub.
rm -f "$PROJ/.env.local" "$DIR5/home/.env.local"
for d in "$DIR4" "$DIR5"; do
  set +e
  out="$(run_launcher --bin "$STUB" --dir "$d" 2>&1)"
  status=$?
  set -e
  if [ "$status" -eq 0 ] && [ -f "$d/home/stub-env-names" ]; then
    pass "envlocal-green ${d#"$TMP_ROOT"/}"
  else
    fail "envlocal-green ${d#"$TMP_ROOT"/}" "exit $status or the stub never ran: $out"
  fi
done

# 6. stop-owned: a stubbed daemon started by the launcher ends under --stop.
DIR6="$TMP_ROOT/case6"
mkdir -p "$DIR6"
run_launcher --bin "$HOLD" --dir "$DIR6" > "$TMP_ROOT/case6.log" 2>&1 &
LAUNCHER6=$!
i=0
while [ "$i" -lt 50 ] && [ ! -s "$DIR6/sandbox.pid" ]; do sleep 0.1; i=$((i + 1)); done
CHILD6="$(cat "$DIR6/sandbox.pid" 2>/dev/null || true)"
set +e
OUT6="$(bash "$LAUNCHER" --stop "$DIR6" 2>&1)"
STATUS6=$?
set -e
i=0
while [ "$i" -lt 50 ] && kill -0 "$LAUNCHER6" 2>/dev/null; do sleep 0.1; i=$((i + 1)); done
if [ -z "$CHILD6" ]; then
  fail stop-owned "the launcher wrote no sandbox.pid: $(cat "$TMP_ROOT/case6.log")"
elif [ "$STATUS6" -ne 0 ] || kill -0 "$CHILD6" 2>/dev/null || [ -e "$DIR6/sandbox.pid" ] \
  || kill -0 "$LAUNCHER6" 2>/dev/null; then
  fail stop-owned "exit $STATUS6; child or launcher alive, or pidfile kept: $OUT6"
else
  pass stop-owned
fi
wait "$LAUNCHER6" 2>/dev/null || true

# 6a. stop-no-false-error (#13893): a stop during start-up is not a failed start,
# but a daemon that exits by itself before binding still is one.
if grep -qF "exited before binding" "$TMP_ROOT/case6.log"; then
  fail stop-no-false-error "a requested stop printed the error: $(cat "$TMP_ROOT/case6.log")"
else
  pass stop-no-false-error
fi
DIE="$TMP_ROOT/stub-tmem-die"
printf '#!/bin/sh\nexit 3\n' > "$DIE"
chmod +x "$DIE"
mkdir -p "$TMP_ROOT/case6a"
set +e
OUT6A="$(run_launcher --bin "$DIE" --dir "$TMP_ROOT/case6a" 2>&1)"
STATUS6A=$?
set -e
if [ "$STATUS6A" -eq 3 ] && printf '%s' "$OUT6A" | grep -qF "exited before binding"; then
  pass early-exit-still-errors
else
  fail early-exit-still-errors "exit $STATUS6A, want 3 with the error: $OUT6A"
fi

# 6b. second-launcher: a live sandbox refuses a second start and keeps its daemon.
DIR6B="$TMP_ROOT/case6b"
mkdir -p "$DIR6B"
run_launcher --bin "$HOLD" --dir "$DIR6B" > "$TMP_ROOT/case6b.log" 2>&1 &
LAUNCHER6B=$!
i=0
while [ "$i" -lt 50 ] && [ ! -s "$DIR6B/sandbox.pid" ]; do sleep 0.1; i=$((i + 1)); done
CHILD6B="$(cat "$DIR6B/sandbox.pid" 2>/dev/null || true)"
# Backgrounded and bounded: a launcher without the guard starts a second stub
# and never returns, which must fail this case, not hang the selftest.
run_launcher --bin "$HOLD" --dir "$DIR6B" > "$TMP_ROOT/case6b-second.log" 2>&1 &
SECOND6B=$!
i=0
while [ "$i" -lt 50 ] && kill -0 "$SECOND6B" 2>/dev/null; do sleep 0.1; i=$((i + 1)); done
STATUS6B=0
AFTER6B="$(cat "$DIR6B/sandbox.pid" 2>/dev/null || true)"
if kill -0 "$SECOND6B" 2>/dev/null; then
  STATUS6B=running
  # Its stub now owns sandbox.pid: stop it, then the first stub by its pid.
  bash "$LAUNCHER" --stop "$DIR6B" >/dev/null 2>&1 || true
  wait "$SECOND6B" 2>/dev/null || true
  [ -z "$CHILD6B" ] || kill "$CHILD6B" 2>/dev/null || true
else
  wait "$SECOND6B" || STATUS6B=$?
fi
OUT6B="$(cat "$TMP_ROOT/case6b-second.log")"
if [ -z "$CHILD6B" ]; then
  fail second-launcher "the first launcher wrote no sandbox.pid: $(cat "$TMP_ROOT/case6b.log")"
elif [ "$STATUS6B" = 0 ] || [ "$STATUS6B" = running ] \
  || ! printf '%s' "$OUT6B" | grep -qF "pid $CHILD6B already runs this sandbox"; then
  fail second-launcher "second start: exit $STATUS6B, want non-zero with the refusal: $OUT6B"
elif ! kill -0 "$CHILD6B" 2>/dev/null || [ "$AFTER6B" != "$CHILD6B" ]; then
  fail second-launcher "first daemon $CHILD6B dead or sandbox.pid changed to [$AFTER6B]"
else
  pass second-launcher
fi
set +e
OUT6C="$(bash "$LAUNCHER" --stop "$DIR6B" 2>&1)"
STATUS6C=$?
set -e
i=0
while [ "$i" -lt 50 ] && kill -0 "$LAUNCHER6B" 2>/dev/null; do sleep 0.1; i=$((i + 1)); done
if [ "$STATUS6C" -ne 0 ] || { [ -n "$CHILD6B" ] && kill -0 "$CHILD6B" 2>/dev/null; } \
  || [ -e "$DIR6B/sandbox.pid" ] || kill -0 "$LAUNCHER6B" 2>/dev/null; then
  fail second-launcher-stop "exit $STATUS6C; daemon or launcher alive, or pidfile kept: $OUT6C"
else
  pass second-launcher-stop
fi
wait "$LAUNCHER6B" 2>/dev/null || true

# 7. stop-decoy: a recorded pid whose argv lacks DIR is refused and survives.
DIR7="$TMP_ROOT/case7"
mkdir -p "$DIR7"
"$HOLD" serve --foreground &
DECOY_PID=$!
echo "$DECOY_PID" > "$DIR7/sandbox.pid"
set +e
OUT7="$(bash "$LAUNCHER" --stop "$DIR7" 2>&1)"
STATUS7=$?
set -e
if [ "$STATUS7" -eq 1 ] && kill -0 "$DECOY_PID" 2>/dev/null && [ -f "$DIR7/sandbox.pid" ]; then
  pass stop-decoy
else
  fail stop-decoy "exit $STATUS7; decoy alive? pidfile kept? $OUT7"
fi
kill "$DECOY_PID" 2>/dev/null || true
wait "$DECOY_PID" 2>/dev/null || true
DECOY_PID=""

# 8. live: a real trusty-memory, isolated from the real palace store.
LIVE_BIN="${SELFTEST_TM_BIN:-}"
if [ -z "$LIVE_BIN" ]; then
  while IFS= read -r cand; do
    case "$cand" in */shims/*) continue ;; esac
    LIVE_BIN="$cand"
    break
  done < <(type -ap trusty-memory || true)
fi
if [ -z "$LIVE_BIN" ]; then
  echo "skip live (no trusty-memory binary; set SELFTEST_TM_BIN)"
else
  echo "info live binary: $LIVE_BIN ($("$LIVE_BIN" --version 2>/dev/null || echo 'version unknown'))"
  case "$(uname -s)" in
    Darwin) REAL_DATA="$HOME/Library/Application Support/trusty-memory" ;;
    *) REAL_DATA="$HOME/.local/share/trusty-memory" ;;
  esac
  REAL_SOCK="$REAL_DATA/trusty-memory.sock"
  # GNU stat takes -c, BSD stat -f.
  inode() {
    if [ ! -e "$1" ]; then echo absent
    elif ! stat -c %i "$1" 2>/dev/null; then stat -f %i "$1"
    fi
  }
  SOCK_BEFORE="$(inode "$REAL_SOCK")"
  LIVE_DIR="$TMP_ROOT/live"
  mkdir -p "$LIVE_DIR"
  SOCK="$LIVE_DIR/data/trusty-memory/trusty-memory.sock"
  env -i PATH="$PATH" GITHUB_TOKEN="$FAKE_TOKEN" bash "$LAUNCHER" --bin "$LIVE_BIN" --dir "$LIVE_DIR" \
    > "$TMP_ROOT/live.log" 2>&1 &
  LAUNCHER8=$!
  i=0
  # Wait for the launcher's own report: it polls the socket every 0.2 s, so
  # the file can exist before the line does.
  while [ "$i" -lt 600 ] && ! grep -qF "listening on $SOCK" "$TMP_ROOT/live.log" \
    && kill -0 "$LAUNCHER8" 2>/dev/null; do
    sleep 0.1
    i=$((i + 1))
  done
  PID8="$(cat "$LIVE_DIR/sandbox.pid" 2>/dev/null || true)"
  if [ ! -S "$SOCK" ] || [ -z "$PID8" ]; then
    fail live-start "no socket at $SOCK or no pid: $(tail -20 "$TMP_ROOT/live.log")"
  elif ! grep -qF "listening on $SOCK" "$TMP_ROOT/live.log"; then
    fail live-start "the launcher never reported the socket"
  else
    pass live-start
    if command -v lsof >/dev/null 2>&1; then
      OPEN="$(lsof -p "$PID8" -Fn 2>/dev/null | sed -n 's/^n//p' || true)"
      if printf '%s\n' "$OPEN" | grep -qF "$REAL_DATA"; then
        fail live-real-data-untouched "the sandbox daemon holds a file under $REAL_DATA"
      elif ! printf '%s\n' "$OPEN" | grep -qF "$LIVE_DIR/data/trusty-memory/"; then
        fail live-real-data-untouched "lsof shows no file under the sandbox data dir: $OPEN"
      else
        pass live-real-data-untouched
      fi
    else
      echo "skip live-real-data-untouched lsof (no lsof)"
    fi
    if leaks "$(cat "$TMP_ROOT/live.log")"; then
      fail live-no-leak "a fake secret value reached the daemon log"
    else
      pass live-no-leak
    fi
  fi
  set +e
  OUT8="$(bash "$LAUNCHER" --stop "$LIVE_DIR" 2>&1)"
  STATUS8=$?
  set -e
  i=0
  while [ "$i" -lt 100 ] && kill -0 "$LAUNCHER8" 2>/dev/null; do sleep 0.1; i=$((i + 1)); done
  if [ "$STATUS8" -ne 0 ] || { [ -n "$PID8" ] && kill -0 "$PID8" 2>/dev/null; } \
    || [ -e "$LIVE_DIR/sandbox.pid" ] || kill -0 "$LAUNCHER8" 2>/dev/null; then
    fail live-stop "exit $STATUS8; daemon or launcher alive, or pidfile kept: $OUT8"
  else
    pass live-stop
  fi
  wait "$LAUNCHER8" 2>/dev/null || true
  SOCK_AFTER="$(inode "$REAL_SOCK")"
  if [ "$SOCK_BEFORE" = "$SOCK_AFTER" ]; then
    pass "live-real-socket-unchanged (inode $SOCK_AFTER)"
  else
    fail live-real-socket-unchanged "real socket inode $SOCK_BEFORE -> $SOCK_AFTER"
  fi
  LIVE_DIR=""
fi

echo "sandbox_memory_daemon_selftest: $PASSED passed, $FAILED failed"
[ "$FAILED" -eq 0 ]
