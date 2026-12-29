#!/usr/bin/env bash
#
# member-gate-lints.sh — run the CI-only script checks as part of a member gate
#   (#12452, #12542).
#
# Why: a rollup member has no PR of its own, so GitHub CI never runs on it.
#   The script checks below run ONLY in CI, so a member could pass every gate
#   its rung names and still turn the rollup PR red: #12448 (the first seven
#   lints), then q10 #12538 (TCP-listener check) and q11 #12540 (rustdoc
#   intra-doc links). This script is the one local command that runs them
#   before a member head is offered, or before a PR push.
#
# What: runs every check in CHECKS whose minimum rung is at or below --rung and
#   whose scope applies to the branch, in order, and does NOT stop at the first
#   failure, so one red check cannot hide another. Each check runs with the
#   exact command and flags of the CI step its row names; nothing here
#   re-derives a check's logic. Exit 0 only when every applicable check ran and
#   exited 0. A failing check, or a check script that is missing, fails the
#   gate: there is no warning-only outcome (Fail-Open Check). The LAST output
#   line is a `VERDICT PASS|FAIL` row naming each failed check.
#
#   Scope, relative to the merge-base of --base (default origin/main) and HEAD,
#   decided by CI's own detectors, never by a list kept here:
#     always   CI runs the check on every change set. These are whole-tree
#              text or manifest scans that take seconds (check_line_cap.sh
#              about a minute) and have no per-crate mode, so they run
#              whole-tree, as CI does; that covers every touched crate.
#     rustdoc  ci.yml's `rustdoc-links` job: scripts/rustdoc-links-scope.sh,
#              fed by scripts/detect-docs-only.sh, answers skip / ordinary /
#              release; `release` adds --require-published, as the job does.
#              The ratchet itself has no per-crate mode (its doc-unit census,
#              lanes and baseline assume `cargo doc --workspace`), so when it
#              runs it runs workspace-wide (docs/reference/ci-scripts.md).
#     crates:<a>,<b>
#              the check reads only those crates and their dependency closure;
#              it runs when scripts/ci-crate-relevance.sh answers `true` for
#              any of them. CI runs it on every change set; skipping it
#              elsewhere only skips a run whose inputs did not change.
#   Every detector fails closed: a missing helper or an error runs the check
#   (rustdoc at its widest, `release`, scope).
#
#   Rungs: the static scans run at every rung, as CI runs them on every change
#   set. A check that builds (the rustdoc ratchet, the trusty-okf boundary's
#   `cargo check`) starts at rung 3.
#
# Usage: scripts/member-gate-lints.sh --rung <1-6> [--base <ref>] [--list]
#   --base   diff base for scoping (default origin/main). The detectors diff
#            merge-base..HEAD, so commit before running.
#   --list   print the checks this rung runs, one `<min-rung> <scope> <script>`
#            row each (tab-separated), and run nothing.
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
bash "$SCRIPT_DIR/lib/require_full.sh" "$ROOT" || exit 2 # #14249

# #12452, #12542: the CI-only checks a member gate runs. One row per check,
# `|`-separated: <min-rung>|<interpreter>|<script under scripts/>|<scope>|<CI step>
CHECKS=(
  "1|bash|check_tmux_exact_targets.sh|always|ci.yml tmux-exact-targets: the gate step after its selftest"
  "1|python3|check_path_literals.py|always|ci.yml changes: Hard-coded project-home / config-dir path gate"
  "3|bash|check_rustdoc_links.sh|rustdoc|ci.yml rustdoc-links: cargo doc + broken-link ratchet"
  "1|bash|check_teardown_guard.sh|always|ci.yml teardown-guard: Every durable write holds the teardown guard"
  "1|bash|check_context_budget.sh|always|ci.yml changes: Startup-context budget gate"
  "1|bash|check_engine_import_path.sh|always|ci.yml changes: Engine import-path gate"
  "1|bash|check_non_exhaustive_errors.sh|always|ci.yml changes: Non-exhaustive error-enum gate"
  "1|bash|check_line_cap.sh|always|line-cap.yml line-cap: Enforce SLOC file cap"
  "1|bash|check_generated_regions.sh|always|line-cap.yml line-cap: Every generated doc region has an owning test"
  "1|bash|check_no_tcp_listeners.sh|always|line-cap.yml line-cap: No TCP listener outside the allowlist (ADR-0032)"
  "1|bash|check_demo_intentions.sh|always|line-cap.yml line-cap: Demo test intentions only in declared demo paths"
  "1|bash|check_dev_dep_edges.sh|always|line-cap.yml dev-dep-edges: No crate's dev/build deps reach outside its normal tree"
  "3|bash|check_okf_boundary.sh|crates:trusty-okf,trusty-assistants|line-cap.yml okf-boundary: trusty-okf keeps its boundary"
)

usage() {
  echo "usage: scripts/member-gate-lints.sh --rung <1-6> [--base <ref>] [--list]" >&2
  printf 'VERDICT\tFAIL\texit 2\tusage error\n'
  exit 2
}

