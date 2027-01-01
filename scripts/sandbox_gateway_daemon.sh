#!/usr/bin/env bash
#
# sandbox_gateway_daemon.sh — start an isolated DEV mobile gateway
# (assistants-app-native/NativeSession/mobile_gateway.py `serve`, which serves
# gateway.py's Gateway routes) for a client rehearsal. # #14756
#
# Why: the installed gateway runs from launchd against the owner's real device
#   store, owner token and access log. A hand-started one inherits every
#   exported credential (#9121), may load a dot-env-local file at or above its
#   cwd (#9161), and with the real $HOME resolves every `Path.home()` default
#   to those live files. A rehearsal needs a gateway that can reach none of it.
# What: validates, then runs in the foreground:
#     env -i TRUSTY_SANDBOX=1 PATH=/usr/bin:/bin HOME=<dir>/home TMPDIR=<dir>/tmp \
#            [<FORWARDED names the caller exported>] \
#            <python> -I <gateway> --state-dir <dir>/state \
#            --enrollment <dir>/enrollment.json --access-log <dir>/logs/access.jsonl \
#            serve --port <port>
#   No other variable reaches the gateway: no bot or owner token, no
#   OPENAI_API_KEY, no TRUSTY_TOOLS_REPO. FORWARDED: LANG, LC_ALL. `python -I`
#   ignores PYTHON* variables and the user site dir. Nothing touches the
#   Keychain: the enrollment is a throwaway P-256 public key made in the
#   sandbox (its private key is discarded), and the owner-token file the
#   gateway reads is <dir>/state/owner-token, which the script never writes.
#   --enrollment FILE uses a real public enrollment instead, so a test device
#   can pair: FILE is only read, then copied to <dir>/enrollment.json. Before
#   anything is written, FILE refuses when it is missing or unreadable, is not
#   exactly the shape enroll.swift writes ({"user","uid","publicKey"}, checked
#   as mobile_gateway.py Store.__init__ checks it), or names a private-key field
#   at any depth. A refusal names the field, never its value.
#   Bind: MobileServer binds 127.0.0.1 only. --tailnet-bind accepts only a
#   tailnet (CGNAT 100.64/10) address and then refuses, because the gateway
#   has no host option yet; 0.0.0.0 and any other address refuse as well.
#   Port: --port, else a free random loopback port; the production gateway's
#   47620 and ta-chat's 47617 refuse.
#   Dev only: the script refuses a --dir (as given, and after symlinks), a
#   <dir>/state, <dir>/home or <dir>/logs, or a --gateway that is or lies
#   inside a path of PROD_PATHS below, a --dir that is the real home or
#   holds it, and any dot-env-local file at or above <dir>/home (its cwd).
#   Each check compares file identity (`-ef`) up the ancestor chain from the
#   nearest existing parent, so case, a /System/Volumes/Data prefix, a
#   symlink or a not-yet-made subfolder cannot pass it. Every refusal exits 1
#   before the script writes anything. SANDBOX_GATEWAY_EXTRA_REFUSE adds one
#   more path to refuse (the selftest uses it); nothing removes one.
#   Limit: an authenticated request is still forwarded to ta-chat on
#   127.0.0.1:47617 (Gateway.upstream_port); with the throwaway enrollment
#   no device can be approved, so none is. With --enrollment a paired device
#   does reach ta-chat.
#   Teardown is kill-by-pid only: the child pid goes to <dir>/sandbox.pid; on
#   EXIT, INT, TERM and under `--stop DIR` the script signals it only while
#   its argv holds `--state-dir <dir>/state` and `serve --port`. TERM, 10 s,
#   then KILL, 5 s. A dir this script made with mktemp (no --dir) carries
#   <dir>/.sandbox-created and is removed on teardown and by --stop. Never
#   pkill, killall, a name match or launchctl.
#
# How to stop: Ctrl-C in the foreground, or from another shell
#   scripts/sandbox_gateway_daemon.sh --stop <dir>   (the dir it printed)
#
# Usage: scripts/sandbox_gateway_daemon.sh [--python PATH] [--gateway PATH] [--dir DIR]
#            [--port N] [--tailnet-bind ADDR] [--enrollment FILE] [--dry-run]
#        scripts/sandbox_gateway_daemon.sh --stop DIR
# Exit: the gateway's status; 1 on a refusal; 2 on a usage error.
#
# Test: scripts/sandbox_gateway_daemon_selftest.sh.
# Portability: bash 3.2 (macOS) and bash 5 (Linux).

