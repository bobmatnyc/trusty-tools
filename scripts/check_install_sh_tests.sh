#!/usr/bin/env bash
#
# check_install_sh_tests.sh — run every tests/test-install-*.sh under bash and
#   under dash, and prove the run can fail (#13997).
#
# Why: no CI job ran the install.sh unit tests, so the #13995 regression (the
#   newest tag was a prerelease, which install.sh picked and then rejected)
#   reached main and a release. `curl | sh` runs install.sh under the host's
#   /bin/sh, which is dash on Debian and Ubuntu, so each test runs once per
#   shell.
# What: the default mode runs each tests/test-install-*.sh once with
#   INSTALL_SH_SHELL=bash and once with INSTALL_SH_SHELL=dash, prints one
#   `PASS|FAIL <shell> <test>` line per run, and fails when any run fails or
#   no test file exists. `--selftest` applies each mutation below to install.sh,
#   runs the default mode, and requires the FAIL line the mutation must cause;
#   install.sh is restored from a copy after each mutation and on exit.
# Env: ALLOW_SKIP is passed through to tests/test-install-path.sh.
# Usage: scripts/check_install_sh_tests.sh [--selftest]
# Exit: 0 pass; 1 a failed run, or a mutation that went unnoticed; 2 usage,
#   or bash or dash missing.
# Test: `--selftest` is this script's fail-first check; ci.yml's
#   `install-sh-tests` job runs both modes.

set -uo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
bash "$(dirname "${BASH_SOURCE[0]}")/lib/require_full.sh" "$REPO_ROOT" || exit 2 # #14249
cd "$REPO_ROOT" || exit 2
SHELLS="bash dash"

for sh in $SHELLS; do
  command -v "$sh" >/dev/null 2>&1 || { echo "error: $sh is not on PATH" >&2; exit 2; }
done

# run_all — every test file under every shell; one summary line per run.
run_all() {
  local rc=0 t sh found=0
  for t in tests/test-install-*.sh; do
    [ -f "$t" ] || continue
    found=1
    for sh in $SHELLS; do
      echo "::group::$sh $t"
      if INSTALL_SH_SHELL="$sh" "./$t"; then
        echo "::endgroup::"
        echo "PASS $sh $t"
      else
        echo "::endgroup::"
        echo "FAIL $sh $t"
        rc=1
      fi
    done
  done
  if [ "$found" -eq 0 ]; then
    echo "FAIL no tests/test-install-*.sh found"
    rc=1
  fi
  return "$rc"
}

# Mutations: `<name>|<perl -pi expression>|<FAIL line the run must print>`.
# 1. A bash array, which dash cannot parse: only the dash runs can catch it.
# No field may contain `|`, the separator.
# 2. The #13995 bug: the strict X.Y.Z tag match loses its closing quote, so a
#    prerelease tag is chosen again.
MUTATIONS='
bash array at the top of install.sh|print "_m13997=(x)\n" if $. == 2|FAIL dash tests/test-install-path.sh
prerelease tag accepted (#13995)|s/\[0-9\]\+\\""/[0-9]+"/|FAIL bash tests/test-install-resolve-version.sh
'

selftest() {
  local backup out failures=0 name expr want
  backup="$(mktemp)"
  cp install.sh "$backup"
  # shellcheck disable=SC2064  # expand $backup now: the path is fixed
  trap "cp '$backup' install.sh; rm -f '$backup'" EXIT
  while IFS='|' read -r name expr want; do
    [ -n "$name" ] || continue
    perl -pi -e "$expr" install.sh
    if cmp -s install.sh "$backup"; then
      echo "SELFTEST FAIL: '$name' did not change install.sh"
      failures=$((failures + 1))
      continue
    fi
    out="$(run_all 2>&1)"
    cp "$backup" install.sh
    if printf '%s\n' "$out" | grep -qxF "$want"; then
      echo "SELFTEST ok: '$name' -> $want"
    else
      echo "SELFTEST FAIL: '$name' did not print '$want'; summary was:"
      printf '%s\n' "$out" | grep -E '^(PASS|FAIL) '
      failures=$((failures + 1))
    fi
  done <<<"$MUTATIONS"
  [ "$failures" -eq 0 ]
}

case "${1:-}" in
  "") run_all ;;
  --selftest) selftest ;;
  *) echo "usage: $0 [--selftest]" >&2; exit 2 ;;
esac
