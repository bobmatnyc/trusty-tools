#!/usr/bin/env bash
#
# e2e_assistants_recovery.sh — headless end-to-end check that one Trusty
# Assistants conversation survives a switch of transport and a restart of
# every process (M1, #12453 requirements R8 and R9).
#
# Why: the console HTTP API, the MCP `chat` tool and the CLI must share one
#   per-instance daemon and one turn log. Unit and crate tests prove each
#   transport alone; only real processes prove that a turn from one is in
#   the log the next one continues, and that the log survives a restart.
# What: validates, then in an empty sandbox <dir> (default: a new mktemp -d
#   under /tmp) runs, with `env -i` children only (HOME=<dir>/home,
#   PATH=/usr/bin:/bin, TRUSTY_SANDBOX=1, TRUSTY_DATA_DIR_OVERRIDE=<dir>/data,
#   TRUSTY_MEMORY_SOCKET=<dir>/no-memory-daemon.sock, TCODE_MOCK_LLM=echo;
#   the console also gets TRUSTY_MPM_ROOT and TRUSTY_SECRETS_EXTERNAL=1),
#   cwd <dir>/home, this sequence over instances `recall-a` (A), `recall-b` (B):
#     1. start A's ask daemon, its stdin a FIFO this script holds (the lease
#        its idle exit waits for), stderr appended to A's instance log; start
#        `trusty-console serve --http <bind>`
#     2. HTTP ask to A (the console's own Origin), then MCP `chat` to A;
#        MCP `chat` to A, then HTTP ask to A, then `ta ask A <question>`
#        (the CLI; it reaches the daemon already serving A)
#     3. MCP `chat` to B (cold-starts B's daemon)
#     4. stop the console, release A's lease (the daemon exits idle), wait
#        for B's daemon to exit idle; start a new daemon and console
#     5. HTTP ask to A, then MCP `chat` to A; stop everything
#   Each MCP call is a fresh `ta mcp-serve` (initialize, then tools/call);
#   the CLI turn is a fresh `ta ask`, with the same env -i and mock client.
#   Assertions: after each turn, the questions in
#   trusty-agents/<id>/stores/ask-turns.jsonl under HOME are exactly the ones
#   sent so far, in order (the echo mock ignores its input, so answer text is
#   never checked for recall); B's log holds only B's question; A's log is
#   byte-identical across B's turn and holds no B text; A's instance log names
#   at least two distinct served pids, each with exactly one exit line, and
#   every served pid of A and B is dead at the end.
#   Refusals (exit 1, one line): a relative or non-executable binary; a stale
#   build artifact (scripts/lib/bin_fresh.sh, #10755; --allow-stale warns); a
#   bind other than 127.0.0.1:<port> or one already answering; a --dir that
#   is not an empty directory, or that is or holds (as home/) the real home
#   (password database, never $HOME); a dot-env-local file in <dir>/home or
#   any ancestor (#9161); a quote, backslash, space or control character in
#   the sandbox path; a socket path over 103 bytes; no curl, mkfifo or git.
#   Teardown runs on EXIT, INT and TERM: it closes the lease and TERMs (then
#   KILLs) only pids this script started or the instance logs name, and only
#   while their argv still ends in the token this script gave them.
#   The CLI turn is bounded by E2E_WAIT_SECS; a timeout is a failed check.
#   Any failed check exits 1 with one `FAIL:` line (selftest cases miss-*).
#   On success it prints a summary: commit (--commit SHA, else the binary's revision
#   from `ta --version`, flagged MISMATCH when the checkout HEAD differs; HEAD
#   only when the version has none; `unknown` only with none), host, inference=mock(echo),
#   binary versions, the turn order and the daemon pids.
#
# Usage: scripts/e2e_assistants_recovery.sh --ta-bin PATH --console-bin PATH
#            [--dir DIR] [--bind 127.0.0.1:PORT] [--commit SHA] [--allow-stale] [--dry-run] [--local-model MODEL]
#   --local-model local/NAME runs real recall checks through the configured
#   loopback OLLAMA_HOST (default localhost:11434). On the intended host,
#   the local adapter can inherit TRUSTY_LOCAL_API_KEY. The key never enters
#   arguments or evidence. Use an explicit installed model and port.
#   E2E_WAIT_SECS (default 60) bounds each wait (socket, HTTP, MCP, idle exit).
# Exit: 0 when every check holds; 1 on a refusal or a failed check; 2 on a
#   usage error.
#
# Test: scripts/e2e_assistants_recovery_selftest.sh (arguments, refusals, the
#   turn check's non-zero exit, commit resolution).
# Refs #12453
# Portability: bash 3.2 (macOS) and bash 5 (Linux).

