#!/usr/bin/env bash
#
# sandbox_assistants_chat.sh — start an isolated Trusty Assistants chat
# server (crates/trusty-assistants/prototype/chat/server.py) for a live check
# of `ta tui` and the chat page (#12453).
#
# Why: a live check needing an isolated daemon starts it only with a
#   scripts/sandbox_*.sh launcher (#9121). A hand-run chat server would
#   inherit every exported credential, load any dot-env-local file at or above
#   its cwd (#9161) and write its threads into the real app dir; in console
#   mode it would also need a hand-built console and ask daemon.
# What: validates, seeds <dir>, then:
#   --backend console (default): starts scripts/sandbox_assistants_console.sh
#     --dir <dir> --instance <instance> --bind 127.0.0.1:<console port> in the
#     --mock-llm <mode> in the background. That launcher seeds the instance
#     and runs trusty-console and `ta ask-daemon` under its own `env -i`, with
#     `TCODE_MOCK_LLM=<mode>`: echo (default) answers at once offline;
#     echo-wait answers after about 10 s, so a turn can be cancelled mid-turn. The console port is a free loopback port
#     probed with python3. This script waits until the console answers HTTP.
#   --backend mock: no console and no daemon; the server's scripted
#     assistants mock-a and mock-b.
#   Then the chat server, in the background, with cwd <dir>/home:
#     env -i HOME=<dir>/home PATH=/usr/bin:/bin TRUSTY_SANDBOX=1 \
#            <python> -B -E -s <server.py> --backend <backend> --port <port> \
#            [--doc-root <path>]... \
#            [--assistants <instance> --console-port <console port>] \
#            --assistants-dir <agents dir>
#   No other variable reaches it. -B writes no bytecode into the checkout; -E
#   and -s ignore PYTHON* and the user site dir. <agents dir> is the
#   trusty-agents dir inside <dir>/home, where the console launcher seeds
#   the instance. Its threads go to the platform app dir under <dir>/home.
#   It binds 127.0.0.1 only; --port 0
#   (default) lets it pick a free port, and this script prints the URL from
#   the server's own start line.
#   Refusals: a --python that is relative, missing, not executable, gives no
#     parseable `major.minor` under `env -i <python> -I` within 5 s
#     (PROBE_SECS), or is older than
#     Python 3.11 (MIN_PYTHON below: device_prompt.py imports tomllib; #14121);
#     the message names the required version and no other interpreter is
#     tried. A relative or non-executable binary; a --port that is
#   not 0-65535; an invalid instance id; a --mock-llm off the list in
#   scripts/lib/mock_llm_modes.sh (shared with the console launcher); a --dir that is, or resolves to, the
#   real home (password database, never $HOME); a dot-env-local file in
#   <dir>/home or any physical ancestor (#9161); a <dir> path holding a quote,
#   backslash or control character; a live chat server already recorded for
#   <dir>. The console launcher adds its own (binary freshness, socket length).
#   Teardown is kill-by-pid only, on EXIT, INT, TERM and HUP, and when the
#   server or the console launcher exits: TERM to <dir>/chat.pid while its
#   argv ends in `--assistants-dir <agents dir>`, then TERM to
#   <dir>/console-launcher.pid while its argv ends in `--dir <dir>` (its own
#   trap stops the console and the daemon), then
#   `sandbox_assistants_console.sh --stop <dir>` for any child it left. 10 s,
#   KILL, 10 s per pid. A <dir> this script made with mktemp is removed; a
#   --dir is kept.
#   Output names variables and paths this script chose; it never prints a
#   value it inherited.
#
# Usage: scripts/sandbox_assistants_chat.sh [--backend console|mock]
#            [--console-bin PATH --ta-bin PATH] [--python PATH] [--dir DIR]
#            [--port N] [--instance ID] [--mock-llm MODE] [--allow-stale]
#            [--doc-root PATH]... [--dry-run]
#   --backend B         console (default) or mock
#   --console-bin PATH  absolute trusty-console binary (console backend)
#   --ta-bin PATH       absolute ta binary (console backend)
#   --python PATH       absolute python3, 3.11 or later (default /usr/bin/python3,
#                       which is 3.9 on macOS and is then refused)
#   --dir DIR           an existing sandbox directory (default: a new mktemp -d)
#   --port N            chat server port on 127.0.0.1 (default 0: a free one)
#   --instance ID       the seeded assistant (default uat, the chat default)
#   --mock-llm MODE     the console daemon's TCODE_MOCK_LLM (default echo),
#                       passed to the console launcher; a usage error with
#                       --backend mock, which runs no daemon
#   --allow-stale       passed to the console launcher (#10755)
#   --doc-root PATH     an existing folder for the docs page, passed to
#                       server.py as its physical path (repeatable, #13102)
#   --dry-run          validate and print what would run; create nothing
#   install paths (#11821): [--projects-root PATH] [--config-dir PATH], inside --dir
#   SANDBOX_START_WAIT_SECS (default 30) bounds each start wait.
# Exit: 0 after a clean stop; 1 on a refusal or a failed start; 2 on a usage
#   error.
#
# Test: scripts/sandbox_assistants_chat_selftest.sh.
# Portability: bash 3.2 (macOS) and bash 5 (Linux).

