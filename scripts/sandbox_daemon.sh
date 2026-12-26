#!/usr/bin/env bash
#
# sandbox_daemon.sh — start an isolated `tm daemon --sandbox` for a live check
# (issue #9121).
#
# Why: a qa live-check hand-built a "sandbox" daemon with its own HOME and
#   port. It inherited TELEGRAM_BOT_TOKEN and polled the real Telegram bot
#   (TerminatedByOtherGetUpdates). A fresh HOME is not isolation: every
#   exported credential is inherited, and the Keychain belongs to the OS user,
#   not to HOME. This script is the one sanctioned way to start an isolated
#   daemon; hand-built `tm daemon` sandboxes are forbidden.
# What: validates, then runs, in the foreground:
#     env -i HOME=<dir>/home PATH=<caller's PATH> \
#            TRUSTY_DATA_DIR_OVERRIDE=<dir>/data \
#            TRUSTY_SANDBOX=1 TMUX_TMPDIR=<dir>/data/tmux \
#            [<FORWARDED names the caller has set>] \
#            <tm> daemon --sandbox
#   The five pinned names are always set; FORWARDED names (locale, terminal,
#   account name, temp dir, log filter) pass through only when the caller set
#   them. No other variable reaches the daemon. Both lists are a subset of the
#   daemon's own closed allowlist (`ENV_ALLOWLIST` and `LOCALE_CATEGORIES` in
#   crates/trusty-mpm/src/bin/tm/commands/daemon_sandbox.rs); keep them in step.
#   The daemon refuses on its own too: any variable outside that allowlist, a
#   missing data-dir override, or HOME equal to the password-database home.
#   The real home is read from the password database (dscl on macOS, getent
#   elsewhere), never from $HOME.
#   Working directory (#9161): the daemon runs with cwd <dir>/home. trusty-common
#   loads the first `.env.local` found walking up from the cwd
#   (`load_env_local_once`, crates/trusty-common/src/credentials/dotenv.rs), and
#   from a worktree that walk reaches the main checkout's `.env.local` (#2474).
#   The script therefore never runs the daemon from the caller's cwd, and
#   refuses when the physical <dir>/home or any ancestor holds a `.env.local`.
#   It does not rely on the daemon's sandbox latch to ignore that file.
#   TRUSTY_SANDBOX=1 (#9178) also tells that loader to read no `.env.local`,
#   project or $HOME tier, as a second layer behind the refusal above.
#   tmux (#9557): the daemon gets a tmux server of its own. TMUX_TMPDIR is
#   <dir>/data/tmux (mode 0700), so tmux's socket is
#   <dir>/data/tmux/tmux-<uid>/default, never the default /tmp/tmux-<uid>/default.
#   The daemon admits tmux only on a TMUX_TMPDIR inside its data dir
#   (crates/trusty-mpm/src/core/tmux_access.rs). The socket path must fit
#   sun_path, so a --dir whose socket path exceeds 103 bytes refuses; pick a
#   shorter --dir (e.g. under /tmp). Teardown (#10922): when the daemon exits,
#   the script runs `tmux -S <socket> kill-server` for every socket in
#   <dir>/data/tmux/tmux-<uid>/ (`default` and each per-workspace tm-ws-*
#   server), having first listed their server and live pane pids (a dead
#   pane's pid is skipped). It then sends TERM to those pids and every
#   descendant of the live panes (a `claude` survives kill-server's SIGHUP),
#   and KILL 3 s later. It never follows a symlink: a symlinked <dir>/data,
#   <dir>/data/tmux or tmux-<uid> (or one that resolves elsewhere) refuses the
#   tmux step with exit 1, and a symlinked socket entry is skipped. Then
#   (#12423) it stops the helpers the daemon spawned: every orphan (ppid 1)
#   holding a cwd, file or socket under <dir>/home or <dir>/data, each pid
#   named first (scripts/lib/sandbox_sweep.sh). A holder that is no orphan,
#   such as a shell cd'd into <dir>, is never signalled. The sweep runs only
#   in a <dir> holding the .trusty-sandbox marker this script writes at
#   start; --dir refuses /, the real home or an ancestor of it, $TMPDIR and
#   the system roots, so that marker never lands in one. Last it
#   confirms that no tmux server answers under that dir and that no process of
#   this user holds a cwd, an open file or a bound unix socket under <dir>
#   (/proc and /proc/net/unix on Linux, /usr/sbin/lsof on macOS); a survivor
#   is named on stderr and the exit becomes 1, and so does a survivor check
#   that could not run, naming the missing check. No tmux
#   call addresses any server but by -S path, and each runs under `env -i`, so
#   an inherited TMUX never reaches tmux. SIGINT, SIGTERM and SIGHUP are passed
#   to the daemon first.
#   Stopping the sandbox (#12226): stop it by its recorded pid, never with
#   `tm stop`, `tm restart` or pkill. The script prints
#   `sandbox_daemon: daemon pid: <pid>` and writes the pid to
#   <dir>/daemon.pid while the daemon runs; it removes that file once the
#   daemon is reaped. Stop the sandbox with Ctrl-C in the script's terminal,
#   or `kill -TERM "$(cat <dir>/daemon.pid)"`; either way the teardown above
#   runs. With --credential the recorded pid is `tm secrets exec`, which
#   forwards the signal to the daemon. A launcher that dies uncleanly
#   (#12519: SIGKILL, a closed terminal) runs no teardown, and the daemon and
#   the trusty-memory daemon holding <dir>/data run on as orphans. Run
#   `scripts/sandbox_daemon.sh --stop --dir <dir>` then: it runs the same
#   teardown on that marked <dir> and starts nothing. It refuses while the
#   launcher still runs: the launcher records itself as pid@start in
#   <dir>/launcher.pid and removes that file on a clean exit, and --stop also
#   refuses while the recorded daemon has a live parent. Stop a live launcher
#   by its pid.
#   WARNING: a `tm stop` older than the
#   #12226 fix stops every trusty-mpm daemon on the host, the operator's real
#   daemon included, whatever env it runs under.
#   Socket (#6288): every tm client reaches the daemon over its Unix socket,
#   <dir>/data/trusty-mpm/trusty-mpm.sock; the script prints that path and the
#   TRUSTY_MPM_SOCKET pin a client uses to reach this sandbox. A --dir whose
#   socket path exceeds 103 bytes refuses, as for tmux. #6288 S3a: the daemon
#   binds no TCP port, so no TRUSTY_MPM_ADDR is passed and --port is ignored.
#   Claude config dir (#13351): the printed client line pins
#   CLAUDE_CONFIG_DIR=<config base>/.trusty-tools/trusty-mpm/claude-config, the
#   dir the daemon's managed spawn uses (<config base> is <dir>/home, or the
#   install.toml config_dir inside <dir>), as a physical path. A client that keeps the caller's
#   live CLAUDE_CONFIG_DIR is still held inside <dir> by tm itself
#   (`SandboxScope`, crates/trusty-mpm/src/core/launch_home.rs): no launch
#   resolves, or the #12077 settings migration rewrites, a user tier outside it.
#   The daemon gets no CLAUDE_CONFIG_DIR: it is not on its allowlist.
#   Output names variables and the paths this script chose; it never prints a
#   value it inherited.
#   Binary freshness (#10755): the script prints the binary's path and mtime.
#   A cargo build artifact older than the newest tm source refuses
#   (scripts/lib/bin_fresh.sh); an installed binary gets a notice instead.
#   Sources: the workspace crates `cargo tree -p trusty-mpm` names, plus
#   crates/trusty-mpm/examples/issue-state (include_str!), under
#   SANDBOX_SRC_ROOT (default: this script's checkout); see bin_fresh.sh.
#   Credential (#10721): `--credential NAME=<ref>` hands the daemon ONE
#   provider key by vault reference. NAME must be ANTHROPIC_API_KEY or
#   OPENROUTER_API_KEY; any other name, or a malformed pair, refuses before
#   anything is created or started. The script then runs, from the caller's
#   cwd (the project checkout whose vault the reference names) and with the
#   caller's environment:
#     <tm> secrets exec --env NAME=<ref> -- \
#          scripts/lib/sandbox_exec.sh <dir> <tm> NAME
#   `tm secrets exec` resolves the reference into NAME, never onto an argv,
#   and exits 1 running nothing when it does not resolve. The wrapper clears
#   every exported name but PATH, NAME and FORWARDED, sets the pinned names,
#   and execs `<tm> daemon --sandbox --sandbox-credential NAME`; the daemon
#   reads NAME once and removes it from its environment. Without
#   --credential nothing changes: `env -i` as above, no credential.
#   Residual risk (Architect ruling Q3, accepted): until the daemon removes
#   NAME, a process of the same user can read it with `ps eww`.
#
# Usage: scripts/sandbox_daemon.sh [--bin PATH] [--port N] [--dir DIR]
#                                  [--credential NAME=<ref>]
#                                  [--allow-stale] [--dry-run]
#                                  [--projects-root PATH] [--config-dir PATH]
#        scripts/sandbox_daemon.sh --stop --dir DIR
#   --bin PATH  the tm binary (default: `tm` on PATH; a mise shim there is
#               replaced by `mise which tm`, else the next non-shim tm on
#               PATH, #11804). A build-lease slot's
#               binary is <slot>/debug/tm; the lease prints <slot> on stderr
#   --allow-stale  run a build artifact older than its sources, with a warning
#   --port N    ignored, with a notice (#6288 S3a: the daemon binds no TCP
#               port); accepted so an older invocation still starts
#   --dir DIR   an existing sandbox directory (default: a new `mktemp -d`);
#               must not be, or resolve to, the real home, nor sit under a
#               `.env.local`
#   --credential NAME=<ref>  admit one provider key, resolved from <ref> by
#               `tm secrets exec` (#10721); the ref is never printed
#   --dry-run   validate and print what would run; create and start nothing
#   --stop      (#12519) tear down the marked --dir a dead launcher left:
#               tmux servers, then every orphan holding <dir>/home or
#               <dir>/data (the tm daemon and its trusty-memory daemon)
#   --projects-root PATH, --config-dir PATH  move the sandbox's install paths
#               (#11821): written to <dir>/home/.trusty-tools/install.toml;
#               each must be absolute and inside --dir, which they require.
#               Without them, an existing install.toml there must name only
#               paths inside <dir>. scripts/lib/sandbox_install_paths.sh.
# Exit: the daemon's status; 1 on a refusal, or when teardown leaves a process
#   under <dir>, refuses a symlinked socket dir, or cannot run its survivor
#   check, after a clean daemon exit; 2 on a usage error.
#
# Test: scripts/sandbox_daemon_selftest.sh.
# Portability: bash 3.2 (macOS) and bash 5 (Linux).

