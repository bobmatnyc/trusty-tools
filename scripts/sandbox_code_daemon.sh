#!/usr/bin/env bash
#
# sandbox_code_daemon.sh — start an isolated `tcode serve` daemon for a live
# check (issues #6637, #9121).
#
# Why: a hand-built "sandbox" daemon with its own data dir and HOME still
#   inherits every exported credential (#9121), loads the `.env.local` at or
#   above its cwd (#9161), and reaches the per-user stores HOME does not
#   isolate. `scripts/sandbox_daemon.sh` solves this for `tm daemon` and
#   `scripts/sandbox_search_daemon.sh` for `trusty-search`; this script does
#   the same for `tcode serve`, which since #6637 slice 2c serves its Unix
#   socket only.
# What: validates, then runs in the foreground:
#     env -i HOME=<dir>/home PATH=/usr/bin:/bin TRUSTY_SANDBOX=1 \
#            TRUSTY_DATA_DIR_OVERRIDE=<dir>/data \
#            TRUSTY_MEMORY_SOCKET=<dir>/no-memory-daemon.sock \
#              (under --with-memory: <dir>/memory/data/trusty-memory/trusty-memory.sock)
#            [<FORWARDED names the caller exported>] \
#            <bin> serve --project <project>
#   No other variable reaches the daemon: no token, no API key, no
#   OPENROUTER*, ANTHROPIC*, AWS*, GITHUB*, TELEGRAM* or SLACK* name, except
#   OPENROUTER_API_KEY from the vault under --provider-key (below).
#   FORWARDED (pass through only when exported): RUST_LOG, TCODE_MOCK_LLM,
#   TCODE_PERMISSION_MODE, LANG, LC_ALL, TMPDIR. TCODE_MOCK_LLM lets a live
#   check run `task.run` with the scripted offline client and no provider key.
#   Data: TRUSTY_DATA_DIR_OVERRIDE puts the socket, logs and log-drain state
#   under <dir>/data; HOME puts `~/.trusty-code` (workstreams, private state)
#   under <dir>/home. TRUSTY_MEMORY_SOCKET names a path nothing serves, so the
#   turn recorder never writes into the live trusty-memory palace, and the
#   trusty-search socket resolves under <dir>/data, where nothing serves.
#   Secure store: `tcode` is built without trusty-common's `keyring-store`
#   feature, so its credential store is the file store under HOME, never the
#   Keychain. The launcher cannot enforce that for an arbitrary `--bin`.
#   Working directory: the daemon runs with cwd <dir>/home. trusty-common loads
#   the first `.env.local` found walking up from the cwd (`load_env_local_once`,
#   crates/trusty-common/src/credentials/dotenv.rs). The script refuses a
#   sandbox dir with a `.env.local` at or above <dir>/home, and TRUSTY_SANDBOX=1
#   (#9178) tells that loader to read none, as a second layer.
#   Project: `--project PATH` binds the daemon to PATH (default <dir>/project,
#   created empty). `tcode serve` writes its agent roster into
#   <project>/.trusty-code/agents/. The project path is the argv token the
#   teardown checks, so it is recorded in <dir>/sandbox.project.
#   Socket (#6637): the daemon binds no TCP port; it serves
#   <dir>/data/trusty-code/trusty-code.sock only, so the script passes no
#   `--port` and takes none. A socket path over 103 bytes (sun_path) refuses.
#   A stale socket file needs no handling: the daemon takes over a dead one
#   and refuses a live one. The script waits up to 60 s
#   (SANDBOX_SOCKET_WAIT_SECS) for the socket and prints its path. Clients
#   reach the sandbox with `TRUSTY_DATA_DIR_OVERRIDE=<dir>/data`.
#   Teardown is kill-by-pid only. The child pid is written to <dir>/sandbox.pid.
#   On EXIT, INT or TERM, and under `--stop DIR`, the script signals that pid
#   after checking that its argv ends `serve --project <project>`. It sends
#   TERM, waits up to 10 s, sends KILL only if the argv check still holds, and
#   waits up to 5 s more. It reports success only when the process is dead. It
#   never uses pkill, killall, a name match or launchctl.
#   Output names variables and the paths this script chose; it prints a value
#   only for the names it pins or forwards.
#   Binary freshness (#10755): the script prints the binary's path and mtime.
#   A cargo build artifact older than the newest tcode source refuses
#   (scripts/lib/bin_fresh.sh); an installed binary gets a notice instead. The
#   ambient $CARGO_TARGET_DIR default is the likeliest stale one: the build
#   lease points cargo at a pool slot only in the build child. Sources: the
#   workspace crates `cargo tree -p trusty-code` names, under SANDBOX_SRC_ROOT
#   (default: this script's checkout); see bin_fresh.sh.
#   Content (#11793): tcode reads its agents from an installed bundle under
#   <config dir>/.trusty-mpm/content, and the sandbox HOME starts empty. Each
#   launch packages this checkout's content/ with scripts/package_content.sh
#   (tag content-v999.0.0-sandbox) into <dir>/content-build, copies the tarball
#   into the cache of the config dir the daemon resolves (<dir>/home, or
#   `config_dir` from <dir>/home/.trusty-tools/install.toml), and writes a
#   content-lock.toml with the sha256 this script computes from that tarball.
#   A missing content/, a failed packer or a cache resolving outside <dir>
#   refuses before the daemon starts. The real home's ~/.trusty-mpm/content is
#   never read: no path here is derived from $HOME.
#   --provider-key KEY (#12707, off by default): ONE provider key for a live
#   turn against a real model. tcode's default route is OpenRouter, so the
#   variable is OPENROUTER_API_KEY and it is the only one forwarded. KEY is a
#   key name of the caller's project vault, `<vault>/<key>`, or `secret://...`
#   (same forms as sandbox_assistants_ask.sh). The launcher starts, from the
#   caller's cwd (the checkout whose vault holds KEY) with the caller's env
#   minus OPENROUTER_API_KEY:
#     <tm> secrets exec --env OPENROUTER_API_KEY=KEY -- \
#          scripts/lib/sandbox_ta_exec.sh <dir> <env words> -- <bin> serve ...
#   `tm secrets exec` puts the value in the wrapper's environment, never on an
#   argv or in a file; the wrapper clears every other variable, sets the same
#   words `env -i` would, and execs the daemon. Output names the key and the
#   variable, never the value; a dry run reads no vault. An unknown key or a
#   locked or unreachable vault makes tm exit 1 before the daemon starts, and
#   the launcher exits 1. `tm` is $SANDBOX_TM_BIN or `tm` on PATH. The recorded
#   pid is tm's: TERM reaches the daemon through tm, a KILL would not. So
#   teardown first notes tm's children whose argv ends `serve --project
#   <project>` (tm forks the daemon into its own process group); a child
#   still alive when tm needs KILL, or after tm has died, gets KILL on its
#   whole group, before tm does.
#   TM_BIN (#12707, unset by default): an executable tm for the daemon's own
#   use. The launcher links <dir>/bin/tm to it and puts <dir>/bin first on the
#   daemon PATH; nothing else from TM_BIN's directory becomes reachable.
#   --with-memory (#12707 G2, off by default): a managed tcode session needs a
#   trusty-memory that answers `palace_info`. The launcher starts one with
#   scripts/sandbox_memory_daemon.sh --bin <memory bin> --dir <dir>/memory,
#   itself under `env -i PATH=/usr/bin:/bin:/usr/sbin:/sbin` (+ RUST_LOG and
#   FASTEMBED_CACHE_DIR when exported), so the memory's data dir, socket,
#   HOME and palaces are all under <dir>/memory and it inherits no caller
#   variable. Its output goes to <dir>/memory/launcher.log. The memory bin is
#   --memory-bin PATH, else the first trusty-memory on PATH outside a
#   `*/shims/*` dir. The daemon starts only once that socket answers a
#   JSON-RPC `tools/call palace_info` (any result or error) within the socket
#   wait; else the launcher stops the memory and refuses. A live memory
#   recorded in <dir>/memory/sandbox.pid refuses the launch. Teardown and
#   `--stop DIR` end the daemon first, then the memory through
#   `sandbox_memory_daemon.sh --stop <dir>/memory`: kill by its recorded pid,
#   only while that pid's argv holds <dir>/memory/bin/trusty-memory serve
#   --foreground. A <dir>/memory that is a symlink or resolves outside <dir>
#   refuses and signals nothing.
#
# Usage: scripts/sandbox_code_daemon.sh [--bin PATH] [--dir DIR]
#                                       [--project PATH] [--allow-stale]
#                                       [--provider-key KEY] [--dry-run]
#                                       [--with-memory [--memory-bin PATH]]
#        scripts/sandbox_code_daemon.sh --stop DIR
#   --bin PATH      the tcode binary (default: target/debug/tcode under
#                   $CARGO_TARGET_DIR, else `tcode` on PATH). A build-lease
#                   slot's binary is <slot>/debug/tcode
#   --allow-stale   run a build artifact older than its sources, with a warning
#   --dir DIR       an existing sandbox directory (default: a new `mktemp -d`);
#                   must not be, or resolve to, the real home
#   --project PATH  an existing project directory (default: <dir>/project)
#   --provider-key KEY  forward OPENROUTER_API_KEY read from vault key KEY
#                   through `tm secrets exec`; see above
#   --with-memory   start a sandbox trusty-memory under <dir>/memory and point
#                   the daemon's TRUSTY_MEMORY_SOCKET at it; see above
#   --memory-bin PATH  the trusty-memory binary for --with-memory
#   --dry-run       print the exact env and argv, then exit 0; starts nothing
#   TM_BIN=PATH     (env) put tm on the daemon PATH as <dir>/bin/tm
#   --stop DIR      stop the daemon recorded in DIR/sandbox.pid, then the
#                   memory recorded in DIR/memory/sandbox.pid
# Exit: the daemon's status; 1 on a refusal; 2 on a usage error.
#
# Test: scripts/sandbox_code_daemon_selftest.sh.
# Portability: bash 3.2 (macOS) and bash 5 (Linux).