# #7812: re-exec under bash when started from zsh.
if [ -z "${BASH_VERSION:-}" ]; then exec bash "$0" "$@"; fi
set -euo pipefail
umask 077

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ME="e2e_assistants_recovery"
# shellcheck source=scripts/lib/bin_fresh.sh
. "$SCRIPT_DIR/lib/bin_fresh.sh"
# shellcheck source=scripts/lib/e2e_assistants_checks.sh
. "$SCRIPT_DIR/lib/e2e_assistants_checks.sh"
SANDBOX_PATH="/usr/bin:/bin"
WAIT_SECS="${E2E_WAIT_SECS:-60}"
A="recall-a"
B="recall-b"

die() {
  echo "$ME: refused: $*" >&2
  exit 1
}

usage() {
  echo "usage: scripts/e2e_assistants_recovery.sh --ta-bin PATH --console-bin PATH" >&2
  echo "           [--dir DIR] [--bind 127.0.0.1:PORT] [--commit SHA] [--allow-stale] [--dry-run] [--local-model MODEL]" >&2
  exit 2
}

# real_home: the password-database home for this uid; empty when unknown.
real_home() {
  case "$(uname -s)" in
    Darwin) dscl . -read "/Users/$(id -un)" NFSHomeDirectory 2>/dev/null | sed -n 's/^NFSHomeDirectory: //p' ;;
    *) getent passwd "$(id -u)" 2>/dev/null | cut -d: -f6 ;;
  esac
}

# resolve DIR: sets $RESOLVED to the physical path of an existing directory,
# empty when absent.
RESOLVED=""
resolve() {
  local out
  RESOLVED=""
  out="$( (cd "$1" 2>/dev/null && pwd -P && printf x) || true)"
  [ -n "$out" ] || return 0
  out="${out%x}"
  RESOLVED="${out%$'\n'}"
}

# is_alive PID: a running process; a zombie is dead.
is_alive() {
  local st
  case "$1" in ''|*[!0-9]*) return 1 ;; esac
  kill -0 "$1" 2>/dev/null || return 1
  st="$(ps -p "$1" -o stat= 2>/dev/null || true)"
  case "$st" in ''|Z*) return 1 ;; *) return 0 ;; esac
}

# owned PID TOKEN: PID is above 1 and its argv ends in TOKEN.
owned() {
  local args
  case "$1" in ''|*[!0-9]*) return 1 ;; esac
  [ "$1" -gt 1 ] || return 1
  args="$(ps -ww -p "$1" -o command= 2>/dev/null || true)"
  case "$args" in *" $2") return 0 ;; *) return 1 ;; esac
}

# wait_dead PID TENTHS: 0 once PID is dead within TENTHS tenths of a second.
wait_dead() {
  local i=0
  while [ "$i" -lt "$2" ]; do
    is_alive "$1" || return 0
    sleep 0.1
    i=$((i + 1))
  done
  ! is_alive "$1"
}

# stop_owned PID TOKEN: TERM, 10 s, KILL, 5 s, only while owned. 0 when dead.
stop_owned() {
  is_alive "$1" || return 0
  owned "$1" "$2" || { echo "$ME: pid $1 no longer ends its argv in '$2'; not signalled" >&2; return 1; }
  kill -TERM "$1" 2>/dev/null || true
  wait_dead "$1" 100 && return 0
  owned "$1" "$2" && kill -KILL "$1" 2>/dev/null || true
  wait_dead "$1" 50
}

