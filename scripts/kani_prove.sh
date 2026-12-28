#!/usr/bin/env bash
#
# kani_prove.sh — on-demand Kani proof run for trusty-delegation-guard (#13954).
#
# Usage: scripts/kani_prove.sh [--faulty[=revise|swap|all]] [--help]
#
#   (no flag)        Prove every harness in HARNESSES. Exit 0 only when each one
#                    is selected, verifies, reports no unsupported construct,
#                    finishes inside KANI_TIMEOUT_SECS, and reports exactly
#                    EXPECTED_COVERS kani::cover! checks, all satisfied.
#   --faulty=revise  Fault: delete the `Some(Verdict::Revise) if
#                    self.rule_refs.is_empty()` arm of DgVerdict::validate. Exit 0
#                    only when the proof FAILS on both its Ok/Err assertion and
#                    its rejection-reason assertion.
#   --faulty=swap    Fault: swap the reason strings "allow with failure_category"
#                    and "revise without rule_ref" in DgVerdict::validate. Exit 0
#                    only when the proof FAILS on its rejection-reason assertion
#                    and NOT on its Ok/Err assertion (the swap keeps Ok/Err).
#   --faulty         Same as --faulty=revise.
#   --faulty=all     Run revise, then swap. Exit 0 only when both are caught.
#
#   Each fault copies this worktree with `cp -a` into its own exact `mktemp -d`
#   path, edits verdict.rs in the copy, checks that the edit applied, and
#   proves there. A build error or timeout is never a pass. The copy is removed
#   afterwards by that exact path. The worktree itself is never edited.
#
# Environment:
#   KANI_TIMEOUT_SECS  wall-clock limit per harness (default 1800).
#   KANI_LOG_DIR       where per-harness logs go (default: a new mktemp -d).
#
# Runs on the Linux build host only. It refuses macOS: Kani is never installed or run
# on the Mac. It also refuses any Kani version other than KANI_VERSION.
#
# Exit codes: 0 pass (or, with --faulty, every expected failure); 1 a harness
# failed, was not selected, timed out, hit an unsupported construct or had the
# wrong cover count or an unsatisfied cover (or, with --faulty, a fault was not
# caught); 2 wrong host, wrong Kani version, or a usage/setup error.

set -euo pipefail

# The one pinned Kani version. Change it here, and only here, when the build host's Kani
# is upgraded on purpose.
KANI_VERSION="0.68.0"

CRATE="trusty-delegation-guard"
# Explicit harness list, by full path (matched with --exact).
HARNESSES=(
    "verdict_proofs::validate_ok_iff_spec"
)
# kani::cover! checks in validate_ok_iff_spec. A run reporting any other count
# fails, so a cover deleted or added without updating this number is caught.
EXPECTED_COVERS=9
FAULT_FILE="crates/trusty-delegation-guard/src/verdict.rs"
# --faulty=revise: the header line of the arm it deletes.
REVISE_LINE='            Some(Verdict::Revise) if self.rule_refs.is_empty() => {'
# --faulty=swap: the two reason lines whose strings it exchanges.
ALLOW_REASON_LINE='                Err(DgError::MalformedVerdict("allow with failure_category"))'
REVISE_REASON_LINE='                Err(DgError::MalformedVerdict("revise without rule_ref"))'
# Failed-check descriptions of the harness assertions (prefixes, matched -F).
OKERR_CHECK="Failed Checks: validate() Ok/Err disagrees with the"
REASON_CHECK="Failed Checks: validate() rejection reason differs from spec_reason"
TIMEOUT_SECS="${KANI_TIMEOUT_SECS:-1800}"

usage() { sed -n '5,5p' "$0"; }

faults=()
case "${1:-}" in
    "") ;;
    --faulty | --faulty=revise) faults=(revise) ;;
    --faulty=swap) faults=(swap) ;;
    --faulty=all) faults=(revise swap) ;;
    -h | --help) sed -n '3,37p' "$0"; exit 0 ;;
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
# Kani prints "Kani Rust Verifier <version> (cargo plugin)", then a CBMC line.
found_version="$(cargo kani --version 2> /dev/null | sed -n 's/^Kani Rust Verifier \([^ ]*\).*/\1/p' || true)"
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
    # Kani lists every unsupported construct it compiled, also unreachable ones;
    # only a check of one that does not hold means that the proof reached it.
    if awk '/^Check [0-9]+: /{unsup = ($0 ~ /\.unsupported_construct\./)}
            unsup && /Status: / && !/Status: (SUCCESS|UNREACHABLE)/{bad = 1}
            END{exit !bad}' "$log"; then
        echo "unsupported construct reached"; return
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
    if [[ "$(printf '%s\n' "$covers" | wc -l)" -ne 1 ]]; then
        echo "more than one cover summary"; return
    fi
    read -r sat _ total _ <<< "$covers"
    if [[ "$total" -ne $EXPECTED_COVERS ]]; then
        echo "covers: $covers, expected $EXPECTED_COVERS"; return
    fi
    if [[ "$sat" != "$total" ]]; then
        echo "covers: $covers"; return
    fi
}