# #7812: re-exec under bash when started from zsh (the harness shell).
if [ -z "${BASH_VERSION:-}" ]; then exec bash "$0" "$@"; fi
set -euo pipefail
# #11821 P6a: --projects-root / --config-dir, shared by every sandbox launcher.
# Builtins only: a selftest runs this launcher on a PATH with no dirname.
case "${BASH_SOURCE[0]}" in */*) SIP_DIR="${BASH_SOURCE[0]%/*}" ;; *) SIP_DIR=. ;; esac
# shellcheck source=scripts/lib/sandbox_install_paths.sh
. "$SIP_DIR/lib/sandbox_install_paths.sh"

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=scripts/lib/bin_fresh.sh
. "$SCRIPT_DIR/lib/bin_fresh.sh"

# Passed through from the caller only when exported — never a credential.
FORWARDED="RUST_LOG TCODE_MOCK_LLM TCODE_PERMISSION_MODE LANG LC_ALL TMPDIR"
SANDBOX_PATH="/usr/bin:/bin"
SOCKET_WAIT_SECS="${SANDBOX_SOCKET_WAIT_SECS:-60}"
# #11793: above any published tag, so a minimum-release check never refuses it.
CONTENT_VERSION="999.0.0-sandbox"
CONTENT_TAG="content-v$CONTENT_VERSION"

die() {
  echo "sandbox_code_daemon: refused: $*" >&2
  exit 1
}

usage() {
  echo "  install paths (#11821): [--projects-root PATH] [--config-dir PATH], inside --dir" >&2
  echo "usage: [TM_BIN=PATH] scripts/sandbox_code_daemon.sh [--bin PATH] [--dir DIR] [--project PATH] [--allow-stale] [--provider-key KEY] [--dry-run]" >&2
  echo "                                   [--with-memory [--memory-bin PATH]]" >&2
  echo "       scripts/sandbox_code_daemon.sh --stop DIR" >&2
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

# owned_pid PID PROJECT: succeeds only when PID is a plain pid above 1 and its
# argv ends with `serve --project PROJECT`.
owned_pid() {
  local pid="$1" project="$2" args
  case "$pid" in ''|*[!0-9]*) return 1 ;; esac
  [ "$pid" -gt 1 ] || return 1
  args="$(ps -p "$pid" -o command= 2>/dev/null || true)"
  [ -n "$args" ] || return 1
  case "$args" in *" serve --project $project") return 0 ;; *) return 1 ;; esac
}

# is_alive PID: a running process; a zombie awaiting its parent is dead.
is_alive() {
  local st
  kill -0 "$1" 2>/dev/null || return 1
  st="$(ps -p "$1" -o stat= 2>/dev/null || true)"
  case "$st" in ''|Z*) return 1 ;; *) return 0 ;; esac
}

# wait_dead PID TENTHS: poll for up to TENTHS tenths of a second.
wait_dead() {
  local i=0
  while [ "$i" -lt "$2" ]; do
    is_alive "$1" || return 0
    sleep 0.1
    i=$((i + 1))
  done
  ! is_alive "$1"
}

# owned_children PID PROJECT: PID's direct children whose argv ends
# `serve --project PROJECT`: under --provider-key, the daemon tm forked.
owned_children() {
  local c
  for c in $(ps -A -o pid= -o ppid= 2>/dev/null | awk -v p="$1" '$2 == p { print $1 }'); do
    if owned_pid "$c" "$2"; then echo "$c"; fi
  done
}

# kill_owned_group PID PROJECT: KILL PID's process group when PID leads it
# (as `tm secrets exec` makes its child), else PID; only while owned_pid holds.
kill_owned_group() {
  local pgid
  owned_pid "$1" "$2" || return 0
  pgid="$(ps -p "$1" -o pgid= 2>/dev/null | tr -d ' ' || true)"
  if [ "$pgid" = "$1" ]; then
    kill -KILL -- "-$1" 2>/dev/null || true
  else
    kill -KILL "$1" 2>/dev/null || true
  fi
}

# end_children PROJECT KIDS...: once tm is gone, give each KID 5 s, then KILL
# its group. Returns 0 only when every KID is dead.
end_children() {
  local project="$1" k rc=0
  shift
  for k in "$@"; do
    wait_dead "$k" 50 && continue
    kill_owned_group "$k" "$project"
    wait_dead "$k" 50 && continue
    echo "sandbox_code_daemon: daemon pid $k is still alive after KILL" >&2
    rc=1
  done
  return "$rc"
}

# terminate_owned PID PROJECT: TERM, wait 10 s, KILL only while owned_pid still
# holds, wait 5 s. Returns 0 only when PID and every owned child of PID are dead.
terminate_owned() {
  local pid="$1" project="$2" kids k
  is_alive "$pid" || return 0
  if ! owned_pid "$pid" "$project"; then
    echo "sandbox_code_daemon: refused: pid '$pid' is not a process whose argv ends 'serve --project $project'; nothing signalled" >&2
    return 1
  fi
  # #12707: under --provider-key PID is tm and the daemon its child. Noted
  # before the TERM: once tm dies the daemon is reparented and unfindable.
  kids="$(owned_children "$pid" "$project")"
  kill -TERM "$pid" 2>/dev/null || true
  # shellcheck disable=SC2086  # kids is a list of plain pids
  if wait_dead "$pid" 100; then end_children "$project" $kids; return; fi
  if owned_pid "$pid" "$project"; then
    # #12707: the daemon first, so no process keeps the key after tm.
    for k in $kids; do kill_owned_group "$k" "$project"; done
    kill -KILL "$pid" 2>/dev/null || true
    # shellcheck disable=SC2086  # kids is a list of plain pids
    if wait_dead "$pid" 50; then end_children "$project" $kids; return; fi
  fi
  echo "sandbox_code_daemon: pid $pid is still alive after TERM and KILL; sandbox.pid kept" >&2
  return 1
}

# stop_recorded DIR: terminate the pid in DIR/sandbox.pid.
stop_recorded() {
  local dir="$1" pid project
  [ -f "$dir/sandbox.pid" ] || { echo "sandbox_code_daemon: no $dir/sandbox.pid" >&2; return 1; }
  [ -f "$dir/sandbox.project" ] || { echo "sandbox_code_daemon: no $dir/sandbox.project; nothing signalled" >&2; return 1; }
  pid=""
  project=""
  read -r pid < "$dir/sandbox.pid" || true
  IFS= read -r project < "$dir/sandbox.project" || true
  case "$pid" in ''|*[!0-9]*) echo "sandbox_code_daemon: refused: pidfile holds '$pid', not a pid; nothing signalled" >&2; return 1 ;; esac
  [ "$pid" -gt 1 ] || { echo "sandbox_code_daemon: refused: pid '$pid'; nothing signalled" >&2; return 1; }
  if ! is_alive "$pid"; then
    rm -f "$dir/sandbox.pid"
    echo "sandbox_code_daemon: pid $pid already dead; removed sandbox.pid"
    return 0
  fi
  terminate_owned "$pid" "$project" || return 1
  rm -f "$dir/sandbox.pid"
  echo "sandbox_code_daemon: stopped pid $pid"
}

# --- #12707 G2: the sandbox trusty-memory under <dir>/memory (--with-memory).

# mem_live DIR: DIR/memory/sandbox.pid names a live process whose argv holds
# DIR/memory/bin/trusty-memory serve --foreground. Signals nothing.
mem_live() {
  local pid="" args
  [ -f "$1/memory/sandbox.pid" ] || return 1
  read -r pid < "$1/memory/sandbox.pid" || true
  case "$pid" in ''|*[!0-9]*) return 1 ;; esac
  [ "$pid" -gt 1 ] && is_alive "$pid" || return 1
  args="$(ps -p "$pid" -o command= 2>/dev/null || true)"
  case " $args " in *" $1/memory/bin/trusty-memory serve --foreground "*) return 0 ;; *) return 1 ;; esac
}

# stop_memory DIR: stop the memory recorded in DIR/memory/sandbox.pid through
# `sandbox_memory_daemon.sh --stop`, which signals only that pid and only while
# its argv names DIR/memory. DIR is physical. No pidfile: nothing to stop.
stop_memory() {
  local dir="$1" mdir="$1/memory"
  [ -e "$mdir" ] || [ -L "$mdir" ] || return 0
  if [ -L "$mdir" ]; then
    echo "sandbox_code_daemon: refused: $mdir is a symlink; no memory signalled" >&2
    return 1
  fi
  resolve "$mdir"
  if [ "$RESOLVED" != "$mdir" ]; then
    echo "sandbox_code_daemon: refused: $mdir resolves to '$RESOLVED', not inside $dir; no memory signalled" >&2
    return 1
  fi
  [ -f "$mdir/sandbox.pid" ] || return 0
  "${MEM_CMD[@]}" --stop "$mdir"
}

# probe_memory SOCKET: SOCKET answers a JSON-RPC `tools/call palace_info`
# (newline-framed, as trusty-common's uds client sends) with a result or error.
probe_memory() {
  python3 -I -c 'import json, socket, sys
s = socket.socket(socket.AF_UNIX)
s.settimeout(2)
s.connect(sys.argv[1])
req = {"jsonrpc": "2.0", "id": 1, "method": "tools/call",
       "params": {"name": "palace_info", "arguments": {"palace": "sandbox-readiness-probe"}}}
s.sendall((json.dumps(req) + "\n").encode())
s.shutdown(socket.SHUT_WR)
buf = b""
while b"\n" not in buf:
    part = s.recv(65536)
    if not part:
        break
    buf += part
r = json.loads(buf)
sys.exit(0 if r.get("jsonrpc") == "2.0" and ("result" in r or "error" in r) else 1)' "$1" 2>/dev/null
}

# sha256_of FILE: the lowercase hex sha256 of FILE.
sha256_of() {
  python3 -I -c 'import hashlib, sys; print(hashlib.sha256(open(sys.argv[1], "rb").read()).hexdigest())' "$1"
}

# in_sandbox PATH: PATH exists and resolves to <dir> or below it.
in_sandbox() {
  resolve "$1"
  [ -n "$RESOLVED" ] || return 1
  case "$RESOLVED" in "$SANDBOX"|"$SANDBOX"/*) return 0 ;; *) return 1 ;; esac
}

# install_content: #11793 — package content/ and pin it in the sandbox's
# content cache; any failure refuses before the daemon starts.
install_content() {
  local build="$SANDBOX/content-build" cache sum side p bundle="$CONTENT_TAG.tar.gz" rc=0
  sip_config_dir sandbox_code_daemon "$SANDBOX" || exit 1
  cache="$SIP_CONFIG_DIR/.trusty-mpm/content"
  # A symlink left in a reused --dir must not carry a write out of it.
  for p in "$build" "$SIP_CONFIG_DIR/.trusty-mpm" "$cache"; do
    [ ! -L "$p" ] || die "$p is a symlink; the sandbox must own its content paths"
  done
  mkdir -p "$build" "$cache"
  in_sandbox "$build" || die "$build resolves outside the sandbox dir"
  in_sandbox "$cache" || die "the content cache $cache resolves outside the sandbox dir"
  cache="$RESOLVED"
  rm -f "$cache/.$bundle.tmp" "$cache/.content-lock.toml.tmp"
  bash "$SCRIPT_DIR/package_content.sh" --version "$CONTENT_VERSION" --out-dir "$build" || rc=$?
  [ "$rc" -eq 0 ] || die "packaging $CONTENT_ROOT failed (scripts/package_content.sh exit $rc); no daemon started"
  sum="$(sha256_of "$build/$bundle")" || die "cannot hash $build/$bundle"
  side=""
  read -r side _ < "$build/$bundle.sha256" || true
  [ "$sum" = "$side" ] || die "$build/$bundle hashes to $sum, its sidecar says '$side'"
  cp "$build/$bundle" "$cache/.$bundle.tmp"
  [ "$(sha256_of "$cache/.$bundle.tmp")" = "$sum" ] || die "the copy of $bundle in $cache does not hash to $sum"
  mv -f "$cache/.$bundle.tmp" "$cache/$bundle"
  printf '# Written by scripts/sandbox_code_daemon.sh (#11793) from content/. Do not edit.\ntag = "%s"\nsha256 = "%s"\n' \
    "$CONTENT_TAG" "$sum" > "$cache/.content-lock.toml.tmp"
  mv -f "$cache/.content-lock.toml.tmp" "$cache/content-lock.toml"
  echo "sandbox_code_daemon: content: $CONTENT_TAG (sha256 $sum) installed in $cache"
}

BIN=""
DIR=""
PROJECT=""
STOP_DIR=""
DRY_RUN=0
ALLOW_STALE=0
PROVIDER_KEY_REF=""
WITH_MEMORY=0
MEM_BIN_ARG=""
# #12707: `tm secrets exec` derives the vault from the caller's checkout.
CALLER_CWD="$(pwd -P)"
while [ "$#" -gt 0 ]; do
  case "$1" in
    --bin) [ "$#" -ge 2 ] || usage; BIN="$2"; shift 2 ;;
    --dir) [ "$#" -ge 2 ] || usage; DIR="$2"; shift 2 ;;
    --project) [ "$#" -ge 2 ] || usage; PROJECT="$2"; shift 2 ;;
    --stop) [ "$#" -ge 2 ] || usage; STOP_DIR="$2"; shift 2 ;;
    --projects-root) [ "$#" -ge 2 ] || usage; SIP_PROJECTS="$2"; shift 2 ;;
    --config-dir) [ "$#" -ge 2 ] || usage; SIP_CONFIG="$2"; shift 2 ;;
    --dry-run) DRY_RUN=1; shift ;;
    --allow-stale) ALLOW_STALE=1; shift ;;
    --provider-key) [ "$#" -ge 2 ] || usage; PROVIDER_KEY_REF="$2"; shift 2 ;;
    --with-memory) WITH_MEMORY=1; shift ;;
    --memory-bin) [ "$#" -ge 2 ] || usage; MEM_BIN_ARG="$2"; shift 2 ;;
    -h|--help) usage ;;
    *) echo "sandbox_code_daemon: unknown argument: $1" >&2; usage ;;
  esac
done

# #12707 G2: the memory launcher runs under env -i too; it pins the memory's
# own env. Only the knobs it forwards pass, and only when exported.
MEM_PATH="/usr/bin:/bin:/usr/sbin:/sbin"
MEM_CMD=(env -i "PATH=$MEM_PATH")
for name in RUST_LOG FASTEMBED_CACHE_DIR; do
  case " $(compgen -e | tr '\n' ' ') " in *" $name "*) MEM_CMD+=("$name=${!name}") ;; esac
done
MEM_CMD+=("$BASH" "$SCRIPT_DIR/sandbox_memory_daemon.sh")

if [ -n "$STOP_DIR" ]; then
  resolve "$STOP_DIR"
  STOP_RESOLVED="$RESOLVED"
  [ -n "$STOP_RESOLVED" ] || die "--stop is not an existing directory: $STOP_DIR"
  STOP_RC=0
  # The daemon first: it is the memory's client. A memory alone (its launcher
  # died before the daemon started) is still stopped.
  if [ -f "$STOP_RESOLVED/sandbox.pid" ] || [ ! -f "$STOP_RESOLVED/memory/sandbox.pid" ]; then
    stop_recorded "$STOP_RESOLVED" || STOP_RC=1
  fi
  stop_memory "$STOP_RESOLVED" || STOP_RC=1
  exit "$STOP_RC"
fi

if [ -z "$BIN" ]; then
  if [ -n "${CARGO_TARGET_DIR:-}" ] && [ -x "$CARGO_TARGET_DIR/debug/tcode" ]; then
    BIN="$CARGO_TARGET_DIR/debug/tcode"
  else
    BIN="$(command -v tcode || true)"
  fi
  [ -n "$BIN" ] || die "no debug tcode under \$CARGO_TARGET_DIR and none on PATH; pass --bin"
fi
[ -x "$BIN" ] && [ -f "$BIN" ] || die "--bin is not an executable file: $BIN"
case "$BIN" in
  */*) BIN_DIR="${BIN%/*}"; [ -n "$BIN_DIR" ] || BIN_DIR=/ ;;
  *) BIN_DIR=. ;;