# #7812: re-exec under bash when started from zsh (the harness shell).
if [ -z "${BASH_VERSION:-}" ]; then exec bash "$0" "$@"; fi
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=scripts/lib/bin_fresh.sh
. "$SCRIPT_DIR/lib/bin_fresh.sh"
# shellcheck source=scripts/lib/sandbox_install_paths.sh
. "$SCRIPT_DIR/lib/sandbox_install_paths.sh"
# shellcheck source=scripts/lib/sandbox_sweep.sh
. "$SCRIPT_DIR/lib/sandbox_sweep.sh"
# #12423: shared helper sweep; SBX_ME is read by the lib.
# shellcheck disable=SC2034  # read by scripts/lib/sandbox_sweep.sh
SBX_ME="sandbox_daemon"

# Always set by this script. Keep in step with the exec below.
# #9178: TRUSTY_SANDBOX=1 stops trusty-common loading any `.env.local`.
# #9557: TMUX_TMPDIR gives the daemon its own tmux server.
# #6288 S3a: TRUSTY_MPM_ADDR left with the daemon's TCP bind.
PINNED="HOME PATH TRUSTY_DATA_DIR_OVERRIDE TRUSTY_SANDBOX TMUX_TMPDIR"
# Passed through from the caller only when set — never a credential.
FORWARDED="LANG LC_ALL LC_COLLATE LC_CTYPE LC_MESSAGES LC_MONETARY LC_NUMERIC LC_TIME \
LC_ADDRESS LC_IDENTIFICATION LC_MEASUREMENT LC_NAME LC_PAPER LC_TELEPHONE \
LOGNAME RUST_LOG SHELL TERM TMPDIR USER"