# #7812: re-exec under bash when started from zsh (the harness shell).
if [ -z "${BASH_VERSION:-}" ]; then exec bash "$0" "$@"; fi
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
FORWARDED="LANG LC_ALL"
SANDBOX_PATH="/usr/bin:/bin"
NAME=sandbox_gateway_daemon
PROD_PORT=47620
UPSTREAM_PORT=47617
MKTEMP_PREFIX=/tmp/tgw-sandbox.

die() {
  echo "$NAME: refused: $*" >&2
  exit 1
}

usage() {
  echo "usage: scripts/sandbox_gateway_daemon.sh [--python PATH] [--gateway PATH] [--dir DIR]" >&2
  echo "           [--port N] [--tailnet-bind ADDR] [--enrollment FILE] [--dry-run]" >&2
  echo "  --tailnet-bind ADDR always refuses today: the gateway binds 127.0.0.1 only" >&2
  echo "  --enrollment FILE  a public enrollment.json to copy in, instead of a throwaway one" >&2
  echo "       scripts/sandbox_gateway_daemon.sh --stop DIR" >&2
  exit 2
}

# real_home: the password-database home for this uid; empty when unknown.
real_home() {
  local user
  user="$(id -un)"
  case "$(uname -s)" in
    Darwin) dscl . -read "/Users/$user" NFSHomeDirectory 2>/dev/null | sed -n 's/^NFSHomeDirectory: //p' ;;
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

# inside PATH ROOT: PATH is ROOT or below it.
inside() {
  [ "$1" = "$2" ] || [ "${1#"$2"/}" != "$1" ]
}

# nearest_existing PATH: sets $NEAREST to PATH or its closest existing ancestor.
NEAREST=""
nearest_existing() {
  local a="$1"
  while [ ! -e "$a" ] && [ "$a" != / ]; do
    a="${a%/*}"
    [ -n "$a" ] || a=/
  done
  NEAREST="$a"
}

# same_or_below PATH ROOT: PATH (or, if missing, its nearest existing ancestor)
# is the same file as ROOT or lies below it. #14756: compared with -ef, so case,
# a /System/Volumes/Data prefix or a symlink cannot change the answer.
same_or_below() {
  local a
  lower() { printf '%s' "$1" | tr '[:upper:]' '[:lower:]'; }
  inside "$(lower "$1")" "$(lower "$2")" && return 0
  [ -e "$2" ] || return 1
  nearest_existing "$1"
  a="$NEAREST"
  while :; do
    [ ! "$a" -ef "$2" ] || return 0
    [ "$a" != / ] || return 1
    a="${a%/*}"
    [ -n "$a" ] || a=/
  done
}

# prod_check LABEL PATH: refuse PATH when it is or lies inside a PROD_PATHS entry.
prod_check() {
  local p
  for p in "${PROD_PATHS[@]}"; do
    ! same_or_below "$2" "$p" || die "$1 $2 lies inside the production gateway path $p"
  done
}

# home_check LABEL PATH: refuse PATH when it is the real home or holds it.
home_check() {
  ! same_or_below "$REAL_HOME" "$2" || die "$1 $2 is or holds the real home"
}

# owned_tmp DIR: DIR is a dir this script made with mktemp.
owned_tmp() {
  [ -f "$1/.sandbox-created" ] || return 1
  case "$1" in "$MKTEMP_PREFIX"*|"/private$MKTEMP_PREFIX"*) return 0 ;; *) return 1 ;; esac
}

owned_pid() {
  local pid="$1" state="$2" args
  case "$pid" in ''|*[!0-9]*) return 1 ;; esac
  [ "$pid" -gt 1 ] || return 1
  args="$(ps -p "$pid" -o command= 2>/dev/null || true)"
  case "$args" in *" --state-dir $state --enrollment "*" serve --port "*) return 0 ;; *) return 1 ;; esac
}

