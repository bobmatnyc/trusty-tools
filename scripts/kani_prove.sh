#!/usr/bin/env bash
#
# kani_prove.sh — on-demand Kani proof run for trusty-delegation-guard (#13954).
#
# Usage: scripts/kani_prove.sh [--faulty[=revise|swap|all]] [--help]
#        scripts/kani_prove.sh --judge=clean|okerr|reason <exit status> <log>
#
#   (no flag)        Prove every harness in HARNESSES. Exit 0 only when each one
#                    is selected, finishes inside KANI_TIMEOUT_SECS, has no check
#                    that fails or stays undecided, and reports exactly
#                    EXPECTED_COVERS kani::cover! checks, all satisfied.
#   --faulty=revise  Fault: delete the `Some(Verdict::Revise) if
#                    self.rule_refs.is_empty()` arm of DgVerdict::validate. Exit 0
#                    only when the Ok/Err assertion of the proof is the one check
#                    that fails. The reason assertion after it does not fail too:
#                    Kani ends a path at its first failed assertion.
#   --faulty=swap    Fault: swap the reason strings "allow with failure_category"
#                    and "revise without rule_ref" in DgVerdict::validate. Exit 0
#                    only when the rejection-reason assertion is the one check
#                    that fails (the swap keeps Ok/Err).
#   --faulty         Same as --faulty=revise.
#   --faulty=all     Run revise, then swap. Exit 0 only when both are caught.
#   --judge=...      Judge a saved log without running Kani, on any host: `clean`
#                    as a proof run, `okerr` or `reason` as a fault run that must
#                    fail at that assertion. <exit status> is cargo kani's.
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
# Proofs run on the Linux build host only. The script refuses macOS: Kani is never
# installed or run on the Mac. It also refuses any Kani version other than
# KANI_VERSION. Measured there with Kani 0.68.0, build included: about 160 s and
# 5.9 GB peak for the proof, 135 to 170 s for each fault and 6.5 GB peak for both.
#
# Exit codes: 0 pass (or, with --faulty, every expected failure); 1 a harness
# failed, was not selected, timed out, reached an unsupported construct or had
# the wrong cover count or an unsatisfied cover (or, with --faulty, a fault was
# not caught); 2 wrong host, wrong Kani version, or a usage/setup error.
#
# Test: scripts/kani_prove_selftest.sh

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
# Descriptions of the two harness assertions that a fault must fail.
OKERR_CHECK="validate() Ok/Err disagrees with the §4.5 specification"
REASON_CHECK="validate() rejection reason differs from spec_reason"
TIMEOUT_SECS="${KANI_TIMEOUT_SECS:-1800}"

usage() { sed -n '5,6p' "$0"; }

faults=()
judge=""
max_args=1
case "${1:-}" in
    "") ;;
    --faulty | --faulty=revise) faults=(revise) ;;
    --faulty=swap) faults=(swap) ;;
    --faulty=all) faults=(revise swap) ;;
    --judge=clean | --judge=okerr | --judge=reason) judge="${1#--judge=}"; max_args=3 ;;
    -h | --help) awk 'NR > 2 && !/^#/ {exit} NR > 2' "$0"; exit 0 ;;
    *) echo "kani_prove: unknown argument: $1" >&2; usage >&2; exit 2 ;;
