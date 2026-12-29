#!/usr/bin/env bash
#
# sandbox_browser_daemon.sh — run an isolated trusty-browser broker for a live check (#14102).
#
# Why: a hand-started broker inherits tokens and opens the login Keychain at its first pairing.
# What: runs `env -i <ENV below> <bin> --state <dir>/state serve` with cwd <home>, waits for its four sockets, prints
#   "started trusty-browser pid N" and stays in the foreground. <dir>/state is the broker's profile folder. Its keys
#   stay in memory: only a build with the `test-seams` feature is accepted.
#   Refusals: a <dir> that is, holds or lies in the real home; a path that leaves <dir>; an existing broker socket or
#   pidfile; a dot-env-local file at or above <home> (#9161); an install.toml in <home>, which could name other folders.
#   Stop: TERM, 10 s, KILL, 5 s, each by the clock, by the pid in <dir>/broker.pid, never by name; the file goes only once the pid is
#   gone. It stops on INT, TERM, HUP, any error, and when its caller dies. After a KILL of this script use --stop,
#   which signals nothing and only removes the file when the recorded pid is already gone.
#   --home is an existing folder in --dir (default <dir>/home). --dry-run prints ENV and argv and starts nothing.
# Exit: 0 when the broker's recorded pid is gone, after a stop or, with --stop, already before it, and after --dry-run;
#   1 on a refusal or failure; 2 on usage.
# Test: scripts/sandbox_browser_daemon_selftest.sh. Portability: bash 3.2 and 5.
if [ -z "${BASH_VERSION:-}" ]; then exec bash "$0" "$@"; fi
set -euo pipefail
ME=sandbox_browser_daemon
# shellcheck source=scripts/lib/sandbox_sweep.sh
. "$(dirname "${BASH_SOURCE[0]}")/lib/sandbox_sweep.sh"

die() { echo "$ME: refused or failed: $*" >&2; exit 1; }
usage() { echo "usage: $ME.sh --bin PATH --dir DIR [--home DIR] [--dry-run] | --stop DIR" >&2; exit 2; }

# alive PID: it exists and is no zombie. Only a failed `kill -0` or a Z state reads as gone.
alive() {
  kill -0 "$1" 2>/dev/null || return 1
  case "$(ps -p "$1" -o stat= 2>/dev/null || true)" in Z*) return 1 ;; esac
}
# under PATH DIR: PATH is DIR or lies in it, by inode, since macOS paths ignore case.
under() { local p="$1"; while [ -n "$p" ]; do [ ! "$p" -ef "$2" ] || return 0; p="${p%/*}"; done; return 1; }
parent() { ps -p "$1" -o ppid= 2>/dev/null | tr -d ' ' || true; }
# ours PID: the broker of $DIR by its argv, or this script's own child, which may not have that argv yet.
ours() {
  case "$(ps -ww -p "$1" -o command= 2>/dev/null || true)" in *" --state $DIR/state serve") return 0 ;; esac
  [ "$(parent "$1")" = "$$" ]
}
# stop_broker PID: 0 only when PID is gone.
stop_broker() {
  local step end
  # By the clock, not by a count of rounds: on a slow host each round's ps and sleep can cost more than its 0.1 s.
  for step in TERM:10 KILL:5; do
    alive "$1" || break
    ours "$1" || { echo "$ME: pid $1 is not the broker of $DIR; nothing signalled" >&2; return 1; }
    kill "-${step%:*}" "$1" 2>/dev/null || true
    end=$((SECONDS + ${step#*:}))  # whole seconds, so with -le a step has its time and at most 1 s more
    while [ "$SECONDS" -le "$end" ] && alive "$1"; do sleep 0.1; done
  done
  if alive "$1"; then echo "$ME: pid $1 is alive after TERM and KILL" >&2; return 1; fi
  rm -f "$DIR/broker.pid" || return 1
  echo "$ME: broker pid $1 is gone"
}
# shellcheck disable=SC2329  # invoked through the traps below
# finish CODE: stop the broker if one was started; a failed stop is always 1.
finish() {
  local code="$1" pid
  trap - EXIT; trap '' INT TERM HUP
  set +u; pid="$!"; set -u
  [ -z "$pid" ] || stop_broker "$pid" || code=1
  exit "$code"
}

BIN="" DIR="" HOME_DIR="" DRY=0 STOP=0 pid=""
while [ "$#" -gt 0 ]; do
  case "$1" in --dry-run) DRY=1; shift; continue ;; esac
  [ "$#" -ge 2 ] || usage
  case "$1" in --bin) BIN="$2" ;; --dir) DIR="$2" ;; --home) HOME_DIR="$2" ;; --stop) DIR="$2" STOP=1 ;; *) usage ;; esac
  shift 2
