#!/usr/bin/env bash
#
# kani_prove.sh — on-demand Kani proof run for trusty-delegation-guard (#13954).
#
# Usage: scripts/kani_prove.sh [--faulty] [--help]
#
#   (no flag)  Prove every harness in HARNESSES. Exit 0 only when each one is
#              selected, verifies, reports no unsupported construct, finishes
#              inside KANI_TIMEOUT_SECS, and satisfies every kani::cover!.
#   --faulty   Copy this worktree with `cp -a` into one exact `mktemp -d` path,
#              delete the `Some(Verdict::Revise) if self.rule_refs.is_empty()`
#              arm of DgVerdict::validate in the copy, and prove there. Exit 0
#              only when the proof FAILS on its specification assertion. The
#              copy is removed afterwards by that exact path. The worktree
#              itself is never edited.
#
# Environment:
#   KANI_TIMEOUT_SECS  wall-clock limit per harness (default 1800).
#   KANI_LOG_DIR       where per-harness logs go (default: a new mktemp -d).
#
# Runs on the Linux build host only. It refuses macOS: Kani is never installed or run
# on the Mac. It also refuses any Kani version other than KANI_VERSION.
#
# Exit codes: 0 pass (or, with --faulty, the expected failure); 1 a harness
# failed, was not selected, timed out, hit an unsupported construct or left a
# cover unsatisfied (or, with --faulty, the fault was not caught); 2 wrong
# host, wrong Kani version, or a usage/setup error.

set -euo pipefail

# The one pinned Kani version. Change it here, and only here, when the build host's Kani
# is upgraded on purpose.
KANI_VERSION="0.68.0"

CRATE="trusty-delegation-guard"
# Explicit harness list, by full path (matched with --exact).
HARNESSES=(
    "verdict_proofs::validate_ok_iff_spec"
)
FAULT_FILE="crates/trusty-delegation-guard/src/verdict.rs"
FAULT_LINE='            Some(Verdict::Revise) if self.rule_refs.is_empty() => {'
TIMEOUT_SECS="${KANI_TIMEOUT_SECS:-1800}"

usage() { sed -n '5,5p' "$0"; }

faulty=0
case "${1:-}" in
    "") ;;
    --faulty) faulty=1 ;;
    -h | --help) sed -n '3,28p' "$0"; exit 0 ;;
    *) echo "kani_prove: unknown argument: $1" >&2; usage >&2; exit 2 ;;