is_alive() {
  local st
  kill -0 "$1" 2>/dev/null || return 1
  st="$(ps -p "$1" -o stat= 2>/dev/null || true)"
  case "$st" in ''|Z*) return 1 ;; *) return 0 ;; esac
}

wait_dead() {
  local i=0
  while [ "$i" -lt "$2" ]; do
    is_alive "$1" || return 0
    sleep 0.1
    i=$((i + 1))
  done
  ! is_alive "$1"
}

terminate_owned() {
  local pid="$1" state="$2"
  is_alive "$pid" || return 0
  if ! owned_pid "$pid" "$state"; then
    echo "$NAME: refused: pid '$pid' argv does not hold '--state-dir $state'; nothing signalled" >&2
    return 1
  fi
  kill -TERM "$pid" 2>/dev/null || true
  wait_dead "$pid" 100 && return 0
  if owned_pid "$pid" "$state"; then
    kill -KILL "$pid" 2>/dev/null || true
    wait_dead "$pid" 50 && return 0
  fi
  echo "$NAME: pid $pid is still alive after TERM and KILL; sandbox.pid kept" >&2
  return 1
}

# remove_owned DIR: remove DIR when this script made it.
remove_owned() {
  owned_tmp "$1" || return 0
  cd /
  rm -rf "$1"
  echo "$NAME: removed $1"
}

PY=""
GATEWAY=""
DIR=""
STOP_DIR=""
PORT=""
TAILNET=""
ENROLL_SRC=""
DRY_RUN=0
while [ "$#" -gt 0 ]; do
  case "$1" in
    --python) [ "$#" -ge 2 ] || usage; PY="$2"; shift 2 ;;
    --gateway) [ "$#" -ge 2 ] || usage; GATEWAY="$2"; shift 2 ;;
    --dir) [ "$#" -ge 2 ] || usage; DIR="$2"; shift 2 ;;
    --port) [ "$#" -ge 2 ] || usage; PORT="$2"; shift 2 ;;
    --tailnet-bind) [ "$#" -ge 2 ] || usage; TAILNET="$2"; shift 2 ;;
    --stop) [ "$#" -ge 2 ] || usage; STOP_DIR="$2"; shift 2 ;;
    --enrollment) [ "$#" -ge 2 ] || usage; ENROLL_SRC="$2"; shift 2 ;;
    --dry-run) DRY_RUN=1; shift ;;
    -h|--help) usage ;;
    *) echo "$NAME: unknown argument: $1" >&2; usage ;;
  esac
done

if [ -n "$STOP_DIR" ]; then
  resolve "$STOP_DIR"
  [ -n "$RESOLVED" ] || die "--stop is not an existing directory: $STOP_DIR"
  SANDBOX="$RESOLVED"
  [ -f "$SANDBOX/sandbox.pid" ] || die "no $SANDBOX/sandbox.pid"
  pid=""
  read -r pid < "$SANDBOX/sandbox.pid" || true
  if is_alive "$pid"; then
    terminate_owned "$pid" "$SANDBOX/state" || exit 1
    echo "$NAME: stopped pid $pid"
  else
    echo "$NAME: pid $pid already dead"
  fi
  rm -f "$SANDBOX/sandbox.pid"
  remove_owned "$SANDBOX"
  exit 0
fi

REAL_HOME="$(real_home)"
[ -n "$REAL_HOME" ] || die "the password database names no home for this user"
resolve "$REAL_HOME"
[ -n "$RESOLVED" ] && REAL_HOME="$RESOLVED"
# #14756: the live state the installed gateway uses today (mobile_gateway.py
# DEFAULT_STATE, gateway.py runtime/owner-token, access_log.py DEFAULT_PATH,
# warm_runner's ask sockets, install-mobile-gateway.py's LaunchAgents plist).
PROD_PATHS=(
  "$REAL_HOME/Library/Application Support/Trusty Mobile Gateway"
  "$REAL_HOME/Library/Logs/Trusty Mobile Gateway"
  "$REAL_HOME/Library/Application Support/trusty-agents"
  "$REAL_HOME/Library/LaunchAgents"
)
# Test hook: SANDBOX_GATEWAY_EXTRA_REFUSE only ADDS a path to refuse; it can never remove one.
[ -z "${SANDBOX_GATEWAY_EXTRA_REFUSE:-}" ] || PROD_PATHS+=("$SANDBOX_GATEWAY_EXTRA_REFUSE")