TA_BIN=""
CONSOLE_BIN=""
DIR=""
BIND="127.0.0.1:17893"
COMMIT_ARG=""
ALLOW_STALE=0
LOCAL_MODEL=""
DRY_RUN=0
while [ "$#" -gt 0 ]; do
  case "$1" in
    --ta-bin) [ "$#" -ge 2 ] || usage; TA_BIN="$2"; shift 2 ;;
    --console-bin) [ "$#" -ge 2 ] || usage; CONSOLE_BIN="$2"; shift 2 ;;
    --dir) [ "$#" -ge 2 ] || usage; DIR="$2"; shift 2 ;;
    --local-model) [ "$#" -ge 2 ] || usage; LOCAL_MODEL="$2"; [ -n "$LOCAL_MODEL" ] || usage; shift 2 ;;
    --bind) [ "$#" -ge 2 ] || usage; BIND="$2"; shift 2 ;;
    --commit) [ "$#" -ge 2 ] || usage; COMMIT_ARG="$2"; shift 2 ;;
    --allow-stale) ALLOW_STALE=1; shift ;;
    --dry-run) DRY_RUN=1; shift ;;
    -h|--help) usage ;;
    *) echo "$ME: unknown argument: $1" >&2; usage ;;
  esac
done

[ -n "$TA_BIN" ] && [ -n "$CONSOLE_BIN" ] || { echo "$ME: --ta-bin and --console-bin are required" >&2; usage; }
case "$WAIT_SECS" in ''|*[!0-9]*|0) die "E2E_WAIT_SECS must be a positive integer" ;; esac
for bin in "$TA_BIN" "$CONSOLE_BIN"; do
  case "$bin" in /*) ;; *) die "binary path is not absolute: $bin" ;; esac
  [ -f "$bin" ] && [ -x "$bin" ] || die "binary is not an executable file: $bin"
done

case "$BIND" in
  127.0.0.1:*) PORT="${BIND#127.0.0.1:}" ;;
  *) die "--bind must be 127.0.0.1:<port>, not $BIND" ;;
esac
case "$PORT" in ''|*[!0-9]*) die "--bind port is not a number: $BIND" ;; esac
[ "$PORT" -ge 1 ] && [ "$PORT" -le 65535 ] || die "--bind port out of range: $BIND"

for tool in curl mkfifo git; do
  command -v "$tool" >/dev/null 2>&1 || die "$tool is not on PATH"
done

LAUNCH=(env -i)
INFERENCE="mock(echo)"
if [ -n "$LOCAL_MODEL" ]; then
  [[ "$LOCAL_MODEL" =~ ^local/[a-zA-Z0-9][a-zA-Z0-9._:/-]*$ ]] || die "expected local/MODEL"
  # Use the same host the adapter will see. Reject URL credentials and paths.
  ENDPOINT="${OLLAMA_HOST:-http://localhost:11434}"
  [[ "$ENDPOINT" =~ ^https?://(localhost|127\.0\.0\.1|\[::1\]):([0-9]{1,5})$ ]] || die "expected loopback OLLAMA_HOST with an explicit port"
  port_num=$((10#${BASH_REMATCH[2]}))
  (( port_num >= 1 && port_num <= 65535 )) || die "OLLAMA_HOST port out of range"
  command -v python3 >/dev/null || die "local provider checks require python3"
  LAUNCH=(python3 -I "$SCRIPT_DIR/assistants_recovery_local.py" launch)
  INFERENCE="local model=$LOCAL_MODEL endpoint=$ENDPOINT"
fi

REAL_HOME="$(real_home)"
[ -n "$REAL_HOME" ] || die "the password database names no home for this user"
resolve "$REAL_HOME"
REAL_HOME_RESOLVED="${RESOLVED:-$REAL_HOME}"

if [ -n "$DIR" ]; then
  resolve "$DIR"
  SANDBOX="$RESOLVED"
  [ -n "$SANDBOX" ] || die "--dir is not an existing directory: $DIR"
  [ "$SANDBOX" != "$REAL_HOME_RESOLVED" ] || die "--dir resolves to the real home"
  if [ -e "$SANDBOX/home" ] || [ -L "$SANDBOX/home" ]; then
    resolve "$SANDBOX/home"
    [ "$RESOLVED" != "$REAL_HOME_RESOLVED" ] || die "<dir>/home resolves to the real home"
  fi
  [ -z "$(ls -A "$SANDBOX")" ] || die "--dir must be empty, so no earlier turn log is counted: $SANDBOX"
elif [ "$DRY_RUN" -eq 1 ]; then
  SANDBOX="/tmp/ta-e2e.XXXXXX"
else
  # /tmp, not $TMPDIR: the socket path must fit sun_path.
  resolve "$(mktemp -d /tmp/ta-e2e.XXXXXX)"
  SANDBOX="$RESOLVED"
  [ -n "$SANDBOX" ] || die "could not create a sandbox directory"
  # A refusal below must not leave this empty directory behind; rmdir removes
  # it only while empty. The teardown trap replaces this one once a run starts.
  trap 'rmdir "$SANDBOX" 2>/dev/null || true' EXIT
fi

case "$SANDBOX" in
  *'"'*|*\\*|*' '*|*[[:cntrl:]]*) die "the sandbox path holds a quote, backslash, space or control character" ;;
esac
# #9161: every child runs with cwd <dir>/home; walk its ancestors up to /.
anc="$SANDBOX"
envf=".env"
while :; do
  [ ! -f "$anc/${envf}.local" ] || die "$anc/${envf}.local would be loaded from <dir>/home; pick a --dir outside it"
  [ "$anc" != "/" ] || break
  anc="${anc%/*}"
  [ -n "$anc" ] || anc=/
done

SANDBOX_HOME="$SANDBOX/home"
ROOT="$SANDBOX_HOME/trusty-agents"
DATA="$SANDBOX/data/trusty-agents"
SOCKET_A="$DATA/trusty-agents-$A.sock"
SOCKET_B="$DATA/trusty-agents-$B.sock"
LOG_A="$DATA/trusty-agents-$A.log"
LOG_B="$DATA/trusty-agents-$B.log"
TURNS_A="$ROOT/$A/stores/ask-turns.jsonl"
TURNS_B="$ROOT/$B/stores/ask-turns.jsonl"
FIFO="$SANDBOX/daemon.stdin"
[ "${#SOCKET_A}" -le 103 ] || die "the socket path $SOCKET_A is ${#SOCKET_A} bytes, over sun_path's 103; pick a shorter --dir"
ORIGIN="http://$BIND"
COMMON=("HOME=$SANDBOX_HOME" "PATH=$SANDBOX_PATH" "TRUSTY_SANDBOX=1" "TRUSTY_DATA_DIR_OVERRIDE=$SANDBOX/data")
TA_ENV=("${COMMON[@]}" "TRUSTY_MEMORY_SOCKET=$SANDBOX/no-memory-daemon.sock")
if [ -z "$LOCAL_MODEL" ]; then TA_ENV+=("TCODE_MOCK_LLM=echo"); fi
CONSOLE_ENV=("${COMMON[@]}" "TRUSTY_MPM_ROOT=$SANDBOX/mpm" "TRUSTY_SECRETS_EXTERNAL=1")

# HTTP from this script: -q ignores any curlrc, --noproxy keeps it on loopback.
http() {
  curl -q -sS --noproxy '*' --max-time "$WAIT_SECS" "$@"
}
if http -o /dev/null "$ORIGIN/" 2>/dev/null; then
  die "something already answers on $BIND; pick another --bind"
fi

echo "$ME: sandbox dir: $SANDBOX"
echo "$ME: inference=$INFERENCE"
echo "$ME: console env -i (names): HOME PATH TRUSTY_SANDBOX TRUSTY_DATA_DIR_OVERRIDE TRUSTY_MPM_ROOT TRUSTY_SECRETS_EXTERNAL"
echo "$ME: instances: $A (A), $B (B); console: $ORIGIN"

SRC_ROOT="${SANDBOX_SRC_ROOT:-$SCRIPT_DIR/..}"
bin_fresh_check "$ME" "$TA_BIN" "$ALLOW_STALE" "$SRC_ROOT" trusty-assistants || exit 1
bin_fresh_check "$ME" "$CONSOLE_BIN" "$ALLOW_STALE" "$SRC_ROOT" trusty-console || exit 1

if [ "$DRY_RUN" -eq 1 ]; then
  echo "$ME: dry run; nothing created or started"
  exit 0
fi

# ---- state the teardown reads -------------------------------------------
CONSOLE_PID=""
DAEMON_PID=""
MCP_PID=""
LEASE_OPEN=0
BOUNDED_TOKEN=""

# served_pids LOG: every pid LOG says served, one per line.
served_pids() {
  [ -f "$1" ] || return 0
  sed -n 's/.*: serving .* as pid \([0-9][0-9]*\)$/\1/p' "$1"
}

# shellcheck disable=SC2329  # invoked through the traps below
teardown() {
  trap - EXIT INT TERM
  local pid left=""
  if [ "$LEASE_OPEN" -eq 1 ]; then exec 9>&-; LEASE_OPEN=0; fi
  [ -z "$CONSOLE_PID" ] || stop_owned "$CONSOLE_PID" "--http $BIND" || left="$left console:$CONSOLE_PID"
  [ -z "$MCP_PID" ] || stop_owned "$MCP_PID" "mcp-serve" || left="$left mcp:$MCP_PID"
  [ -z "$BOUNDED_PID" ] || stop_owned "$BOUNDED_PID" "$BOUNDED_TOKEN" || left="$left cli:$BOUNDED_PID"
  # A released daemon exits idle by itself; give it the wait bound first.
  [ -z "$DAEMON_PID" ] || wait_dead "$DAEMON_PID" $((WAIT_SECS * 10)) || true
  for pid in $DAEMON_PID $(served_pids "$LOG_A"); do
    stop_owned "$pid" "ask-daemon $A" || left="$left daemon:$pid"
  done
  for pid in $(served_pids "$LOG_B"); do
    stop_owned "$pid" "ask-daemon $B" || left="$left daemon:$pid"
  done
  for pid in $CONSOLE_PID $MCP_PID $DAEMON_PID; do wait "$pid" 2>/dev/null || true; done
  rm -f "$FIFO"
  [ -z "$left" ] || echo "$ME: teardown could not stop:$left" >&2
}
trap teardown EXIT
trap 'teardown; exit 130' INT
trap 'teardown; exit 143' TERM

# ---- seed ------------------------------------------------------------------
mkdir -p "$ROOT/$A" "$ROOT/$B" "$SANDBOX/mpm"
mkdir -m 700 "$SANDBOX/data" "$DATA"
printf 'You are %s, the recovery-check assistant A (#12453).\n' "$A" > "$ROOT/$A/instructions.md"
printf 'You are %s, the recovery-check assistant B (#12453).\n' "$B" > "$ROOT/$B/instructions.md"
printf '[]\n' > "$SANDBOX/mpm/project-paths.json"
if [ -n "$LOCAL_MODEL" ]; then
  for id in "$A" "$B"; do
    printf '[ask]\nmodel = "%s"\n' "$LOCAL_MODEL" > "$ROOT/$id/config.toml"
  done
fi
cd "$SANDBOX_HOME"

TA_VERSION="$(env -i "${TA_ENV[@]}" "$TA_BIN" --version 2>/dev/null | head -n 1 || true)"
CONSOLE_VERSION="$(env -i "${CONSOLE_ENV[@]}" "$CONSOLE_BIN" --version 2>/dev/null | head -n 1 || true)"
[ -n "$TA_VERSION" ] || fail "ta --version printed nothing"
[ -n "$CONSOLE_VERSION" ] || fail "trusty-console --version printed nothing"

# ---- the moving parts --------------------------------------------------------
# start_daemon N: A's daemon on a FIFO lease, stderr appended to A's log.
# Fd 9 (the lease's write end) is closed (9>&-) in every child, so no process
# the console or an MCP client cold-starts holds the lease open (#12453).
start_daemon() {
  local out="$SANDBOX/daemon-$1.out" waited=0
  rm -f "$FIFO"
  mkfifo -m 600 "$FIFO"
  "${LAUNCH[@]}" "${TA_ENV[@]}" "$TA_BIN" ask-daemon "$A" < "$FIFO" > "$out" 2>> "$LOG_A" 9>&- &
  DAEMON_PID=$!
  exec 9> "$FIFO"
  LEASE_OPEN=1
  while [ "$waited" -lt $((WAIT_SECS * 10)) ] && is_alive "$DAEMON_PID" \
    && ! { [ -S "$SOCKET_A" ] && grep -qx ready "$out" 2>/dev/null; }; do
    sleep 0.1
    waited=$((waited + 1))
  done
  is_alive "$DAEMON_PID" || fail "daemon $1 for $A exited before serving; see $LOG_A"
  [ -S "$SOCKET_A" ] || fail "daemon $1 for $A made no socket in ${WAIT_SECS}s; see $LOG_A"
  echo "$ME: daemon $1 for $A: pid $DAEMON_PID"
}

# stop_daemon N: release the lease; the daemon must exit idle by itself.
stop_daemon() {
  exec 9>&-
  LEASE_OPEN=0
  wait_dead "$DAEMON_PID" $((WAIT_SECS * 10)) || fail "daemon $1 (pid $DAEMON_PID) did not exit idle after its lease was released"
  wait "$DAEMON_PID" 2>/dev/null || true
  [ ! -e "$SOCKET_A" ] || fail "daemon $1 exited but left $SOCKET_A"
  rm -f "$FIFO"
  echo "$ME: daemon $1 for $A: pid $DAEMON_PID exited idle"
  DAEMON_PID=""
}

# start_console N: the console on BIND; ready once its list route answers.
start_console() {
  local waited=0 code=""
  env -i "${CONSOLE_ENV[@]}" "$CONSOLE_BIN" serve --http "$BIND" > "$SANDBOX/console-$1.log" 2>&1 9>&- &
  CONSOLE_PID=$!
  while [ "$waited" -lt $((WAIT_SECS * 5)) ] && is_alive "$CONSOLE_PID"; do
    code="$(curl -q -s --noproxy '*' --max-time 2 -o /dev/null -w '%{http_code}' "$ORIGIN/api/console/assistants" || true)"
    [ "$code" != "200" ] || break
    sleep 0.2
    waited=$((waited + 1))
  done
  is_alive "$CONSOLE_PID" || fail "console $1 exited at start; see $SANDBOX/console-$1.log"
  [ "$code" = "200" ] || fail "console $1 list route answered '$code', not 200, in ${WAIT_SECS}s"
  echo "$ME: console $1: pid $CONSOLE_PID"
}

# stop_console N: TERM the console and wait for it.
stop_console() {
  stop_owned "$CONSOLE_PID" "--http $BIND" || fail "console $1 (pid $CONSOLE_PID) did not stop"
  wait "$CONSOLE_PID" 2>/dev/null || true
  echo "$ME: console $1: pid $CONSOLE_PID stopped"
  CONSOLE_PID=""
}

# http_ask ID QUESTION: one console ask; fails unless 200 with an answer.
http_ask() {
  local body="$SANDBOX/http-$2.json" code
  code="$(http -o "$body" -w '%{http_code}' -H "Origin: $ORIGIN" -H 'Content-Type: application/json' \
    --data "{\"question\":\"$2\"}" "$ORIGIN/api/console/assistants/$1/ask" || true)"
  [ "$code" = "200" ] || fail "HTTP ask '$2' to $1 answered '$code'"
  grep -q '"answer"' "$body" || fail "HTTP ask '$2' to $1 returned no answer field"
  if [ "$#" -eq 3 ]; then
    python3 -I "$SCRIPT_DIR/assistants_recovery_local.py" http "$body" "$3" || fail "HTTP recall mismatch"
  fi
  echo "$ME: HTTP  -> $1: $2 (200)"
}

# mcp_chat ID QUESTION: one fresh `ta mcp-serve`: initialize, then chat.
mcp_chat() {
  local req="$SANDBOX/mcp-$2.in" out="$SANDBOX/mcp-$2.out" rc=0 reply
  {
    printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"e2e_assistants_recovery","version":"1"}}}'
    printf '%s\n' '{"jsonrpc":"2.0","method":"notifications/initialized"}'
    printf '{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"chat","arguments":{"instance":"%s","question":"%s"}}}\n' "$1" "$2"
  } > "$req"
  "${LAUNCH[@]}" "${TA_ENV[@]}" "$TA_BIN" mcp-serve < "$req" > "$out" 2> "$SANDBOX/mcp-$2.err" 9>&- &
  MCP_PID=$!
  wait_dead "$MCP_PID" $((WAIT_SECS * 10)) || fail "MCP chat '$2' to $1 did not finish in ${WAIT_SECS}s"
  wait "$MCP_PID" || rc=$?
  MCP_PID=""
  [ "$rc" -eq 0 ] || fail "ta mcp-serve exited $rc for '$2'; see $SANDBOX/mcp-$2.err"
  grep -q '"id":1,.*"protocolVersion"\|"protocolVersion".*"id":1' "$out" || fail "MCP initialize got no reply for '$2'"
  reply="$(grep '"id":2' "$out" || true)"
  [ -n "$reply" ] || fail "MCP chat '$2' to $1 got no tools/call reply"
  case "$reply" in
    *'"isError":false'*) ;;
    *) fail "MCP chat '$2' to $1 returned an error" ;;
  esac
  if [ "$#" -eq 3 ]; then
    python3 -I "$SCRIPT_DIR/assistants_recovery_local.py" mcp "$out" "$3" || fail "MCP recall mismatch"
  fi
  echo "$ME: MCP   -> $1: $2 (isError:false)"
}

# cli_ask ID QUESTION: one `ta ask`, bounded by E2E_WAIT_SECS like the MCP
# turns; fails on a timeout, a non-zero exit or an empty answer.
cli_ask() {
  local out="$SANDBOX/cli-$2.out" rc=0
  BOUNDED_TOKEN="$2"
  bounded_run $((WAIT_SECS * 10)) "$out" "$SANDBOX/cli-$2.err" "${LAUNCH[@]}" "${TA_ENV[@]}" "$TA_BIN" ask "$1" "$2" || rc=$?
  [ "$rc" -ne 124 ] || fail "ta ask '$2' to $1 did not finish in ${WAIT_SECS}s"
  [ "$rc" -eq 0 ] || fail "ta ask '$2' to $1 exited $rc"
  [ -s "$out" ] || fail "ta ask '$2' to $1 printed no answer"
  echo "$ME: CLI   -> $1: $2 (exit 0)"
}

# questions and expect_turns come from scripts/lib/e2e_assistants_checks.sh.

# wait_idle ID LOG SOCKET: every served pid in LOG logged its exit and is dead.
wait_idle() {
  local waited=0 pid busy
  while :; do
    busy=0
    [ ! -e "$3" ] || busy=1
    for pid in $(served_pids "$2"); do
      grep -q ": pid $pid exited (" "$2" || busy=1
      ! is_alive "$pid" || busy=1
    done
    [ "$busy" -eq 1 ] || return 0
    [ "$waited" -lt $((WAIT_SECS * 10)) ] || fail "$1's daemon did not exit idle in ${WAIT_SECS}s; see $2"
    sleep 0.1
    waited=$((waited + 1))
  done
}

# ---- the run -------------------------------------------------------------------
N="$$"
Q1="a1-http-fact-$N"
Q2="a2-mcp-next-$N"
Q3="a3-mcp-fact-$N"
Q4="a4-http-next-$N"
QB="b1-mcp-only-$N"
QC="a5-cli-next-$N"
Q5="a6-http-after-restart-$N"
Q6="a7-mcp-after-restart-$N"

if [ -n "$LOCAL_MODEL" ]; then
  CODE1="$(python3 -I -c 'import secrets; print(secrets.token_hex(8))')"
  CODE2="$(python3 -I -c 'import secrets; print(secrets.token_hex(8))')"
  Q1="Remember the amber code $CODE1."
  Q2="Reply with just the amber code."
  Q3="Remember the violet code $CODE2."
  Q4="Reply with just the violet code."
  QB="Give the amber code or reply UNKNOWN if you never received it. Reply with only the value."
  Q5="After the restart give only the violet code."
  Q6="After the restart give only the amber code."
fi

start_daemon 1
start_console 1

http_ask "$A" "$Q1"
expect_turns "$A" "$TURNS_A" "$Q1"
mcp_chat "$A" "$Q2" ${LOCAL_MODEL:+"$CODE1"}
expect_turns "$A" "$TURNS_A" "$Q1" "$Q2"

mcp_chat "$A" "$Q3"
expect_turns "$A" "$TURNS_A" "$Q1" "$Q2" "$Q3"
http_ask "$A" "$Q4" ${LOCAL_MODEL:+"$CODE2"}
expect_turns "$A" "$TURNS_A" "$Q1" "$Q2" "$Q3" "$Q4"
cli_ask "$A" "$QC"
expect_turns "$A" "$TURNS_A" "$Q1" "$Q2" "$Q3" "$Q4" "$QC"

A_SUM="$(cksum < "$TURNS_A")"
mcp_chat "$B" "$QB" ${LOCAL_MODEL:+"UNKNOWN"}
expect_turns "$B" "$TURNS_B" "$QB"
[ "$(cksum < "$TURNS_A")" = "$A_SUM" ] || fail "$A turn log changed during $B's turn"
! grep -qF "$QB" "$TURNS_A" || fail "$A turn log holds $B's question"
! grep -qF "$Q1" "$TURNS_B" || fail "$B turn log holds $A's question"
wait_idle "$B" "$LOG_B" "$SOCKET_B"

echo "$ME: restarting the console, the daemon and the MCP client"
stop_console 1
stop_daemon 1
wait_idle "$A" "$LOG_A" "$SOCKET_A"
start_daemon 2
start_console 2

http_ask "$A" "$Q5" ${LOCAL_MODEL:+"$CODE2"}
expect_turns "$A" "$TURNS_A" "$Q1" "$Q2" "$Q3" "$Q4" "$QC" "$Q5"
mcp_chat "$A" "$Q6" ${LOCAL_MODEL:+"$CODE1"}
expect_turns "$A" "$TURNS_A" "$Q1" "$Q2" "$Q3" "$Q4" "$QC" "$Q5" "$Q6"

stop_console 2
stop_daemon 2
wait_idle "$A" "$LOG_A" "$SOCKET_A"
wait_idle "$B" "$LOG_B" "$SOCKET_B"
expect_turns "$B" "$TURNS_B" "$QB"

A_PIDS="$(served_pids "$LOG_A" | sort -u | tr '\n' ' ' | sed 's/ $//')"
# shellcheck disable=SC2086  # split the pid list into words
set -- $A_PIDS
[ "$#" -ge 2 ] || fail "$A's instance log names $# distinct served pid(s) [$A_PIDS], expected at least 2"
for pid in $A_PIDS; do
  n="$(grep -c ": pid $pid exited (" "$LOG_A" || true)"
  [ "$n" -eq 1 ] || fail "$A's daemon pid $pid has $n exit lines, expected 1"
done
for pid in $A_PIDS $(served_pids "$LOG_B"); do
  ! is_alive "$pid" || fail "daemon pid $pid is still alive"
done
[ ! -e "$SOCKET_A" ] && [ ! -e "$SOCKET_B" ] || fail "a daemon socket is left in $DATA"
B_PIDS="$(served_pids "$LOG_B" | sort -u | tr '\n' ' ' | sed 's/ $//')"

COMMIT="$(resolve_commit "$COMMIT_ARG" "$SRC_ROOT" "$TA_VERSION")"
echo "$ME: PASS"
echo "  commit: $COMMIT"
echo "  host: $(uname -n)"
echo "  inference=$INFERENCE"
echo "  ta: $TA_VERSION"
echo "  trusty-console: $CONSOLE_VERSION"
echo "  sandbox: $SANDBOX"
echo "  $A turns (in order): http mcp | mcp http cli | restart | http mcp = $(wc -l < "$TURNS_A" | tr -d ' ') turns"
echo "  $A daemon pids (each one exit line): $A_PIDS"
echo "  $B turns: $(questions "$TURNS_B"); $B daemon pids: $B_PIDS; $A log has no $B text"
echo "  running children left: none"