esac
resolve "$BIN_DIR"
[ -n "$RESOLVED" ] || die "cannot resolve the directory of --bin: $BIN"
BIN="$RESOLVED/${BIN##*/}"
# #10755: refuse a stale build artifact before anything is created.
bin_fresh_check sandbox_code_daemon "$BIN" "$ALLOW_STALE" "${SANDBOX_SRC_ROOT:-$SCRIPT_DIR/..}" trusty-code || exit 1

# #12707 G2: the trusty-memory binary for --with-memory, as an absolute path.
MEM_BIN=""
if [ "$WITH_MEMORY" -eq 1 ]; then
  MEM_BIN="$MEM_BIN_ARG"
  if [ -z "$MEM_BIN" ]; then
    # Not a version-manager shim: a shim needs its manager's env, which env -i removes.
    while IFS= read -r cand; do
      case "$cand" in */shims/*) continue ;; esac
      MEM_BIN="$cand"
      break
    done < <(type -ap trusty-memory || true)
    [ -n "$MEM_BIN" ] || die "--with-memory needs trusty-memory: pass --memory-bin or put it on PATH outside a shims dir"
  fi
  [ -x "$MEM_BIN" ] && [ -f "$MEM_BIN" ] || die "--memory-bin is not an executable file: $MEM_BIN"
  case "$MEM_BIN" in */*) mdir="${MEM_BIN%/*}"; [ -n "$mdir" ] || mdir=/ ;; *) mdir=. ;; esac
  resolve "$mdir"
  [ -n "$RESOLVED" ] || die "cannot resolve the directory of --memory-bin: $MEM_BIN"
  MEM_BIN="$RESOLVED/${MEM_BIN##*/}"
