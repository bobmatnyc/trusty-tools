#!/usr/bin/env bash
#
# member-gate-lints_selftest.sh — self-test for scripts/member-gate-lints.sh
#   (#12452, #12542).
#
# Why: the member gate exists so the CI-only lints run before a rollup. A gate
#   that dropped one from its list, or turned a failure into a pass, would
#   report green exactly like a clean tree.
# What: `--list` must name every check at rung 3, and the two building checks
#   (rustdoc ratchet, trusty-okf boundary) at no rung below 3. The run cases
#   copy the gate into a throwaway fixture whose `scripts/` holds stub checks,
#   so no real check and no cargo runs: each check's failing stub fails the gate
#   and the later stubs still run, a missing stub fails it, rung 2 skips the
#   building stubs, and a bad --rung is a usage error. Stub scope detectors
#   prove the scoping (#12542): a `skip` rustdoc scope and an all-`false` crate
#   relevance skip their checks, a `release` scope passes --require-published,
#   and with no detector at all every check still runs (fail closed).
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

# #12452, #12542: every check the gate must run. The two building checks are
# rung 3+; the rest run at every rung.
STATIC_LINTS="check_tmux_exact_targets.sh check_path_literals.py check_teardown_guard.sh
check_context_budget.sh check_engine_import_path.sh check_non_exhaustive_errors.sh
check_line_cap.sh check_generated_regions.sh check_no_tcp_listeners.sh
check_demo_intentions.sh check_dev_dep_edges.sh"
BUILD_LINTS="check_rustdoc_links.sh check_okf_boundary.sh"
ALL_LINTS="$STATIC_LINTS $BUILD_LINTS"

ok() { PASSED=$((PASSED + 1)); echo "ok   $1"; }
bad() { FAILED=$((FAILED + 1)); echo "FAIL $1: $2"; }

# new_fixture <name> [<failing-lint> <rc>]: the gate plus one stub per lint.
# Each stub leaves a `ran-<lint>` marker and exits 0, except the named one,
# which exits <rc>.
new_fixture() {
  local dir="$TMP_ROOT/$1" fail="${2:-}" frc="${3:-0}" s rc
  mkdir -p "$dir/scripts/lib"
  cp "$GATE" "$dir/scripts/member-gate-lints.sh"
  cp "$(dirname "$GATE")/lib/require_full.sh" "$dir/scripts/lib/"
  for s in $ALL_LINTS; do
    rc=0
    if [ "$s" = "$fail" ]; then rc="$frc"; fi
    case "$s" in
      *.py)
        printf 'import pathlib, sys\npathlib.Path("%s/ran-%s").touch()\nsys.exit(%s)\n' \
          "$dir" "$s" "$rc" > "$dir/scripts/$s"
        ;;
      *) printf 'echo "$*" > "%s/ran-%s"; exit %s\n' "$dir" "$s" "$rc" > "$dir/scripts/$s" ;;
    esac
  done
  echo "$dir"
}

# run_gate <dir> <args...>: sets RC and OUT.
run_gate() {
  local dir="$1"
  shift
  RC=0
  OUT="$(bash "$dir/scripts/member-gate-lints.sh" "$@" 2>&1)" || RC=$?
}

# all_ran <dir>: every stub left its marker.
all_ran() {
  local s
  for s in $ALL_LINTS; do [ -f "$1/ran-$s" ] || return 1; done
}

# --- the check list (the #12452 regression) ---------------------------------
LIST3="$(bash "$GATE" --rung 3 --list)"
for s in $ALL_LINTS; do
  if printf '%s\n' "$LIST3" | grep -q "scripts/$s\$"; then
    ok "rung 3 list names $s"
  else
    bad "rung 3 list names $s" "got: $LIST3"
  fi
done
for r in 1 2; do
  L="$(bash "$GATE" --rung "$r" --list)"
  good=1
  for s in $BUILD_LINTS; do
    if printf '%s\n' "$L" | grep -q "$s"; then good=0; fi
  done
  for s in $STATIC_LINTS; do
    printf '%s\n' "$L" | grep -q "scripts/$s\$" || good=0
  done
  if [ "$good" -eq 1 ]; then
    ok "rung $r list is the static scans only"
  else
    bad "rung $r list is the static scans only" "got: $L"
  fi
