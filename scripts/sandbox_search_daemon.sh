#!/usr/bin/env bash
#
# sandbox_search_daemon.sh — start an isolated `trusty-search` daemon for a live
# check or an RSS measurement (issues #8275, #9121).
#
# Why: a hand-built "sandbox" daemon with its own data dir and HOME still inherits
#   every exported credential, and the Keychain belongs to the OS user, not to
#   HOME (#9121). `scripts/sandbox_daemon.sh` solves this for `tm daemon`; this
#   script does the same for `trusty-search`, which has its own flags and data
#   directory variable. The #8275 RSS measurement and the live checks of #8176,
#   #8149, #8659, #8686, #8777 and #8958 need a daemon that cannot reach the
#   live one (`com.trusty.search`, its socket) or its data.
# What: validates, then runs in the foreground:
#     env -i HOME=<dir>/home PATH=/usr/bin:/bin:/usr/sbin:/sbin TRUSTY_SANDBOX=1 \
#            TRUSTY_DATA_DIR=<dir>/data TRUSTY_DATA_DIR_OVERRIDE=<dir>/data \
#            [FASTEMBED_CACHE_DIR=<model cache>] [<KNOBS the caller set>] \
#            [<the seam of a Second start mode>] \
#            <bin> start --foreground [--no-auto-discover] \
#                  --data-dir <dir>/data [--socket PATH]
#   No other variable reaches the daemon: no token, no API key, no OPENROUTER*,
#   ANTHROPIC*, GITHUB* or SLACK* name. KNOBS (pass through only when the
#   caller exported them): TRUSTY_WARMBOOT_MAX_INDEXES, TRUSTY_MAX_RESIDENT_INDEXES,
#   TRUSTY_REDB_CACHE_MB, TRUSTY_EMBEDDING_CACHE, TRUSTY_EMBED_INFLIGHT, RUST_LOG,
#   TRUSTY_EMBEDDERD_BIN, the residency knobs TRUSTY_RESIDENCY and
#   TRUSTY_RESIDENCY_{PULL,STALE,GRACE}_SECS (see #10533; unset stays unset;
#   TRUSTY_DATA_DIR_OVERRIDE=<dir>/data is pinned so the tm pull dials the
#   tm sandbox of the same <dir>), and the perf-probe knobs (#10192): idle evict
#   TRUSTY_CHUNKS_IDLE_EVICT_SECS, rehydrate TRUSTY_REHYDRATE_COST_SCALE_UNIT_MS
#   and TRUSTY_REHYDRATE_WAIT_MS, query TRUSTY_QUERY_TIMEOUT_SECS and
#   TRUSTY_QUERY_EMBED_DEADLINE_MS (#10194, read once that lands), sidecar
#   TRUSTY_EMBEDDERD_IDLE_SHUTDOWN_SECS and TRUSTY_EMBEDDERD_STARTUP_TIMEOUT_SECS,
#   and the #14094 eviction knobs TRUSTY_QUERY_IDLE_EVICT_SECS and
#   TRUSTY_RESIDENT_INDEX_BUDGET_MB (scripts/bench_idle_eviction_14094.py).
#   Embedder knobs (#9828; pass through only when exported with a non-empty
#   value): TRUSTY_EMBEDDER, TRUSTY_DEVICE, TRUSTY_UV_BIN, TRUSTY_UV_FETCH, and every
#   TRUSTY_EMBEDDERD_PY_* and TRUSTY_EMBEDDERD_RECYCLE_* name except one
#   holding TOKEN, KEY, SECRET, PASSWORD, CREDENTIAL or AUTH. With
#   TRUSTY_EMBEDDER=python the daemon finds `uv` through TRUSTY_UV_BIN, else
#   PATH, else /opt/homebrew/bin, /usr/local/bin and <dir>/home's .local/bin
#   and .cargo/bin; PATH stays the fixed system dirs. Its venv (~3 GB on first use)
#   and uv's cache land under <dir>/home, as HOME decides both.
#   Auto-discovery: `--no-auto-discover` is passed unless `--auto-discover` is
#   given, which omits it so a live check of #8176 can see the daemon's own
#   default on an explicit data dir. It does NOT pass the daemon's
#   `--auto-discover` opt-in. The scan roots come from `dirs::home_dir()` (HOME,
#   so <dir>/home: `Projects`, `code`, `src`, or `scan_paths` in a config.yaml
#   under <dir>/home), never the real home. A fresh <dir>/home holds none, so
#   the scan returns before it contacts any daemon. A root created under
#   <dir>/home is registered into this sandbox's own daemon, over its socket.
#   Working directory: the daemon runs with cwd <dir>/home. At startup it walks
#   up from its cwd for a `.env.local` and loads it (`load_env_local_once`,
#   crates/trusty-common/src/credentials/dotenv.rs). The script refuses a
#   sandbox dir with a `.env.local` in any ancestor, so a cwd inside a checkout
#   cannot reload the very keys `env -i` removed.
#   TRUSTY_SANDBOX=1 (#9178) also tells that loader to read no `.env.local`,
#   project or $HOME tier, as a second layer behind the refusal above.
#   Embedder sidecar: with the fixed system PATH the daemon finds `trusty-embedderd`
#   only as a sibling of the `--bin` executable or through TRUSTY_EMBEDDERD_BIN.
#   `--bin` therefore needs a sibling `trusty-embedderd`, or export
#   TRUSTY_EMBEDDERD_BIN before calling.
#   Socket (#9214): the daemon binds no TCP port; it serves the Unix socket
#   <dir>/data/trusty-search/trusty-search.sock only (#10989: the path tm
#   resolves under TRUSTY_DATA_DIR_OVERRIDE=<dir>/data, so a tm sandbox of the
#   same <dir> reaches it; the directory is a real 0700 dir, never a symlink),
#   so the script passes no `--port` and
#   takes none. It removes a stale socket file before the start, refusing
#   while sandbox.pid names a live daemon of this dir, while the socket accepts
#   a connection (a daemon sandbox.pid does not record), or when a python3
#   connect probe cannot tell either way. It waits up to 60 s
#   (SANDBOX_SOCKET_WAIT_SECS) for the socket to appear, and prints its path,
#   or says it timed out. Clients reach the sandbox with
#   `TRUSTY_DATA_DIR=<dir>/data/trusty-search` or `TRUSTY_SEARCH_SOCKET=<that path>`.
#   Model cache: a fresh HOME makes the embedder download its ONNX model into
#   <dir>/home/.cache/fastembed. `--model-cache PATH` (or an exported
#   FASTEMBED_CACHE_DIR) forwards that one directory as FASTEMBED_CACHE_DIR;
#   the resolver is `resolve_fastembed_cache_dir` in
#   crates/trusty-common/src/embedder/types.rs. The mount is not read-only: no
#   env var can make it so, and fastembed may write lock files there. The
#   directory must already exist. The script creates nothing in the real home,
#   with one exception: when `--model-cache` (or FASTEMBED_CACHE_DIR) names a
#   directory in the real home, such as ~/.cache/fastembed, fastembed may write
#   lock files and new model files there. The flag is not refused.
#   Teardown is kill-by-pid only. The child pid is written to <dir>/sandbox.pid.
#   On EXIT, INT or TERM, and under `--stop DIR`, the script signals that pid
#   after checking that the process's argv holds the token
#   `--data-dir <dir>/data` followed by a space or the end of argv. It sends
#   TERM, waits up to 10 s, sends KILL only if the argv check still holds, and
#   waits up to 5 s more. It reports success only when the process is dead; on
#   failure it keeps sandbox.pid and says why. It never uses pkill, killall, a
#   name match or launchctl.
#   Second start (#13505): two opt-in modes start a second daemon on a --dir
#   whose first daemon this script started. Each records its pid in
#   <dir>/sandbox.second.pid, takes the same --data-dir, leaves the first
#   daemon's socket alone and refuses while sandbox.second.pid names a live
#   daemon of the dir. A plain start on that dir is still refused.
#     --standby adds TRUSTY_SEARCH_TEST_ASSUME_LAUNCHD_SUPERVISED=1 and needs a
#       live daemon in sandbox.pid. The daemon then stands by behind it (#10358,
#       #13062: SIGTERM ends the standby with exit 0) instead of refusing.
#     --console-socket PATH adds
#       TRUSTY_SEARCH_TEST_PRODUCTION_DATA_DIR=<dir>/data/trusty-search and
#       passes `--socket PATH`. The daemon treats <dir>/data/trusty-search as the
#       production data dir, so a socket other than its own is refused before
#       the lock (#12840), naming the holder's pid and socket. No live first
#       daemon is needed; without one the refusal says no daemon holds the lock.
#   Both seams are named TEST in trusty-search and announce themselves on
#   stderr. Both modes need --dir. Production locations, for these modes: the
#   real home's `Library/Application Support/trusty-search`,
#   `.local/share/trusty-search` and `.trusty-search`, and
#   $XDG_DATA_HOME/trusty-search; they hold the production data dir and
#   socket. --dir must not be or lie inside one. PATH must be absolute, have no
#   `.` or `..` segment, not exist yet, lie under --dir (its nearest existing
#   ancestor resolved too) and not under a production location.
#   `--stop DIR` stops sandbox.second.pid first, then sandbox.pid;
#   `--stop DIR --standby` stops sandbox.second.pid only.
#   Limit: the launcher cannot isolate the OS Keychain or secure-store credential
#   tiers; it relies on trusty-search not reading them (see #9121).
#   Output names variables and the paths this script chose; it prints a value
#   only for the names this script pins or the knobs above.
#
# Usage: scripts/sandbox_search_daemon.sh [--bin PATH] [--dir DIR]
#                                         [--model-cache PATH] [--auto-discover]
#                                         [--standby | --console-socket PATH]
#                                         [--dry-run]
#        scripts/sandbox_search_daemon.sh --stop DIR [--standby]
#   --bin PATH          the trusty-search binary (default: on PATH)
#   --dir DIR           an existing sandbox directory (default: a new `mktemp -d`);
#                       must not be, or resolve to, the real home
#   --model-cache PATH  an existing fastembed cache directory to reuse
#   --auto-discover     omit --no-auto-discover (default: it is passed); the
#                       scan stays inside <dir>/home, see Auto-discovery above
#   --standby           a second daemon that stands by behind the live one of
#                       --dir; see Second start above
#   --console-socket PATH  a second daemon on PATH, refused as #12840; see
#                       Second start above
#   --dry-run           print the exact env and argv, then exit 0; creates and
#                       starts nothing
#   --stop DIR          stop the daemons recorded in DIR/sandbox.second.pid and
#                       DIR/sandbox.pid; with --standby, the first only
# Exit: the daemon's status; 1 on a refusal; 2 on a usage error.
#
# Test: scripts/sandbox_search_daemon_selftest.sh.
# Portability: bash 3.2 (macOS) and bash 5 (Linux).