if [[ ${#faults[@]} -eq 0 ]]; then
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

# --faulty: each fault gets one copy at one exact path, removed by that path only.
faulty_dir=""
# shellcheck disable=SC2329 # invoked by the EXIT trap and after each fault
cleanup() {
    if [[ -n "${faulty_dir:-}" && -d "$faulty_dir" ]]; then
        rm -rf -- "$faulty_dir"
    fi
    faulty_dir=""
}
trap cleanup EXIT

# need_once <file> <line>: exits 2 unless <line> occurs exactly once in <file>.
need_once() {
    local n
    n="$(grep -cxF "$2" "$1" || true)"
    if [[ "$n" != "1" ]]; then
        echo "kani_prove: fault site found $n times in $FAULT_FILE, need 1: $2" >&2
        exit 2
    fi
}

# line_of <file> <line>: the line number of the one exact match.
line_of() { grep -nxF "$2" "$1" | cut -d: -f1; }

# apply_revise <file>: deletes the Revise arm (header, body, closing brace).
apply_revise() {
    local target="$1" before after
    need_once "$target" "$REVISE_LINE"
    before="$(wc -l < "$target")"
    awk -v site="$REVISE_LINE" '$0 == site {skip = 3} skip > 0 {skip--; next} {print}' \
        "$target" > "$target.faulty"
    mv "$target.faulty" "$target"
    after="$(wc -l < "$target")"
    if [[ $((before - after)) -ne 3 ]] || grep -qF "revise without rule_ref" "$target"; then
        echo "kani_prove: the revise fault did not apply cleanly" >&2
        exit 2
    fi
}

# apply_swap <file>: exchanges the two reason lines in place.
apply_swap() {
    local target="$1" allow_at revise_at before after
    need_once "$target" "$ALLOW_REASON_LINE"
    need_once "$target" "$REVISE_REASON_LINE"
    allow_at="$(line_of "$target" "$ALLOW_REASON_LINE")"
    revise_at="$(line_of "$target" "$REVISE_REASON_LINE")"
    before="$(wc -l < "$target")"
    awk -v a="$ALLOW_REASON_LINE" -v r="$REVISE_REASON_LINE" \
        '$0 == a {print r; next} $0 == r {print a; next} {print}' \
        "$target" > "$target.faulty"
    mv "$target.faulty" "$target"
    after="$(wc -l < "$target")"
    if [[ "$before" -ne "$after" ]] \
        || [[ "$(line_of "$target" "$REVISE_REASON_LINE")" != "$allow_at" ]] \
        || [[ "$(line_of "$target" "$ALLOW_REASON_LINE")" != "$revise_at" ]]; then
        echo "kani_prove: the swap fault did not apply cleanly" >&2
        exit 2
    fi
}

# run_fault <revise|swap>: proves on a faulted copy and sets the global
# `caught` to 1 when the proof failed at the expected assertion. It always
# returns 0 and is never called in a `||` list, so `set -e` stays in force.
run_fault() {
    local fault="$1" tree target h log
    faulty_dir="$(mktemp -d "${TMPDIR:-/tmp}/kani-faulty-${fault}.XXXXXX")"
    tree="$faulty_dir/tree"
    cp -a "$repo_root" "$tree"
    target="$tree/$FAULT_FILE"
    case "$fault" in
        revise) apply_revise "$target" ;;
        swap) apply_swap "$target" ;;
    esac

    h="${HARNESSES[0]}"
    log="$log_dir/${h//::/__}.faulty-${fault}.log"
    run_harness "$tree" "$h" "$log"
    cleanup
    caught=0
    if [[ $rc -ne 124 && $rc -ne 137 && $rc -ne 0 ]] \
        && grep -qF "Checking harness ${h}" "$log" \
        && grep -q "VERIFICATION:- FAILED" "$log" \
        && grep -qF "$REASON_CHECK" "$log"; then
        case "$fault" in
            revise) if grep -qF "$OKERR_CHECK" "$log"; then caught=1; fi ;;
            swap) if ! grep -qF "$OKERR_CHECK" "$log"; then caught=1; fi ;;
        esac
    fi
    if [[ $caught -eq 1 ]]; then
        echo "PASS (fault $fault caught) $h ${secs}s"
    else
        echo "FAIL (fault $fault not caught) $h ${secs}s: exit $rc (log: $log)"
    fi
}

failures=0
for fault in "${faults[@]}"; do
    run_fault "$fault"
    if [[ $caught -ne 1 ]]; then failures=$((failures + 1)); fi
done
[[ $failures -eq 0 ]] || exit 1
exit 0
