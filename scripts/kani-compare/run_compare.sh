#!/usr/bin/env bash
#
# run_compare.sh — unit tests vs Kani proof on identical mutants of
# DgVerdict::validate (#13954 pilot). See scripts/kani-compare/README.md.
#
# Usage: scripts/kani-compare/run_compare.sh [--help]
#
# Runs on the Linux build host from a clean checkout whose code equals the pin
# a943b877b0 (only scripts/kani-compare/ may differ). For the unmutated tree
# and then for each mutant patch in scripts/kani-compare/mutants/, it runs the
# named verdict_schema unit tests and the Kani harness, each under
# /usr/bin/time -v and timeout, records the outcome and cost per step in
# results.tsv, and reverts the tree with `git checkout -- .`.
#
# Environment:
#   KANI_COMPARE_OUT         output directory (default: a new mktemp -d).
#   KANI_COMPARE_TOTAL_SECS  total wall-clock budget for all steps (default 3600).
#   KANI_COMPARE_STEP_SECS   cap for any one step (default 1800, as kani_prove.sh).
#   CARGO_TARGET_DIR, CARGO_BUILD_JOBS are used as set; nothing is overridden.
#
# Installs nothing. Cargo runs with CARGO_NET_OFFLINE=true, so only the local
# registry cache is used. The host name is replaced by <host> in every file.
#
# Exit codes: 0 the run completed (outcomes are data, not a verdict); 2 wrong
# host, missing tool, wrong Kani version, dirty or wrong tree, or a patch that
# does not apply.

set -euo pipefail

PIN="a943b877b0c983d0f76d9874a4572996fd03cb5a"
CRATE="trusty-delegation-guard"
TEST_FILE="crates/trusty-delegation-guard/tests/verdict_schema.rs"
# Same harness and flags as scripts/kani_prove.sh (HARNESSES, EXPECTED_COVERS).
HARNESS="verdict_proofs::validate_ok_iff_spec"
EXPECTED_COVERS=9
# Every #[test] in verdict_schema.rs, found with
#   grep -A1 '^#\[test\]' tests/verdict_schema.rs | grep -oE '^fn [a-z0-9_]+'
# status_and_verdict_must_agree is one of the ten. Checked against the file at start.
TESTS=(
    verdict_round_trips_through_json
    unknown_verdict_key_is_rejected
    allow_with_failure_category_is_rejected
    revise_without_rule_ref_is_rejected
    status_and_verdict_must_agree
    mismatch_of_exactly_300_ascii_chars_is_ok
    mismatch_of_301_ascii_chars_is_rejected
    mismatch_of_300_two_byte_chars_is_ok
    mismatch_of_301_two_byte_chars_is_rejected
    verdict_citing_foreign_rule_is_rejected
)
# Run order: the four mutants the brief names first, so a capped run still
# answers them.
MUTANTS=(
    revise
    swap
    len300_ge
    no_receipt_guard
    receipt_no_account
    unavailable_fc_ignored
    swap_findings_disagree
    swap_disagree_receipt
    chars_to_len
    max_chars_301
)
TOTAL_SECS="${KANI_COMPARE_TOTAL_SECS:-3600}"
STEP_SECS="${KANI_COMPARE_STEP_SECS:-1800}"

case "${1:-}" in
    "") ;;
    -h | --help) sed -n '3,27p' "$0"; exit 0 ;;
    *) echo "run_compare: unknown argument: $1" >&2; exit 2 ;;
esac

die() { echo "run_compare: $*" >&2; exit 2; }

[[ "$(uname -s)" == "Linux" ]] || die "run this on the Linux build host only (#13954)."
for tool in cargo git timeout perl awk /usr/bin/time; do
    command -v "$tool" > /dev/null || die "$tool not found; this script installs nothing."
done

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$repo_root"
mutant_dir="scripts/kani-compare/mutants"

