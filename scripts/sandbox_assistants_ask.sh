#!/usr/bin/env bash
#
# sandbox_assistants_ask.sh — run one `ta ask` against an isolated assistant
# instance and prove its on-demand daemon exits idle (#11650 slice 3d).
#
# Why: `ta ask` starts a per-instance daemon on demand, and that daemon
#   inherits the client's environment. The other sandbox launchers (#9121)
#   start one long-lived foreground daemon by argv, which does not fit a
#   client-spawned, self-exiting daemon. A hand-run `ta ask` would inherit
#   every exported credential, load the `.env.local` at or above its cwd
#   (#9161), and read the real assistant homes.
# What: validates, then runs:
#     env -i HOME=<dir>/home PATH=/usr/bin:/bin TRUSTY_SANDBOX=1 \
#            TRUSTY_DATA_DIR_OVERRIDE=<dir>/data \
#            TRUSTY_MEMORY_SOCKET=<dir>/no-memory-daemon.sock \
#              (with --memory-daemon: the sandbox trusty-memory's socket)
#            [<FORWARDED names the caller exported>] \
#            <bin> ask <instance> <question>
#   with cwd <dir>/home. No other variable reaches `ta` or its daemon.
#   FORWARDED (only when exported): RUST_LOG, TCODE_MOCK_LLM, LANG, LC_ALL,
#   TMPDIR, TA_ASK_USAGE_LOG, TA_ASK_NOW, TA_ASK_TOOL_FIXTURE. `TCODE_MOCK_LLM=echo` answers offline with no
#   provider key. `TA_ASK_USAGE_LOG=<absolute path>` records the ask's token
#   usage there, to measure a live check's cost (#12453).
#   TA_ASK_NOW (RFC 3339) and TA_ASK_TOOL_FIXTURE (a fixture JSON path) are
#   honoured by `ta` only under TRUSTY_SANDBOX=1: the date line's instant, and
#   every tool answered from recorded results (#14169).
#   Request record (#12655): with TCODE_MOCK_LLM=record exported, the launcher
#   also sets TCODE_MOCK_LLM_RECORD_LOG=<dir>/mock-requests.log; the mock
#   appends one line per model request,
#   {"ts_ms":<epoch ms>,"call":<n per ask, from 0>,"tools":[<names>]}, and
#   answers as echo. The daemon logs `ready at <epoch ms> ms, pid N` in the
#   instance log when it prints `ready`; the launcher prints those lines, the
#   record log, and `ask N start_ms=/end_ms=` around each ask.
#   --mcp-stubs (#12655): writes <config dir>/.trusty-tools/mcp/servers.toml
#   (config dir: <dir>/home, or --config-dir) when absent, naming three
#   allowlisted servers, each a copy of scripts/lib/sandbox_mcp_stub.sh in
#   <dir>/mcp-stubs: trusty-memory (memory_recall), trusty-mpm (session_list),
#   and trusty-search (search), which starts after SANDBOX_MCP_STUB_SLOW_SECS
#   (default 4). Local processes only; no network, Keychain or connector.
#   Each start appends to <dir>/mcp-stubs/spawns.log.
#   --warm (#12655): the launcher starts `ask-daemon <instance>` itself with
#   the same env, holding its stdin (the lease) on a fifo, waits for `ready`,
#   runs the ask twice on that one daemon (ask 2 is the warm baseline), then
#   sends TERM to the daemon's own pid and checks it exited.
#   Instance: the home is <dir>/home/trusty-agents/<instance>/. `--role
#   personal|cto` writes its `instructions.md` from the crate's role template
#   (crates/trusty-assistants/src/assistants/templates/<role>.md) when absent;
#   without `--role` the home must already hold one. The sandbox HOME holds no
#   MCP server config, so the ask registry has `okg_search` and no MCP tools.
#   Idle proof: after the ask returns, the script waits up to
#   SANDBOX_IDLE_WAIT_SECS (default 30) until the instance socket
#   <dir>/data/trusty-agents/trusty-agents-<instance>.sock and the health
#   socket are gone, and every `serving ... as pid N` line in the instance log
#   has its `pid N exited` line and pid N is dead. It prints those lines.
#   Teardown on timeout is kill-by-pid only: TERM to a logged pid whose argv
#   ends `ask-daemon <instance>`, never pkill, a name match or launchctl.
#   The sandbox directory is kept; its path is printed.
#   --runner OTHER (#12951): the Assistant Runner instead of on-demand
#   daemons. Seeds OTHER's home with INSTANCE's instructions.md when absent,
#   starts `<bin> runner run` itself (same env -i, stdin /dev/null, stderr to
#   <dir>/runner.stderr), waits for its `ready` line, runs one `ta ask` to
#   INSTANCE and one to OTHER, and checks both instance logs carry
#   `runner `<id>`: serving` and no `ask daemon` line (no on-demand daemon
#   started). It then sends TERM to the runner's own pid and requires exit
#   143. No launchd job is loaded. Not with --warm.
#   --plan-tick (#12836): no ask. Runs `ta plan add`, `ta plan tick` and
#   `ta plan list` on one new instance and checks five delivery cases: normal,
#   repeated, late, failed (daemon unreachable, model failing) and timed out.
#   Takes INSTANCE and no QUESTION; about four minutes. Always offline: it sets
#   the mock model itself and forwards no provider key, base URL or usage log.
#   Combines only with --bin, --dir, --role, --allow-stale and --dry-run.
#   Exit 1 when any case fails. Cases and faults: scripts/lib/sandbox_plan_tick.sh.
#   --aws-profile NAME --aws-region REGION (#12832, off by default): one
#   Bedrock test turn. Adds AWS_PROFILE=NAME, AWS_REGION and
#   AWS_DEFAULT_REGION=REGION, AWS_CONFIG_FILE=<real home>/.aws/config and
#   AWS_SHARED_CREDENTIALS_FILE=<real home>/.aws/credentials (the sandbox HOME
#   holds no ~/.aws, so the profile name alone resolves nothing). The child
#   reads those two real files by path; nothing is copied or written, and the
#   launcher only tests that each exists, never reads or prints its content.
#   No key or token value is forwarded. Intended for profile `default`, region
#   us-east-1; never a work or client profile. The SDK finds its SSO token cache under
#   $HOME/.aws/sso/cache, so an SSO profile fails in the sandbox. The launcher
#   appends aws_config=warn,
#   aws_smithy_runtime=warn,aws_sdk_bedrockruntime=warn,aws_runtime=warn to
#   RUST_LOG and prints no other AWS value.
#   --aws-config FILE --aws-credentials FILE (#14745, both or neither; with or
#   without --aws-profile): AWS_CONFIG_FILE and AWS_SHARED_CREDENTIALS_FILE
#   name exactly these files, and the real ~/.aws paths are not passed. Refused
#   when either is missing, or when either holds a [default] or
#   [profile default] section, an [sso-session] section, an sso_* key or
#   credential_process, so the child reaches only the profiles in the files.
#   --aws-sso PROFILE (Db3, with --aws-config/--aws-credentials): the SSO
#   sign-in. The config may then hold [sso-session] and sso_* keys; either
#   file setting aws_access_key_id, aws_secret_access_key or
#   aws_session_token refuses. <dir>/home is made 0700, and when
#   <dir>/home/.trusty-agents/config.toml has no aws_signin text an
#   [aws_signin] section is appended: config_file, credentials_file (the two
#   files) and profile PROFILE. The SSO token cache is
#   <dir>/home/.aws/sso/cache, never the real one. --aws-sso-cache FILE copies
#   FILE (named <sha1 of the session>.json) there, 0600 in 0700 directories.
#   --aws-key-profile NAME (key mode, with --aws-sso): the credentials file,
#   0600 in a 0700 directory (checked before it is read), may hold
#   aws_access_key_id and aws_secret_access_key in [NAME] only; anywhere else
#   they refuse. Values are dropped as each line is read, never printed. The
#   caller seeds [aws_signin] (key_profile, role_name, sso_profile, models) first.
#   Case script: scripts/sandbox_sso_expiry_check.sh.
#   OpenRouter opt-in: TCODE_OPENROUTER_BASE_URL and OPENROUTER_API_KEY are
#   forwarded by name, only when the caller exported them non-empty; an unset
#   one stays unset. No value is written in this script, and the --dry-run and
#   env listing print `NAME=<set; value not printed>`, never the value.
#   --provider-key KEY (#13322, off by default): ONE provider key by vault
#   key name, for a live turn. The ask's default model, anthropic/claude-sonnet-4-6,
#   routes through OpenRouter, so the variable is OPENROUTER_API_KEY and it is
#   the only one forwarded. KEY is a bare key name of the caller's project vault,
#   for example OPENROUTER_API_KEY. A `secret://...` reference or a
#   `<vault>/<key>` path is a usage error (exit 2): `tm secrets exec` takes
#   neither (#13647).
#   The launcher runs, from the caller's cwd (the checkout whose vault holds
#   KEY) and with the caller's environment:
#     <tm> secrets exec --env OPENROUTER_API_KEY=KEY -- \
#          scripts/lib/sandbox_ta_exec.sh <dir> <env words> -- <bin> ask ...
#   `tm secrets exec` puts the value in the wrapper's environment, never on an
#   argv or in a file. The wrapper unsets every other exported variable, sets
#   the same allowlisted words `env -i` would, and execs `ta`; the on-demand
#   daemon inherits the key from that client, nowhere else. The value is not
#   echoed, logged or printed under --dry-run (names only: KEY and
#   OPENROUTER_API_KEY), and xtrace is forced off here and in the wrapper. `tm` is `$SANDBOX_TM_BIN`
#   or `tm` on PATH. An exported OPENROUTER_API_KEY is dropped when the flag is
#   given. Not with --warm or --runner. A key name that reads as a connector
#   (slack, gmail, google, notion, drive) is refused. Bedrock (`bedrock/...`
#   model) needs the AWS chain, which is several variables or a profile file,
#   not one key: use --aws-profile instead.
#   --ingest PATH (#13322): before the ask, copy the regular file PATH into
#   the `ingest-fixtures` directory of the sandbox HOME and run the installed `ta okg ingest <instance>
#   --root <that directory> --source-id fixture` with the same env -i
#   (no key: ingest takes no model turn), so the sandbox's own OKG
#   (<home>/okg) holds it. A failed ingest stops the run before the ask.
#   --memory-daemon (See #12453 R2, off by default): a real, isolated
#   trusty-memory for the ask. The launcher starts
#     env -u FASTEMBED_CACHE_DIR scripts/sandbox_memory_daemon.sh \
#         --dir <dir>/mem [--bin <--memory-bin PATH>]
#   in the background (output in <dir>/memory-daemon.log), waits up to
#   SANDBOX_MEMORY_WAIT_SECS (default 60) for its socket
#   <dir>/mem/data/trusty-memory/trusty-memory.sock, and pins
#   TRUSTY_MEMORY_SOCKET to that socket instead of <dir>/no-memory-daemon.sock.
#   That launcher's own `env -i`, sandbox HOME and dotenv-local-file refusal apply
#   to the daemon; FASTEMBED_CACHE_DIR is dropped, so no model cache under the
#   real home is read (a model download lands in <dir>/mem/home). On EXIT, INT
#   or TERM, a refusal included, the launcher runs
#   `sandbox_memory_daemon.sh --stop <dir>/mem` (kill-by-pid with its argv
#   check), then waits up to 20 s for that launcher's own pid, sending it TERM
#   if it is still alive. Without the flag nothing here changes.
#   --memory-bin PATH: the trusty-memory binary for --memory-daemon (default:
#   sandbox_memory_daemon.sh's own PATH lookup).
#   No connector: no Slack, Gmail, Notion or Drive credential is on the
#   allowlist (names above), `env -i` and the wrapper's unset loop drop every
#   other exported variable, and the sandbox HOME holds no MCP server config
#   (unless --mcp-stubs, whose servers are local stubs). The dry run prints a
#   `connectors: none` line to say so.
#   Binary freshness (#10755): a cargo build artifact older than the
#   trusty-assistants sources refuses (scripts/lib/bin_fresh.sh).
#
# Usage: scripts/sandbox_assistants_ask.sh [--bin PATH] [--dir DIR]
#            [--role personal|cto] [--mcp-stubs] [--warm] [--runner OTHER] [--allow-stale]
#            [--aws-profile NAME --aws-region REGION]
#            [--aws-config FILE --aws-credentials FILE]
#            [--aws-sso PROFILE [--aws-sso-cache FILE] [--aws-key-profile NAME]]
#            [--provider-key KEY] [--ingest PATH]
#            [--memory-daemon [--memory-bin PATH]] [--dry-run]
#            INSTANCE QUESTION
#        scripts/sandbox_assistants_ask.sh --plan-tick [--bin PATH] [--dir DIR]
#            [--role personal|cto] [--allow-stale] [--dry-run] INSTANCE
#   --bin PATH     the ta binary (default: the build lease's slot binary,
#                  $CARGO_TARGET_DIR/debug/ta; refuses when absent, no PATH
#                  fallback)
#   --dir DIR      an existing sandbox directory (default: a new mktemp -d
#                  under /tmp); must not be, or resolve to, the real home
#   --role ROLE    seed the instance's instructions from the ROLE template
#   --mcp-stubs    seed the stub MCP servers described above
#   --warm         keep one daemon for two asks, then stop it by pid
#   --runner OTHER host INSTANCE and OTHER in one `ta runner run`, ask both
#   --plan-tick    check scheduled plan delivery; see above
#   --allow-stale  run a build artifact older than its sources, with a warning
#   --aws-profile NAME  with --aws-region REGION (both or neither): pass them
#                  plus AWS_CONFIG_FILE and AWS_SHARED_CREDENTIALS_FILE
#                  (paths to the real ~/.aws files) to the child; see above
#   --aws-config FILE  with --aws-credentials FILE: point the two AWS file
#                  variables at these files instead; see above
#   --provider-key KEY  forward OPENROUTER_API_KEY read from the vault key with
#                  the bare name KEY through `tm secrets exec`; see above
#   --ingest PATH  ingest the file PATH into the sandbox's own OKG first
#   --memory-daemon  start an isolated trusty-memory through
#                  scripts/sandbox_memory_daemon.sh and point
#                  TRUSTY_MEMORY_SOCKET at it; stopped on exit; see above
#   --memory-bin PATH  the trusty-memory binary for --memory-daemon
#   --dry-run     print the exact env and argv, then exit 0; runs nothing
#   OPENROUTER_API_KEY, TCODE_OPENROUTER_BASE_URL  forwarded by name when
#                  exported (values never printed)
# Exit: the ask's status; 1 on a refusal or when the daemon did not exit idle;
#   2 on a usage error.
#
# Test: scripts/sandbox_assistants_ask_selftest.sh.
# Portability: bash 3.2 (macOS) and bash 5 (Linux).