done
DIR="$(sbx_phys "${DIR:-/nonexistent}")"
if why="$(sbx_broad "$DIR")"; then die "--dir or --stop: $why"; fi
eval "real=~$(id -un)"  # the password database's home, never $HOME
real="$(sbx_phys "${real:-}")"
[ -n "$real" ] || die "cannot tell the real home"
if under "$DIR" "$real" || under "$real" "$DIR"; then die "$DIR is, holds or lies in the real home"; fi
if [ "$STOP" -eq 1 ]; then
  sbx_marked "$DIR" "$ME" || die "$DIR has no marker of this launcher; nothing signalled"
  [ ! -f "$DIR/broker.pid" ] || read -r pid < "$DIR/broker.pid" || true
  case "$pid" in ''|0*|1|*[!0-9]*) die "$DIR/broker.pid names no pid; nothing signalled" ;; esac
  stop_broker "$pid" && exit 0 || exit 1
fi

case "$BIN" in /*) ;; *) die "--bin is not an absolute path: $BIN" ;; esac
[ -f "$BIN" ] && [ -x "$BIN" ] || die "not an executable file: $BIN"
grep -qa 'TEST SEAMS ACTIVE' "$BIN" || die "$BIN has no test-seams feature and would open the login Keychain"
[ -n "$HOME_DIR" ] || { HOME_DIR="$DIR/home"; [ -e "$HOME_DIR" ] || mkdir -m 700 "$HOME_DIR"; }
for path in "$DIR/state" "$DIR/tmp" "$HOME_DIR"; do
  [ -e "$path" ] || [ "$path" = "$HOME_DIR" ] || mkdir -m 700 "$path"
  case "$(sbx_phys "$path")" in "$DIR"/?*) ;; *) die "$path is no folder inside $DIR" ;; esac
done
HOME_DIR="$(sbx_phys "$HOME_DIR")"
SOCKETS=("$DIR/state/service.sock" "$DIR/state/agent.sock" "$DIR/state/enrollment.sock" "$DIR/state/operator.sock")
for path in "${SOCKETS[@]}" "$DIR/broker.pid" "$HOME_DIR/.trusty-tools/install.toml"; do
  if [ -e "$path" ] || [ -L "$path" ]; then die "$path already exists"; fi
done
above="$HOME_DIR/x"
while [ -n "$above" ]; do above="${above%/*}"; [ ! -e "$above/.env.local" ] || die "$above/.env.local would be loaded"; done
ENV=("HOME=$HOME_DIR" "CFFIXED_USER_HOME=$HOME_DIR" "TMPDIR=$DIR/tmp" PATH=/usr/bin:/bin LANG=en_US.UTF-8
  TRUSTY_SANDBOX=1 TRUSTY_BROWSER_TEST_SEAMS=1)
printf "$ME: env %s\n" "${ENV[@]}"
echo "$ME: argv $BIN --state $DIR/state serve"
[ "$DRY" -eq 0 ] || exit 0

sbx_mark "$DIR" "$ME" || die "cannot mark $DIR"
trap 'finish 1' EXIT INT TERM HUP  # a stop before the broker serves is a failed start
cd "$HOME_DIR"
env -i "${ENV[@]}" "$BIN" --state "$DIR/state" serve &
pid=$!
echo "$pid" > "$DIR/broker.pid"
for _ in $(seq 100); do
  up=1
  for path in "${SOCKETS[@]}"; do [ -S "$path" ] || up=0; done
  [ "$up" -eq 0 ] && alive "$pid" && [ "$(parent $$)" = "$PPID" ] || break
  sleep 0.2
done
if [ "$up" -eq 0 ] || ! alive "$pid"; then die "the broker did not serve its four sockets"; fi
trap 'finish 0' INT TERM HUP
echo "$ME: started trusty-browser pid $pid"
while alive "$pid"; do
  [ "$(parent $$)" = "$PPID" ] || die "the caller is gone; stopping the broker"
  sleep 0.5
done
die "the broker ended by itself"
