#!/usr/bin/env bash
#
# sandbox_secrets_console.sh — start an isolated trusty-secrets server and
# trusty-console for a live check of the Secrets page (issue #9793).
#
# Why: the live checks of #9067, #9712 and #9066 need a secrets server that
#   writes `file` values into a throwaway HOME and never touches the login
#   Keychain, plus a console that bridges to it. A hand-built pair inherits
#   every exported credential (#9121), may load a `.env.local` (#9161), and,
#   before #9793, sent every `set` to the Keychain or refused it. This script
#   is the one sanctioned way to start that pair; `scripts/sandbox_daemon.sh`
#   is the `tm daemon` equivalent and is unchanged.
# What: validates, prepares <dir>, then starts two children in the background
#   and stays in the foreground:
#     env -i HOME=<dir>/home PATH=/usr/bin:/bin TRUSTY_SANDBOX=1 \
#            TRUSTY_DATA_DIR_OVERRIDE=<dir>/data \
#            <secrets-bin> serve --idle-timeout-secs <N> --socket <socket>
#     env -i HOME=<dir>/home PATH=/usr/bin:/bin TRUSTY_SANDBOX=1 \
#            TRUSTY_DATA_DIR_OVERRIDE=<dir>/data TRUSTY_MPM_ROOT=<dir>/mpm \
#            TRUSTY_SECRETS_EXTERNAL=1 [ARCHITECT_PROJECT_DIR=<caller's>] \
#            <console-bin> serve --http <bind>
#   ARCHITECT_PROJECT_DIR (#12717) reaches the console only when the caller
#   set it non-empty; it names the Architect directory the console's
#   `architect-dashboard` mount serves. The secrets server never gets it.
#   <socket> is <dir>/home/.trusty-tools/trusty-secrets/secrets.sock, where
#   the console dials. No other variable reaches either child. Under these
#   variables trusty-secrets reads `file` consent from
#   <dir>/home/.trusty-tools/trusty-common/config.yaml, which this script
#   writes as `secrets: default_backend: file`, and opens no Keychain or CLI
#   backend (DOC-74 §6.1, #9793). TRUSTY_SECRETS_EXTERNAL=1 stops the console
#   spawning a second server through its own binary lookup.
#   Projects: <dir>/projects/sandbox-<i> (i = 1..N), each `git init` with
#   origin git@github.com:trusty-sandbox/sandbox-<i>.git so the server derives
#   a project and an owner scope. <dir>/mpm/project-paths.json lists the ones
#   that are existing directories, as tm's registry does; the console reads it
#   through TRUSTY_MPM_ROOT. No tm daemon runs.
#   Refusals: a relative or non-executable binary; a bind that is not
#   127.0.0.1:<port> or [::1]:<port>; a --dir that is, or resolves to, the
#   real home (password database, never $HOME); a `.env.local` in <dir>/home
#   or any physical ancestor (#9161); a <dir> path holding a quote, a
#   backslash or a control character (it is written into JSON); a live child
#   already recorded for <dir>.
#   Event bus dir (#11159): <dir>/data/trusty-events is made, or narrowed, to
#   0700 before any child starts. The console resolves it with the caller's
#   umask (0775 under 002) and refuses to dial a socket in a directory that
#   is not 0700. A symlinked <dir>/data or <dir>/data/trusty-events refuses.
#   Event bus (#11159): with --events-bin a third child serves the bus:
#     env -i HOME=<dir>/home PATH=/usr/bin:/bin TRUSTY_SANDBOX=1 \
#            TRUSTY_DATA_DIR_OVERRIDE=<dir>/data \
#            <events-bin> serve --socket <dir>/data/trusty-events/trusty-events.sock
#   It starts after the dir above is 0700 and before the console, so the
#   console's subscription connects. A stale socket from an earlier run is
#   removed first, so the wait sees only a socket the new child bound; no
#   socket within the wait refuses and tears down. Without --events-bin no
#   bus runs, and the console reports it not running.
#   Teardown is kill-by-pid only: <dir>/secrets.pid, <dir>/console.pid and
#   <dir>/events.pid.
#   A pid is signalled only while its argv still ends in the token this
#   script gave it (`--socket <socket>` or `--http <bind>`): TERM, 10 s, KILL,
#   5 s. On EXIT, INT, TERM, when any child exits, and under `--stop DIR`.
#   Helpers (#12423): the children spawn helpers no pidfile records (search,
#   memory, analyze, the embedder). Before signalling, the script takes the
#   recorded children's process tree; after, it stops that tree and every
#   orphan (ppid 1) holding a cwd, file or socket under <dir>/home or
#   <dir>/data, naming each pid first (scripts/lib/sandbox_sweep.sh). Any
#   other holder of <dir> is named, never signalled, and the exit is 1. The
#   script itself leaves <dir>/home once the children start.
#   Guard (#12423): the script writes <dir>/.trusty-sandbox at start. `--stop`
#   refuses (exit 1, nothing signalled) a <dir> without it, and a <dir> that
#   is /, the real home or an ancestor of it, $TMPDIR or a system root; --dir
#   refuses the same broad dirs. A marked <dir> with no pidfile is not swept.
#   A survivor probe that cannot run refuses before any signal.
#   Output names variables and paths this script chose; it never prints a
#   value it inherited.
#
# Usage: scripts/sandbox_secrets_console.sh --secrets-bin PATH --console-bin PATH
#            [--dir DIR] [--tm-bin PATH] [--events-bin PATH] [--bind HOST:PORT]
#            [--projects N] [--idle-secs N] [--dry-run]
#        scripts/sandbox_secrets_console.sh --stop DIR
#   --secrets-bin PATH  absolute path of the trusty-secrets binary
#   --console-bin PATH  absolute path of the trusty-console binary
#   --events-bin PATH   absolute path of a trusty-events binary to serve the
#                       sandbox's event bus (#11159); default: no bus
#   --tm-bin PATH       absolute path of a directory holding an executable `tm`
#                       (and `trusty-mpm`), or of the `tm` file in it. The
#                       console's PATH becomes <that dir>:/usr/bin:/bin so its
#                       children find `tm` (chat) and `trusty-mpm` (shared
#                       handle); nothing else from your PATH is added, and the
#                       secrets server's PATH is unchanged. Without it the
#                       console finds neither and every chat turn is a 503.
#   --dir DIR           an existing sandbox directory (default: a new mktemp -d)
#   --bind HOST:PORT    console listener, loopback only (default 127.0.0.1:17890)
#   --projects N        sandbox projects to seed, 1-9 (default 2)
#   --idle-secs N       the server's idle exit, in seconds (default 14400)
#   --dry-run           validate and print what would run; create nothing
#   --stop DIR          stop the children recorded in DIR
#   SANDBOX_SOCKET_WAIT_SECS (default 10) bounds the wait for the socket.
# Exit: 0 after a clean stop; 1 on a refusal; 2 on a usage error.
#
# Test: scripts/sandbox_secrets_console_selftest.sh.
# Portability: bash 3.2 (macOS) and bash 5 (Linux).