# #7812: re-exec under bash when started from zsh.
if [ -z "${BASH_VERSION:-}" ]; then exec bash "$0" "$@"; fi
set -euo pipefail
# #13322: never trace; an exported credential's expansion would print.
set +x
# #11821 P6a: --projects-root / --config-dir, shared by every sandbox launcher.
# Builtins only: a selftest runs this launcher on a PATH with no dirname.
case "${BASH_SOURCE[0]}" in */*) SIP_DIR="${BASH_SOURCE[0]%/*}" ;; *) SIP_DIR=. ;; esac
# shellcheck source=scripts/lib/sandbox_install_paths.sh
. "$SIP_DIR/lib/sandbox_install_paths.sh"

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=scripts/lib/bin_fresh.sh
. "$SCRIPT_DIR/lib/bin_fresh.sh"
# shellcheck source=scripts/lib/sandbox_plan_tick.sh
. "$SCRIPT_DIR/lib/sandbox_plan_tick.sh"

# #14169: TA_ASK_NOW and TA_ASK_TOOL_FIXTURE, the sandbox-only clock and tool fixture.
FORWARDED="RUST_LOG TCODE_MOCK_LLM LANG LC_ALL TMPDIR TA_ASK_USAGE_LOG TA_ASK_NOW TA_ASK_TOOL_FIXTURE"
# Forwarded by name when exported non-empty; their values are never printed.
FORWARDED_SECRET="TCODE_OPENROUTER_BASE_URL OPENROUTER_API_KEY"
SANDBOX_PATH="/usr/bin:/bin"
IDLE_WAIT_SECS="${SANDBOX_IDLE_WAIT_SECS:-30}"
TEMPLATES="$SCRIPT_DIR/../crates/trusty-assistants/src/assistants/templates"

die() {
  echo "sandbox_assistants_ask: refused: $*" >&2
  exit 1
}

usage() {
  echo "  install paths (#11821): [--projects-root PATH] [--config-dir PATH], inside --dir" >&2
  echo "  --bin defaults to the build lease's \$CARGO_TARGET_DIR/debug/ta; OPENROUTER_API_KEY and TCODE_OPENROUTER_BASE_URL are forwarded by name when exported (values never printed)" >&2
  echo "  --provider-key KEY takes a bare key name of the current checkout's vault, for example OPENROUTER_API_KEY; not a secret:// reference or a <vault>/<key> path" >&2
  echo "usage: scripts/sandbox_assistants_ask.sh [--bin PATH] [--dir DIR] [--role personal|cto] [--mcp-stubs] [--warm] [--runner OTHER] [--allow-stale] [--aws-profile NAME --aws-region REGION] [--aws-config FILE --aws-credentials FILE] [--aws-sso PROFILE [--aws-sso-cache FILE] [--aws-key-profile NAME]] [--provider-key KEY] [--ingest PATH] [--memory-daemon [--memory-bin PATH]] [--dry-run] INSTANCE QUESTION" >&2
  echo "       scripts/sandbox_assistants_ask.sh --plan-tick [--bin PATH] [--dir DIR] [--role personal|cto] [--allow-stale] [--dry-run] INSTANCE" >&2
  exit 2
}

real_home() {
  local user
  user="$(id -un)"
  case "$(uname -s)" in
    Darwin) dscl . -read "/Users/$user" NFSHomeDirectory 2>/dev/null | sed -n 's/^NFSHomeDirectory: //p' ;;
    *) getent passwd "$(id -u)" 2>/dev/null | cut -d: -f6 ;;
  esac
}

RESOLVED=""
resolve() {
  local out
  RESOLVED=""
  out="$( (cd "$1" 2>/dev/null && pwd -P && printf x) || true)"
  [ -n "$out" ] || return 0
  out="${out%x}"
  RESOLVED="${out%$'\n'}"
}

is_alive() {
  local st
  kill -0 "$1" 2>/dev/null || return 1
  st="$(ps -p "$1" -o stat= 2>/dev/null || true)"
  case "$st" in ''|Z*) return 1 ;; *) return 0 ;; esac
}

# owned_daemon PID: PID's argv ends `ask-daemon <instance>`.
owned_daemon() {
  local args
  case "$1" in ''|*[!0-9]*) return 1 ;; esac
  [ "$1" -gt 1 ] || return 1
  args="$(ps -p "$1" -o command= 2>/dev/null || true)"
  case "$args" in *" ask-daemon $INSTANCE") return 0 ;; *) return 1 ;; esac
}

# owned_runner PID: PID's argv ends `runner run` (#12951).
owned_runner() {
  local args
  case "$1" in ''|*[!0-9]*) return 1 ;; esac
  [ "$1" -gt 1 ] || return 1
  args="$(ps -p "$1" -o command= 2>/dev/null || true)"
  case "$args" in *" runner run") return 0 ;; *) return 1 ;; esac
}

# The pids the instance log says served, one per line.
served_pids() {
  [ -f "$LOG" ] || return 0
  sed -n 's/.*: serving .* as pid \([0-9][0-9]*\)$/\1/p' "$LOG"
}

# idle: no socket, every served pid logged its exit and is dead.
idle() {
  local pid
  [ ! -e "$SOCKET" ] && [ ! -e "$HEALTH_SOCKET" ] || return 1
  for pid in $(served_pids); do
    grep -q ": pid $pid exited (" "$LOG" || return 1
    ! is_alive "$pid" || return 1
  done
  return 0
}

BIN=""
DIR=""
ROLE=""
MCP_STUBS=0
WARM=0
RUNNER_OTHER=""
PLAN_TICK=0
DRY_RUN=0
ALLOW_STALE=0
AWS_PROFILE_OPT=""
AWS_REGION_OPT=""
AWS_CONFIG_OPT=""
AWS_CREDS_OPT=""
AWS_SSO_PROFILE=""
AWS_SSO_CACHE=""
AWS_KEY_PROFILE=""
PROVIDER_KEY_REF=""
INGEST_PATH=""
# See #12453 R2: opt-in isolated trusty-memory.
MEMORY_DAEMON=0
MEMORY_BIN=""
# #13322: `tm secrets exec` derives the vault from the caller's checkout.
CALLER_CWD="$(pwd -P)"
POSITIONAL=()
while [ "$#" -gt 0 ]; do
  case "$1" in
    --bin) [ "$#" -ge 2 ] || usage; BIN="$2"; shift 2 ;;
    --dir) [ "$#" -ge 2 ] || usage; DIR="$2"; shift 2 ;;
    --role) [ "$#" -ge 2 ] || usage; ROLE="$2"; shift 2 ;;
    --projects-root) [ "$#" -ge 2 ] || usage; SIP_PROJECTS="$2"; shift 2 ;;
    --config-dir) [ "$#" -ge 2 ] || usage; SIP_CONFIG="$2"; shift 2 ;;
    --aws-profile) [ "$#" -ge 2 ] || usage; AWS_PROFILE_OPT="$2"; shift 2 ;;
    --aws-region) [ "$#" -ge 2 ] || usage; AWS_REGION_OPT="$2"; shift 2 ;;
    --aws-config) [ "$#" -ge 2 ] || usage; AWS_CONFIG_OPT="$2"; shift 2 ;;
    --aws-credentials) [ "$#" -ge 2 ] || usage; AWS_CREDS_OPT="$2"; shift 2 ;;
    --aws-sso) [ "$#" -ge 2 ] || usage; AWS_SSO_PROFILE="$2"; shift 2 ;;
    --aws-sso-cache) [ "$#" -ge 2 ] || usage; AWS_SSO_CACHE="$2"; shift 2 ;;
    --aws-key-profile) [ "$#" -ge 2 ] || usage; AWS_KEY_PROFILE="$2"; shift 2 ;;
    --provider-key) [ "$#" -ge 2 ] || usage; PROVIDER_KEY_REF="$2"; shift 2 ;;
    --ingest) [ "$#" -ge 2 ] || usage; INGEST_PATH="$2"; shift 2 ;;
    --memory-daemon) MEMORY_DAEMON=1; shift ;;
    --memory-bin) [ "$#" -ge 2 ] || usage; MEMORY_BIN="$2"; shift 2 ;;
    --dry-run) DRY_RUN=1; shift ;;
    --mcp-stubs) MCP_STUBS=1; shift ;;
    --warm) WARM=1; shift ;;
    --runner) [ "$#" -ge 2 ] || usage; RUNNER_OTHER="$2"; shift 2 ;;
    --plan-tick) PLAN_TICK=1; shift ;;
    --allow-stale) ALLOW_STALE=1; shift ;;
    -h|--help) usage ;;
    -*) echo "sandbox_assistants_ask: unknown argument: $1" >&2; usage ;;
    *) POSITIONAL+=("$1"); shift ;;
  esac
done
# #12836: --plan-tick asks nothing, so it takes no QUESTION.
if [ "$PLAN_TICK" -eq 1 ]; then
  [ "${#POSITIONAL[@]}" -eq 1 ] || usage
  [ "$WARM$MCP_STUBS$MEMORY_DAEMON" = 000 ] && [ -z "$RUNNER_OTHER$AWS_PROFILE_OPT$AWS_REGION_OPT$AWS_CONFIG_OPT$AWS_CREDS_OPT$AWS_SSO_PROFILE$AWS_SSO_CACHE$AWS_KEY_PROFILE$PROVIDER_KEY_REF$INGEST_PATH$MEMORY_BIN$SIP_PROJECTS$SIP_CONFIG" ] \
    || die "--plan-tick combines only with --bin, --dir, --role, --allow-stale and --dry-run"
  POSITIONAL+=("")
fi
[ "${#POSITIONAL[@]}" -eq 2 ] || usage
INSTANCE="${POSITIONAL[0]}"
QUESTION="${POSITIONAL[1]}"
case "$INSTANCE" in
  ''|.|..|*[!a-z0-9._-]*) die "instance id must be [a-z0-9._-] and not . or ..: $INSTANCE" ;;
esac
if [ -n "$AWS_PROFILE_OPT$AWS_REGION_OPT" ]; then
  [ -n "$AWS_PROFILE_OPT" ] && [ -n "$AWS_REGION_OPT" ] || die "--aws-profile and --aws-region go together"
  case "$AWS_PROFILE_OPT" in *[!A-Za-z0-9._-]*) die "--aws-profile must be [A-Za-z0-9._-]" ;; esac
  case "$AWS_REGION_OPT" in *[!a-z0-9-]*) die "--aws-region must be [a-z0-9-]" ;; esac
fi
# #14745: refuse an AWS file with a default profile, SSO or credential_process.
check_aws_file() {
  local line name="" key
  [ -f "$2" ] && [ -r "$2" ] || die "$1: no readable file $2"
  while IFS= read -r line || [ -n "$line" ]; do
    line="${line#"${line%%[![:space:]]*}"}"
    # Db3: a value is dropped at once; only section and key names are kept.
    case "$line" in '['*) ;; *) line="${line%%=*}" ;; esac
    key="${line%%[ =]*}"
    case "$line" in
      '['*)
        name="${line#\[}"
        name="${name%%\]*}"
        name="${name#"${name%%[![:space:]]*}"}"
        name="${name%"${name##*[![:space:]]}"}"
        case "$name" in
          default|'profile default') die "$1: $2 has a [$name] section" ;;
          sso-session*) [ -n "$AWS_SSO_PROFILE" ] || die "$1: $2 has an [sso-session] section" ;;
        esac ;;
      credential_process*) die "$1: $2 sets ${line%%[ =]*}" ;;
      sso_*) [ -n "$AWS_SSO_PROFILE" ] || die "$1: $2 sets ${line%%[ =]*}" ;;
      aws_access_key_id*|aws_secret_access_key*)
        # Db3 key mode: the pair only, only in [--aws-key-profile] of the credentials file.
        if [ -n "$AWS_KEY_PROFILE" ] && [ "$1" = --aws-credentials ] && [ "$name" = "$AWS_KEY_PROFILE" ]; then :
        elif [ -n "$AWS_SSO_PROFILE" ]; then die "$1: $2 sets $key in [$name]; --aws-sso takes no static key outside the --aws-key-profile section (${AWS_KEY_PROFILE:-none}) of --aws-credentials"
        fi ;;
      aws_session_token*)
        [ -z "$AWS_SSO_PROFILE" ] || die "$1: $2 sets $key; --aws-sso takes no session token" ;;
    esac
  done < "$2"
}
if [ -n "$AWS_CONFIG_OPT$AWS_CREDS_OPT" ]; then
  [ -n "$AWS_CONFIG_OPT" ] && [ -n "$AWS_CREDS_OPT" ] || die "--aws-config and --aws-credentials go together"
  # The child runs from <dir>/home, so a relative path is made absolute here.
  case "$AWS_CONFIG_OPT" in /*) ;; *) AWS_CONFIG_OPT="$CALLER_CWD/$AWS_CONFIG_OPT" ;; esac
  case "$AWS_CREDS_OPT" in /*) ;; *) AWS_CREDS_OPT="$CALLER_CWD/$AWS_CREDS_OPT" ;; esac
  # Db3 key mode: the key file is checked owner-only before it is read.
  perm_of() { stat -c %a "$1" 2>/dev/null || stat -f %Lp "$1"; }
  if [ -n "$AWS_KEY_PROFILE" ]; then
    case "$AWS_KEY_PROFILE" in *[!A-Za-z0-9._-]*|default) die "--aws-key-profile must be [A-Za-z0-9._-] and not default" ;; esac
    [ -f "$AWS_CREDS_OPT" ] || die "--aws-key-profile: no credentials file $AWS_CREDS_OPT"
    [ "$(perm_of "$AWS_CREDS_OPT")" = 600 ] || die "--aws-key-profile: $AWS_CREDS_OPT must be mode 600"
    [ "$(perm_of "${AWS_CREDS_OPT%/*}")" = 700 ] || die "--aws-key-profile: ${AWS_CREDS_OPT%/*} must be mode 700"
  fi
  check_aws_file --aws-config "$AWS_CONFIG_OPT"
  check_aws_file --aws-credentials "$AWS_CREDS_OPT"
fi
# Db3: the SSO sign-in rides on the two isolated files.
if [ -n "$AWS_SSO_PROFILE$AWS_SSO_CACHE$AWS_KEY_PROFILE" ]; then
  [ -n "$AWS_SSO_PROFILE" ] || die "--aws-sso-cache and --aws-key-profile need --aws-sso"
  [ -n "$AWS_CONFIG_OPT" ] || die "--aws-sso needs --aws-config and --aws-credentials"
  case "$AWS_SSO_PROFILE" in *[!A-Za-z0-9._-]*|default) die "--aws-sso must be [A-Za-z0-9._-] and not default" ;; esac
  case "$AWS_CONFIG_OPT$AWS_CREDS_OPT" in *'"'*|*\\*) die "--aws-sso: an AWS file path holds a quote or backslash" ;; esac
  if [ -n "$AWS_SSO_CACHE" ]; then
    [ -f "$AWS_SSO_CACHE" ] && [ -r "$AWS_SSO_CACHE" ] || die "--aws-sso-cache: no readable file $AWS_SSO_CACHE"
    sso_stem="${AWS_SSO_CACHE##*/}"
    sso_stem="${sso_stem%.json}"
    case "$sso_stem" in
      *[!0-9a-f]*) die "--aws-sso-cache: the file name must be <40 hex>.json" ;;
    esac
    [ "${#sso_stem}" -eq 40 ] && [ "${AWS_SSO_CACHE##*/}" = "$sso_stem.json" ] \
      || die "--aws-sso-cache: the file name must be <40 hex>.json"
    # Never the caller's own token cache: a copy would hand the owner's
    # sign-in to the sandbox.
    sso_src_dir="$(cd "$(dirname "$AWS_SSO_CACHE")" && pwd -P)" \
      || die "--aws-sso-cache: cannot resolve the directory of $AWS_SSO_CACHE"
    owner_aws="$(cd "$HOME" 2>/dev/null && pwd -P)/.aws"
    case "$sso_src_dir/" in
      "$owner_aws"/*) die "--aws-sso-cache: refusing a token from the caller's own ~/.aws; copy a test token from elsewhere" ;;
    esac
  fi
fi
# #13322: one provider key by key name; only the name is ever printed.
PROVIDER_KEY_NAME=OPENROUTER_API_KEY
TM_BIN=""
if [ -n "$PROVIDER_KEY_REF" ]; then
  case "$PROVIDER_KEY_REF" in
    # #13647: `tm secrets exec` takes no KEY with a `/`; the argument is not echoed.
    */*)
      echo "sandbox_assistants_ask: --provider-key takes the bare key name only, not a secret:// reference or a <vault>/<key> path; run from the checkout whose vault holds the key and pass, for example: --provider-key OPENROUTER_API_KEY" >&2
      usage ;;
    *[!A-Za-z0-9._:-]*) die "--provider-key must be a bare key name, [A-Za-z0-9._:-] only" ;;
  esac
  case "$PROVIDER_KEY_REF" in
    *[Ss][Ll][Aa][Cc][Kk]*|*[Gg][Mm][Aa][Ii][Ll]*|*[Gg][Oo][Oo][Gg][Ll][Ee]*|*[Nn][Oo][Tt][Ii][Oo][Nn]*|*[Dd][Rr][Ii][Vv][Ee]*)
      die "--provider-key names a connector credential (slack, gmail, google, notion, drive); only a model provider key is admitted" ;;
  esac
  [ "$WARM" -eq 0 ] && [ -z "$RUNNER_OTHER" ] || die "--provider-key does not combine with --warm or --runner"
  TM_BIN="${SANDBOX_TM_BIN:-$(command -v tm || true)}"
  [ -n "$TM_BIN" ] && [ -x "$TM_BIN" ] && [ -f "$TM_BIN" ] || die "--provider-key needs the tm binary: set SANDBOX_TM_BIN or put tm on PATH"