elif [ -n "$MEM_BIN_ARG" ]; then
  echo "sandbox_code_daemon: --memory-bin needs --with-memory" >&2
  usage
fi

# #12707: one provider key by vault key name; only the name is ever printed.
PROVIDER_KEY_NAME=OPENROUTER_API_KEY
VAULT_TM=""
if [ -n "$PROVIDER_KEY_REF" ]; then
  case "$PROVIDER_KEY_REF" in
    *[!A-Za-z0-9._/:-]*) die "--provider-key must be a key name, <vault>/<key> or secret://..., [A-Za-z0-9._/:-] only" ;;
    secret://?*) ;;
    */*) PROVIDER_KEY_REF="secret://$PROVIDER_KEY_REF" ;;
    *) ;;
  esac
  case "$PROVIDER_KEY_REF" in
    *[Ss][Ll][Aa][Cc][Kk]*|*[Gg][Mm][Aa][Ii][Ll]*|*[Gg][Oo][Oo][Gg][Ll][Ee]*|*[Nn][Oo][Tt][Ii][Oo][Nn]*|*[Dd][Rr][Ii][Vv][Ee]*)
      die "--provider-key names a connector credential (slack, gmail, google, notion, drive); only a model provider key is admitted" ;;
  esac
  VAULT_TM="${SANDBOX_TM_BIN:-$(command -v tm || true)}"
  [ -n "$VAULT_TM" ] && [ -x "$VAULT_TM" ] && [ -f "$VAULT_TM" ] || die "--provider-key needs the tm binary: set SANDBOX_TM_BIN or put tm on PATH"
  [ -x "$SCRIPT_DIR/lib/sandbox_ta_exec.sh" ] || die "no executable $SCRIPT_DIR/lib/sandbox_ta_exec.sh"
fi
# #12707: an explicit TM_BIN makes tm resolvable on the daemon PATH.
TM_TARGET=""
if [ -n "${TM_BIN:-}" ]; then
  [ -x "$TM_BIN" ] && [ -f "$TM_BIN" ] || die "TM_BIN is not an executable file: $TM_BIN"
  case "$TM_BIN" in */*) tdir="${TM_BIN%/*}"; [ -n "$tdir" ] || tdir=/ ;; *) tdir=. ;; esac
  resolve "$tdir"
  [ -n "$RESOLVED" ] || die "cannot resolve the directory of TM_BIN: $TM_BIN"
  TM_TARGET="$RESOLVED/${TM_BIN##*/}"