# #7812: re-exec under bash when started from zsh (the harness shell).
if [ -z "${BASH_VERSION:-}" ]; then exec bash "$0" "$@"; fi
set -euo pipefail
# #11821 P6a: --projects-root / --config-dir, shared by every sandbox launcher.
# Builtins only: a selftest runs this launcher on a PATH with no dirname.
case "${BASH_SOURCE[0]}" in */*) SIP_DIR="${BASH_SOURCE[0]%/*}" ;; *) SIP_DIR=. ;; esac
# shellcheck source=scripts/lib/sandbox_install_paths.sh
. "$SIP_DIR/lib/sandbox_install_paths.sh"

# Passed through from the caller only when exported — tuning knobs, never a credential.
KNOBS="TRUSTY_WARMBOOT_MAX_INDEXES TRUSTY_MAX_RESIDENT_INDEXES TRUSTY_REDB_CACHE_MB \
TRUSTY_EMBEDDING_CACHE TRUSTY_EMBED_INFLIGHT RUST_LOG TRUSTY_EMBEDDERD_BIN \
TRUSTY_CHUNKS_IDLE_EVICT_SECS TRUSTY_REHYDRATE_COST_SCALE_UNIT_MS TRUSTY_REHYDRATE_WAIT_MS \
TRUSTY_QUERY_TIMEOUT_SECS TRUSTY_QUERY_EMBED_DEADLINE_MS TRUSTY_BM25_CORPUS_CAP \
TRUSTY_EMBEDDERD_IDLE_SHUTDOWN_SECS TRUSTY_EMBEDDERD_STARTUP_TIMEOUT_SECS \
TRUSTY_RESIDENCY TRUSTY_RESIDENCY_PULL_SECS TRUSTY_RESIDENCY_STALE_SECS TRUSTY_RESIDENCY_GRACE_SECS \
TRUSTY_QUERY_IDLE_EVICT_SECS TRUSTY_RESIDENT_INDEX_BUDGET_MB"
# #13570: /usr/sbin holds macOS `sysctl`, the daemon's RAM probe; without it the
# daemon falls back to the Degraded tier. System dirs only, never the caller's PATH.
SANDBOX_PATH="/usr/bin:/bin:/usr/sbin:/sbin"
# #9214: the daemon serves this socket under its data dir; it binds no port.
SOCKET_NAME="trusty-search.sock"
SOCKET_WAIT_SECS="${SANDBOX_SOCKET_WAIT_SECS:-60}"

die() {
  echo "sandbox_search_daemon: refused: $*" >&2
  exit 1
}

usage() {
  echo "  install paths (#11821): [--projects-root PATH] [--config-dir PATH], inside --dir" >&2
  echo "usage: scripts/sandbox_search_daemon.sh [--bin PATH] [--dir DIR]" >&2
  echo "                                        [--model-cache PATH] [--auto-discover] [--dry-run]" >&2
  echo "                                        [--standby | --console-socket PATH]" >&2
  echo "       scripts/sandbox_search_daemon.sh --stop DIR [--standby]" >&2
  exit 2
}

# Path audit (#9121): a `$(...)` strips trailing newlines, so a path feeding a
# security decision never goes through one. Paths are produced by `resolve`
# into $RESOLVED, and the ancestor walk uses parameter expansion. The pid file
# holds digits only; `ps` argv and the mktemp name (random suffix)
# cannot end in a newline that matters.
# CDPATH is deliberately not unset: `resolve` runs `cd` on caller-supplied
# values, and a CDPATH hit could only redirect a relative one (below the bar).

# real_home: the password-database home for this uid; empty when unknown. A
# home whose name holds a newline cannot be told apart in dscl/getent's
# line-oriented output; the real-home refusal is defence in depth only.
real_home() {
  local user
  user="$(id -un)"
  case "$(uname -s)" in
    Darwin) dscl . -read "/Users/$user" NFSHomeDirectory 2>/dev/null | sed -n 's/^NFSHomeDirectory: //p' ;;
    *) getent passwd "$(id -u)" 2>/dev/null | cut -d: -f6 ;;
  esac
}

# resolve DIR: sets $RESOLVED to the physical path of an existing directory,
# empty when absent. A sentinel keeps a trailing newline in the name; the
# result is never returned through `$(...)`.
RESOLVED=""
resolve() {
  local out
  RESOLVED=""
  out="$( (cd "$1" 2>/dev/null && pwd -P && printf x) || true)"
  [ -n "$out" ] || return 0
  out="${out%x}"
  RESOLVED="${out%$'\n'}"
}

# owned_pid PID DIR: succeeds only when PID is a plain pid above 1 and its argv
# holds the token `--data-dir DIR/data/trusty-search` followed by a space or the end of argv.
# A negative, zero, group-shaped or reused pid, and a sibling dir such as
# `DIR-other`, fail.
owned_pid() {
  local pid="$1" dir="$2" args
  case "$pid" in ''|*[!0-9]*) return 1 ;; esac
  [ "$pid" -gt 1 ] || return 1
  args="$(ps -p "$pid" -o command= 2>/dev/null || true)"
  [ -n "$args" ] || return 1
  case "$args " in *"--data-dir $dir/data/trusty-search "*) return 0 ;; *) return 1 ;; esac
}

# is_alive PID: a running process; a zombie awaiting its parent is dead.
is_alive() {
  local st
  kill -0 "$1" 2>/dev/null || return 1
  st="$(ps -p "$1" -o stat= 2>/dev/null || true)"
  case "$st" in ''|Z*) return 1 ;; *) return 0 ;; esac
}

# socket_accepts PATH (#9214): one python3 connect to the Unix socket PATH,
# 1 s timeout, nothing sent. Returns 0 when it is accepted (live), 3 when it is
# refused or PATH is not a socket (stale), anything else when it cannot tell:
# no python3, a timeout, or any other error. Stale is 3, not 1, so a python3
# that dies on its own reads as "cannot tell", never as stale.
socket_accepts() {
  local py
  py="$(command -v python3 || true)"
  [ -n "$py" ] || return 2
  "$py" -c 'import errno, socket, sys
s = socket.socket(socket.AF_UNIX)
s.settimeout(1)
try:
    s.connect(sys.argv[1])
except OSError as e:
    sys.exit(3 if e.errno in (errno.ECONNREFUSED, errno.ENOENT, errno.ENOTSOCK) else 2)
s.close()' "$1"
}

# wait_dead PID TENTHS: poll for up to TENTHS tenths of a second; succeeds when dead.
wait_dead() {
  local i=0
  while [ "$i" -lt "$2" ]; do
    is_alive "$1" || return 0
    sleep 0.1
    i=$((i + 1))
  done
  ! is_alive "$1"
}

# terminate_owned PID DIR: TERM, wait 10 s, KILL only while owned_pid still
# holds, wait 5 s. Returns 0 only when PID is dead. Returns 1 and prints why
# when PID is alive but not owned (nothing signalled) or survives KILL.
terminate_owned() {
  local pid="$1" dir="$2"
  is_alive "$pid" || return 0
  if ! owned_pid "$pid" "$dir"; then
    echo "sandbox_search_daemon: refused: pid '$pid' is not a process whose argv holds --data-dir $dir/data/trusty-search; nothing signalled" >&2
    return 1
  fi
  kill -TERM "$pid" 2>/dev/null || true
  wait_dead "$pid" 100 && return 0
  if owned_pid "$pid" "$dir"; then
    kill -KILL "$pid" 2>/dev/null || true
    wait_dead "$pid" 50 && return 0
  fi
  echo "sandbox_search_daemon: pid $pid is still alive after TERM and KILL; $dir/sandbox.pid kept" >&2
  return 1
}

# stop_recorded DIR [NAME]: terminate the pid in DIR/NAME (default sandbox.pid).
# The pidfile is removed, and 0 returned, only once that process is dead.
stop_recorded() {
  local dir="$1" pidfile pid
  pidfile="$dir/${2:-sandbox.pid}"
  [ -f "$pidfile" ] || { echo "sandbox_search_daemon: no $pidfile" >&2; return 1; }
  pid=""
  read -r pid < "$pidfile" || true
  case "$pid" in ''|*[!0-9]*) echo "sandbox_search_daemon: refused: pidfile holds '$pid', not a pid; nothing signalled" >&2; return 1 ;; esac
  [ "$pid" -gt 1 ] || { echo "sandbox_search_daemon: refused: pid '$pid'; nothing signalled" >&2; return 1; }
  if ! is_alive "$pid"; then
    rm -f "$pidfile"
    echo "sandbox_search_daemon: pid $pid already dead; removed ${2:-sandbox.pid}"
    return 0
  fi
  terminate_owned "$pid" "$dir" || return 1
  rm -f "$pidfile"
  echo "sandbox_search_daemon: stopped pid $pid"
}

BIN=""
DIR=""
MODEL_CACHE=""
STOP_DIR=""
AUTO_DISCOVER=0
DRY_RUN=0
STANDBY=0
CONSOLE_SOCKET=""
CONSOLE=0
while [ "$#" -gt 0 ]; do
  case "$1" in
    --bin) [ "$#" -ge 2 ] || usage; BIN="$2"; shift 2 ;;
    --dir) [ "$#" -ge 2 ] || usage; DIR="$2"; shift 2 ;;
    --model-cache) [ "$#" -ge 2 ] || usage; MODEL_CACHE="$2"; shift 2 ;;
    --stop) [ "$#" -ge 2 ] || usage; STOP_DIR="$2"; shift 2 ;;
    --auto-discover) AUTO_DISCOVER=1; shift ;;
    # #13505: the two Second start modes; see the header.
    --standby) STANDBY=1; shift ;;
    --console-socket) [ "$#" -ge 2 ] || usage; CONSOLE=1; CONSOLE_SOCKET="$2"; shift 2 ;;
    --projects-root) [ "$#" -ge 2 ] || usage; SIP_PROJECTS="$2"; shift 2 ;;
    --config-dir) [ "$#" -ge 2 ] || usage; SIP_CONFIG="$2"; shift 2 ;;
    --dry-run) DRY_RUN=1; shift ;;
    -h|--help) usage ;;
    *) echo "sandbox_search_daemon: unknown argument: $1" >&2; usage ;;
  esac
done

if [ -n "$STOP_DIR" ]; then
  resolve "$STOP_DIR"
  STOP_RESOLVED="$RESOLVED"
  [ -n "$STOP_RESOLVED" ] || die "--stop is not an existing directory: $STOP_DIR"
  # #13505: the second daemon goes first; --standby stops it alone.
  if [ -f "$STOP_RESOLVED/sandbox.second.pid" ] || [ "$STANDBY" -eq 1 ]; then
    stop_recorded "$STOP_RESOLVED" sandbox.second.pid || exit 1
  fi
  [ "$STANDBY" -eq 1 ] || stop_recorded "$STOP_RESOLVED" || exit 1
  exit 0
fi
[ "$STANDBY" -eq 0 ] || [ "$CONSOLE" -eq 0 ] || { echo "sandbox_search_daemon: --standby and --console-socket are exclusive" >&2; usage; }
SECOND=$((STANDBY + CONSOLE))
if [ "$SECOND" -eq 1 ] && [ -z "$DIR" ]; then
  echo "sandbox_search_daemon: --standby and --console-socket need --dir" >&2
  usage
fi

if [ -z "$BIN" ]; then
  BIN="$(command -v trusty-search || true)"
  [ -n "$BIN" ] || die "no trusty-search binary on PATH; pass --bin"
fi
[ -x "$BIN" ] && [ -f "$BIN" ] || die "--bin is not an executable file: $BIN"
# Absolute, so the launch works from the sandbox cwd and a sibling
# trusty-embedderd is found next to it.
case "$BIN" in
  */*) BIN_DIR="${BIN%/*}"; [ -n "$BIN_DIR" ] || BIN_DIR=/ ;;
  *) BIN_DIR=. ;;