fi
if [ -n "$INGEST_PATH" ]; then
  { [ -f "$INGEST_PATH" ] && [ ! -L "$INGEST_PATH" ]; } || die "--ingest takes one regular file (not a symlink or directory): $INGEST_PATH"
fi
if [ -n "$MEMORY_BIN" ]; then
  [ "$MEMORY_DAEMON" -eq 1 ] || die "--memory-bin needs --memory-daemon"
  [ -x "$MEMORY_BIN" ] && [ -f "$MEMORY_BIN" ] || die "--memory-bin is not an executable file: $MEMORY_BIN"
fi
if [ -n "$RUNNER_OTHER" ]; then
  case "$RUNNER_OTHER" in
    ''|.|..|*[!a-z0-9._-]*) die "--runner instance id must be [a-z0-9._-] and not . or ..: $RUNNER_OTHER" ;;
  esac
  [ "$RUNNER_OTHER" != "$INSTANCE" ] || die "--runner names a second instance, not $INSTANCE again"
  [ "$WARM" -eq 0 ] || die "--runner and --warm do not combine"
fi
case "$ROLE" in
  ''|personal|cto) ;;
  *) die "--role must be personal or cto: $ROLE" ;;
esac

if [ -z "$BIN" ]; then
  # The build lease exports its pool slot as $CARGO_TARGET_DIR; its binary is <slot>/debug/ta.
  if [ -n "${CARGO_TARGET_DIR:-}" ] && [ -x "$CARGO_TARGET_DIR/debug/ta" ]; then
    BIN="$CARGO_TARGET_DIR/debug/ta"
  else
    die "no build-lease binary at \$CARGO_TARGET_DIR/debug/ta; pass --bin PATH"
  fi