esac
if [[ $# -gt $max_args ]]; then
    echo "kani_prove: too many arguments" >&2; usage >&2; exit 2
fi

# judge_log <harness> <clean|okerr|reason> <exit status> <log>: prints why the
# run is not the wanted one, or nothing. It reads each check's own Status and
# requires the summary, the verdict and the last line to agree with them, so a
# truncated or changed log is never accepted.
judge_log() {
    local harness="$1" want="$2" status="$3" log="$4" expected=""
    case "$want" in
        okerr) expected="$OKERR_CHECK" ;;
        reason) expected="$REASON_CHECK" ;;
    esac
    if [[ $status -eq 124 || $status -eq 137 ]]; then echo "timed out after ${TIMEOUT_SECS}s"; return; fi
    awk -v harness="$harness" -v expected="$expected" -v rc="$status" -v covers="$EXPECTED_COVERS" '
        function no(reason) { if (why == "") why = reason }
        /^Checking harness / { runs++; if ($0 != "Checking harness " harness "...") other = 1 }
        /^RESULTS:$/ { listing = 1; next }
        /^SUMMARY:$/ { listing = 0; next }
        listing && /^Check [0-9]+: / {
            n++
            if ($2 != n ":") gap = 1
            name[n] = $0; sub(/^Check [0-9]+: /, "", name[n])
            next
        }
        listing && /^[ \t]*- Status: / { state[n] = $NF; next }
        listing && /^[ \t]*- Description: / { text[n] = $0; sub(/^[ \t]*- Description: /, "", text[n]); next }
        /^ \*\* [0-9]+ of [0-9]+ failed/ { sums++; sum_failed = $2; sum_checks = $4 }
        /^ \*\* [0-9]+ of [0-9]+ cover properties satisfied/ { cover_sums++; sum_sat = $2; sum_covers = $4 }
        /^VERIFICATION:- / { verdicts++; verdict = $0 }
        /^Complete - / { ends++; end = $0 }
        END {
            if (runs != 1 || other) no("harness not selected, or the build failed")
            for (i = 1; i <= n; i++) {
                own = (index(name[i], harness ".assertion.") == 1)
                if (state[i] == "") gap = 1
                else if (name[i] ~ /\.cover\.[0-9]+$/) {
                    seen++
                    if (state[i] == "SATISFIED") sat++
                    else if (expected == "") no("cover is " state[i] ": " text[i])
                    else if (state[i] != "UNSATISFIABLE" && state[i] != "UNREACHABLE") no("cover is " state[i] ": " text[i])
                } else if (state[i] == "FAILURE") {
                    failed++
                    # Kani prints the message of assert! inside a second pair of quotes.
                    if (expected != "" && own && text[i] == "\"\"" expected "\"\"") hits++
                    else if (name[i] ~ /\.unsupported_construct\./) no("unsupported construct reached: " name[i])
                    else no("check failed: " name[i] " " text[i])
                } else if (state[i] != "SUCCESS" && (own || state[i] != "UNREACHABLE")) no("check is " state[i] ": " name[i])
            }
            if (gap || !n) no("incomplete check list")
            if (expected != "" && hits != 1) no("expected assertion did not fail exactly once: " expected)
            if (sums != 1 || sum_failed != failed + 0 || sum_checks != n - seen) no("summary missing or not matching the checks")
            if (cover_sums != 1 || sum_sat != sat + 0 || sum_covers != seen + 0) no("cover summary missing or not matching the covers")
            if (seen != covers) no("covers: " seen + 0 ", expected " covers)
            if (rc != (expected == "" ? 0 : 1)) no("unexpected exit status " rc)
            if (verdicts != 1 || verdict != "VERIFICATION:- " (expected == "" ? "SUCCESSFUL" : "FAILED")) no("verdict missing or unexpected")
            if (ends != 1 || end != "Complete - " (expected == "" ? "1 successfully verified harnesses, 0 failures" : "0 successfully verified harnesses, 1 failures") ", 1 total.") no("final line missing or unexpected")
            if (why != "") print why
        }' "$log"
}

if [[ -n "$judge" ]]; then
    if [[ $# -ne 3 || ! "$2" =~ ^[0-9]+$ || ! -r "$3" ]]; then
        echo "kani_prove: --judge needs an exit status and a readable log" >&2; usage >&2; exit 2
    fi
    reason="$(judge_log "${HARNESSES[0]}" "$judge" "$2" "$3")"
    if [[ -n "$reason" ]]; then echo "FAIL ($judge) $reason"; exit 1; fi
    echo "PASS ($judge)"
    exit 0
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

if [[ ${#faults[@]} -eq 0 ]]; then
    failures=0
    for h in "${HARNESSES[@]}"; do
        log="$log_dir/${h//::/__}.log"
        run_harness "$repo_root" "$h" "$log"
        reason="$(judge_log "$h" clean "$rc" "$log")"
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
# `caught` to 1 when the expected assertion is the one failed check. It always
# returns 0 and is never called in a `||` list, so `set -e` stays in force.
run_fault() {
    local fault="$1" tree target h log want reason
    faulty_dir="$(mktemp -d "${TMPDIR:-/tmp}/kani-faulty-${fault}.XXXXXX")"
    tree="$faulty_dir/tree"
    cp -a "$repo_root" "$tree"
    target="$tree/$FAULT_FILE"
    case "$fault" in
        revise) apply_revise "$target"; want=okerr ;;
        swap) apply_swap "$target"; want=reason ;;
    esac

    h="${HARNESSES[0]}"
    log="$log_dir/${h//::/__}.faulty-${fault}.log"
    run_harness "$tree" "$h" "$log"
    cleanup
    caught=0
    reason="$(judge_log "$h" "$want" "$rc" "$log")"
    if [[ -z "$reason" ]]; then
        caught=1
        echo "PASS (fault $fault caught) $h ${secs}s"
    else
        echo "FAIL (fault $fault not caught) $h ${secs}s: $reason (log: $log)"
    fi
}

failures=0
for fault in "${faults[@]}"; do
    run_fault "$fault"
    if [[ $caught -ne 1 ]]; then failures=$((failures + 1)); fi
done
[[ $failures -eq 0 ]] || exit 1
exit 0