die() {
  echo "sandbox_daemon: refused: $*" >&2
  exit 1
}

usage() {
  echo "usage: scripts/sandbox_daemon.sh [--bin PATH] [--port N] [--dir DIR] [--credential NAME=<ref>] [--allow-stale] [--dry-run]" >&2
  echo "                                   [--projects-root PATH] [--config-dir PATH]" >&2
  echo "       scripts/sandbox_daemon.sh --stop --dir DIR" >&2
  exit 2
}

# real_home: the password-database home for this uid; empty when unknown.
real_home() {
  local user
  user="$(id -un)"
  case "$(uname -s)" in
    Darwin) dscl . -read "/Users/$user" NFSHomeDirectory 2>/dev/null | awk '{print $2}' ;;
    *) getent passwd "$(id -u)" 2>/dev/null | cut -d: -f6 ;;
  esac
}

# resolve DIR: the physical path of an existing directory; empty when absent.
resolve() {
  (cd "$1" 2>/dev/null && pwd -P) || true
}

BIN=""
DIR=""
DRY_RUN=0
STOP=0
ALLOW_STALE=0
CRED_SPEC=""
# #10721: `tm secrets exec` derives the vault from the caller's checkout.
CALLER_CWD="$(pwd -P)"
while [ "$#" -gt 0 ]; do
  case "$1" in
    --bin) [ "$#" -ge 2 ] || usage; BIN="$2"; shift 2 ;;
    # #6288 S3a: accepted and ignored; the daemon binds no TCP port.
    --port)
      [ "$#" -ge 2 ] || usage
      echo "sandbox_daemon: --port is ignored: the daemon binds no TCP port (#6288)" >&2
      shift 2 ;;
    --dir) [ "$#" -ge 2 ] || usage; DIR="$2"; shift 2 ;;
    # #10721: one provider key by vault reference; validated below.
    --credential)
      [ "$#" -ge 2 ] || usage
      [ -z "$CRED_SPEC" ] || die "--credential may be given once"
      CRED_SPEC="$2"; shift 2 ;;
    --dry-run) DRY_RUN=1; shift ;;
    # #12519: teardown only, for a <dir> whose launcher died uncleanly.
    --stop) STOP=1; shift ;;
    --allow-stale) ALLOW_STALE=1; shift ;;
    # #11821 P6a: validated by sip_check once the sandbox dir is known.
    --projects-root) [ "$#" -ge 2 ] || usage; SIP_PROJECTS="$2"; shift 2 ;;
    --config-dir) [ "$#" -ge 2 ] || usage; SIP_CONFIG="$2"; shift 2 ;;
    -h|--help) usage ;;
    *) echo "sandbox_daemon: unknown argument: $1" >&2; usage ;;
  esac