fi
[ -x "$BIN" ] && [ -f "$BIN" ] || die "--bin is not an executable file: $BIN"
case "$BIN" in
  */*) BIN_DIR="${BIN%/*}"; [ -n "$BIN_DIR" ] || BIN_DIR=/ ;;
  *) BIN_DIR=. ;;
esac
resolve "$BIN_DIR"
[ -n "$RESOLVED" ] || die "cannot resolve the directory of --bin: $BIN"
BIN="$RESOLVED/${BIN##*/}"
bin_fresh_check sandbox_assistants_ask "$BIN" "$ALLOW_STALE" "${SANDBOX_SRC_ROOT:-$SCRIPT_DIR/..}" trusty-assistants || exit 1

REAL_HOME="$(real_home)"
[ -n "$REAL_HOME" ] || die "the password database names no home for this user"
resolve "$REAL_HOME"
REAL_HOME_RESOLVED="${RESOLVED:-$REAL_HOME}"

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
  # /tmp, not $TMPDIR: the socket path must fit sun_path.
  resolve "$(mktemp -d /tmp/ta-sandbox.XXXXXX)"
  SANDBOX="$RESOLVED"
  [ -n "$SANDBOX" ] || die "could not create a sandbox directory"
fi

# #9161: `ta` loads the first `.env.local` walking up from its cwd <dir>/home.
if [ "${SANDBOX#<}" = "$SANDBOX" ]; then
  anc="$SANDBOX"
  if [ -d "$SANDBOX/home" ]; then resolve "$SANDBOX/home"; anc="$RESOLVED"; fi
  while :; do
    [ ! -f "$anc/.env.local" ] || die "$anc/.env.local would be loaded from <dir>/home; pick a --dir outside it"
    [ "$anc" != "/" ] || break
    anc="${anc%/*}"
    [ -n "$anc" ] || anc=/
  done