fi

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
  # /tmp, not $TMPDIR: the socket path must fit sun_path (macOS $TMPDIR is long).
  MADE="$(mktemp -d /tmp/tc-sandbox.XXXXXX)"
  resolve "$MADE"
  SANDBOX="$RESOLVED"
  [ -n "$SANDBOX" ] || die "could not create a sandbox directory"
fi

# #9161: the daemon loads the first `.env.local` found walking up from its cwd,
# <dir>/home. Walk the physical path, and cover <dir>/home/.env.local itself.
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

if [ -n "$PROJECT" ]; then
  resolve "$PROJECT"
  [ -n "$RESOLVED" ] || die "--project is not an existing directory: $PROJECT"
  PROJECT="$RESOLVED"
else
  PROJECT="$SANDBOX/project"
fi

SOCKET="$SANDBOX/data/trusty-code/trusty-code.sock"
if [ "${SANDBOX#<}" = "$SANDBOX" ] && [ "${#SOCKET}" -gt 103 ]; then
  die "the socket path $SOCKET is ${#SOCKET} bytes, over sun_path's 103; pick a shorter --dir (e.g. under /tmp)"
fi
# #12707 G2: unserved by default, so the turn recorder writes no palace.
MEM_SOCKET="$SANDBOX/no-memory-daemon.sock"
if [ "$WITH_MEMORY" -eq 1 ]; then
  MEM_SOCKET="$SANDBOX/memory/data/trusty-memory/trusty-memory.sock"
  # sandbox_memory_daemon.sh's own limit.
  if [ "${SANDBOX#<}" = "$SANDBOX" ] && [ "${#MEM_SOCKET}" -gt 100 ]; then
    die "the memory socket path $MEM_SOCKET is ${#MEM_SOCKET} bytes, over 100; pick a shorter --dir (e.g. under /tmp)"
  fi