RUNG=""
LIST=0
BASE="origin/main"
while [ "$#" -gt 0 ]; do
  case "$1" in
    --rung)
      [ -n "${2:-}" ] || usage
      RUNG="$2"
      shift 2
      ;;
    --base)
      [ -n "${2:-}" ] || usage
      BASE="$2"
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

# rustdoc_scope: prints skip|ordinary|release from ci.yml's own two detectors,
# run the way the `rustdoc-links` job runs them for a pull_request. Fails
# closed to `release`.
rustdoc_scope() {
  local det="$ROOT/scripts/detect-docs-only.sh" sc="$ROOT/scripts/rustdoc-links-scope.sh"
  local docs_only="" branch subject out
  if [ ! -f "$det" ] || [ ! -f "$sc" ]; then
    echo "member-gate-lints: rustdoc scope helper missing; running at release scope (fail closed)" >&2
    echo release
    return 0
  fi
  # An error leaves docs_only empty, which rustdoc-links-scope.sh reads as
  # `ordinary` (the job's own fail-closed rule).
  docs_only="$(cd "$ROOT" && env -u GITHUB_OUTPUT DOCS_ONLY_BASE="$BASE" bash "$det" 2>/dev/null \
    | sed -n 's/^docs_only=//p')" || docs_only=""
  branch="$(git -C "$ROOT" rev-parse --abbrev-ref HEAD 2>/dev/null)" || branch=""
  subject="$(git -C "$ROOT" log -1 --format=%s 2>/dev/null)" || subject=""
  if ! out="$(cd "$ROOT" && env -u GITHUB_OUTPUT EVENT_NAME=pull_request DOCS_ONLY="$docs_only" \
      PR_TITLE="$subject" PR_HEAD_REF="$branch" bash "$sc")"; then
    out=release
  fi
  case "$out" in
    skip|ordinary|release) echo "$out" ;;
    *) echo release ;;
  esac
}

# crates_relevant <a,b,...>: exit 0 when scripts/ci-crate-relevance.sh answers
# `true` for any named crate. A missing helper or any error is relevant.
crates_relevant() {
  local rel="$ROOT/scripts/ci-crate-relevance.sh" crate ans
  if [ ! -f "$rel" ]; then
    echo "member-gate-lints: ci-crate-relevance.sh missing; running (fail closed)" >&2
    return 0
  fi
  for crate in $(printf '%s\n' "$1" | tr ',' ' '); do
    ans="$(cd "$ROOT" && env -u GITHUB_OUTPUT CRATE_RELEVANCE_BASE="$BASE" bash "$rel" "$crate" \
      2>/dev/null)" || ans=true
    [ "$ans" = "false" ] || return 0
  done
  return 1
}

FAILURES=()
RAN=0
SKIPPED=0
for row in "${CHECKS[@]}"; do
  IFS='|' read -r min interp script scope ci_step <<EOF
$row
EOF
  [ "$RUNG" -ge "$min" ] || continue
  if [ "$LIST" -eq 1 ]; then
    printf '%s\t%s\t%s\n' "$min" "$scope" "scripts/$script"
    continue
  fi
  args=()
  case "$scope" in
    always) ;;
    rustdoc)
      rs="$(rustdoc_scope)"
      if [ "$rs" = "skip" ]; then
        echo "member-gate-lints: skip scripts/$script (Cargo-inert change set, as CI skips it)" >&2
        SKIPPED=$((SKIPPED + 1))
        continue
      fi
      if [ "$rs" = "release" ]; then args=(--require-published); fi
      ;;
    crates:*)
      if ! crates_relevant "${scope#crates:}"; then
        echo "member-gate-lints: skip scripts/$script (no change reaches ${scope#crates:})" >&2
        SKIPPED=$((SKIPPED + 1))
        continue
      fi
      ;;
    *)
      echo "member-gate-lints: FAIL scripts/$script has unknown scope '$scope'" >&2
      FAILURES+=("scripts/$script (bad scope)")
      continue
      ;;
  esac
  path="$ROOT/scripts/$script"
  echo "member-gate-lints: running scripts/$script${args[*]:+ ${args[*]}}" >&2
  if [ ! -f "$path" ]; then
    echo "member-gate-lints: FAIL scripts/$script is missing" >&2
    FAILURES+=("scripts/$script (missing)")
    continue
  fi
  RAN=$((RAN + 1))
  rc=0
  (cd "$ROOT" && "$interp" "$path" ${args[@]+"${args[@]}"}) || rc=$?
  if [ "$rc" -ne 0 ]; then
    echo "member-gate-lints: FAIL scripts/$script exited $rc [CI: $ci_step]" >&2
    FAILURES+=("scripts/$script (exit $rc)")
  fi
done

[ "$LIST" -eq 0 ] || exit 0

if [ "${#FAILURES[@]}" -gt 0 ]; then
  printf 'VERDICT\tFAIL\texit 1\t%s failure(s): %s\n' "${#FAILURES[@]}" "${FAILURES[*]}"
  exit 1
fi
printf 'VERDICT\tPASS\texit 0\t%s check(s) at rung %s, %s out of scope\n' "$RAN" "$RUNG" "$SKIPPED"