# #7812: re-exec under bash when started from zsh (the harness shell).
if [ -z "${BASH_VERSION:-}" ]; then exec bash "$0" "$@"; fi
set -euo pipefail
# #11821 P6a: --projects-root / --config-dir, shared by every sandbox launcher.
# Builtins only: a selftest runs this launcher on a PATH with no dirname.
case "${BASH_SOURCE[0]}" in */*) SIP_DIR="${BASH_SOURCE[0]%/*}" ;; *) SIP_DIR=. ;; esac
# shellcheck source=scripts/lib/sandbox_install_paths.sh
. "$SIP_DIR/lib/sandbox_install_paths.sh"
# #12423: --stop and teardown also stop the helpers the children spawned.
# shellcheck source=scripts/lib/sandbox_sweep.sh
. "$SIP_DIR/lib/sandbox_sweep.sh"
# shellcheck disable=SC2034  # read by scripts/lib/sandbox_sweep.sh
SBX_ME="sandbox_secrets_console"

SANDBOX_PATH="/usr/bin:/bin"
SOCKET_SUBPATH=".trusty-tools/trusty-secrets/secrets.sock"
CONSENT_SUBPATH=".trusty-tools/trusty-common/config.yaml"
# #11159: trusty_common::control_bus::events_socket_path() under the data dir.
EVENTS_SUBPATH="trusty-events/trusty-events.sock"
EVENTS_DIR=""
SOCKET_WAIT_SECS="${SANDBOX_SOCKET_WAIT_SECS:-10}"
ME="sandbox_secrets_console"

die() {
  echo "$ME: refused: $*" >&2
  exit 1
}

usage() {
  echo "  install paths (#11821): [--projects-root PATH] [--config-dir PATH], inside --dir" >&2
  echo "usage: scripts/sandbox_secrets_console.sh --secrets-bin PATH --console-bin PATH" >&2
  echo "           [--dir DIR] [--tm-bin PATH] [--events-bin PATH] [--bind HOST:PORT] [--projects N] [--idle-secs N] [--dry-run]" >&2
  echo "  --tm-bin PATH  directory holding an executable tm (and trusty-mpm), or the tm file;" >&2
  echo "                 prepended to the console's PATH only (default PATH: /usr/bin:/bin)" >&2
  echo "       scripts/sandbox_secrets_console.sh --stop DIR" >&2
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
# empty when absent. A sentinel keeps a trailing newline in the name.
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

# owned PID TOKEN: PID is a plain pid above 1 whose argv ends in TOKEN.
owned() {
  local pid="$1" token="$2" args
  case "$pid" in ''|*[!0-9]*) return 1 ;; esac
  [ "$pid" -gt 1 ] || return 1
  args="$(ps -ww -p "$pid" -o command= 2>/dev/null || true)"
  case "$args" in *" $token") return 0 ;; *) return 1 ;; esac
}

# wait_dead PID TENTHS: poll up to TENTHS tenths of a second; 0 when dead.
wait_dead() {
  local i=0
  while [ "$i" -lt "$2" ]; do
    is_alive "$1" || return 0
    sleep 0.1
    i=$((i + 1))
  done
  ! is_alive "$1"
}

# stop_owned PID TOKEN: TERM, 10 s, KILL while still owned, 5 s. 0 when dead.
stop_owned() {
  local pid="$1" token="$2"
  is_alive "$pid" || return 0
  if ! owned "$pid" "$token"; then
    echo "$ME: refused: pid '$pid' does not end its argv in '$token'; nothing signalled" >&2
    return 1
  fi
  kill -TERM "$pid" 2>/dev/null || true
  wait_dead "$pid" 100 && return 0
  if owned "$pid" "$token"; then
    kill -KILL "$pid" 2>/dev/null || true
    wait_dead "$pid" 50 && return 0
  fi
  echo "$ME: pid $pid is still alive after TERM and KILL" >&2
  return 1
}

# The token each child's argv ends in, for DIR.
secrets_token() { echo "--socket $1/home/$SOCKET_SUBPATH"; }
events_token() { echo "--socket $1/data/$EVENTS_SUBPATH"; }
console_token() {
  local addr=""
  [ -f "$1/console.addr" ] && read -r addr < "$1/console.addr"
  echo "--http $addr"
}

# token_for ROLE DIR: the argv token of the recorded child ROLE.
token_for() {
  case "$1" in
    console) console_token "$2" ;;
    events) events_token "$2" ;;
    *) secrets_token "$2" ;;
  esac
}

# stop_recorded DIR: stop every recorded child; a pidfile goes only once
# its process is dead. Then stop the helpers they spawned. 0 when all are dead.
stop_recorded() {
  local dir="$1" status=0 role pid token roots="" recorded=0
  for role in console events secrets; do [ ! -f "$dir/$role.pid" ] || recorded=1; done
  # #12423: no pidfile, nothing recorded: no signal and no sweep.
  [ "$recorded" -eq 1 ] || return 0
  # #12423: a probe that cannot run refuses before any signal.
  sbx_held_pairs "$dir" > /dev/null || return 1
  # #12423: the children spawn helpers no pidfile records; take their tree,
  # stamped with start times, while the children still own it, then sweep
  # it and <dir>'s orphans.
  for role in console events secrets; do
    [ -f "$dir/$role.pid" ] || continue
    pid=""
    read -r pid < "$dir/$role.pid" || true
    is_alive "$pid" && owned "$pid" "$(token_for "$role" "$dir")" && roots="$roots $pid"
  done
  local tracked=""
  # shellcheck disable=SC2046,SC2086  # word lists of pids
  [ -z "${roots// /}" ] || tracked="$(sbx_stamped $(sbx_descendants $roots))"
  for role in console events secrets; do
    [ -f "$dir/$role.pid" ] || continue
    pid=""
    read -r pid < "$dir/$role.pid" || true
    token="$(token_for "$role" "$dir")"
    if stop_owned "$pid" "$token"; then
      rm -f "$dir/$role.pid"
    else
      status=1
    fi
  done
  # Off <dir>, so this script is no holder of it.
  cd / || true
  sbx_sweep "$dir" "$tracked" "$ME" || status=1
  return "$status"
}

SECRETS_BIN=""
CONSOLE_BIN=""
DIR=""
TM_BIN=""
EVENTS_BIN=""
BIND="127.0.0.1:17890"
PROJECTS=2
IDLE=14400
STOP_DIR=""
DRY_RUN=0
while [ "$#" -gt 0 ]; do
  case "$1" in
    --secrets-bin) [ "$#" -ge 2 ] || usage; SECRETS_BIN="$2"; shift 2 ;;
    --console-bin) [ "$#" -ge 2 ] || usage; CONSOLE_BIN="$2"; shift 2 ;;
    --dir) [ "$#" -ge 2 ] || usage; DIR="$2"; shift 2 ;;
    --tm-bin) [ "$#" -ge 2 ] || usage; TM_BIN="$2"; shift 2 ;;
    --events-bin) [ "$#" -ge 2 ] || usage; EVENTS_BIN="$2"; shift 2 ;;
    --bind) [ "$#" -ge 2 ] || usage; BIND="$2"; shift 2 ;;
    --projects) [ "$#" -ge 2 ] || usage; PROJECTS="$2"; shift 2 ;;
    --idle-secs) [ "$#" -ge 2 ] || usage; IDLE="$2"; shift 2 ;;
    --stop) [ "$#" -ge 2 ] || usage; STOP_DIR="$2"; shift 2 ;;
    --projects-root) [ "$#" -ge 2 ] || usage; SIP_PROJECTS="$2"; shift 2 ;;
    --config-dir) [ "$#" -ge 2 ] || usage; SIP_CONFIG="$2"; shift 2 ;;
    --dry-run) DRY_RUN=1; shift ;;
    -h|--help) usage ;;
    *) echo "$ME: unknown argument: $1" >&2; usage ;;
  esac
done

if [ -n "$STOP_DIR" ]; then
  resolve "$STOP_DIR"
  [ -n "$RESOLVED" ] || die "--stop is not an existing directory: $STOP_DIR"
  # #12423: only a dir this launcher marked, never /, the home or above it.
  if why="$(sbx_broad "$RESOLVED")"; then die "--stop: $why; nothing signalled"; fi
  sbx_marked "$RESOLVED" "$ME" || die "--stop: $RESOLVED has no $SBX_MARKER marker from $ME; nothing signalled"
  stop_recorded "$RESOLVED" || exit 1
  echo "$ME: stopped the children recorded in $RESOLVED"
  exit 0
fi

case "$PROJECTS" in [1-9]) ;; *) echo "$ME: --projects must be 1-9" >&2; usage ;; esac
case "$IDLE" in ''|*[!0-9]*|0) echo "$ME: --idle-secs must be a positive number" >&2; usage ;; esac

for bin in "$SECRETS_BIN" "$CONSOLE_BIN"; do
  [ -n "$bin" ] || { echo "$ME: --secrets-bin and --console-bin are required" >&2; usage; }
  case "$bin" in /*) ;; *) die "binary path is not absolute: $bin" ;; esac
  [ -f "$bin" ] && [ -x "$bin" ] || die "binary is not an executable file: $bin"
done
if [ -n "$EVENTS_BIN" ]; then
  case "$EVENTS_BIN" in /*) ;; *) die "binary path is not absolute: $EVENTS_BIN" ;; esac
  [ -f "$EVENTS_BIN" ] && [ -x "$EVENTS_BIN" ] || die "binary is not an executable file: $EVENTS_BIN"
fi

# --tm-bin: the console's only extra PATH entry, a physical directory holding
# an executable `tm` (#9979 df-D4c).
TM_DIR=""
if [ -n "$TM_BIN" ]; then
  case "$TM_BIN" in /*) ;; *) die "--tm-bin is not absolute: $TM_BIN" ;; esac
  if [ -d "$TM_BIN" ]; then
    resolve "$TM_BIN"
    TM_DIR="$RESOLVED"
  elif [ -f "$TM_BIN" ]; then
    resolve "${TM_BIN%/*}/"
    TM_DIR="$RESOLVED"
  else
    die "--tm-bin does not exist: $TM_BIN"
  fi
  [ -n "$TM_DIR" ] || die "--tm-bin cannot be resolved: $TM_BIN"
  case "$TM_DIR" in
    *:*|*[[:space:]]*|*[[:cntrl:]]*) die "--tm-bin directory holds a colon, whitespace or control character: $TM_DIR" ;;
  esac
  [ -f "$TM_DIR/tm" ] && [ -x "$TM_DIR/tm" ] || die "--tm-bin: no executable tm in $TM_DIR"
fi

# Loopback only: the page carries secret names and confirmations.
case "$BIND" in
  127.0.0.1:*) PORT="${BIND#127.0.0.1:}" ;;
  '[::1]':*) PORT="${BIND#\[::1\]:}" ;;
  *) die "--bind must be 127.0.0.1:<port> or [::1]:<port>, not $BIND" ;;
esac
case "$PORT" in ''|*[!0-9]*) die "--bind port is not a number: $BIND" ;; esac
[ "$PORT" -ge 1 ] && [ "$PORT" -le 65535 ] || die "--bind port out of range: $BIND"

REAL_HOME="$(real_home)"
[ -n "$REAL_HOME" ] || die "the password database names no home for this user"
resolve "$REAL_HOME"
REAL_HOME_RESOLVED="${RESOLVED:-$REAL_HOME}"

if [ -n "$DIR" ]; then
  resolve "$DIR"
  SANDBOX="$RESOLVED"
  [ -n "$SANDBOX" ] || die "--dir is not an existing directory: $DIR"
  [ "$SANDBOX" != "$REAL_HOME_RESOLVED" ] || die "--dir resolves to the real home"
  # #12423: teardown sweeps <dir>, so a broad one refuses up front.
  if why="$(sbx_broad "$SANDBOX")"; then die "--dir: $why"; fi
  if [ -d "$SANDBOX/home" ]; then
    resolve "$SANDBOX/home"
    [ "$RESOLVED" != "$REAL_HOME_RESOLVED" ] || die "<dir>/home resolves to the real home"
  fi
elif [ "$DRY_RUN" -eq 1 ]; then
  SANDBOX="<new mktemp -d>"
else
  MADE="$(mktemp -d "${TMPDIR:-/tmp}/secrets-sandbox.XXXXXX")"
  resolve "$MADE"
  SANDBOX="$RESOLVED"
  [ -n "$SANDBOX" ] || die "could not create a sandbox directory"
fi

if [ "${SANDBOX#<}" = "$SANDBOX" ]; then
  # The registry is JSON written by hand; refuse what would need escaping.
  case "$SANDBOX" in
    *'"'*|*\\*|*[[:cntrl:]]*) die "the sandbox path holds a quote, backslash or control character" ;;
  esac
  # #9161: both children run with cwd <dir>/home; walk its physical path up to /.
  if [ -e "$SANDBOX/home" ] || [ -L "$SANDBOX/home" ]; then
    resolve "$SANDBOX/home"
    anc="$RESOLVED"
    [ -n "$anc" ] || die "<dir>/home exists but cannot be resolved: $SANDBOX/home"
  else
    anc="$SANDBOX"
  fi
  while :; do
    [ ! -f "$anc/.env.local" ] || die "$anc/.env.local would be loaded from <dir>/home; pick a --dir outside it"
    [ "$anc" != "/" ] || break
    anc="${anc%/*}"
    [ -n "$anc" ] || anc=/
  done
fi

SOCKET="$SANDBOX/home/$SOCKET_SUBPATH"
COMMON=("HOME=$SANDBOX/home" "TRUSTY_SANDBOX=1" "TRUSTY_DATA_DIR_OVERRIDE=$SANDBOX/data")
CONSOLE_PATH="$SANDBOX_PATH"
[ -z "$TM_DIR" ] || CONSOLE_PATH="$TM_DIR:$SANDBOX_PATH"
SECRETS_ENV=("${COMMON[@]}" "PATH=$SANDBOX_PATH")
CONSOLE_ENV=("${COMMON[@]}" "PATH=$CONSOLE_PATH" "TRUSTY_MPM_ROOT=$SANDBOX/mpm" "TRUSTY_SECRETS_EXTERNAL=1")
CONSOLE_NAMES="HOME PATH TRUSTY_SANDBOX TRUSTY_DATA_DIR_OVERRIDE TRUSTY_MPM_ROOT TRUSTY_SECRETS_EXTERNAL"
# #12717: the Architect dashboard's directory, passed only when the caller set it.
if [ -n "${ARCHITECT_PROJECT_DIR:-}" ]; then
  CONSOLE_ENV+=("ARCHITECT_PROJECT_DIR=$ARCHITECT_PROJECT_DIR")
  CONSOLE_NAMES="$CONSOLE_NAMES ARCHITECT_PROJECT_DIR"
fi
SECRETS_ARGV=("$SECRETS_BIN" serve --idle-timeout-secs "$IDLE" --socket "$SOCKET")
CONSOLE_ARGV=("$CONSOLE_BIN" serve --http "$BIND")
EVENTS_SOCKET="$SANDBOX/data/$EVENTS_SUBPATH"
EVENTS_ARGV=("$EVENTS_BIN" serve --socket "$EVENTS_SOCKET")

echo "$ME: sandbox dir: $SANDBOX"
echo "$ME: secrets socket: $SOCKET"
if [ -n "$EVENTS_BIN" ]; then
  echo "$ME: events env -i (names): HOME PATH TRUSTY_SANDBOX TRUSTY_DATA_DIR_OVERRIDE"
  echo "$ME: events argv: ${EVENTS_ARGV[*]}"
else
  echo "$ME: no --events-bin: no event bus runs; the console reports it not running"
fi
echo "$ME: console: http://$BIND/"
echo "$ME: secrets env -i (names): HOME PATH TRUSTY_SANDBOX TRUSTY_DATA_DIR_OVERRIDE"
echo "$ME: console PATH: $CONSOLE_PATH"
echo "$ME: console env -i (names): $CONSOLE_NAMES"
echo "$ME: secrets argv: ${SECRETS_ARGV[*]}"
echo "$ME: console argv: ${CONSOLE_ARGV[*]}"

# #11821 P6a: admit only install paths inside the sandbox dir.
sip_check sandbox_secrets_console "$SANDBOX" || exit 1
if [ "$DRY_RUN" -eq 1 ]; then
  echo "$ME: dry run; nothing created or started"
  exit 0
fi
sip_write sandbox_secrets_console "$SANDBOX" || exit 1
# #12423: the marker --stop and teardown require before any sweep.
sbx_mark "$SANDBOX" "$ME" || die "cannot write the sandbox marker in $SANDBOX"

for role in secrets console events; do
  if [ -f "$SANDBOX/$role.pid" ]; then
    prev=""
    read -r prev < "$SANDBOX/$role.pid" || true
    is_alive "$prev" && die "pid $prev ($role) is recorded live for this dir; stop it with --stop $SANDBOX"
  fi
done

# #11159: the console's create_dir_all makes the bus dir with the caller's umask
# (0775 under 002), then refuses to dial into it; make or narrow it to 0700
# before any child starts. A failure is fatal, never a warning.
EVENTS_DIR="$SANDBOX/data/${EVENTS_SUBPATH%/*}"
[ ! -L "$SANDBOX/data" ] || die "$SANDBOX/data is a symlink"
[ ! -L "$EVENTS_DIR" ] || die "$EVENTS_DIR is a symlink"
mkdir -p "$SANDBOX/home/${CONSENT_SUBPATH%/*}" "$SANDBOX/data" "$SANDBOX/mpm" "$SANDBOX/projects"
{ mkdir -p "$EVENTS_DIR" && chmod 700 "$EVENTS_DIR"; } || die "cannot make the event bus dir 0700: $EVENTS_DIR"
printf 'secrets:\n  default_backend: file\n' > "$SANDBOX/home/$CONSENT_SUBPATH"

# Seed the projects; git runs with the sandbox's own empty environment.
ROWS=""
i=1
while [ "$i" -le "$PROJECTS" ]; do
  name="sandbox-$i"
  path="$SANDBOX/projects/$name"
  i=$((i + 1))
  if ! mkdir -p "$path" 2>/dev/null || [ ! -d "$path" ]; then
    echo "$ME: $path is not a directory; left out of the registry" >&2
    continue
  fi
  if [ ! -d "$path/.git" ]; then
    env -i HOME="$SANDBOX/home" PATH="$SANDBOX_PATH" git -c init.defaultBranch=main -C "$path" init -q
    env -i HOME="$SANDBOX/home" PATH="$SANDBOX_PATH" \
      git -C "$path" remote add origin "git@github.com:trusty-sandbox/$name.git"
  fi
  ROWS="$ROWS${ROWS:+,}
  {\"alias\": \"$name\", \"path\": \"$path\"}"
done
printf '[%s\n]\n' "$ROWS" > "$SANDBOX/mpm/project-paths.json"
echo "$BIND" > "$SANDBOX/console.addr"

SECRETS_PID=""
CONSOLE_PID=""
EVENTS_PID=""
# shellcheck disable=SC2329  # invoked through the traps below
teardown() {
  trap - EXIT INT TERM
  stop_recorded "$SANDBOX" || echo "$ME: teardown left a child running; see the pidfiles in $SANDBOX" >&2
  # Reap our own children, so none outlives this script as a zombie.
  local pid
  for pid in $SECRETS_PID $CONSOLE_PID $EVENTS_PID; do wait "$pid" 2>/dev/null || true; done
}
trap teardown EXIT
trap 'teardown; exit 130' INT
trap 'teardown; exit 143' TERM

# wait_socket PID SOCKET NAME: up to SOCKET_WAIT_SECS for PID to serve
# SOCKET; refuses when PID exits first.
wait_socket() {
  local waited=0
  while [ "$waited" -lt $((SOCKET_WAIT_SECS * 5)) ] && [ ! -S "$2" ] && is_alive "$1"; do
    sleep 0.2
    waited=$((waited + 1))
  done
  is_alive "$1" || die "$3 exited before serving $2"
}

cd "$SANDBOX/home"
env -i "${SECRETS_ENV[@]}" "${SECRETS_ARGV[@]}" &
SECRETS_PID=$!
echo "$SECRETS_PID" > "$SANDBOX/secrets.pid"
wait_socket "$SECRETS_PID" "$SOCKET" trusty-secrets
[ -S "$SOCKET" ] || echo "$ME: no socket at $SOCKET after ${SOCKET_WAIT_SECS}s; starting the console anyway" >&2

# #11159: the bus starts before the console, so its first subscription connects.
# A socket left by an earlier run would satisfy the wait before the new child
# binds, so it goes first; a bus that never binds is fatal, not a warning.
if [ -n "$EVENTS_BIN" ]; then
  [ ! -S "$EVENTS_SOCKET" ] || rm -f "$EVENTS_SOCKET"
  env -i "${SECRETS_ENV[@]}" "${EVENTS_ARGV[@]}" &
  EVENTS_PID=$!
  echo "$EVENTS_PID" > "$SANDBOX/events.pid"
  wait_socket "$EVENTS_PID" "$EVENTS_SOCKET" trusty-events
  [ -S "$EVENTS_SOCKET" ] || die "trusty-events bound no socket at $EVENTS_SOCKET after ${SOCKET_WAIT_SECS}s"
fi

env -i "${CONSOLE_ENV[@]}" "${CONSOLE_ARGV[@]}" &
CONSOLE_PID=$!
echo "$CONSOLE_PID" > "$SANDBOX/console.pid"
# #12423: the children keep cwd <dir>/home; this script leaves it so the
# sweep's holder check never counts it.
cd /
echo "$ME: started trusty-secrets pid $SECRETS_PID and trusty-console pid $CONSOLE_PID"
[ -z "$EVENTS_PID" ] || echo "$ME: started trusty-events pid $EVENTS_PID"
echo "$ME: TRUSTY_SANDBOX=1 is set for every child; the Keychain and CLI backends stay closed"
echo "$ME: stop with: scripts/sandbox_secrets_console.sh --stop $SANDBOX (or Ctrl-C here)"

# bash 3.2 has no `wait -n`: poll until any child exits, then tear down.
while is_alive "$SECRETS_PID" && is_alive "$CONSOLE_PID" \
  && { [ -z "$EVENTS_PID" ] || is_alive "$EVENTS_PID"; }; do
  sleep 1
done
echo "$ME: a child exited; stopping the other" >&2
exit 0