# Bind: loopback only (#14756). A tailnet address is named, never 0.0.0.0.
BIND=127.0.0.1
if [ -n "$TAILNET" ]; then
  case "$TAILNET" in
    100.*.*.*)
      o2="${TAILNET#100.}"; o2="${o2%%.*}"
      case "$o2" in ''|*[!0-9]*) die "--tailnet-bind $TAILNET is not a tailnet (CGNAT 100.64/10) address" ;; esac
      [ "$o2" -ge 64 ] && [ "$o2" -le 127 ] || die "--tailnet-bind $TAILNET is not a tailnet (CGNAT 100.64/10) address"
      die "--tailnet-bind $TAILNET: the gateway's MobileServer binds 127.0.0.1 only; it has no host option yet" ;;
    *) die "--tailnet-bind $TAILNET is not a tailnet (CGNAT 100.64/10) address; only loopback or tailnet binds are allowed" ;;
  esac
fi

if [ -n "$PORT" ]; then
  case "$PORT" in ''|*[!0-9]*) die "--port is not a number: $PORT" ;; esac
  [ "$PORT" -ge 1024 ] && [ "$PORT" -le 65535 ] || die "--port $PORT is outside 1024-65535"
  [ "$PORT" -ne "$PROD_PORT" ] || die "--port $PORT is the production gateway's port"
  [ "$PORT" -ne "$UPSTREAM_PORT" ] || die "--port $PORT is ta-chat's port"
fi

if [ -z "$PY" ]; then
  if [ -x /opt/homebrew/bin/python3 ]; then PY=/opt/homebrew/bin/python3; else PY="$(command -v python3 || true)"; fi
  [ -n "$PY" ] || die "no python3; pass --python"
fi
[ -x "$PY" ] && [ -f "$PY" ] || die "--python is not an executable file: $PY"
GATEWAY="${GATEWAY:-$SCRIPT_DIR/../assistants-app-native/NativeSession/mobile_gateway.py}"
[ -f "$GATEWAY" ] || die "--gateway is not a file: $GATEWAY"
resolve "$(dirname "$GATEWAY")"
GATEWAY="$RESOLVED/${GATEWAY##*/}"
prod_check "--gateway" "$GATEWAY"

# --enrollment: read-only checks before anything is written. The shape is what
# enroll.swift writes and mobile_gateway.py Store.__init__ checks: "uid" this
# account's uid, "user" its name, "publicKey" a base64 uncompressed P-256 point.
# Field names only are printed, never a value.
CHECK='import base64, json, os, pwd, re, sys
def bad(why):
    print(why)
    sys.exit(1)
try:
    with open(sys.argv[1], "rb") as f:
        raw = f.read(65537)
except OSError as error:
    bad("is unreadable (" + (error.strerror or "error") + ")")
if len(raw) > 65536:
    bad("is larger than 64 KiB")
try:
    doc = json.loads(raw.decode("utf-8"))
except ValueError:
    bad("is not valid JSON")
SECRET = re.compile("priv|secret|seed|pkcs|pem|mnemonic|passphrase|password")
def walk(node, where):
    items = node.items() if isinstance(node, dict) else enumerate(node) if isinstance(node, list) else []
    for name, value in items:
        here = where + "." + str(name)[:40] if isinstance(name, str) else where + "[" + str(name) + "]"
        norm = re.sub("[^a-z0-9]", "", str(name).lower()) if isinstance(name, str) else ""
        if norm == "d" or SECRET.search(norm):
            bad("holds private key material (field " + here + "); pass a public enrollment only")
        walk(value, here)
walk(doc, "$")
if not isinstance(doc, dict) or sorted(doc) != ["publicKey", "uid", "user"]:
    bad("is not an enrollment: expected exactly the fields uid, user, publicKey")