# #7812: re-exec under bash when started from zsh (the harness shell).
if [ -z "${BASH_VERSION:-}" ]; then exec bash "$0" "$@"; fi
set -euo pipefail
# #11821 P6a: --projects-root / --config-dir, shared by every sandbox launcher.
case "${BASH_SOURCE[0]}" in */*) SIP_DIR="${BASH_SOURCE[0]%/*}" ;; *) SIP_DIR=. ;; esac
# shellcheck source=scripts/lib/sandbox_install_paths.sh
. "$SIP_DIR/lib/sandbox_install_paths.sh"
# shellcheck source=scripts/lib/mock_llm_modes.sh
. "$SIP_DIR/lib/mock_llm_modes.sh"

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
CONSOLE_LAUNCHER="$SCRIPT_DIR/sandbox_assistants_console.sh"
SERVER_PY="$(cd "$SCRIPT_DIR/../crates/trusty-assistants/prototype/chat" && pwd)/server.py"
SANDBOX_PATH="/usr/bin:/bin"
# #14121: the oldest Python server.py loads under (device_prompt.py imports
# tomllib, 3.11+). The one copy: check_python reads it, the selftest pins the
# header to it.
MIN_PYTHON="3.11"
# #14121: the bound on check_python's version probe, in seconds.
PROBE_SECS=5
START_WAIT_SECS="${SANDBOX_START_WAIT_SECS:-30}"
ME="sandbox_assistants_chat"

die() {
  echo "$ME: refused: $*" >&2
  exit 1
}

usage() {
  echo "usage: scripts/sandbox_assistants_chat.sh [--backend console|mock]" >&2
  echo "           [--console-bin PATH --ta-bin PATH] [--python PATH] [--dir DIR]" >&2
  echo "           [--port N] [--instance ID] [--mock-llm MODE] [--allow-stale] [--doc-root PATH]... [--dry-run]" >&2
  echo "  install paths (#11821): [--projects-root PATH] [--config-dir PATH], inside --dir" >&2
  exit 2
}

# check_python PATH: refuse (exit 1) unless PATH is an absolute executable
#   Python at MIN_PYTHON or later.
# Why: /usr/bin/python3 is 3.9 on macOS and server.py dies there on `import
#   tomllib` after the launcher has already reported a start (#14121).
# What: asks the interpreter itself, under `env -i ... -I`, for
#   `major.minor`, bounded by PROBE_SECS; a failed or timed-out probe,
#   output that is not two digit groups, or a
#   version below MIN_PYTHON is a refusal naming MIN_PYTHON. It never tries
#   another interpreter.
# Test: scripts/sandbox_assistants_chat_selftest.sh, the `python ...` refusal
#   cases.
check_python() {
  local py="$1" need ver major minor want_major want_minor
  need="the chat server needs Python $MIN_PYTHON or later; pass --python PATH"
  case "$py" in /*) ;; *) die "--python is not an absolute path: $py; $need" ;; esac
  [ -f "$py" ] && [ -x "$py" ] || die "--python is not an executable file: $py; $need"
  # #14121: perl bounds the probe (stock macOS has no `timeout`); it reads the
  # child's output on its own pipe, so a grandchild holding stdout cannot stall
  # this substitution, and on the alarm it KILLs the child and exits 124.
  # shellcheck disable=SC2016  # $secs, $pid, $fh are perl variables
  ver="$(env -i PATH="$SANDBOX_PATH" perl -e '
    my $secs = shift;
    my $pid = open(my $fh, "-|", @ARGV) or exit 127;
    local $SIG{ALRM} = sub { kill "KILL", $pid; exit 124 };
    alarm $secs;
    my $out = join "", <$fh>;
    alarm 0;
    close $fh or exit 1;
    print $out;
  ' "$PROBE_SECS" "$py" -I -c 'import sys; print("%d.%d" % sys.version_info[:2])' 2>/dev/null)" \
    || die "--python did not report its version within ${PROBE_SECS} s: $py; $need"
  major="${ver%%.*}"
  minor="${ver#*.}"
  case "$major" in ''|*[!0-9]*) die "--python gave no parseable version: $py; $need" ;; esac
  case "$minor" in ''|*[!0-9]*) die "--python gave no parseable version: $py; $need" ;; esac
  [ "${#major}" -le 4 ] && [ "${#minor}" -le 4 ] || die "--python gave no parseable version: $py; $need"
  want_major="${MIN_PYTHON%%.*}"
  want_minor="${MIN_PYTHON#*.}"
  if [ $((10#$major)) -lt "$want_major" ] \
    || { [ $((10#$major)) -eq "$want_major" ] && [ $((10#$minor)) -lt "$want_minor" ]; }; then
    die "--python is Python $ver: $py; $need"
  fi
}

# real_home: the password-database home for this uid; empty when unknown.
real_home() {
  case "$(uname -s)" in
    Darwin) dscl . -read "/Users/$(id -un)" NFSHomeDirectory 2>/dev/null | sed -n 's/^NFSHomeDirectory: //p' ;;
    *) getent passwd "$(id -u)" 2>/dev/null | cut -d: -f6 ;;
  esac
}

# resolve DIR: sets $RESOLVED to the physical path of an existing directory.
RESOLVED=""
resolve() {
  local out
  RESOLVED=""
  out="$( (cd "$1" 2>/dev/null && pwd -P && printf x) || true)"
  [ -n "$out" ] || return 0
  out="${out%x}"
  RESOLVED="${out%$'\n'}"
}

# is_alive PID: a running process; a zombie awaiting its parent is dead.
is_alive() {
  local st
  case "$1" in ''|*[!0-9]*) return 1 ;; esac
  kill -0 "$1" 2>/dev/null || return 1
  st="$(ps -p "$1" -o stat= 2>/dev/null || true)"
  case "$st" in ''|Z*) return 1 ;; *) return 0 ;; esac
}

# stop_owned PID TOKEN: TERM, 10 s, KILL, 10 s, only while PID's argv ends in TOKEN.
# shellcheck disable=SC2329  # invoked from teardown, through the traps
stop_owned() {
  local pid="$1" token="$2" i args
  is_alive "$pid" || return 0
  [ "$pid" -gt 1 ] || return 1
  args="$(ps -ww -p "$pid" -o command= 2>/dev/null || true)"
  case "$args" in
    *" $token") ;;
    *) echo "$ME: refused: pid '$pid' does not end its argv in '$token'; nothing signalled" >&2; return 1 ;;
  esac
  for sig in TERM KILL; do
    kill "-$sig" "$pid" 2>/dev/null || true
    i=0
    while [ "$i" -lt 100 ] && is_alive "$pid"; do sleep 0.1; i=$((i + 1)); done
    is_alive "$pid" || return 0
  done
  echo "$ME: pid $pid is still alive after TERM and KILL" >&2
  return 1
}

read_word() {
  local v=""
  [ -f "$1" ] && read -r v < "$1"
  echo "$v"
}

BACKEND="console"
CONSOLE_BIN=""
TA_BIN=""
PYTHON="/usr/bin/python3"
DIR=""
PORT="0"
INSTANCE="uat"
MOCK_LLM="echo"
MOCK_LLM_SET=0
ALLOW_STALE=0
DRY_RUN=0
DOC_ROOTS=()
while [ "$#" -gt 0 ]; do
  case "$1" in
    --backend) [ "$#" -ge 2 ] || usage; BACKEND="$2"; shift 2 ;;
    --console-bin) [ "$#" -ge 2 ] || usage; CONSOLE_BIN="$2"; shift 2 ;;
    --ta-bin) [ "$#" -ge 2 ] || usage; TA_BIN="$2"; shift 2 ;;
    --python) [ "$#" -ge 2 ] || usage; PYTHON="$2"; shift 2 ;;
    --dir) [ "$#" -ge 2 ] || usage; DIR="$2"; shift 2 ;;
    --port) [ "$#" -ge 2 ] || usage; PORT="$2"; shift 2 ;;
    --instance) [ "$#" -ge 2 ] || usage; INSTANCE="$2"; shift 2 ;;
    --mock-llm) [ "$#" -ge 2 ] || usage; MOCK_LLM="$2"; MOCK_LLM_SET=1; shift 2 ;;
    --allow-stale) ALLOW_STALE=1; shift ;;
    --projects-root) [ "$#" -ge 2 ] || usage; SIP_PROJECTS="$2"; shift 2 ;;
    --config-dir) [ "$#" -ge 2 ] || usage; SIP_CONFIG="$2"; shift 2 ;;
    --doc-root) [ "$#" -ge 2 ] || usage; DOC_ROOTS+=("$2"); shift 2 ;;
    --dry-run) DRY_RUN=1; shift ;;
    -h|--help) usage ;;
    *) echo "$ME: unknown argument: $1" >&2; usage ;;
  esac
done

case "$BACKEND" in console|mock) ;; *) echo "$ME: --backend must be console or mock" >&2; usage ;; esac
# #12453: the mock backend runs no daemon, so a --mock-llm there is a mistake.
if [ "$BACKEND" = mock ] && [ "$MOCK_LLM_SET" -eq 1 ]; then
  echo "$ME: --mock-llm applies to --backend console only" >&2
  usage
fi
mock_llm_known "$MOCK_LLM" || die "--mock-llm is not a known mock mode: $MOCK_LLM"
case "$PORT" in ''|*[!0-9]*) die "--port is not a number: $PORT" ;; esac
[ "$PORT" -le 65535 ] || die "--port out of range: $PORT"
# The `ta` instance-id rule: 1-64 of [a-z0-9._-], a letter or digit, not . or ..
case "$INSTANCE" in
  ''|.|..|*[!a-z0-9._-]*) die "--instance must be [a-z0-9._-] and not . or ..: $INSTANCE" ;;
esac
case "$INSTANCE" in *[a-z0-9]*) ;; *) die "--instance needs a letter or digit: $INSTANCE" ;; esac
[ "${#INSTANCE}" -le 64 ] || die "--instance is over 64 characters"

if [ "$BACKEND" = console ]; then
  [ -n "$CONSOLE_BIN" ] && [ -n "$TA_BIN" ] || { echo "$ME: --backend console needs --console-bin and --ta-bin" >&2; usage; }
fi
# #14121: the interpreter is checked for the version server.py needs, dry run too.
check_python "$PYTHON"
BINS=()
[ "$BACKEND" != console ] || BINS+=("$CONSOLE_BIN" "$TA_BIN")
for bin in ${BINS[@]+"${BINS[@]}"}; do
  case "$bin" in /*) ;; *) die "binary path is not absolute: $bin" ;; esac
  [ -f "$bin" ] && [ -x "$bin" ] || die "binary is not an executable file: $bin"
done

# #13102: each --doc-root reaches server.py as its physical absolute path.
DOC_ARGV=()
for root in ${DOC_ROOTS[@]+"${DOC_ROOTS[@]}"}; do
  [ -d "$root" ] || die "--doc-root is not an existing directory: $root"
  resolve "$root"
  case "$RESOLVED" in /*) ;; *) die "--doc-root does not resolve to an absolute path: $root" ;; esac
  DOC_ARGV+=(--doc-root "$RESOLVED")
done

REAL_HOME="$(real_home)"
[ -n "$REAL_HOME" ] || die "the password database names no home for this user"
resolve "$REAL_HOME"
REAL_HOME_RESOLVED="${RESOLVED:-$REAL_HOME}"

MADE_DIR=0
if [ -n "$DIR" ]; then
  resolve "$DIR"
  SANDBOX="$RESOLVED"
  [ -n "$SANDBOX" ] || die "--dir is not an existing directory: $DIR"
  [ "$SANDBOX" != "$REAL_HOME_RESOLVED" ] || die "--dir resolves to the real home"
  if [ -d "$SANDBOX/home" ]; then
    resolve "$SANDBOX/home"
    [ "$RESOLVED" != "$REAL_HOME_RESOLVED" ] || die "<dir>/home resolves to the real home"
  fi
elif [ "$DRY_RUN" -eq 1 ]; then
  SANDBOX="<new mktemp -d>"
else
  # /tmp, not $TMPDIR: the console launcher's socket path must fit sun_path.
  resolve "$(mktemp -d /tmp/ta-chat.XXXXXX)"
  SANDBOX="$RESOLVED"
  [ -n "$SANDBOX" ] || die "could not create a sandbox directory"
  MADE_DIR=1
  # A refusal before the children start still removes the new dir.
  trap 'rm -rf "$SANDBOX"' EXIT
fi

if [ "${SANDBOX#<}" = "$SANDBOX" ]; then
  case "$SANDBOX" in
    *'"'*|*\\*|*[[:cntrl:]]*) die "the sandbox path holds a quote, backslash or control character" ;;
  esac
  # #9161: the server runs with cwd <dir>/home; walk its physical path up to /.
  anc="$SANDBOX"
  if [ -e "$SANDBOX/home" ]; then resolve "$SANDBOX/home"; anc="$RESOLVED"; fi
  [ -n "$anc" ] || die "<dir>/home exists but cannot be resolved"
  envf=".env"
  while :; do
    [ ! -f "$anc/${envf}.local" ] || die "$anc/${envf}.local would be loaded from <dir>/home; pick a --dir outside it"
    [ "$anc" != "/" ] || break
    anc="${anc%/*}"
    [ -n "$anc" ] || anc=/
  done
fi

# The sandbox HOME is <dir>/home: the console launcher fixes that name.
SB_HOME="$SANDBOX/home"
AGENTS_DIR="$SB_HOME/trusty-agents"
TOKEN="--assistants-dir $AGENTS_DIR"
SERVER_ENV=("HOME=$SB_HOME" "PATH=$SANDBOX_PATH" "TRUSTY_SANDBOX=1")
SERVER_ARGV=("$PYTHON" -B -E -s "$SERVER_PY" --backend "$BACKEND" --port "$PORT" ${DOC_ARGV[@]+"${DOC_ARGV[@]}"})
echo "$ME: sandbox dir: $SANDBOX"
echo "$ME: backend: $BACKEND"
echo "$ME: server env -i (names): HOME PATH TRUSTY_SANDBOX"
if [ "$BACKEND" = console ]; then
  echo "$ME: console: $CONSOLE_LAUNCHER --dir $SANDBOX --instance $INSTANCE --bind 127.0.0.1:<free port> --mock-llm $MOCK_LLM"
  echo "$ME: mock llm: $MOCK_LLM"
  echo "$ME: server argv: ${SERVER_ARGV[*]} --assistants $INSTANCE --console-port <console port> $TOKEN"
else
  echo "$ME: server argv: ${SERVER_ARGV[*]} $TOKEN"
fi

# #11821 P6a: admit only install paths inside the sandbox dir.
sip_check "$ME" "$SANDBOX" || exit 1
if [ "$DRY_RUN" -eq 1 ]; then
  echo "$ME: dry run; nothing created or started"
  exit 0
fi

prev="$(read_word "$SANDBOX/chat.pid")"
! is_alive "$prev" || die "pid $prev (chat server) is recorded live for this dir"
mkdir -p "$AGENTS_DIR"
sip_write "$ME" "$SANDBOX" || exit 1

CHAT_PID=""
LAUNCHER_PID=""
# shellcheck disable=SC2329  # invoked through the traps below
teardown() {
  trap - EXIT INT TERM HUP
  local status=0
  stop_owned "$(read_word "$SANDBOX/chat.pid")" "$TOKEN" && rm -f "$SANDBOX/chat.pid" || status=1
  if [ "$BACKEND" = console ]; then
    stop_owned "$(read_word "$SANDBOX/console-launcher.pid")" "--dir $SANDBOX" \
      && rm -f "$SANDBOX/console-launcher.pid" || status=1
    bash "$CONSOLE_LAUNCHER" --stop "$SANDBOX" > /dev/null || status=1
  fi
  local pid
  for pid in $CHAT_PID $LAUNCHER_PID; do wait "$pid" 2>/dev/null || true; done
  if [ "$status" -ne 0 ]; then
    echo "$ME: teardown left a child running; kept $SANDBOX for its pidfiles" >&2
  elif [ "$MADE_DIR" -eq 1 ]; then
    rm -rf "$SANDBOX"
    echo "$ME: stopped; removed $SANDBOX"
  else
    echo "$ME: stopped; kept --dir $SANDBOX"
  fi
}
trap teardown EXIT
trap 'teardown; exit 130' INT
trap 'teardown; exit 143' TERM
trap 'teardown; exit 129' HUP

# wait_for SECS CMD...: poll CMD every 0.2 s for SECS seconds; 0 once it passes.
wait_for() {
  local n=0 max=$(($1 * 5))
  shift
  while [ "$n" -lt "$max" ]; do
    "$@" && return 0
    sleep 0.2
    n=$((n + 1))
  done
  return 1
}

if [ "$BACKEND" = console ]; then
  # A probe socket, closed at once: the console launcher needs a fixed port.
  CPORT="$(env -i "$PYTHON" -I -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1]); s.close()')"
  STALE=()
  [ "$ALLOW_STALE" -eq 0 ] || STALE=(--allow-stale)
  bash "$CONSOLE_LAUNCHER" --console-bin "$CONSOLE_BIN" --ta-bin "$TA_BIN" ${STALE[@]+"${STALE[@]}"} \
    --instance "$INSTANCE" --bind "127.0.0.1:$CPORT" --mock-llm "$MOCK_LLM" --dir "$SANDBOX" > "$SANDBOX/console-launcher.log" 2>&1 &
  LAUNCHER_PID=$!
  echo "$LAUNCHER_PID" > "$SANDBOX/console-launcher.pid"
  # shellcheck disable=SC2329  # invoked through wait_for
  console_up() {
    is_alive "$LAUNCHER_PID" || return 1
    [ "$(curl -s -o /dev/null -w '%{http_code}' --max-time 2 "http://127.0.0.1:$CPORT/api/console/assistants" || true)" = 200 ]
  }
  wait_for "$START_WAIT_SECS" console_up \
    || die "the console did not answer on 127.0.0.1:$CPORT; see $SANDBOX/console-launcher.log"
  echo "$ME: console launcher pid $LAUNCHER_PID; console on http://127.0.0.1:$CPORT/"
  SERVER_ARGV+=(--assistants "$INSTANCE" --console-port "$CPORT")
fi
SERVER_ARGV+=(--assistants-dir "$AGENTS_DIR")

cd "$SB_HOME"
env -i "${SERVER_ENV[@]}" "${SERVER_ARGV[@]}" > "$SANDBOX/chat.out" 2> "$SANDBOX/chat.log" &
CHAT_PID=$!
echo "$CHAT_PID" > "$SANDBOX/chat.pid"
# The server prints `... on http://127.0.0.1:<port>/ ...` once it is bound.
# shellcheck disable=SC2329  # invoked through wait_for
server_up() {
  is_alive "$CHAT_PID" || return 1
  grep -q 'on http://127\.0\.0\.1:[0-9]*/' "$SANDBOX/chat.out" 2>/dev/null
}
wait_for "$START_WAIT_SECS" server_up || die "the chat server did not start; see $SANDBOX/chat.log"
URL="$(sed -n 's|.* on \(http://127\.0\.0\.1:[0-9]*/\) .*|\1|p' "$SANDBOX/chat.out" | head -n 1)"
echo "$ME: chat server pid $CHAT_PID"
echo "$ME: url: $URL"
echo "$ME: stop: Ctrl-C here, or kill -TERM $$"

# bash 3.2 has no `wait -n`: poll until the server or the console launcher exits.
while is_alive "$CHAT_PID" && { [ -z "$LAUNCHER_PID" ] || is_alive "$LAUNCHER_PID"; }; do
  sleep 1
done
echo "$ME: a child exited; stopping the rest" >&2
exit 0
