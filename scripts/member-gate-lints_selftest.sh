#!/usr/bin/env bash
#
# member-gate-lints_selftest.sh — self-test for scripts/member-gate-lints.sh
#   (#12452).
#
# Why: the member gate exists so the CI-only lints run before a rollup. A gate
#   that dropped one from its list, or turned a failure into a pass, would
#   report green exactly like a clean tree.
# What: `--list` must name all three lints at rung 3 and the rustdoc ratchet
#   at no rung below 3. The run cases copy the gate into a throwaway fixture
#   whose `scripts/` holds stub lints, so no real lint and no cargo runs: a
#   failing stub fails the gate and the later stubs still run, a missing stub
#   fails it, rung 2 skips the rustdoc stub, and a bad --rung is a usage error.
#
# Usage: bash scripts/member-gate-lints_selftest.sh [--gate <path>]
#   --gate  run the cases against another copy of the gate (mutation demo).
# Exit:  0 when every case behaves; 1 naming each case that does not.
#
# Portability: bash 3.2 (macOS) and bash 5 (Linux CI).

# #7812: re-exec under bash when started from zsh (the harness shell).
if [ -z "${BASH_VERSION:-}" ]; then exec bash "$0" "$@"; fi
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
GATE="$SCRIPT_DIR/member-gate-lints.sh"
if [ "${1:-}" = "--gate" ] && [ -n "${2:-}" ]; then GATE="$2"; fi
PASSED=0
FAILED=0
TMP_ROOT="$(mktemp -d)"
trap 'rm -rf "$TMP_ROOT"' EXIT

ok() { PASSED=$((PASSED + 1)); echo "ok   $1"; }
bad() { FAILED=$((FAILED + 1)); echo "FAIL $1: $2"; }

# new_fixture <name> <tmux-rc> <path-rc> <rustdoc-rc>: the gate plus three
# stub lints. Each stub exits with its code and leaves a marker that it ran.
new_fixture() {
  local dir="$TMP_ROOT/$1"
  mkdir -p "$dir/scripts"
  cp "$GATE" "$dir/scripts/member-gate-lints.sh"
  printf 'touch "%s/ran-tmux"; exit %s\n' "$dir" "$2" > "$dir/scripts/check_tmux_exact_targets.sh"
  printf 'import pathlib, sys\npathlib.Path("%s/ran-path").touch()\nsys.exit(%s)\n' \
    "$dir" "$3" > "$dir/scripts/check_path_literals.py"
  printf 'touch "%s/ran-rustdoc"; exit %s\n' "$dir" "$4" > "$dir/scripts/check_rustdoc_links.sh"
  echo "$dir"
}

# run_gate <dir> <args...>: sets RC and OUT.
run_gate() {
  local dir="$1"
  shift
  RC=0
  OUT="$(bash "$dir/scripts/member-gate-lints.sh" "$@" 2>&1)" || RC=$?
}

# --- the check list (the #12452 regression) ---------------------------------
LIST3="$(bash "$GATE" --rung 3 --list)"
for s in check_tmux_exact_targets.sh check_path_literals.py check_rustdoc_links.sh; do
  if printf '%s\n' "$LIST3" | grep -q "scripts/$s\$"; then
    ok "rung 3 list names $s"
  else
    bad "rung 3 list names $s" "got: $LIST3"
  fi
done
for r in 1 2; do
  L="$(bash "$GATE" --rung "$r" --list)"
  if printf '%s\n' "$L" | grep -q 'check_rustdoc_links' \
    || ! printf '%s\n' "$L" | grep -q 'check_tmux_exact_targets' \
    || ! printf '%s\n' "$L" | grep -q 'check_path_literals'; then
    bad "rung $r list is the two static scans only" "got: $L"
  else
    ok "rung $r list is the two static scans only"
  fi
done

# --- run cases against stubs -------------------------------------------------
d="$(new_fixture all-pass 0 0 0)"
run_gate "$d" --rung 3
if [ "$RC" -eq 0 ] && [ -f "$d/ran-tmux" ] && [ -f "$d/ran-path" ] && [ -f "$d/ran-rustdoc" ] \
  && printf '%s\n' "$OUT" | tail -n 1 | grep -q $'^VERDICT\tPASS'; then
  ok "all stubs pass: exit 0, every stub ran"
else
  bad "all stubs pass" "rc=$RC out=$OUT"
fi

d="$(new_fixture path-fails 0 1 0)"
run_gate "$d" --rung 3
if [ "$RC" -eq 1 ] && [ -f "$d/ran-rustdoc" ] \
  && printf '%s\n' "$OUT" | tail -n 1 | grep -q 'check_path_literals.py (exit 1)'; then
  ok "a failing lint fails the gate and later lints still run"
else
  bad "a failing lint fails the gate" "rc=$RC out=$OUT"
fi

d="$(new_fixture rustdoc-fails 0 0 3)"
run_gate "$d" --rung 4
if [ "$RC" -eq 1 ] && printf '%s\n' "$OUT" | tail -n 1 | grep -q 'check_rustdoc_links.sh (exit 3)'; then
  ok "a rustdoc no-verdict exit (3) fails the gate"
else
  bad "a rustdoc no-verdict exit fails the gate" "rc=$RC out=$OUT"
fi

d="$(new_fixture rung2-skips-rustdoc 0 0 1)"
run_gate "$d" --rung 2
if [ "$RC" -eq 0 ] && [ ! -f "$d/ran-rustdoc" ]; then
  ok "rung 2 does not run the rustdoc ratchet"
else
  bad "rung 2 does not run the rustdoc ratchet" "rc=$RC out=$OUT"
fi

d="$(new_fixture missing 0 0 0)"
rm "$d/scripts/check_tmux_exact_targets.sh"
run_gate "$d" --rung 1
if [ "$RC" -eq 1 ] && printf '%s\n' "$OUT" | grep -q 'check_tmux_exact_targets.sh (missing)'; then
  ok "a missing lint script fails the gate"
else
  bad "a missing lint script fails the gate" "rc=$RC out=$OUT"
fi

for args in "" "--rung" "--rung 0" "--rung 7" "--rung x"; do
  # shellcheck disable=SC2086   # word-split the case's arguments
  run_gate "$d" $args
  if [ "$RC" -eq 2 ]; then
    ok "usage error for '${args}'"
  else
    bad "usage error for '${args}'" "rc=$RC out=$OUT"
  fi
done

echo "member-gate-lints selftest: ${PASSED} passed, ${FAILED} failed"
[ "$FAILED" -eq 0 ]
