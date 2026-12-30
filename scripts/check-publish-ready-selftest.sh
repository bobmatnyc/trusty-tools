#!/usr/bin/env bash
#
# check-publish-ready-selftest.sh — version parsing in check-publish-ready.sh.
#
# Why: the script's read_package_version() matched only X.Y.Z, so the mandatory
#   publish gate refused a pre-release crate such as 0.19.0-rc.1. Its later
#   form skipped a refused package line and read a dependency table's version.
# What: extracts read_package_version() from the script and feeds it fixture
#   manifests that carry a dependency table after [package]: stable and -rc.N
#   versions print; every other package version fails with "refused" and is
#   never replaced by the dependency's version. A last case executes the script
#   with CHECK_PUBLISH_READY_SOURCE_ONLY=1 and expects the gate to still run.
#   CHECK_PUBLISH_READY=<path> runs the same cases against another copy, which
#   shows they can fail.
# Usage: bash scripts/check-publish-ready-selftest.sh
# Test: this IS the test; ci.yml's `changes` job runs it.

set -uo pipefail
REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SCRIPT="${CHECK_PUBLISH_READY:-${REPO_ROOT}/scripts/check-publish-ready.sh}"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/check-publish-ready-selftest.XXXXXX")"
trap 'rm -rf "${WORK}"' EXIT

CASES=0
FAILURES=0

# expect <label> <manifest-body> <want-version | FAIL:<message fragment>>
expect() {
  local label="$1" body="$2" want="$3" out rc err
  printf '%s\n' "${body}" > "${WORK}/Cargo.toml"
  out="$(bash -c 'eval "$(grep -E "^SEMVER_RE=" "$1" || true)"; eval "$(awk "/^read_package_version\\(\\) \\{/,/^\\}/" "$1")"; read_package_version "$2"' \
    _ "${SCRIPT}" "${WORK}/Cargo.toml" 2>"${WORK}/err")"
  rc=$?
  err="$(cat "${WORK}/err")"
  CASES=$((CASES + 1))
  if [[ "${want}" == FAIL:* ]]; then
    if [[ "${rc}" -ne 0 && -z "${out}" && "${err}" == *"${want#FAIL:}"* ]]; then
      echo "  PASS: ${label}"; return
    fi
  elif [[ "${rc}" -eq 0 && "${out}" == "${want}" ]]; then
    echo "  PASS: ${label}"; return
  fi
  echo "  FAIL: ${label} (rc=${rc} out='${out}' err='${err}' want='${want}')"
  FAILURES=$((FAILURES + 1))
}

# [package] version, then a dotted dependency table with its own version line.
pkg() { printf '[package]\nname = "x"\nversion = "%s"\n\n[dependencies.dep]\nversion = "1.0.200"\n' "$1"; }

expect "release X.Y.Z"            "$(pkg 1.2.3)"          1.2.3
expect "stable 0.19.0"            "$(pkg 0.19.0)"         0.19.0
expect "rc.1"                     "$(pkg 0.19.0-rc.1)"    0.19.0-rc.1
expect "rc.12"                    "$(pkg 2.0.0-rc.12)"    2.0.0-rc.12
expect "beta.1 refused"           "$(pkg 0.19.0-beta.1)"  "FAIL:refused"
expect "alpha refused"            "$(pkg 2.0.0-alpha)"    "FAIL:refused"
expect "bare rc refused"          "$(pkg 0.19.0-rc)"      "FAIL:refused"
expect "rc.0 refused"             "$(pkg 0.19.0-rc.0)"    "FAIL:refused"
expect "rc.01 refused"            "$(pkg 0.19.0-rc.01)"   "FAIL:refused"
expect "rc.1.2 refused"           "$(pkg 0.19.0-rc.1.2)"  "FAIL:refused"
expect "build metadata refused"   "$(pkg 0.19.0+b1)"      "FAIL:refused"
expect "garbage text refused"     "$(pkg abc)"            "FAIL:refused"
expect "two-part refused"         "$(pkg 1.2)"            "FAIL:refused"
expect "trailing dash refused"    "$(pkg 1.2.3-)"         "FAIL:refused"
expect "trailing junk refused"    "$(pkg '1.2.3 junk')"   "FAIL:refused"
expect "no package version"       '[dependencies.dep]
name = "dep"' "FAIL:could not find"

# The gate must always run when the script is executed, whatever the env holds.
CASES=$((CASES + 1))
gate_out="$(CHECK_PUBLISH_READY_SOURCE_ONLY=1 bash "${SCRIPT}" 2>&1)"
gate_rc=$?
if [[ "${gate_rc}" -eq 2 && "${gate_out}" == *"Usage: scripts/check-publish-ready.sh"* ]]; then
  echo "  PASS: executed script runs the gate despite CHECK_PUBLISH_READY_SOURCE_ONLY=1"
else
  echo "  FAIL: executed script skipped the gate (rc=${gate_rc} out='${gate_out}')"
  FAILURES=$((FAILURES + 1))
fi

if [[ "${FAILURES}" -eq 0 ]]; then
  echo "check-publish-ready-selftest: ${CASES} case(s), all pass"
  exit 0
fi
echo "check-publish-ready-selftest: ${FAILURES} of ${CASES} case(s) FAILED" >&2
exit 1
