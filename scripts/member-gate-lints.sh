#!/usr/bin/env bash
#
# member-gate-lints.sh — run the CI-only lint scripts as part of a member gate
#   (#12452).
#
# Why: a rollup member has no PR of its own, so GitHub CI never runs on it.
#   Seven lints run ONLY in CI — the tmux exact-target scan, the path-literal
#   ratchet, the rustdoc broken-link ratchet, the teardown-guard scan, the
#   startup-context budget, the engine import-path scan and the
#   non-exhaustive error-enum scan — so a member could pass every gate its rung
#   names and still turn the rollup PR red (#12448). This script is the one
#   local command that runs them before a member head is offered.
#
# What: runs every check in CHECKS whose minimum rung is at or below --rung,
#   in order, and does NOT stop at the first failure, so one red lint cannot
#   hide another. Exit 0 only when every applicable check ran and exited 0.
#   A failing check, or a check script that is missing, fails the gate: there
#   is no warning-only outcome (Fail-Open Check). The LAST output line is a
#   `VERDICT PASS|FAIL` row naming the exit status.
#
#   Rungs: the six static scans take seconds each and run at every rung, as CI
#   runs them on every change set (the `changes` job's steps carry no `if:`;
#   the tmux and teardown jobs skip only a diff their detector calls
#   irrelevant, and fail closed). The rustdoc ratchet runs `cargo doc
#   --workspace` once per feature lane, so it runs at rung 3 and above. It has no per-crate mode, and one is not cheap: its
#   doc-unit census, feature-lane coverage and baseline all assume a
#   workspace run (docs/reference/ci-scripts.md).
#
# Usage: scripts/member-gate-lints.sh --rung <1-6> [--list]
#   --list   print the checks this rung runs, one `<min-rung> <script>` row
#            each, and run nothing.
# Exit:  0 pass; 1 a check failed or is missing; 2 usage error.
#
# Test: scripts/member-gate-lints_selftest.sh
#
# Portability: bash 3.2 (macOS) and bash 5 (Linux CI).

# #7812: re-exec under bash when started from zsh (the harness shell).
if [ -z "${BASH_VERSION:-}" ]; then exec bash "$0" "$@"; fi
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

# #12452: the CI-only lints a member gate runs. One row per check:
#   <min-rung> <interpreter> <script under scripts/>
CHECKS=(
  "1 bash check_tmux_exact_targets.sh"
  "1 python3 check_path_literals.py"
  "3 bash check_rustdoc_links.sh"
  "1 bash check_teardown_guard.sh"
  "1 bash check_context_budget.sh"
  "1 bash check_engine_import_path.sh"
  "1 bash check_non_exhaustive_errors.sh"
)

usage() {
  echo "usage: scripts/member-gate-lints.sh --rung <1-6> [--list]" >&2
  printf 'VERDICT\tFAIL\texit 2\tusage error\n'
  exit 2
}

RUNG=""
LIST=0
while [ "$#" -gt 0 ]; do
  case "$1" in
    --rung)
      [ -n "${2:-}" ] || usage
      RUNG="$2"
      shift 2
      ;;
    --list) LIST=1; shift ;;
    -h|--help) usage ;;
    *) echo "member-gate-lints: unknown argument: $1" >&2; usage ;;
  esac
done
case "$RUNG" in
  [1-6]) ;;
  *) echo "member-gate-lints: --rung must be 1 to 6, got '${RUNG}'" >&2; usage ;;
esac

FAILURES=()
RAN=0
for row in "${CHECKS[@]}"; do
  # shellcheck disable=SC2086   # the row is three space-separated fields
  set -- $row
  min="$1" interp="$2" script="$3"
  [ "$RUNG" -ge "$min" ] || continue
  if [ "$LIST" -eq 1 ]; then
    printf '%s\t%s\n' "$min" "scripts/$script"
    continue
  fi
  path="$ROOT/scripts/$script"
  echo "member-gate-lints: running scripts/$script" >&2
  if [ ! -f "$path" ]; then
    echo "member-gate-lints: FAIL scripts/$script is missing" >&2
    FAILURES+=("scripts/$script (missing)")
    continue
  fi
  RAN=$((RAN + 1))
  rc=0
  (cd "$ROOT" && "$interp" "$path") || rc=$?
  if [ "$rc" -ne 0 ]; then
    echo "member-gate-lints: FAIL scripts/$script exited $rc" >&2
    FAILURES+=("scripts/$script (exit $rc)")
  fi
done

[ "$LIST" -eq 0 ] || exit 0

if [ "${#FAILURES[@]}" -gt 0 ]; then
  printf 'VERDICT\tFAIL\texit 1\t%s failure(s): %s\n' "${#FAILURES[@]}" "${FAILURES[*]}"
  exit 1
fi
printf 'VERDICT\tPASS\texit 0\t%s check(s) at rung %s\n' "$RAN" "$RUNG"