fi

INSTANCE_HOME="$SANDBOX/home/trusty-agents/$INSTANCE"
DATA="$SANDBOX/data/trusty-agents"
SOCKET="$DATA/trusty-agents-$INSTANCE.sock"
HEALTH_SOCKET="$DATA/trusty-agents.sock"
LOG="$DATA/trusty-agents-$INSTANCE.log"
if [ "${SANDBOX#<}" = "$SANDBOX" ] && [ "${#SOCKET}" -gt 103 ]; then
  die "the socket path $SOCKET is ${#SOCKET} bytes, over sun_path's 103; pick a shorter --dir"
fi

EXPORTED=" $(compgen -e | tr '\n' ' ') "
# Isolation default: a socket nothing serves. See #12453 R2 for the opt-in.
MEMORY_SOCKET="$SANDBOX/no-memory-daemon.sock"
MEM_DIR="$SANDBOX/mem"
MEM_LOG="$SANDBOX/memory-daemon.log"
MEM_ARGV=("$SCRIPT_DIR/sandbox_memory_daemon.sh" --dir "$MEM_DIR")
[ -z "$MEMORY_BIN" ] || MEM_ARGV+=(--bin "$MEMORY_BIN")
[ "$MEMORY_DAEMON" -eq 0 ] || MEMORY_SOCKET="$MEM_DIR/data/trusty-memory/trusty-memory.sock"
ENV_WORDS=("HOME=$SANDBOX/home" "PATH=$SANDBOX_PATH" "TRUSTY_SANDBOX=1"
  "TRUSTY_DATA_DIR_OVERRIDE=$SANDBOX/data"
  "TRUSTY_MEMORY_SOCKET=$MEMORY_SOCKET")
