#!/usr/bin/env bash
#
# sandbox_ta_exec.sh — the credential launch wrapper for
# scripts/sandbox_assistants_ask.sh --provider-key (issue #13322) and
# scripts/sandbox_code_daemon.sh --provider-key (#12707). Never run by hand.
#
# Why: `--provider-key REF` hands `ta ask` ONE provider key by vault
#   reference. `tm secrets exec` resolves REF and sets OPENROUTER_API_KEY in
#   this wrapper's environment, so the value never reaches an argv or a file.
#   That exec runs with the caller's environment (it needs the caller's HOME
#   and project checkout to reach the vault), so this wrapper clears
#   everything else before `ta` starts. `env -i NAME=value` is not usable: it
#   would put the value on argv.
# What: usage `sandbox_ta_exec.sh SANDBOX WORD... -- CMD...`. Each WORD is a
#   `NAME=value` pinned for the child; none holds the key (the launcher
#   drops the caller's own OPENROUTER_API_KEY when --provider-key is given).
#   Refuses unless OPENROUTER_API_KEY is set. Then, in order: close the
#   grant-token fd (refusing a malformed TRUSTY_SECRETS_TOKEN_FD) and every
#   other fd above stderr, cd to SANDBOX/home (#9161), unset every exported
#   variable and function except PATH and OPENROUTER_API_KEY (and bash's own
#   read-only SHELLOPTS and BASHOPTS, dropped at the exec; xtrace is forced off), export the
#   WORDs, and exec `env -u _ -u SHLVL CMD...`. Output names variables only,
#   never a value.
#   Residual risk (same as sandbox_exec.sh, Architect ruling Q3): until `ta`
#   runs, a process of the same user can read the value from this process's
#   environment (`ps eww`).
# Exit: 1 on a refusal; otherwise the exec'd command's status.
#
# Test: scripts/sandbox_assistants_ask_selftest.sh (the `provider-key` case),
#   scripts/sandbox_code_daemon_selftest.sh (the `provider-key` cases).
# Portability: bash 3.2 (macOS) and bash 5 (Linux).

set -euo pipefail
# #13322: a caller's `bash -x` (or an exported SHELLOPTS=xtrace) would trace
# the value-bearing expansions below. Off before anything reads the key.
set +x

refuse() {
  echo "sandbox_ta_exec: refused: $*" >&2
  exit 1
}

NAME=OPENROUTER_API_KEY
[ "$#" -ge 3 ] || refuse "usage: sandbox_ta_exec.sh SANDBOX WORD... -- CMD..."
SANDBOX="$1"
shift
WORDS=()
while [ "$#" -gt 0 ] && [ "$1" != "--" ]; do
  WORDS+=("$1")
  shift
done
[ "${#WORDS[@]}" -gt 0 ] || refuse "no NAME=value WORD before --"
[ "$#" -ge 2 ] || refuse "no command after --"
shift
# Fail closed: no fallback to any other source of the value.
[ -n "${!NAME:-}" ] || refuse "$NAME is not set; tm secrets exec did not inject it"
for w in "${WORDS[@]}"; do
  case "$w" in
    "$NAME"=*) refuse "a WORD names $NAME; the key comes only from tm secrets exec" ;;
    [A-Za-z_]*=*) ;;
    *) refuse "a WORD is not NAME=value" ;;
  esac
done

# `tm secrets exec` leaves its grant-token fd open and names it in
# TRUSTY_SECRETS_TOKEN_FD; a child holding it could re-resolve the credential.
if [ -n "${TRUSTY_SECRETS_TOKEN_FD+set}" ]; then
  case "$TRUSTY_SECRETS_TOKEN_FD" in
    [1-9] | [1-9][0-9] | [1-9][0-9][0-9] | [1-9][0-9][0-9][0-9]) ;;
    *) refuse "TRUSTY_SECRETS_TOKEN_FD is not an fd number" ;;
  esac
  [ "$TRUSTY_SECRETS_TOKEN_FD" -gt 2 ] || refuse "TRUSTY_SECRETS_TOKEN_FD names stdio"
  eval "exec $TRUSTY_SECRETS_TOKEN_FD<&-" || refuse "cannot close the token fd"
fi
for fdpath in /dev/fd/*; do
  fd="${fdpath##*/}"
  case "$fd" in
    '' | *[!0-9]*) refuse "cannot list open fds: $fdpath" ;;
  esac
  [ "$fd" -le 2 ] || eval "exec $fd<&-" || refuse "cannot close fd $fd"
done

# SHELLOPTS and BASHOPTS are bash's own read-only exports; `env -u` drops them.
KEEP=" PATH $NAME SHELLOPTS BASHOPTS "
# This script's own variables must not leak past the loop, nor be unset by it.
export -n SANDBOX NAME WORDS KEEP var fn fd fdpath w

# #9161: before the unset loop, so the PWD and OLDPWD it sets are cleared too.
cd "$SANDBOX/home" || refuse "cannot enter <dir>/home: $SANDBOX/home"

for var in $(compgen -e); do
  case "$KEEP" in
    *" $var "*) ;;
    *) unset "$var" 2>/dev/null || refuse "cannot clear $var" ;;
  esac
done
# Exported functions travel as BASH_FUNC_* entries that `compgen -e` omits.
for fn in $(declare -F -x | awk '{print $3}'); do
  unset -f "$fn"
done

for w in "${WORDS[@]}"; do
  # shellcheck disable=SC2163  # $w is a whole NAME=value word, validated above
  export "$w"
done

exec env -u _ -u SHLVL -u SHELLOPTS -u BASHOPTS "$@"