done

# #10721: refuse a bad --credential before anything is created or started.
# Only NAME is ever printed; the ref stays out of every message.
CRED_NAME=""
CRED_REF=""
if [ -n "$CRED_SPEC" ]; then
  case "$CRED_SPEC" in
    *=*) CRED_NAME="${CRED_SPEC%%=*}"; CRED_REF="${CRED_SPEC#*=}" ;;
    *) die "--credential takes NAME=<ref>" ;;
  esac
  # Keep in step with SANDBOX_CREDENTIAL_NAMES in secret_source.rs.
  case "$CRED_NAME" in
    ANTHROPIC_API_KEY|OPENROUTER_API_KEY) ;;
    *) die "--credential name not allowed (allowed: ANTHROPIC_API_KEY, OPENROUTER_API_KEY)" ;;
  esac
  [ -n "$CRED_REF" ] || die "--credential $CRED_NAME has an empty reference"
fi

# is_mise_shim PATH: 0 when PATH is a mise shim, a link to a binary named
# `mise` or an entry of a `.../mise/shims` directory.
is_mise_shim() {
  local t
  case "$1" in */mise/shims/*) return 0 ;; esac
  [ -L "$1" ] || return 1
  t="$(readlink "$1")" || return 1
  [ "${t##*/}" = mise ]
}