done

# --- run cases against stubs -------------------------------------------------
d="$(new_fixture all-pass)"
run_gate "$d" --rung 3
if [ "$RC" -eq 0 ] && all_ran "$d" \
  && printf '%s\n' "$OUT" | tail -n 1 | grep -q $'^VERDICT\tPASS'; then
  ok "all stubs pass: exit 0, every stub ran"
else
  bad "all stubs pass" "rc=$RC out=$OUT"
fi

# One failure-path row per lint: its failing stub fails the gate, the VERDICT
# names it, and every other stub still ran.
for s in $ALL_LINTS; do
  d="$(new_fixture "fails-$s" "$s" 1)"
  run_gate "$d" --rung 3
  if [ "$RC" -eq 1 ] && all_ran "$d" \
    && printf '%s\n' "$OUT" | tail -n 1 | grep -qF "scripts/$s (exit 1)"; then
    ok "a failing $s fails the gate and the other lints still run"
  else
    bad "a failing $s fails the gate" "rc=$RC out=$OUT"
  fi
done

d="$(new_fixture rustdoc-no-verdict check_rustdoc_links.sh 3)"
run_gate "$d" --rung 4
if [ "$RC" -eq 1 ] && printf '%s\n' "$OUT" | tail -n 1 | grep -q 'check_rustdoc_links.sh (exit 3)'; then
  ok "a rustdoc no-verdict exit (3) fails the gate"
else
  bad "a rustdoc no-verdict exit fails the gate" "rc=$RC out=$OUT"
fi

d="$(new_fixture rung2-skips-builds check_rustdoc_links.sh 1)"
run_gate "$d" --rung 2
if [ "$RC" -eq 0 ] && [ ! -f "$d/ran-check_rustdoc_links.sh" ] \
  && [ ! -f "$d/ran-check_okf_boundary.sh" ]; then
  ok "rung 2 does not run the building checks"
else
  bad "rung 2 does not run the building checks" "rc=$RC out=$OUT"
fi

# --- scoping (#12542): stub detectors in place of CI's own ------------------
# stub_scope <dir> <rustdoc-scope> <relevance>: detect-docs-only.sh and
# rustdoc-links-scope.sh answer <rustdoc-scope>; ci-crate-relevance.sh answers
# <relevance> for every crate.
stub_scope() {
  printf 'echo docs_only=false\n' > "$1/scripts/detect-docs-only.sh"
  printf 'echo %s\n' "$2" > "$1/scripts/rustdoc-links-scope.sh"
  printf 'echo %s\n' "$3" > "$1/scripts/ci-crate-relevance.sh"
}

d="$(new_fixture scope-skip)"
stub_scope "$d" skip false
run_gate "$d" --rung 3
if [ "$RC" -eq 0 ] && [ ! -f "$d/ran-check_rustdoc_links.sh" ] \
  && [ ! -f "$d/ran-check_okf_boundary.sh" ] && [ -f "$d/ran-check_line_cap.sh" ] \
  && printf '%s\n' "$OUT" | tail -n 1 | grep -q '2 out of scope'; then
  ok "an out-of-scope branch skips rustdoc and okf, and still runs the scans"
else
  bad "an out-of-scope branch skips rustdoc and okf" "rc=$RC out=$OUT"
fi

d="$(new_fixture scope-release)"
stub_scope "$d" release true
run_gate "$d" --rung 3
if [ "$RC" -eq 0 ] && grep -qx -- '--require-published' "$d/ran-check_rustdoc_links.sh" \
  && [ -f "$d/ran-check_okf_boundary.sh" ]; then
  ok "a release scope passes --require-published; a relevant crate runs okf"
else
  bad "a release scope passes --require-published" "rc=$RC out=$OUT"
fi

d="$(new_fixture scope-ordinary)"
stub_scope "$d" ordinary false
run_gate "$d" --rung 3
if [ "$RC" -eq 0 ] && [ -f "$d/ran-check_rustdoc_links.sh" ] \
  && [ -z "$(cat "$d/ran-check_rustdoc_links.sh")" ]; then
  ok "an ordinary scope runs the ratchet bare, as CI does"
else
  bad "an ordinary scope runs the ratchet bare" "rc=$RC out=$OUT"
fi

d="$(new_fixture missing)"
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