esac
resolve "$BIN_DIR"
BIN_DIR="$RESOLVED"
[ -n "$BIN_DIR" ] || die "cannot resolve the directory of --bin: $BIN"
BIN="$BIN_DIR/${BIN##*/}"

REAL_HOME="$(real_home)"
[ -n "$REAL_HOME" ] || die "the password database names no home for this user"
resolve "$REAL_HOME"
REAL_HOME_RESOLVED="$RESOLVED"
[ -n "$REAL_HOME_RESOLVED" ] || REAL_HOME_RESOLVED="$REAL_HOME"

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
  # #10989: under /tmp, not $TMPDIR; macOS $TMPDIR is long and the socket path
  # <dir>/data/trusty-search/trusty-search.sock must fit sun_path (104 bytes).
  MADE="$(mktemp -d /tmp/ts-sandbox.XXXXXX)"
  resolve "$MADE"
  SANDBOX="$RESOLVED"
  [ -n "$SANDBOX" ] || die "could not create a sandbox directory"
fi

# #9121: the daemon loads the first `.env.local` found walking up from its cwd.
# Its cwd is <dir>/home, and `current_dir()` is the physical path, so the walk
# starts at the physical <dir>/home (a symlinked home must not escape it) and
# covers <dir>/home/.env.local itself.
if [ "${SANDBOX#<}" = "$SANDBOX" ]; then
  if [ -e "$SANDBOX/home" ] || [ -L "$SANDBOX/home" ]; then
    resolve "$SANDBOX/home"
    anc="$RESOLVED"
    [ -n "$anc" ] || die "<dir>/home exists but cannot be resolved to a directory: $SANDBOX/home"
  else
    anc="$SANDBOX"
  fi
  while :; do
    [ ! -f "$anc/.env.local" ] || die "$anc/.env.local would be loaded by the daemon from <dir>/home; pick a --dir outside it"
    [ "$anc" != "/" ] || break
    anc="${anc%/*}"
    [ -n "$anc" ] || anc=/
  done