# mise_real_tm SHIM: the real tm a mise shim stands for, on stdout. First
# `mise which tm`, run here with the caller's env and cwd, outside the
# sandbox; only its stdout (a path) is read. Then the first non-shim `tm` on
# PATH, the binary the shim itself falls back to. Returns 1 when neither names one.
mise_real_tm() {
  local mise p t dir
  local -a dirs
  mise="$(command -v mise || true)"
  if [ -z "$mise" ] && [ -L "$1" ]; then
    t="$(readlink "$1")"
    case "$t" in /*) mise="$t" ;; *) mise="${1%/*}/$t" ;; esac
  fi
  if [ -n "$mise" ]; then
    p="$("$mise" which tm </dev/null 2>/dev/null || true)"
    if [ -n "$p" ] && [ -f "$p" ] && [ -x "$p" ] && ! is_mise_shim "$p"; then
      echo "sandbox_daemon: tm on PATH is a mise shim ($1); using \`mise which tm\`: $p" >&2
      printf '%s\n' "$p"
      return 0
    fi
  fi
  IFS=: read -r -a dirs <<< "$PATH"
  for dir in ${dirs[@]+"${dirs[@]}"}; do
    p="${dir:-.}/tm"
    if [ -f "$p" ] && [ -x "$p" ] && ! is_mise_shim "$p"; then
      echo "sandbox_daemon: tm on PATH is a mise shim ($1); using the next tm on PATH: $p" >&2
      printf '%s\n' "$p"
      return 0
    fi
  done
  return 1
}

# #12519: --stop starts nothing, so it needs no binary; it needs the marked dir.
if [ "$STOP" -eq 1 ]; then
  [ -n "$DIR" ] || die "--stop needs --dir"
  [ "$DRY_RUN" -eq 0 ] && [ -z "$CRED_SPEC" ] || die "--stop takes only --dir"
  BIN="${BIN:-$(command -v tm || true)}"
  BIN="${BIN:-/usr/bin/true}"
  ALLOW_STALE=1
fi
if [ -z "$BIN" ]; then
  BIN="$(command -v tm || true)"
  [ -n "$BIN" ] || die "no tm binary on PATH; pass --bin"
  # #11804: a mise shim re-adds __MISE_* names, which the daemon refuses; launch the real tm.
  if is_mise_shim "$BIN"; then
    BIN="$(mise_real_tm "$BIN")" \
      || die "tm on PATH is a mise shim and neither \`mise which tm\` nor PATH names a real tm; pass --bin"
  fi
fi
[ -x "$BIN" ] || die "--bin is not an executable file: $BIN"
# Absolute, so a relative --bin still names the same file from the sandbox cwd.
BIN_DIR="$(resolve "$(dirname "$BIN")")"
[ -n "$BIN_DIR" ] || die "cannot resolve the directory of --bin: $BIN"
BIN="$BIN_DIR/$(basename "$BIN")"
# #10755: refuse a stale build artifact before anything is created.
# examples/issue-state is compiled in by include_str! outside src/.
[ "$STOP" -eq 1 ] || bin_fresh_check sandbox_daemon "$BIN" "$ALLOW_STALE" \
  "${SANDBOX_SRC_ROOT:-$SCRIPT_DIR/..}" trusty-mpm crates/trusty-mpm/examples/issue-state || exit 1

REAL_HOME="$(real_home)"
[ -n "$REAL_HOME" ] || die "the password database names no home for this user"
REAL_HOME_RESOLVED="$(resolve "$REAL_HOME")"
[ -n "$REAL_HOME_RESOLVED" ] || REAL_HOME_RESOLVED="$REAL_HOME"

if [ -n "$DIR" ]; then
  SANDBOX="$(resolve "$DIR")"
  [ -n "$SANDBOX" ] || die "--dir is not an existing directory: $DIR"
  [ "$SANDBOX" != "$REAL_HOME_RESOLVED" ] || die "--dir resolves to the real home"
  # #12423: teardown sweeps <dir>, so a broad one refuses up front.
  if why="$(sbx_broad "$SANDBOX")"; then die "--dir: $why"; fi
  if [ -d "$SANDBOX/home" ] && [ "$(resolve "$SANDBOX/home")" = "$REAL_HOME_RESOLVED" ]; then
    die "<dir>/home resolves to the real home"
  fi
elif [ "$DRY_RUN" -eq 1 ]; then
  SANDBOX="<new mktemp -d>"
else
  SANDBOX="$(resolve "$(mktemp -d "${TMPDIR:-/tmp}/tm-sandbox.XXXXXX")")"
  [ -n "$SANDBOX" ] || die "could not create a sandbox directory"
fi

# #9161: the daemon's cwd is <dir>/home, and `current_dir()` is the physical
# path, so the walk starts at the physical <dir>/home (a symlinked home must
# not escape the check) and covers <dir>/home/.env.local itself. It climbs to
# /, past every boundary the loader stops at, so it covers the loader's reach.
# Only an absent <dir>/home (mkdir creates it below) starts the walk at <dir>.
# `${anc%/*}`, not `$(dirname)`: command substitution strips a trailing newline
# from a directory name and would skip that directory.
if [ "${SANDBOX#<}" = "$SANDBOX" ]; then
  if [ -e "$SANDBOX/home" ] || [ -L "$SANDBOX/home" ]; then
    anc="$(resolve "$SANDBOX/home")"
    [ -n "$anc" ] || die "cannot resolve <dir>/home: $SANDBOX/home"
    # `$(resolve)` strips a trailing newline, so the result can name another dir.
    [ "$anc" -ef "$SANDBOX/home" ] || die "cannot resolve <dir>/home: $SANDBOX/home"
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

# #11821 P6a: admit only install paths inside the sandbox dir.
sip_check sandbox_daemon "$SANDBOX" || exit 1

# #9557: the sandbox's own tmux socket directory and socket.
TMUX_DIR="$SANDBOX/data/tmux"
SOCK="$TMUX_DIR/tmux-$(id -u)/default"
if [ "${SANDBOX#<}" = "$SANDBOX" ] && [ "${#SOCK}" -gt 103 ]; then
  die "the tmux socket path is ${#SOCK} bytes, over the 103-byte sun_path limit: $SOCK; pick a shorter --dir"
fi
# #6288: the daemon socket every tm client dials, as
# trusty_common::daemon_socket_path("trusty-mpm") derives it under
# TRUSTY_DATA_DIR_OVERRIDE. It is longer than the tmux socket, so it is
# checked against sun_path too: the daemon would refuse to bind it.
DAEMON_SOCK="$SANDBOX/data/trusty-mpm/trusty-mpm.sock"
if [ "${SANDBOX#<}" = "$SANDBOX" ] && [ "${#DAEMON_SOCK}" -gt 103 ]; then
  die "the daemon socket path is ${#DAEMON_SOCK} bytes, over the 103-byte sun_path limit: $DAEMON_SOCK; pick a shorter --dir"
fi

# The FORWARDED names the caller exported, as NAME=value words for env -i.
# `compgen -e` lists exported names only: bash itself sets SHELL and TERM as
# plain shell variables, which the caller never passed. Values are read by
# indirect expansion and passed straight to exec; only names are printed.
EXPORTED=" $(compgen -e | tr '\n' ' ') "
PASSED_NAMES="$PINNED"
EXTRA=()
for name in $FORWARDED; do
  if [ "${EXPORTED#* "$name" }" != "$EXPORTED" ]; then
    EXTRA+=("$name=${!name}")
    PASSED_NAMES="$PASSED_NAMES $name"
  fi
done

[ -z "$CRED_NAME" ] || PASSED_NAMES="$PASSED_NAMES $CRED_NAME"

# #13351: the sandbox's own Claude config dir, the one the daemon's managed
# spawn resolves under HOME=<dir>/home (its install.toml config_dir, else
# <dir>/home). The client line pins CLAUDE_CONFIG_DIR to it, so a client never
# carries the caller's live claude-config into the sandbox. sip_check admitted
# only an install.toml whose paths sit inside <dir>.
CLAUDE_CFG_BASE="$SANDBOX/home"
if [ -n "$SIP_CONFIG" ]; then
  CLAUDE_CFG_BASE="$SIP_CONFIG"
elif [ "${SANDBOX#<}" = "$SANDBOX" ] && [ -f "$SANDBOX/home/.trusty-tools/install.toml" ]; then
  sip_config_dir sandbox_daemon "$SANDBOX" || exit 1
  CLAUDE_CFG_BASE="$SIP_CONFIG_DIR"
fi
# #13351: physical, as $SANDBOX is (`resolve`), so a /tmp or $TMPDIR value,
# a symlink on macOS, compares equal. realpath as sip_check's own test uses it,
# which also resolves a config dir sip_write has not created yet. python3 is
# present: sip_check needed it to admit either value.
if [ "$CLAUDE_CFG_BASE" != "$SANDBOX/home" ]; then
  CLAUDE_CFG_BASE="$(python3 -I -c 'import os, sys; print(os.path.realpath(sys.argv[1]))' "$CLAUDE_CFG_BASE")" \
    || die "cannot resolve the sandbox Claude config base: $CLAUDE_CFG_BASE"
fi
CLAUDE_CFG="$CLAUDE_CFG_BASE/.trusty-tools/trusty-mpm/claude-config"
case "$CLAUDE_CFG" in
  "$SANDBOX"/*) ;;
  *) die "the sandbox Claude config dir is outside --dir: $CLAUDE_CFG" ;;
esac

# #12519: --stop runs the teardown below on the marked <dir> and exits.
if [ "$STOP" -eq 1 ]; then
  sbx_marked "$SANDBOX" sandbox_daemon || die "--stop: $SANDBOX has no sandbox marker; nothing signalled"
  # #12519: key on the launcher itself, pid@start, so a reused pid never reads
  # as live and an absent or dead daemon.pid never hides a live launcher.
  LAUNCHER_TOK="$(cat "$SANDBOX/launcher.pid" 2>/dev/null || true)"
  case "$LAUNCHER_TOK" in [0-9]*@?*) ;; *) LAUNCHER_TOK="" ;; esac
  if [ -n "$LAUNCHER_TOK" ] && sbx_same "$LAUNCHER_TOK"; then
    die "--stop: launcher pid ${LAUNCHER_TOK%%@*} still runs; stop it with kill -TERM ${LAUNCHER_TOK%%@*}"
  fi
  OLD_PID="$(cat "$SANDBOX/daemon.pid" 2>/dev/null || true)"
  case "$OLD_PID" in ''|*[!0-9]*) OLD_PID="" ;; esac
  if [ -n "$OLD_PID" ] && kill -0 "$OLD_PID" 2>/dev/null \
    && [ "$(ps -p "$OLD_PID" -o ppid= 2>/dev/null | tr -d ' ')" != 1 ]; then
    die "--stop: daemon pid $OLD_PID still has its launcher; stop it with kill -TERM $OLD_PID"
  fi
fi

# #12519: --stop prints, creates and starts nothing.
if [ "$STOP" -eq 0 ]; then
  echo "sandbox_daemon: sandbox dir: $SANDBOX"
  echo "sandbox_daemon: daemon socket: $DAEMON_SOCK"
  # #11077: the sandbox flag and data override make `tm launch`/`tm connect`
  # write their launch files under $SANDBOX/home, not the caller's home.
  # #13351: CLAUDE_CONFIG_DIR pins the client's Claude config dir inside <dir>.
  echo "sandbox_daemon: client: TRUSTY_SANDBOX=1 TRUSTY_DATA_DIR_OVERRIDE=$SANDBOX/data TRUSTY_MPM_SOCKET=$DAEMON_SOCK CLAUDE_CONFIG_DIR=$CLAUDE_CFG tm <command>"
  echo "sandbox_daemon: claude config dir: $CLAUDE_CFG"
  echo "sandbox_daemon: variables passed (names only): $PASSED_NAMES"
  echo "sandbox_daemon: working directory: $SANDBOX/home"
  echo "sandbox_daemon: tmux socket: $SOCK"
  if [ -z "$CRED_NAME" ]; then
    echo "sandbox_daemon: command: env -i $PASSED_NAMES $BIN daemon --sandbox"
  else
    echo "sandbox_daemon: credential: $CRED_NAME, by vault reference (not shown)"
    echo "sandbox_daemon: command: $BIN secrets exec --env $CRED_NAME=<ref> -- $SCRIPT_DIR/lib/sandbox_exec.sh $SANDBOX $BIN $CRED_NAME"
  fi

  if [ "$DRY_RUN" -eq 1 ]; then
    echo "sandbox_daemon: dry run; nothing started"
    exit 0
  fi

  mkdir -p "$SANDBOX/home" "$SANDBOX/data"
  sip_write sandbox_daemon "$SANDBOX" || exit 1
  # #12423: the marker teardown requires before it sweeps <dir>.
  sbx_mark "$SANDBOX" sandbox_daemon || die "cannot write the sandbox marker in $SANDBOX"
  # #12519: this launcher's identity, read by --stop; removed on a clean exit.
  sbx_stamped "$$" | tr -d ' ' > "$SANDBOX/launcher.pid" \
    || die "cannot record the launcher in $SANDBOX/launcher.pid"
  # #9161: never the caller's cwd; see the Working directory note in the header.
  # CDPATH stays set: the path is absolute, and CDPATH never rewrites one.
  cd "$SANDBOX/home" || die "cannot enter <dir>/home: $SANDBOX/home"
  # #9557: 0700, since the daemon refuses a socket dir others can write.
  { mkdir -p "$TMUX_DIR" && chmod 700 "$TMUX_DIR"; } || die "cannot create the tmux socket dir: $TMUX_DIR"
fi

# sbx_tmux ARGS...: tmux with no inherited TMUX; callers always pass -S.
sbx_tmux() { env -i PATH="$PATH" tmux "$@"; }

# #12423: sbx_descendants, sbx_held_under and sbx_sweep come from
# scripts/lib/sandbox_sweep.sh, shared with sandbox_secrets_console.sh.

# tmux_dir_ok DIR: 0 when DIR is absent, or when no component from
# <dir>/data down is a symlink and DIR resolves to itself. #10922: teardown
# must never reach a socket outside the sandbox, such as /tmp/tmux-<uid>.
tmux_dir_ok() {
  local c
  for c in "$SANDBOX/data" "$TMUX_DIR" "$1"; do
    [ ! -L "$c" ] || return 1
  done
  [ -e "$1" ] || return 0
  [ "$(cd "$1" 2>/dev/null && pwd -P)" = "$1" ]
}

# teardown: stop every tmux server under the sandbox's socket dir, then the
# processes they ran, then confirm nothing is left. Returns 1 on a survivor,
# a refused socket dir, or a survivor check that could not run.
# #10922: managed sessions run on per-workspace servers (tm-ws-*) beside
# `default`, and `claude` outlives the SIGHUP kill-server sends its pane.
teardown() {
  local dir s tracked="" panes="" pid sp pp dead survivors="" i held failed=0
  local -a sockets=()
  dir="${SOCK%/*}"
  # Off <dir>, so this script is not counted as a survivor.
  cd / || true
  if ! tmux_dir_ok "$dir"; then
    echo "sandbox_daemon: teardown refused the tmux socket dir: $dir has a symlinked component; no tmux server was stopped" >&2
    failed=1
  elif command -v tmux >/dev/null 2>&1; then
    # A symlinked entry is skipped: -S would follow it out of the sandbox.
    for s in "$dir"/*; do
      if [ -L "$s" ]; then
        echo "sandbox_daemon: teardown skipped a symlinked socket entry: $s" >&2
      elif [ -S "$s" ]; then
        sockets+=("$s")
      fi
    done
    for s in ${sockets[@]+"${sockets[@]}"}; do
      # A dead pane's pid may already belong to another process; skip it.
      while read -r sp pp dead; do
        [ -n "$sp" ] || continue
        tracked="$tracked $sp"
        [ "$dead" = 1 ] || panes="$panes $pp"
      done <<< "$(sbx_tmux -S "$s" list-panes -a -F '#{pid} #{pane_pid} #{pane_dead}' 2>/dev/null || true)"
    done
    # shellcheck disable=SC2086  # $panes is a word list of pids
    [ -z "${panes// /}" ] || tracked="$tracked $panes $(sbx_descendants $panes)"
    for s in ${sockets[@]+"${sockets[@]}"}; do sbx_tmux -S "$s" kill-server >/dev/null 2>&1 || true; done
  fi
  # TERM what kill-server left, 3 s, then KILL, 2 s.
  for pid in $tracked; do kill -TERM "$pid" 2>/dev/null || true; done
  for i in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15; do
    survivors=""
    for pid in $tracked; do kill -0 "$pid" 2>/dev/null && survivors="$survivors $pid"; done
    [ -n "$survivors" ] || break
    [ "$i" -ne 15 ] || break
    [ "$i" -ne 10 ] || for pid in $survivors; do kill -KILL "$pid" 2>/dev/null || true; done
    sleep 0.3
  done
  # #12423: the daemon is reaped, so the helpers it spawned are orphans
  # (ppid 1); stop those holding <dir>/home or <dir>/data, in a <dir> this
  # script marked. The confirm below names the rest.
  sbx_sweep "$SANDBOX" "" sandbox_daemon || true
  # Confirm: no server answers under <dir>, and no process of this user holds
  # a cwd, an open file or a bound socket under <dir>.
  for s in ${sockets[@]+"${sockets[@]}"}; do
    sbx_tmux -S "$s" list-sessions >/dev/null 2>&1 && survivors="$survivors tmux:$s"
  done
  if held="$(sbx_held_under "$SANDBOX")"; then
    for pid in $held; do
      [ "$pid" != "$$" ] || continue
      case " $survivors " in *" $pid "*) ;; *) survivors="$survivors $pid" ;; esac
    done
  else
    failed=1
  fi
  if [ -n "${survivors// /}" ]; then
    echo "sandbox_daemon: teardown left processes under $SANDBOX:$survivors" >&2
    return 1
  fi
  return "$failed"
}

# #12519: a dead launcher's <dir>: teardown only, then exit.
if [ "$STOP" -eq 1 ]; then
  echo "sandbox_daemon: --stop: tearing down $SANDBOX"
  STATUS=0
  teardown || STATUS=1
  rm -f "$SANDBOX/daemon.pid" "$SANDBOX/launcher.pid"
  exit "$STATUS"
fi

if [ -z "$CRED_NAME" ]; then
  # `${EXTRA[@]+...}`: bash 3.2 treats an empty array as unset under `set -u`.
  env -i \
    HOME="$SANDBOX/home" \
    PATH="$PATH" \
    TRUSTY_DATA_DIR_OVERRIDE="$SANDBOX/data" \
    TRUSTY_SANDBOX=1 \
    TMUX_TMPDIR="$TMUX_DIR" \
    ${EXTRA[@]+"${EXTRA[@]}"} \
    "$BIN" daemon --sandbox &
else
  # #10721: from the caller's cwd, so `tm secrets exec` names the caller's
  # vault; the wrapper moves the daemon to <dir>/home and clears the env.
  # The subshell execs, so DAEMON_PID is `tm secrets exec` itself, which
  # forwards the signals below to the daemon.
  (cd "$CALLER_CWD" && exec "$BIN" secrets exec --env "$CRED_NAME=$CRED_REF" -- \
    "$SCRIPT_DIR/lib/sandbox_exec.sh" "$SANDBOX" "$BIN" "$CRED_NAME") &
fi
DAEMON_PID=$!
# #12226: teardown is by this recorded pid; see "Stopping the sandbox" above.
PID_FILE="$SANDBOX/daemon.pid"
printf '%s\n' "$DAEMON_PID" > "$PID_FILE" || echo "sandbox_daemon: could not write $PID_FILE" >&2
echo "sandbox_daemon: daemon pid: $DAEMON_PID (stop: kill -TERM $DAEMON_PID; never tm stop)"
trap 'kill -TERM "$DAEMON_PID" 2>/dev/null || true' INT TERM HUP
# A trapped signal ends `wait` early; wait again until the daemon is reaped.
while :; do
  set +e
  wait "$DAEMON_PID"
  STATUS=$?
  set -e
  kill -0 "$DAEMON_PID" 2>/dev/null || break
done
# #12226: the pid is reaped and may be reused; never leave it recorded.
rm -f "$PID_FILE"
# #10922: the daemon is reaped, so its pid may be reused; a signal during
# teardown must not reach `kill -TERM "$DAEMON_PID"`.
trap '' INT TERM HUP
# #10922: a survivor turns a clean daemon exit into exit 1.
if ! teardown && [ "$STATUS" -eq 0 ]; then STATUS=1; fi
rm -f "$SANDBOX/launcher.pid"
exit "$STATUS"