fi

# The FORWARDED names the caller exported, as NAME=value words for env -i.
EXPORTED=" $(compgen -e | tr '\n' ' ') "
[ -z "$TM_TARGET" ] || SANDBOX_PATH="$SANDBOX/bin:$SANDBOX_PATH"
ENV_WORDS=("HOME=$SANDBOX/home" "PATH=$SANDBOX_PATH" "TRUSTY_SANDBOX=1"
  "TRUSTY_DATA_DIR_OVERRIDE=$SANDBOX/data"
  "TRUSTY_MEMORY_SOCKET=$MEM_SOCKET")
for name in $FORWARDED; do
  if [ "${EXPORTED#* "$name" }" != "$EXPORTED" ]; then
    ENV_WORDS+=("$name=${!name}")
  fi
done
ARGV=("$BIN" serve --project "$PROJECT")

echo "sandbox_code_daemon: sandbox dir: $SANDBOX"
echo "sandbox_code_daemon: socket: $SOCKET"
echo "sandbox_code_daemon: env -i:"
for w in "${ENV_WORDS[@]}"; do echo "  $w"; done
[ -z "$PROVIDER_KEY_REF" ] || echo "  $PROVIDER_KEY_NAME=<from vault key $PROVIDER_KEY_REF at launch; value not printed>"
echo "sandbox_code_daemon: argv: ${ARGV[*]}"
[ -z "$TM_TARGET" ] || echo "sandbox_code_daemon: tm: $SANDBOX/bin/tm -> $TM_TARGET"
if [ "$WITH_MEMORY" -eq 1 ]; then
  echo "sandbox_code_daemon: memory: ${MEM_CMD[*]} --bin $MEM_BIN --dir $SANDBOX/memory"
  echo "sandbox_code_daemon: memory socket: $MEM_SOCKET (the daemon starts once it answers palace_info)"