for name in $FORWARDED; do
  # #12832: with the AWS switch on, RUST_LOG is rebuilt below.
  [ -z "$AWS_PROFILE_OPT$AWS_CONFIG_OPT" ] || [ "$name" != RUST_LOG ] || continue
  if [ "${EXPORTED#* "$name" }" != "$EXPORTED" ]; then
    ENV_WORDS+=("$name=${!name}")
  fi
done
for name in $FORWARDED_SECRET; do
  # #13322: with --provider-key the key comes only from `tm secrets exec`.
  [ -z "$PROVIDER_KEY_REF" ] || [ "$name" != "$PROVIDER_KEY_NAME" ] || continue
  if [ "${EXPORTED#* "$name" }" != "$EXPORTED" ] && [ -n "${!name:-}" ]; then
    ENV_WORDS+=("$name=${!name}")
  fi
done
# #12832: the profile and region, plus the two ~/.aws file paths (by reference).
if [ -n "$AWS_PROFILE_OPT$AWS_CONFIG_OPT" ]; then
  if [ -n "$AWS_CONFIG_OPT" ]; then
    # #14745: the caller's files, already checked; never the real ~/.aws.
    AWS_CFG="$AWS_CONFIG_OPT"
    AWS_CREDS="$AWS_CREDS_OPT"
  else
    AWS_CFG="$REAL_HOME/.aws/config"
    [ -f "$AWS_CFG" ] || die "--aws-profile: no $AWS_CFG to point AWS_CONFIG_FILE at"
    AWS_CREDS="$REAL_HOME/.aws/credentials"
    [ -f "$AWS_CREDS" ] || die "--aws-profile: no $AWS_CREDS to point AWS_SHARED_CREDENTIALS_FILE at"
  fi
  AWS_LOGS="aws_config=warn,aws_smithy_runtime=warn,aws_sdk_bedrockruntime=warn,aws_runtime=warn"
  if [ "${EXPORTED#* RUST_LOG }" != "$EXPORTED" ] && [ -n "${RUST_LOG:-}" ]; then
    ENV_WORDS+=("RUST_LOG=$RUST_LOG,$AWS_LOGS")
  else
    ENV_WORDS+=("RUST_LOG=$AWS_LOGS")
  fi
  [ -z "$AWS_PROFILE_OPT" ] || ENV_WORDS+=("AWS_PROFILE=$AWS_PROFILE_OPT"
    "AWS_REGION=$AWS_REGION_OPT" "AWS_DEFAULT_REGION=$AWS_REGION_OPT")
  ENV_WORDS+=("AWS_CONFIG_FILE=$AWS_CFG" "AWS_SHARED_CREDENTIALS_FILE=$AWS_CREDS")
fi
# #12655: the record mock's log is the launcher's to place.
RECORD_LOG=""
if [ "${EXPORTED#* TCODE_MOCK_LLM }" != "$EXPORTED" ] && [ "${TCODE_MOCK_LLM:-}" = record ]; then
  RECORD_LOG="$SANDBOX/mock-requests.log"
  ENV_WORDS+=("TCODE_MOCK_LLM_RECORD_LOG=$RECORD_LOG")
fi
ARGV=("$BIN" ask "$INSTANCE" "$QUESTION")
SBX_HOME="$SANDBOX/home"
if [ "$PLAN_TICK" -eq 1 ]; then
  ARGV=("$BIN" plan tick --json)
  PT_MODEL_LOG="$SANDBOX/mock-requests.log"
  pt_env echo
  ENV_WORDS=("${PT_ENV[@]}")
fi
INGEST_ROOT="$SBX_HOME/ingest-fixtures"
INGEST_ARGV=("$BIN" okg ingest "$INSTANCE" --root "$INGEST_ROOT" --source-id fixture)

echo "sandbox_assistants_ask: sandbox dir: $SANDBOX"
echo "sandbox_assistants_ask: instance home: $INSTANCE_HOME"
echo "sandbox_assistants_ask: socket: $SOCKET"
echo "sandbox_assistants_ask: env -i:"
for w in "${ENV_WORDS[@]}"; do
  case "$w" in
    TCODE_OPENROUTER_BASE_URL=*|OPENROUTER_API_KEY=*) echo "  ${w%%=*}=<set; value not printed>" ;;
    *) echo "  $w" ;;
  esac
done
[ -z "$PROVIDER_KEY_REF" ] || echo "  $PROVIDER_KEY_NAME=<from vault reference $PROVIDER_KEY_REF; value not printed>"
[ -z "$INGEST_PATH" ] || echo "sandbox_assistants_ask: ingest: copy $INGEST_PATH to $INGEST_ROOT/, then (same env -i, no key): ${INGEST_ARGV[*]}"
if [ -n "$PROVIDER_KEY_REF" ]; then
  echo "sandbox_assistants_ask: ask: $TM_BIN secrets exec --env $PROVIDER_KEY_NAME=<ref> -- $SCRIPT_DIR/lib/sandbox_ta_exec.sh $SANDBOX <env names above> -- ${ARGV[*]}"
else
  echo "sandbox_assistants_ask: argv: ${ARGV[*]}"
fi
STUBS_NOTE=""
[ "$MCP_STUBS" -eq 0 ] || STUBS_NOTE="; --mcp-stubs adds local stub servers only"
echo "sandbox_assistants_ask: connectors: none (no Slack, Gmail, Notion or Drive credential on the allowlist; the sandbox HOME holds no MCP config$STUBS_NOTE)"
[ "$WARM" -eq 0 ] || echo "sandbox_assistants_ask: --warm: daemon argv: $BIN ask-daemon $INSTANCE; the ask runs twice"
[ -z "$RUNNER_OTHER" ] || echo "sandbox_assistants_ask: --runner: runner argv: $BIN runner run; asks $INSTANCE and $RUNNER_OTHER"
[ "$MEMORY_DAEMON" -eq 0 ] || echo "sandbox_assistants_ask: --memory-daemon: env -u FASTEMBED_CACHE_DIR ${MEM_ARGV[*]} (log $MEM_LOG); socket $MEMORY_SOCKET; stopped with --stop $MEM_DIR on exit"

# #11821 P6a: admit only install paths inside the sandbox dir.
sip_check sandbox_assistants_ask "$SANDBOX" || exit 1
if [ "$DRY_RUN" -eq 1 ]; then
  echo "sandbox_assistants_ask: dry run; nothing started"
  exit 0
fi
sip_write sandbox_assistants_ask "$SANDBOX" || exit 1