if not all(isinstance(doc[k], str) for k in doc):
    bad("is not an enrollment: uid, user and publicKey must be strings")
if doc["uid"] != str(os.getuid()) or doc["user"] != pwd.getpwuid(os.getuid()).pw_name:
    bad("belongs to a different account (uid or user is not this one)")
try:
    point = base64.b64decode(doc["publicKey"], validate=True)
except ValueError:
    bad("is not an enrollment: publicKey is not base64")
if len(point) != 65 or point[0] != 4:
    bad("is not an enrollment: publicKey is not an uncompressed P-256 point")'
if [ -n "$ENROLL_SRC" ]; then
  case "$ENROLL_SRC" in /*) ;; *) ENROLL_SRC="$PWD/$ENROLL_SRC" ;; esac
  [ -f "$ENROLL_SRC" ] || die "--enrollment is not a file: $ENROLL_SRC"
  [ -r "$ENROLL_SRC" ] || die "--enrollment is not readable: $ENROLL_SRC"
  why="$(env -i PATH="$SANDBOX_PATH" "$PY" -I -c "$CHECK" "$ENROLL_SRC" 2>/dev/null)" \
    || die "--enrollment $ENROLL_SRC ${why:-could not be checked with $PY}"
fi

if [ -n "$DIR" ]; then
  case "$DIR" in /*) LEXICAL="$DIR" ;; *) LEXICAL="$PWD/$DIR" ;; esac
  prod_check "--dir" "${LEXICAL%/}"
  home_check "--dir" "${LEXICAL%/}"
  resolve "$DIR"
  SANDBOX="$RESOLVED"
  [ -n "$SANDBOX" ] || die "--dir is not an existing directory: $DIR"
elif [ "$DRY_RUN" -eq 1 ]; then
  SANDBOX="<new mktemp -d>"
else
  SANDBOX="$(mktemp -d "${MKTEMP_PREFIX}XXXXXX")"
  resolve "$SANDBOX"
  SANDBOX="$RESOLVED"
  : > "$SANDBOX/.sandbox-created"
  # A refusal below must not leave the fresh dir behind.
  trap 'remove_owned "$SANDBOX" >/dev/null' EXIT
fi

if [ "${SANDBOX#<}" = "$SANDBOX" ]; then
  home_check "--dir" "$SANDBOX"
  prod_check "--dir" "$SANDBOX"
  for sub in state home logs; do
    if [ -e "$SANDBOX/$sub" ] || [ -L "$SANDBOX/$sub" ]; then
      resolve "$SANDBOX/$sub"
      [ -n "$RESOLVED" ] || die "<dir>/$sub exists but is not a directory"
      [ "$RESOLVED" = "$SANDBOX/$sub" ] || die "<dir>/$sub is a symlink to $RESOLVED"
      prod_check "<dir>/$sub" "$RESOLVED"
    fi
  done
  # #9161: no dot-env-local file at or above the gateway's cwd.
  anc="$SANDBOX/home"
  [ -d "$anc" ] || anc="$SANDBOX"
  envf=.env
  while :; do
    [ ! -f "$anc/${envf}.local" ] || die "$anc/${envf}.local would sit above the gateway's cwd; pick a --dir outside it"
    [ "$anc" != "/" ] || break
    anc="${anc%/*}"
    [ -n "$anc" ] || anc=/
  done
fi

if [ -z "$PORT" ]; then
  for _ in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20; do
    PORT=$((20000 + RANDOM % 40000))
    [ "$PORT" -ne "$PROD_PORT" ] && [ "$PORT" -ne "$UPSTREAM_PORT" ] || continue
    [ -x /usr/sbin/lsof ] || break
    /usr/sbin/lsof -nP -iTCP:"$PORT" -sTCP:LISTEN >/dev/null 2>&1 || break
  done
fi

STATE="$SANDBOX/state"
ENROLLMENT="$SANDBOX/enrollment.json"
ACCESS_LOG="$SANDBOX/logs/access.jsonl"
EXPORTED=" $(compgen -e | tr '\n' ' ') "
ENV_WORDS=("HOME=$SANDBOX/home" "PATH=$SANDBOX_PATH" "TMPDIR=$SANDBOX/tmp" "TRUSTY_SANDBOX=1")
for name in $FORWARDED; do
  if [ "${EXPORTED#* "$name" }" != "$EXPORTED" ]; then
    ENV_WORDS+=("$name=${!name}")
  fi
done
ARGV=("$PY" -I "$GATEWAY" --state-dir "$STATE" --enrollment "$ENROLLMENT"
  --access-log "$ACCESS_LOG" serve --port "$PORT")

echo "$NAME: sandbox dir: $SANDBOX"
echo "$NAME: bind: $BIND:$PORT"
echo "$NAME: env -i:"
for w in "${ENV_WORDS[@]}"; do echo "  $w"; done
echo "$NAME: argv: ${ARGV[*]}"
echo "$NAME: enrollment: ${ENROLL_SRC:-throwaway (made in the sandbox)}"
if [ "$DRY_RUN" -eq 1 ]; then
  echo "$NAME: dry run; nothing started"
  exit 0
fi

if [ -f "$SANDBOX/sandbox.pid" ]; then
  prev=""
  read -r prev < "$SANDBOX/sandbox.pid" || true
  if is_alive "$prev" && owned_pid "$prev" "$STATE"; then
    die "pid $prev is a running sandbox gateway of this dir; stop it with --stop $SANDBOX first"
  fi
fi
mkdir -p "$SANDBOX/home" "$SANDBOX/tmp" "$SANDBOX/logs" "$STATE"
chmod 0700 "$SANDBOX/home" "$SANDBOX/tmp" "$SANDBOX/logs" "$STATE"

CHILD=""
# shellcheck disable=SC2329  # invoked through the traps below
teardown() {
  trap - EXIT INT TERM
  if [ -n "$CHILD" ] && terminate_owned "$CHILD" "$STATE"; then
    wait "$CHILD" 2>/dev/null || true
    rm -f "$SANDBOX/sandbox.pid"
  fi
  # A child that outlived TERM and KILL keeps its dir; otherwise an owned dir goes.
  if [ -z "$CHILD" ] || ! is_alive "$CHILD"; then remove_owned "$SANDBOX"; fi
}
trap teardown EXIT
trap 'teardown; exit 130' INT
trap 'teardown; exit 143' TERM

cd "$SANDBOX/home"
# A throwaway owner identity: the gateway needs an enrollment; no Keychain key is used.
GEN='import base64, json, os, pwd
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import ec
key = ec.generate_private_key(ec.SECP256R1()).public_key()
point = key.public_bytes(serialization.Encoding.X962, serialization.PublicFormat.UncompressedPoint)
print(json.dumps({"uid": str(os.getuid()), "user": pwd.getpwuid(os.getuid()).pw_name,
                  "publicKey": base64.b64encode(point).decode()}))'
if [ -n "$ENROLL_SRC" ]; then
  # Read-only use of the caller's file: only the sandbox copy is written.
  [ ! "$ENROLL_SRC" -ef "$ENROLLMENT" ] || die "--enrollment is the sandbox's own copy; pass the source file"
  (umask 077 && cat "$ENROLL_SRC" > "$ENROLLMENT") || die "could not copy --enrollment into the sandbox"
  why="$(env -i PATH="$SANDBOX_PATH" "$PY" -I -c "$CHECK" "$ENROLLMENT" 2>/dev/null)" \
    || die "--enrollment changed before it was copied: the copy ${why:-could not be checked}"
else
  env -i "${ENV_WORDS[@]}" "$PY" -I -c "$GEN" > "$ENROLLMENT" || die "could not make a throwaway enrollment with $PY"
fi
[ -s "$ENROLLMENT" ] || die "the enrollment is empty"

env -i "${ENV_WORDS[@]}" "${ARGV[@]}" &
CHILD=$!
echo "$CHILD" > "$SANDBOX/sandbox.pid"
echo "$NAME: started pid $CHILD on http://$BIND:$PORT (stop with: scripts/sandbox_gateway_daemon.sh --stop $SANDBOX)"
STATUS=0
wait "$CHILD" || STATUS=$?
exit "$STATUS"