fi
if [ -n "$PROVIDER_KEY_REF" ]; then
  echo "sandbox_code_daemon: launch (from $CALLER_CWD): $VAULT_TM secrets exec --env $PROVIDER_KEY_NAME=<key> -- $SCRIPT_DIR/lib/sandbox_ta_exec.sh $SANDBOX <env words above> -- ${ARGV[*]}"
fi

# #11793: the bundle comes from this checkout's content/, never from a home.
resolve "$SCRIPT_DIR/.."
CONTENT_ROOT="$RESOLVED/content"
[ -d "$CONTENT_ROOT" ] || die "no content tree at $CONTENT_ROOT; the daemon needs a bundle packaged from this checkout's content/"
echo "sandbox_code_daemon: content: $CONTENT_ROOT, packaged as $CONTENT_TAG at launch"

# #11821 P6a: admit only install paths inside the sandbox dir.
sip_check sandbox_code_daemon "$SANDBOX" || exit 1
if [ "$DRY_RUN" -eq 1 ]; then
  echo "sandbox_code_daemon: dry run; nothing started"
  exit 0
fi
sip_write sandbox_code_daemon "$SANDBOX" || exit 1

mkdir -p "$SANDBOX/home" "$SANDBOX/data"
[ -d "$PROJECT" ] || mkdir -p "$PROJECT"
if [ -f "$SANDBOX/sandbox.pid" ] && [ -f "$SANDBOX/sandbox.project" ]; then
  prev=""
  prev_project=""
  read -r prev < "$SANDBOX/sandbox.pid" || true
  IFS= read -r prev_project < "$SANDBOX/sandbox.project" || true
  if is_alive "$prev" && owned_pid "$prev" "$prev_project"; then
    die "pid $prev is a running sandbox daemon of this dir; stop it with --stop $SANDBOX first"
  fi
fi
if [ "$WITH_MEMORY" -eq 1 ]; then
  [ ! -L "$SANDBOX/memory" ] || die "$SANDBOX/memory is a symlink; the sandbox must own its memory dir"
  if mem_live "$SANDBOX"; then
    die "$SANDBOX/memory/sandbox.pid names a running sandbox memory of this dir; stop it with --stop $SANDBOX first"
  fi
  mkdir -p "$SANDBOX/memory"
  resolve "$SANDBOX/memory"
  [ "$RESOLVED" = "$SANDBOX/memory" ] || die "$SANDBOX/memory resolves outside the sandbox dir"
  # Not live (above): stale. Gone now, so teardown never reads it as ours.
  rm -f "$SANDBOX/memory/sandbox.pid"
fi
install_content
# #12707: link tm into a bin dir the sandbox owns; a reused --dir must not
# carry the link out of it.
if [ -n "$TM_TARGET" ]; then
  [ ! -L "$SANDBOX/bin" ] || die "$SANDBOX/bin is a symlink; the sandbox must own its bin dir"
  mkdir -p "$SANDBOX/bin"
  in_sandbox "$SANDBOX/bin" || die "$SANDBOX/bin resolves outside the sandbox dir"
  { [ ! -e "$SANDBOX/bin/tm" ] || [ -L "$SANDBOX/bin/tm" ]; } || die "$SANDBOX/bin/tm exists and is not a symlink"
  ln -sfn "$TM_TARGET" "$SANDBOX/bin/tm"