esac
if [[ $# -gt 1 ]]; then
    echo "kani_prove: too many arguments" >&2; usage >&2; exit 2
fi

if [[ "$(uname -s)" == "Darwin" ]]; then
    echo "kani_prove: refusing to run on macOS. Run this on the Linux build host, not macOS (#13954)." >&2
    exit 2
fi
for tool in cargo timeout; do
    command -v "$tool" > /dev/null || { echo "kani_prove: $tool not found" >&2; exit 2; }
done
found_version="$(cargo kani --version 2> /dev/null | awk '{print $NF}' || true)"
if [[ "$found_version" != "$KANI_VERSION" ]]; then
    echo "kani_prove: need Kani $KANI_VERSION, found '${found_version:-none}'." >&2
    exit 2
fi

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
log_dir="${KANI_LOG_DIR:-$(mktemp -d "${TMPDIR:-/tmp}/kani-logs.XXXXXX")}"
mkdir -p "$log_dir"

# run_harness <tree> <harness> <log>: runs one harness under the timeout and
# sets the globals `rc` (cargo kani exit status) and `secs` (wall time).
run_harness() {
    local tree="$1" harness="$2" log="$3" start
    start=$SECONDS
    rc=0
    (cd "$tree" && timeout --kill-after=30 "$TIMEOUT_SECS" \
        cargo kani -p "$CRATE" --harness "$harness" --exact) > "$log" 2>&1 || rc=$?
    secs=$((SECONDS - start))
}

# check_log <harness> <log>: prints the reason a clean run fails, or nothing.
check_log() {
    local harness="$1" log="$2" covers
    if [[ $rc -eq 124 || $rc -eq 137 ]]; then echo "timed out after ${TIMEOUT_SECS}s"; return; fi
    if ! grep -qF "Checking harness ${harness}" "$log"; then
        echo "harness not found or not selected"; return
    fi
    if grep -qi "unsupported construct" "$log"; then
        echo "unsupported construct"; return
    fi
    if [[ $rc -ne 0 ]] || ! grep -q "VERIFICATION:- SUCCESSFUL" "$log"; then
        echo "verification failed (exit $rc)"; return
    fi
    # Cover checks: their check name carries `.cover.`; the Status line
    # follows the name. A plain assertion may be UNREACHABLE in std code, so
    # only cover checks are judged here.
    if awk '/^Check [0-9]+: /{cover = ($0 ~ /\.cover\./)}
            cover && /Status: (UNSATISFIABLE|UNREACHABLE)/{bad = 1}
            END{exit !bad}' "$log"; then
        echo "a cover is UNSATISFIABLE or UNREACHABLE"; return
    fi
    covers="$(grep -oE '[0-9]+ of [0-9]+ cover properties satisfied' "$log" || true)"
    if [[ -z "$covers" ]]; then echo "no cover summary"; return; fi
    read -r sat _ total _ <<< "$covers"
    if [[ "$sat" != "$total" || "$total" -eq 0 ]]; then
        echo "covers: $covers"; return
    fi
}

if [[ $faulty -eq 0 ]]; then
    failures=0
    for h in "${HARNESSES[@]}"; do
        log="$log_dir/${h//::/__}.log"
        run_harness "$repo_root" "$h" "$log"
        reason="$(check_log "$h" "$log")"
        if [[ -z "$reason" ]]; then
            echo "PASS $h ${secs}s"
        else
            echo "FAIL $h ${secs}s: $reason (log: $log)"
            failures=$((failures + 1))
        fi
    done
    [[ $failures -eq 0 ]] || exit 1
    exit 0
fi

# --faulty: one copy at one exact path, removed by that path only.
faulty_dir="$(mktemp -d "${TMPDIR:-/tmp}/kani-faulty.XXXXXX")"
# shellcheck disable=SC2329 # invoked by the EXIT trap below
cleanup() {
    if [[ -n "${faulty_dir:-}" && -d "$faulty_dir" ]]; then
        rm -rf -- "$faulty_dir"
    fi
}
trap cleanup EXIT

tree="$faulty_dir/tree"
cp -a "$repo_root" "$tree"
target="$tree/$FAULT_FILE"
matches="$(grep -cxF "$FAULT_LINE" "$target" || true)"
if [[ "$matches" != "1" ]]; then
    echo "kani_prove: fault site found $matches times in $FAULT_FILE, need 1" >&2
    exit 2
fi
before="$(wc -l < "$target")"
# Delete the arm: its header line, its body line and its closing brace.
awk -v site="$FAULT_LINE" '$0 == site {skip = 3} skip > 0 {skip--; next} {print}' \
    "$target" > "$target.faulty"
mv "$target.faulty" "$target"
after="$(wc -l < "$target")"
if [[ $((before - after)) -ne 3 ]] || grep -qF "revise without rule_ref" "$target"; then
    echo "kani_prove: the fault did not apply cleanly" >&2
    exit 2
fi

h="${HARNESSES[0]}"
log="$log_dir/${h//::/__}.faulty.log"
run_harness "$tree" "$h" "$log"
if [[ $rc -ne 124 && $rc -ne 137 && $rc -ne 0 ]] \
    && grep -qF "Checking harness ${h}" "$log" \
    && grep -q "VERIFICATION:- FAILED" "$log" \
    && grep -qF "Failed Checks: validate() disagrees with the" "$log"; then
    echo "PASS (fault caught) $h ${secs}s"
    exit 0
fi
echo "FAIL (fault not caught) $h ${secs}s: exit $rc (log: $log)"
exit 1