kani_version="$(grep -m1 -oE '^KANI_VERSION="[^"]+"' scripts/kani_prove.sh | cut -d'"' -f2)"
found_version="$(cargo kani --version 2> /dev/null | awk '{print $NF}' || true)"
[[ "$found_version" == "$kani_version" ]] \
    || die "need Kani $kani_version (scripts/kani_prove.sh), found '${found_version:-none}'."

# The tree must be clean and its code must equal the pin.
if ! git diff --quiet || ! git diff --cached --quiet; then
    die "tracked files are modified; use a clean checkout."
fi
git cat-file -e "${PIN}^{commit}" 2> /dev/null || die "pin $PIN is not in this clone; fetch it."
git diff --quiet "$PIN" HEAD -- . ':(exclude)scripts/kani-compare' \
    || die "HEAD differs from $PIN outside scripts/kani-compare/."

# The test list must be exactly the file's #[test] functions.
found_tests="$(grep -A1 '^#\[test\]' "$TEST_FILE" | grep -oE '^fn [a-z0-9_]+' | cut -d' ' -f2 | sort)"
want_tests="$(printf '%s\n' "${TESTS[@]}" | sort)"
[[ "$found_tests" == "$want_tests" ]] || die "TESTS differs from the #[test] functions in $TEST_FILE."

for m in "${MUTANTS[@]}"; do
    [[ -f "$mutant_dir/$m.patch" ]] || die "missing $mutant_dir/$m.patch"
    git apply --check "$mutant_dir/$m.patch" || die "$m.patch does not apply."
done

out="${KANI_COMPARE_OUT:-$(mktemp -d "${TMPDIR:-/tmp}/kani-compare.XXXXXX")}"
mkdir -p "$out/logs"
tsv="$out/results.tsv"
header="$out/header.txt"

# The host name, long and short, is replaced by <host> in every output file.
host_long="$(uname -n)"
host_short="${host_long%%.*}"
scrub() {
    local f
    for f in "$@"; do
        [[ -f "$f" ]] || continue
        H1="$host_long" H2="$host_short" perl -pi -e \
            's/\Q$ENV{H1}\E/<host>/g if length $ENV{H1} > 1; s/\Q$ENV{H2}\E/<host>/g if length $ENV{H2} > 1' "$f"
    done
}

# Any exit, including an interrupt mid-mutant, leaves the tree unmutated.
trap 'git -C "$repo_root" checkout -- . || true' EXIT

export CARGO_NET_OFFLINE=true

{
    echo "pin	$PIN"
    echo "head	$(git rev-parse HEAD)"
    echo "started_utc	$(date -u +%Y-%m-%dT%H:%M:%SZ)"
    echo "cargo	$(cargo --version)"
    echo "rustc	$(rustc --version 2> /dev/null || echo unknown)"
    echo "cargo_kani	$(cargo kani --version 2>&1 | head -n1)"
    echo "uname	$(uname -a)"
    echo "cargo_build_jobs	${CARGO_BUILD_JOBS:-unset}"
    echo "cargo_target_dir	${CARGO_TARGET_DIR:-unset}"
    echo "total_secs	$TOTAL_SECS"
    echo "step_secs	$STEP_SECS"
    echo "harness	$HARNESS"
    echo "tests	${TESTS[*]}"
    echo "mutants	${MUTANTS[*]}"
} > "$header"
scrub "$header"

printf 'mutant\tside\toutcome\twall_s\tuser_s\tsys_s\tmaxrss_kb\texit\n' > "$tsv"
run_start=$SECONDS

# to_secs <h:mm:ss|m:ss.ss>: GNU time's elapsed field in seconds.
to_secs() { awk -F: '{s = 0; for (i = 1; i <= NF; i++) s = s * 60 + $i; printf "%.2f", s}' <<< "$1"; }

# time_field <timefile> <label>: the value after "<label>: " in time -v output.
time_field() { { grep -F "$2" "$1" || true; } | head -n1 | awk -F': ' '{print $NF}'; }

# classify <side> <is_baseline> <rc> <log>: prints the outcome of one step.
classify() {
    local side="$1" base="$2" rc="$3" log="$4" passed
    if [[ $rc -eq 124 || $rc -eq 137 ]]; then echo timeout; return; fi
    # Not a bare `error:` line: a failing cargo test prints `error: test failed`.
    if grep -qE 'error\[E[0-9]+\]|could not compile|Failed to compile' "$log"; then
        echo compile-error; return
    fi
    case "$side" in
        build) if [[ $rc -eq 0 ]]; then echo pass; else echo fail; fi ;;
        tests)
            passed="$(grep -oE 'test result: [a-zA-Z]+\. [0-9]+ passed' "$log" \
                | awk '{s += $4} END {print s + 0}' || true)"
            if [[ $rc -eq 0 && "$passed" -eq ${#TESTS[@]} ]]; then
                if [[ $base -eq 1 ]]; then echo pass; else echo survived; fi
            elif [[ $rc -ne 0 ]] && grep -q 'test result: FAILED' "$log"; then
                if [[ $base -eq 1 ]]; then echo fail; else echo killed; fi
            else
                echo error
            fi
            ;;
        kani)
            if ! grep -qF "Checking harness ${HARNESS}" "$log"; then echo error; return; fi
            if [[ $rc -eq 0 ]] && grep -q 'VERIFICATION:- SUCCESSFUL' "$log"; then
                if [[ $base -eq 0 ]]; then echo survived
                elif grep -qE "(^|[^0-9])${EXPECTED_COVERS} of ${EXPECTED_COVERS} cover properties satisfied" "$log"; then
                    echo pass
                else
                    echo fail
                fi
            elif [[ $rc -ne 0 ]] && grep -q 'VERIFICATION:- FAILED' "$log"; then
                if [[ $base -eq 1 ]]; then echo fail; else echo killed; fi
            else
                echo error
            fi
            ;;
    esac
}

# step <mutant> <side> <is_baseline> <cmd...>: runs one capped, timed step and
# appends its row to results.tsv. Never fails the script.
step() {
    local mutant="$1" side="$2" base="$3"
    shift 3
    local log="$out/logs/$mutant.$side.log" tf="$out/logs/$mutant.$side.time"
    local remaining cap rc outcome wall user sys rss
    remaining=$((TOTAL_SECS - (SECONDS - run_start)))
    cap=$((remaining < STEP_SECS ? remaining : STEP_SECS))
    if [[ $cap -le 0 ]]; then
        echo "not started: total cap of ${TOTAL_SECS}s reached" > "$log"
        printf '%s\t%s\ttimeout\t0\t0\t0\t0\t-\n' "$mutant" "$side" >> "$tsv"
        echo "$mutant $side timeout (not started)"
        return 0
    fi
    rc=0
    /usr/bin/time -v -o "$tf" timeout --kill-after=30 "$cap" "$@" > "$log" 2>&1 || rc=$?
    scrub "$log" "$tf"
    outcome="$(classify "$side" "$base" "$rc" "$log")"
    wall="$(to_secs "$(time_field "$tf" 'Elapsed (wall clock) time')")"
    user="$(time_field "$tf" 'User time (seconds)')"
    sys="$(time_field "$tf" 'System time (seconds)')"
    rss="$(time_field "$tf" 'Maximum resident set size (kbytes)')"
    printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\n' \
        "$mutant" "$side" "$outcome" "$wall" "${user:-0}" "${sys:-0}" "${rss:-0}" "$rc" >> "$tsv"
    echo "$mutant $side $outcome ${wall}s (cap ${cap}s)"
}

test_cmd=(cargo test -p "$CRATE" --no-fail-fast -- --exact "${TESTS[@]}")
kani_cmd=(cargo kani -p "$CRATE" --harness "$HARNESS" --exact)

# Baseline: warm the test build, then the tests and the proof on the pin.
step baseline build 1 cargo test -p "$CRATE" --no-run
step baseline tests 1 "${test_cmd[@]}"
step baseline kani 1 "${kani_cmd[@]}"

for m in "${MUTANTS[@]}"; do
    git apply "$mutant_dir/$m.patch"
    step "$m" tests 0 "${test_cmd[@]}"
    step "$m" kani 0 "${kani_cmd[@]}"
    git checkout -- .
    git diff --quiet || die "the tree did not revert after $m."
done

echo "finished_utc	$(date -u +%Y-%m-%dT%H:%M:%SZ)" >> "$header"
echo "total_wall_s	$((SECONDS - run_start))" >> "$header"
scrub "$header" "$tsv"
echo "results: $tsv"
echo "header:  $header"
echo "logs:    $out/logs"
