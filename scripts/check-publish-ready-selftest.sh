#!/usr/bin/env bash
#
# check-publish-ready-selftest.sh — version parsing in check-publish-ready.sh.
#
# Why: the script's read_package_version() matched only X.Y.Z, so the mandatory
#   publish gate refused a pre-release crate such as 0.19.0-rc.1.
# What: sources the script (CHECK_PUBLISH_READY_SOURCE_ONLY=1, no main) and feeds
#   read_package_version() fixture manifests: stable and -rc.N versions
#   must print the version; garbage and dependency-only pins must fail.
#   CHECK_PUBLISH_READY=<path> runs the same cases against another copy, which
#   shows they can fail (the pre-fix file fails every rc case).
# Usage: bash scripts/check-publish-ready-selftest.sh
# Test: this IS the test; ci.yml's `changes` job runs it.

set -uo pipefail
REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SCRIPT="${CHECK_PUBLISH_READY:-${REPO_ROOT}/scripts/check-publish-ready.sh}"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/check-publish-ready-selftest.XXXXXX")"
trap 'rm -rf "${WORK}"' EXIT

CASES=0
FAILURES=0

# expect <label> <manifest-body> <want-version | FAIL>
expect() {
  local label="$1" body="$2" want="$3" out rc
  printf '%s\n' "${body}" > "${WORK}/Cargo.toml"
  out="$(CHECK_PUBLISH_READY_SOURCE_ONLY=1 bash -c \
    'source "$1" && read_package_version "$2"' _ "${SCRIPT}" "${WORK}/Cargo.toml" 2>/dev/null)"
  rc=$?
  CASES=$((CASES + 1))
  if [[ "${want}" == "FAIL" ]]; then
    if [[ "${rc}" -ne 0 && -z "${out}" ]]; then echo "  PASS: ${label}"; return; fi
  elif [[ "${rc}" -eq 0 && "${out}" == "${want}" ]]; then
    echo "  PASS: ${label}"; return
  fi
  echo "  FAIL: ${label} (rc=${rc} out='${out}' want='${want}')"
  FAILURES=$((FAILURES + 1))
}

pkg() { printf '[package]\nname = "x"\nversion = "%s"\n' "$1"; }

expect "release X.Y.Z"            "$(pkg 1.2.3)"          1.2.3
expect "stable 0.19.0"            "$(pkg 0.19.0)"         0.19.0
expect "rc.1"                     "$(pkg 0.19.0-rc.1)"    0.19.0-rc.1
expect "rc.12"                    "$(pkg 2.0.0-rc.12)"    2.0.0-rc.12
expect "beta.1 refused"           "$(pkg 0.19.0-beta.1)"  FAIL
expect "alpha refused"            "$(pkg 2.0.0-alpha)"    FAIL
expect "bare rc refused"          "$(pkg 0.19.0-rc)"      FAIL
expect "rc.0 refused"             "$(pkg 0.19.0-rc.0)"    FAIL
expect "rc.01 refused"            "$(pkg 0.19.0-rc.01)"   FAIL
expect "rc.1.2 refused"           "$(pkg 0.19.0-rc.1.2)"  FAIL
expect "build metadata refused"   "$(pkg 0.19.0+b1)"      FAIL
expect "garbage text"             "$(pkg abc)"            FAIL
expect "two-part version"         "$(pkg 1.2)"            FAIL
expect "trailing dash"            "$(pkg 1.2.3-)"         FAIL
expect "trailing junk"            "$(pkg '1.2.3 junk')"   FAIL
expect "dependency pin only"      '[dependencies]
foo = { version = "1.2.3" }' FAIL

if [[ "${FAILURES}" -eq 0 ]]; then
  echo "check-publish-ready-selftest: ${CASES} case(s), all pass"
  exit 0
fi
echo "check-publish-ready-selftest: ${FAILURES} of ${CASES} case(s) FAILED" >&2
exit 1