fi

# #13505: a Second start mode reaches no production location; see the header.
if [ "$SECOND" -eq 1 ]; then
  PROD_DIRS=()
  for h in "$REAL_HOME" "$REAL_HOME_RESOLVED"; do
    PROD_DIRS+=("$h/Library/Application Support/trusty-search" "$h/.local/share/trusty-search" "$h/.trusty-search")
  done
  case "${XDG_DATA_HOME:-}" in /*) PROD_DIRS+=("$XDG_DATA_HOME/trusty-search") ;; esac
  for p in "${PROD_DIRS[@]}"; do
    resolve "$p"
    [ -z "$RESOLVED" ] || PROD_DIRS+=("$RESOLVED")
  done
  for p in "${PROD_DIRS[@]}"; do
    case "$SANDBOX/" in "$p"/*) die "--dir is, or lies inside, the production location $p" ;; esac
  done
fi
if [ "$CONSOLE" -eq 1 ]; then
  sock="$CONSOLE_SOCKET"
  case "$sock" in /*) ;; *) die "--console-socket must be an absolute path: $sock" ;; esac
  case "/$sock/" in */./*|*/../*) die "--console-socket has a . or .. segment: $sock" ;; esac
  [ ! -e "$sock" ] && [ ! -L "$sock" ] || die "--console-socket already exists: $sock"
  # The --dir spelling the caller gave becomes the resolved one (/tmp is /private/tmp on macOS).
  case "$sock" in "${DIR%/}"/*) sock="$SANDBOX/${sock#"${DIR%/}"/}" ;; esac
  case "$sock" in "$SANDBOX"/*) ;; *) die "--console-socket is not under --dir $SANDBOX: $sock" ;; esac
  anc="${sock%/*}"
  while [ ! -e "$anc" ] && [ ! -L "$anc" ]; do anc="${anc%/*}"; done
  resolve "$anc"
  case "$RESOLVED/" in "$SANDBOX"/*) ;; *) die "--console-socket resolves outside --dir: $anc is $RESOLVED" ;; esac
  for p in "${PROD_DIRS[@]}"; do
    case "$sock/" in "$p"/*) die "--console-socket lies inside the production location $p" ;; esac
    case "$RESOLVED/" in "$p"/*) die "--console-socket resolves inside the production location $p" ;; esac
  done
  [ "${#sock}" -le 103 ] || die "--console-socket is ${#sock} bytes, over the 103-byte unix-socket limit: $sock"
  CONSOLE_SOCKET="$sock"
fi

# The model cache: --model-cache wins, then an exported FASTEMBED_CACHE_DIR.
[ -n "$MODEL_CACHE" ] || MODEL_CACHE="${FASTEMBED_CACHE_DIR:-}"
if [ -n "$MODEL_CACHE" ]; then
  resolve "$MODEL_CACHE"
  MODEL_CACHE_RESOLVED="$RESOLVED"
  [ -n "$MODEL_CACHE_RESOLVED" ] || die "model cache is not an existing directory: $MODEL_CACHE"
  MODEL_CACHE="$MODEL_CACHE_RESOLVED"
fi

# The KNOBS the caller exported, as NAME=value words for env -i. `compgen -e`
# lists exported names only. Values are read by indirect expansion.
EXPORTED=" $(compgen -e | tr '\n' ' ') "
ENV_WORDS=("HOME=$SANDBOX/home" "PATH=$SANDBOX_PATH" "TRUSTY_DATA_DIR=$SANDBOX/data/trusty-search" "TRUSTY_SANDBOX=1"
  # See #10533: the same override sandbox_daemon.sh pins, so mpm_socket() resolves
  # <dir>/data/trusty-mpm/trusty-mpm.sock, the socket of a tm sandbox of this <dir>.
  "TRUSTY_DATA_DIR_OVERRIDE=$SANDBOX/data")
if [ -n "$MODEL_CACHE" ]; then
  ENV_WORDS+=("FASTEMBED_CACHE_DIR=$MODEL_CACHE")
fi
for name in $KNOBS; do
  if [ "${EXPORTED#* "$name" }" != "$EXPORTED" ]; then
    ENV_WORDS+=("$name=${!name}")
  fi
done
# #9828: the embedder knobs, so a soak can run the Python sidecar. Non-empty
# values only; a credential-shaped name under the two prefixes is skipped.
# #9966: TRUSTY_UV_FETCH, so a live check can run with the uv fetch off (=0).
for name in $EXPORTED; do
  case "$name" in
    TRUSTY_EMBEDDER|TRUSTY_DEVICE|TRUSTY_UV_BIN|TRUSTY_UV_FETCH|TRUSTY_EMBEDDERD_PY_*|TRUSTY_EMBEDDERD_RECYCLE_*) ;;
    *) continue ;;
  esac
  case "$name" in *TOKEN*|*KEY*|*SECRET*|*PASSWORD*|*CREDENTIAL*|*AUTH*) continue ;; esac
  [ -z "${!name}" ] || ENV_WORDS+=("$name=${!name}")
done
# #8176: --auto-discover leaves the flag off; the daemon's own default decides.
if [ "$AUTO_DISCOVER" -eq 1 ]; then
  ARGV=("$BIN" start --foreground --data-dir "$SANDBOX/data/trusty-search")
else
  ARGV=("$BIN" start --foreground --no-auto-discover --data-dir "$SANDBOX/data/trusty-search")
fi
# #13505: each Second start mode adds one trusty-search test seam, no credential.
PIDFILE="$SANDBOX/sandbox.pid"
if [ "$STANDBY" -eq 1 ]; then
  ENV_WORDS+=("TRUSTY_SEARCH_TEST_ASSUME_LAUNCHD_SUPERVISED=1")
elif [ "$CONSOLE" -eq 1 ]; then
  ENV_WORDS+=("TRUSTY_SEARCH_TEST_PRODUCTION_DATA_DIR=$SANDBOX/data/trusty-search")
  ARGV+=(--socket "$CONSOLE_SOCKET")
fi
[ "$SECOND" -eq 0 ] || PIDFILE="$SANDBOX/sandbox.second.pid"
SOCKET="$SANDBOX/data/trusty-search/$SOCKET_NAME"
# #10989: sun_path holds 104 bytes on macOS (108 on Linux) with the NUL; the
# daemon refuses a longer path (SocketPathTooLong). 103 usable bytes, both OSes.
if [ "${SANDBOX#<}" = "$SANDBOX" ] && [ "${#SOCKET}" -gt 103 ]; then
  die "socket path is ${#SOCKET} bytes, over the 103-byte unix-socket limit: $SOCKET; pass a shorter --dir (for example /tmp/ts-sbx)"
fi

echo "sandbox_search_daemon: sandbox dir: $SANDBOX"
echo "sandbox_search_daemon: socket: $SOCKET"
if [ -z "$MODEL_CACHE" ]; then
  echo "sandbox_search_daemon: no model cache given; the embedder downloads into $SANDBOX/home/.cache/fastembed" \
    "(pass --model-cache PATH to reuse one)"
fi
echo "sandbox_search_daemon: env -i:"
for w in "${ENV_WORDS[@]}"; do echo "  $w"; done
echo "sandbox_search_daemon: argv: ${ARGV[*]}"

# #11821 P6a: admit only install paths inside the sandbox dir.
sip_check sandbox_search_daemon "$SANDBOX" || exit 1
if [ "$DRY_RUN" -eq 1 ]; then
  echo "sandbox_search_daemon: dry run; nothing started"
  exit 0
fi
sip_write sandbox_search_daemon "$SANDBOX" || exit 1

mkdir -p "$SANDBOX/home" "$SANDBOX/data"
# #10989: tm resolves this socket at <dir>/data/trusty-search/trusty-search.sock
# (daemon_socket_path under TRUSTY_DATA_DIR_OVERRIDE=<dir>/data): a real 0700 dir.
[ ! -L "$SANDBOX/data/trusty-search" ] || die "$SANDBOX/data/trusty-search is a symlink; remove it"
{ mkdir -p "$SANDBOX/data/trusty-search" && chmod 700 "$SANDBOX/data/trusty-search"; } \
  || die "cannot create $SANDBOX/data/trusty-search (mode 0700)"

# #9214: a socket file left by an earlier run must not pass for ours, but a
# live sandbox daemon of this dir owns its socket; refuse rather than unlink it.
# recorded_live NAME: succeeds when <dir>/NAME names a live daemon of this dir; sets $prev.
recorded_live() {
  prev=""
  [ -f "$SANDBOX/$1" ] || return 1
  read -r prev < "$SANDBOX/$1" || true
  is_alive "$prev" && owned_pid "$prev" "$SANDBOX"
}
if [ "$SECOND" -eq 0 ]; then
  if recorded_live sandbox.pid; then
    die "pid $prev is a running sandbox daemon of this dir; stop it with --stop $SANDBOX first"
  fi
else
  # #13505: one second daemon at a time; the first daemon's socket stays its own.
  if recorded_live sandbox.second.pid; then
    die "pid $prev is a running second daemon of this dir; stop it with --stop $SANDBOX --standby first"
  fi
  if [ "$STANDBY" -eq 1 ] && ! recorded_live sandbox.pid; then
    die "--standby needs a running sandbox daemon of this dir in $SANDBOX/sandbox.pid; start one without --standby first"
  fi
fi
# #9214: a daemon of <dir>/data that sandbox.pid does not record still owns
# its socket; unlink only a file nothing accepts on.
if [ "$SECOND" -eq 0 ] && { [ -e "$SOCKET" ] || [ -L "$SOCKET" ]; }; then
  accepts=0
  socket_accepts "$SOCKET" || accepts=$?
  case "$accepts" in
    0) die "$SOCKET accepts connections: a daemon sandbox.pid does not record serves it; stop that daemon first" ;;
    3) rm -f "$SOCKET" ;;
    *) die "cannot tell whether $SOCKET is live (no python3, or the connect was neither accepted nor refused); remove it by hand once no daemon serves it" ;;
  esac
fi

CHILD=""
# teardown: end only the pid this script spawned, and only while its argv still
# holds the sandbox's --data-dir. The pidfile goes only once the child is dead.
# shellcheck disable=SC2329  # invoked through the traps below
teardown() {
  local dead=1
  trap - EXIT INT TERM
  if [ -n "$CHILD" ] && terminate_owned "$CHILD" "$SANDBOX"; then
    dead=0
    wait "$CHILD" 2>/dev/null || true
  fi
  if [ "$dead" -eq 0 ]; then rm -f "$PIDFILE"; fi
}
trap teardown EXIT
trap 'teardown; exit 130' INT
trap 'teardown; exit 143' TERM

# cwd <dir>/home: see the Working directory note in the header.
cd "$SANDBOX/home"
env -i "${ENV_WORDS[@]}" "${ARGV[@]}" &
CHILD=$!
echo "$CHILD" > "$PIDFILE"
if [ "$SECOND" -eq 1 ]; then
  # #13505: the first daemon serves $SOCKET; this one's outcome is its exit status.
  echo "sandbox_search_daemon: started second pid $CHILD, recorded in $PIDFILE (stop with: scripts/sandbox_search_daemon.sh --stop $SANDBOX --standby)"
  STATUS=0
  wait "$CHILD" || STATUS=$?
  echo "sandbox_search_daemon: second pid $CHILD exited $STATUS"
  exit "$STATUS"
fi
echo "sandbox_search_daemon: started pid $CHILD (stop with: scripts/sandbox_search_daemon.sh --stop $SANDBOX)"

# #9214: the socket is the daemon's only listener; its appearance is readiness.
waited=0
while [ "$waited" -lt $((SOCKET_WAIT_SECS * 5)) ] && [ ! -S "$SOCKET" ] && is_alive "$CHILD"; do
  sleep 0.2
  waited=$((waited + 1))
done
if [ -S "$SOCKET" ]; then
  echo "sandbox_search_daemon: serving socket: $SOCKET"
elif is_alive "$CHILD"; then
  echo "sandbox_search_daemon: no socket at $SOCKET after ${SOCKET_WAIT_SECS}s; the daemon is not serving yet" >&2
else
  echo "sandbox_search_daemon: the daemon exited before binding $SOCKET" >&2
fi
STATUS=0
wait "$CHILD" || STATUS=$?
exit "$STATUS"