fi
printf '%s\n' "$PROJECT" > "$SANDBOX/sandbox.project"

CHILD=""
MEM_LAUNCHER=""
# end_memory: #12707 G2 — stop the memory this run started, by the pid its
# launcher recorded. The launcher writes that pidfile just after it forks, so
# wait up to 5 s for it while the launcher lives.
# shellcheck disable=SC2329  # invoked by teardown
end_memory() {
  local i=0
  while [ "$i" -lt 50 ] && [ ! -f "$SANDBOX/memory/sandbox.pid" ] && is_alive "$MEM_LAUNCHER"; do
    sleep 0.1
    i=$((i + 1))
  done
  if stop_memory "$SANDBOX"; then
    wait "$MEM_LAUNCHER" 2>/dev/null || true
  fi
}
# teardown: end only the pids this script spawned, and only while their argv
# still names this sandbox. The pidfile goes only once the child is dead.
# shellcheck disable=SC2329  # invoked through the traps below
teardown() {
  local dead=1
  trap - EXIT INT TERM
  if [ -n "$CHILD" ] && terminate_owned "$CHILD" "$PROJECT"; then
    dead=0
    wait "$CHILD" 2>/dev/null || true
  fi
  if [ "$dead" -eq 0 ]; then rm -f "$SANDBOX/sandbox.pid"; fi
  [ -z "$MEM_LAUNCHER" ] || end_memory
}
trap teardown EXIT
trap 'teardown; exit 130' INT
trap 'teardown; exit 143' TERM

# #12707 G2: the memory first; the daemon starts only once it answers.
if [ "$WITH_MEMORY" -eq 1 ]; then
  mem_log="$SANDBOX/memory/launcher.log"
  "${MEM_CMD[@]}" --bin "$MEM_BIN" --dir "$SANDBOX/memory" > "$mem_log" 2>&1 &
  MEM_LAUNCHER=$!
  echo "sandbox_code_daemon: memory: started sandbox_memory_daemon.sh pid $MEM_LAUNCHER (log: $mem_log)"
  deadline=$((SECONDS + SOCKET_WAIT_SECS))
  mem_ready=0
  while [ "$SECONDS" -lt "$deadline" ] && is_alive "$MEM_LAUNCHER"; do
    if [ -S "$MEM_SOCKET" ] && probe_memory "$MEM_SOCKET"; then mem_ready=1; break; fi
    sleep 0.2
  done
  if [ "$mem_ready" -eq 0 ]; then
    tail -n 20 "$mem_log" | sed 's/^/  memory | /' >&2
    die "the sandbox trusty-memory did not answer palace_info on $MEM_SOCKET within ${SOCKET_WAIT_SECS}s; no daemon started"
  fi
  echo "sandbox_code_daemon: memory: answers palace_info on $MEM_SOCKET"
fi

cd "$SANDBOX/home"
if [ -n "$PROVIDER_KEY_REF" ]; then
  # #12707: tm puts the value in the wrapper's env; it is never on an argv.
  # env -u: tm must not take the caller's own key as a fallback source.
  (cd "$CALLER_CWD" && exec env -u "$PROVIDER_KEY_NAME" "$VAULT_TM" secrets exec --env "$PROVIDER_KEY_NAME=$PROVIDER_KEY_REF" -- \
    "$SCRIPT_DIR/lib/sandbox_ta_exec.sh" "$SANDBOX" "${ENV_WORDS[@]}" -- "${ARGV[@]}") &
else
  env -i "${ENV_WORDS[@]}" "${ARGV[@]}" &
fi
CHILD=$!
echo "$CHILD" > "$SANDBOX/sandbox.pid"
echo "sandbox_code_daemon: started pid $CHILD (stop with: scripts/sandbox_code_daemon.sh --stop $SANDBOX)"

# #6637: the socket is the daemon's only listener; its appearance is readiness.
waited=0
while [ "$waited" -lt $((SOCKET_WAIT_SECS * 5)) ] && [ ! -S "$SOCKET" ] && is_alive "$CHILD"; do
  sleep 0.2
  waited=$((waited + 1))
done
SERVED=0
if [ -S "$SOCKET" ]; then
  SERVED=1
  echo "sandbox_code_daemon: serving socket: $SOCKET"
elif is_alive "$CHILD"; then
  echo "sandbox_code_daemon: no socket at $SOCKET after ${SOCKET_WAIT_SECS}s; the daemon is not serving yet" >&2
else
  echo "sandbox_code_daemon: the daemon exited before binding $SOCKET" >&2
fi
STATUS=0
wait "$CHILD" || STATUS=$?
if [ -n "$PROVIDER_KEY_REF" ] && [ "$SERVED" -eq 0 ] && ! is_alive "$CHILD"; then
  # #12707: fail closed; tm's own message (no value) is above.
  echo "sandbox_code_daemon: refused: the vault did not supply $PROVIDER_KEY_NAME for key $PROVIDER_KEY_REF (unknown key, locked or unreachable vault), or the daemon exited at start; no daemon is serving" >&2
  [ "$STATUS" -ne 0 ] || STATUS=1
fi
exit "$STATUS"