mkdir -p "$INSTANCE_HOME" "$SANDBOX/data"
# Db3: an isolated, owner-only HOME; its SSO token cache is the sandbox's own.
if [ -n "$AWS_SSO_PROFILE" ]; then
  chmod 700 "$SANDBOX/home"
  mkdir -p "$SANDBOX/home/.trusty-agents"
  signin_cfg="$SANDBOX/home/.trusty-agents/config.toml"
  if [ -n "$AWS_KEY_PROFILE" ] && ! grep -q '^key_profile = "'"$AWS_KEY_PROFILE"'"$' "$signin_cfg" 2>/dev/null; then
    die "--aws-key-profile: seed [aws_signin] with key_profile = \"$AWS_KEY_PROFILE\", role_name, sso_profile and models in $signin_cfg first"
  fi
  if ! grep -q aws_signin "$signin_cfg" 2>/dev/null; then
    printf '\n[aws_signin]\nconfig_file = "%s"\ncredentials_file = "%s"\nprofile = "%s"\n' \
      "$AWS_CONFIG_OPT" "$AWS_CREDS_OPT" "$AWS_SSO_PROFILE" >> "$signin_cfg"
    echo "sandbox_assistants_ask: --aws-sso: wrote [aws_signin] for profile $AWS_SSO_PROFILE"
  fi
  if [ -n "$AWS_SSO_CACHE" ]; then
    (umask 077; mkdir -p "$SANDBOX/home/.aws/sso/cache")
    chmod 700 "$SANDBOX/home/.aws" "$SANDBOX/home/.aws/sso" "$SANDBOX/home/.aws/sso/cache"
    install -m 600 "$AWS_SSO_CACHE" "$SANDBOX/home/.aws/sso/cache/${AWS_SSO_CACHE##*/}"
    echo "sandbox_assistants_ask: --aws-sso-cache: seeded one token file (content not printed)"
  fi
fi
if [ -n "$ROLE" ] && [ ! -f "$INSTANCE_HOME/instructions.md" ]; then
  [ -f "$TEMPLATES/$ROLE.md" ] || die "no role template at $TEMPLATES/$ROLE.md"
  cp "$TEMPLATES/$ROLE.md" "$INSTANCE_HOME/instructions.md"
  echo "sandbox_assistants_ask: seeded instructions.md from the $ROLE template"
fi
[ -f "$INSTANCE_HOME/instructions.md" ] || die "no $INSTANCE_HOME/instructions.md; pass --role"

# Milliseconds since the epoch; bash 3.2 and BSD date have no %N.
now_ms() { perl -MTime::HiRes=time -e 'printf "%d\n", time() * 1000'; }

# #12655: stub MCP servers under allowlisted names, local processes only.
seed_mcp_stubs() {
  local cfg="$SANDBOX/home" stubs="$SANDBOX/mcp-stubs" toml entry
  local slow="${SANDBOX_MCP_STUB_SLOW_SECS:-4}"
  case "$slow" in ''|*[!0-9]*) die "SANDBOX_MCP_STUB_SLOW_SECS must be whole seconds: $slow" ;; esac
  case "$SANDBOX" in *'"'*|*\\*) die "--mcp-stubs: the sandbox path holds a quote or backslash: $SANDBOX" ;; esac
  if [ -n "$SIP_PROJECTS$SIP_CONFIG" ]; then
    sip_config_dir sandbox_assistants_ask "$SANDBOX" || exit 1
    cfg="$SIP_CONFIG_DIR"
  fi
  toml="$cfg/.trusty-tools/mcp/servers.toml"
  if [ -e "$toml" ]; then
    echo "sandbox_assistants_ask: --mcp-stubs: $toml exists; left unchanged"
    return 0
  fi
  mkdir -p "$stubs" "${toml%/*}"
  cp "$SCRIPT_DIR/lib/sandbox_mcp_stub.sh" "$stubs/stub.sh"
  chmod 700 "$stubs/stub.sh"
  : > "$toml"
  for entry in "trusty-memory memory_recall 0" "trusty-mpm session_list 0" "trusty-search search $slow"; do
    # shellcheck disable=SC2086  # three words by construction
    set -- $entry
    printf '[[servers]]\nname = "%s"\n[servers.transport]\ntype = "stdio"\ncommand = "%s"\nargs = ["%s", "%s", "%s", "%s"]\n\n' \
      "$1" "$stubs/stub.sh" "$1" "$2" "$3" "$stubs/spawns.log" >> "$toml"
  done
  echo "sandbox_assistants_ask: --mcp-stubs: wrote $toml (trusty-memory, trusty-mpm, trusty-search after ${slow}s)"
}

# run_ask N: one `ta ask`, bracketed by epoch-ms stamps; a failure sets STATUS.
run_ask() {
  local rc=0
  echo "sandbox_assistants_ask: ask $1 start_ms=$(now_ms)"
  if [ -n "$PROVIDER_KEY_REF" ]; then
    # #13322: the wrapper clears the environment; the value is never on an argv.
    # env -u: tm must not inherit the caller's own key as a fallback source.
    (cd "$CALLER_CWD" && exec env -u "$PROVIDER_KEY_NAME" "$TM_BIN" secrets exec --env "$PROVIDER_KEY_NAME=$PROVIDER_KEY_REF" -- \
      "$SCRIPT_DIR/lib/sandbox_ta_exec.sh" "$SANDBOX" "${ENV_WORDS[@]}" -- "${ARGV[@]}") || rc=$?
  else
    (cd "$SANDBOX/home" && env -i "${ENV_WORDS[@]}" "${ARGV[@]}") || rc=$?
  fi
  echo "sandbox_assistants_ask: ask $1 end_ms=$(now_ms) exit=$rc"
  [ "$rc" -eq 0 ] || STATUS=$rc
}

# #12655 --warm: start the daemon here, holding its stdin lease on fd 3.
DAEMON_PID=""
start_daemon() {
  local lease="$SANDBOX/daemon.lease" out="$SANDBOX/daemon.stdout" waited=0
  [ ! -e "$SOCKET" ] || die "--warm: $SOCKET already exists; it needs a cold start"
  rm -f "$lease" "$out"
  mkfifo "$lease"
  mkdir -p "$DATA"
  (cd "$SANDBOX/home" && umask 077 && exec env -i "${ENV_WORDS[@]}" "$BIN" ask-daemon "$INSTANCE" <"$lease" >"$out" 2>>"$LOG") &
  DAEMON_PID=$!
  exec 3>"$lease"
  while [ "$waited" -lt 150 ] && ! grep -qx ready "$out" 2>/dev/null && is_alive "$DAEMON_PID"; do
    sleep 0.1
    waited=$((waited + 1))
  done
  if ! grep -qx ready "$out" 2>/dev/null; then
    stop_daemon
    die "--warm: daemon pid $DAEMON_PID printed no ready line within 15s; its log is $LOG"
  fi
  echo "sandbox_assistants_ask: --warm: daemon pid $DAEMON_PID ready"
}

# Stop the --warm daemon by its own pid, never by name; release the lease.
stop_daemon() {
  if [ -n "$DAEMON_PID" ] && is_alive "$DAEMON_PID" && owned_daemon "$DAEMON_PID"; then
    kill -TERM "$DAEMON_PID" 2>/dev/null || true
    echo "sandbox_assistants_ask: --warm: sent TERM to daemon pid $DAEMON_PID"
  fi
  exec 3>&-
}

# #12951 --runner: one `ta runner run` hosting INSTANCE and RUNNER_OTHER.
RUNNER_PID=""
start_runner() {
  local out="$SANDBOX/runner.stdout" waited=0 other="${INSTANCE_HOME%/*}/$RUNNER_OTHER"
  mkdir -p "$other" "$DATA"
  [ -f "$other/instructions.md" ] || cp "$INSTANCE_HOME/instructions.md" "$other/instructions.md"
  rm -f "$out"
  (cd "$SANDBOX/home" && umask 077 && exec env -i "${ENV_WORDS[@]}" "$BIN" runner run </dev/null >"$out" 2>>"$SANDBOX/runner.stderr") &
  RUNNER_PID=$!
  while [ "$waited" -lt 300 ] && ! grep -qx ready "$out" 2>/dev/null && is_alive "$RUNNER_PID"; do
    sleep 0.1
    waited=$((waited + 1))
  done
  grep -qx ready "$out" 2>/dev/null || { stop_runner; die "--runner: pid $RUNNER_PID printed no ready line within 30s; see $SANDBOX/runner.stderr"; }
  echo "sandbox_assistants_ask: --runner: runner pid $RUNNER_PID ready"
}

# Stop the runner by its own pid, never by name; require exit 143.
stop_runner() {
  local rc=0
  [ -n "$RUNNER_PID" ] || return 0
  if is_alive "$RUNNER_PID" && owned_runner "$RUNNER_PID"; then
    kill -TERM "$RUNNER_PID" 2>/dev/null || true
  fi
  wait "$RUNNER_PID" || rc=$?
  echo "sandbox_assistants_ask: --runner: runner pid $RUNNER_PID exited $rc"
  [ "$rc" -eq 143 ] || STATUS=1
  RUNNER_PID=""
}

# Both instance logs show the runner serving and no on-demand daemon.
check_runner_logs() {
  local id log
  for id in "$INSTANCE" "$RUNNER_OTHER"; do
    log="$DATA/trusty-agents-$id.log"
    grep -q "runner \`$id\`: serving " "$log" 2>/dev/null || { echo "sandbox_assistants_ask: --runner: $id was not served by the runner" >&2; STATUS=1; }
    ! grep -q "ask daemon \`" "$log" 2>/dev/null || { echo "sandbox_assistants_ask: --runner: an on-demand daemon served $id" >&2; STATUS=1; }
  done
}

# See #12453 R2 --memory-daemon: the trusty-memory launcher runs in the
# background; MEM_PID is that launcher's pid (our own child), never the daemon's.
MEM_PID=""
start_memory() {
  local waited=0 wait_secs="${SANDBOX_MEMORY_WAIT_SECS:-60}"
  case "$wait_secs" in ''|*[!0-9]*) die "SANDBOX_MEMORY_WAIT_SECS must be whole seconds: $wait_secs" ;; esac
  mkdir -p "$MEM_DIR"
  # Installed before the spawn, so a refusal or signal from here on stops it.
  trap stop_memory EXIT
  trap 'stop_memory; exit 130' INT
  trap 'stop_memory; exit 143' TERM
  # FASTEMBED_CACHE_DIR may name a cache under the real home; never forward it.
  env -u FASTEMBED_CACHE_DIR "${MEM_ARGV[@]}" >"$MEM_LOG" 2>&1 &
  MEM_PID=$!
  while [ "$waited" -lt $((wait_secs * 10)) ] && [ ! -S "$MEMORY_SOCKET" ] && is_alive "$MEM_PID"; do
    sleep 0.1
    waited=$((waited + 1))
  done
  [ -S "$MEMORY_SOCKET" ] || die "--memory-daemon: no socket at $MEMORY_SOCKET within ${wait_secs}s; see $MEM_LOG"
  echo "sandbox_assistants_ask: --memory-daemon: trusty-memory listening on $MEMORY_SOCKET (launcher pid $MEM_PID)"
}

# Stop the sandbox trusty-memory through its launcher's --stop (pidfile plus
# argv check), then reap that launcher; TERM it by its own pid only if --stop
# left it running. Idempotent: the EXIT trap runs it after INT/TERM did.
# shellcheck disable=SC2329  # invoked through the traps above
stop_memory() {
  local waited=0 rc=0
  [ -n "$MEM_PID" ] || return 0
  "$SCRIPT_DIR/sandbox_memory_daemon.sh" --stop "$MEM_DIR" >>"$MEM_LOG" 2>&1 \
    || echo "sandbox_assistants_ask: --memory-daemon: --stop $MEM_DIR failed; see $MEM_LOG" >&2
  while [ "$waited" -lt 200 ] && is_alive "$MEM_PID"; do
    sleep 0.1
    waited=$((waited + 1))
  done
  if is_alive "$MEM_PID"; then
    kill -TERM "$MEM_PID" 2>/dev/null || true
    echo "sandbox_assistants_ask: --memory-daemon: sent TERM to launcher pid $MEM_PID" >&2
  fi
  wait "$MEM_PID" 2>/dev/null || rc=$?
  echo "sandbox_assistants_ask: --memory-daemon: launcher pid $MEM_PID exited $rc"
  MEM_PID=""
}

# #13322: the ingest takes no model turn, so it never sees the provider key or
# base URL, whether the caller exported them or --provider-key is given.
INGEST_ENV_WORDS=()
for w in "${ENV_WORDS[@]}"; do
  case "$w" in
    OPENROUTER_API_KEY=*|TCODE_OPENROUTER_BASE_URL=*) ;;
    *) INGEST_ENV_WORDS+=("$w") ;;
  esac
done

# #13322: put INGEST_PATH into the sandbox's own OKG, no model turn, no key.
run_ingest() {
  local rc=0
  mkdir -p "$INGEST_ROOT"
  [ ! -L "$INGEST_PATH" ] || die "--ingest: $INGEST_PATH became a symlink"
  cp -- "$INGEST_PATH" "$INGEST_ROOT/${INGEST_PATH##*/}"
  echo "sandbox_assistants_ask: ingest: ${INGEST_ARGV[*]}"
  (cd "$SANDBOX/home" && env -i "${INGEST_ENV_WORDS[@]}" "${INGEST_ARGV[@]}") || rc=$?
  [ "$rc" -eq 0 ] || die "ingest of $INGEST_PATH failed (exit $rc); the ask did not run"
}

# #12836: the plan-tick mode runs its own cases and never reaches the ask.
if [ "$PLAN_TICK" -eq 1 ]; then
  run_plan_tick || exit 1
  exit 0
fi

[ "$MEMORY_DAEMON" -eq 0 ] || start_memory
[ "$MCP_STUBS" -eq 0 ] || seed_mcp_stubs
[ -z "$INGEST_PATH" ] || run_ingest

STATUS=0
if [ -n "$RUNNER_OTHER" ]; then
  start_runner
  run_ask 1
  ARGV=("$BIN" ask "$RUNNER_OTHER" "$QUESTION")
  run_ask 2
  check_runner_logs
  stop_runner
elif [ "$WARM" -eq 1 ]; then
  start_daemon
  run_ask 1
  run_ask 2
  stop_daemon
else
  run_ask 1
fi
echo "sandbox_assistants_ask: ask exit: $STATUS"

waited=0
while [ "$waited" -lt $((IDLE_WAIT_SECS * 10)) ] && ! idle; do
  sleep 0.1
  waited=$((waited + 1))
done
if [ -f "$LOG" ]; then
  echo "sandbox_assistants_ask: daemon lifecycle:"
  grep -E ': ready at |: serving | exited \(' "$LOG" | sed 's/^/  /' || true
fi
if [ -n "$RECORD_LOG" ]; then
  echo "sandbox_assistants_ask: model requests ($RECORD_LOG):"
  sed 's/^/  /' "$RECORD_LOG" 2>/dev/null || echo "  (none recorded)"
fi
if [ -f "$SANDBOX/mcp-stubs/spawns.log" ]; then
  echo "sandbox_assistants_ask: MCP stub starts:"
  sed 's/^/  /' "$SANDBOX/mcp-stubs/spawns.log"
fi
if idle; then
  echo "sandbox_assistants_ask: idle: no daemon serves $INSTANCE and its sockets are gone"
  exit "$STATUS"
fi

echo "sandbox_assistants_ask: the daemon did not exit idle within ${IDLE_WAIT_SECS}s" >&2
for pid in $(served_pids); do
  if is_alive "$pid" && owned_daemon "$pid"; then
    kill -TERM "$pid" 2>/dev/null || true
    echo "sandbox_assistants_ask: sent TERM to pid $pid" >&2
  fi
done
exit 1
