#!/usr/bin/env bash
#
# kani_prove_selftest.sh — fixture cases for the log judging of
# scripts/kani_prove.sh (#13954). Needs no Kani.
#
# Why: a fault run that Kani failed as wanted was reported "not caught", and
#   only a real run on the build host could show it.
# What: judges the logs in scripts/test-data/kani-prove/ and altered copies of
#   them with `kani_prove.sh --judge`. Each case asserts the exit status and the
#   reason, so a case that fails for another cause is red. The fixtures are real
#   Kani 0.68.0 logs of the proof, --faulty=revise and --faulty=swap, cut to a
#   few checks, renumbered, with the summary count adjusted.
#
# Usage: scripts/kani_prove_selftest.sh [dir]   (dir: uncut clean.log,
#   okerr.log and reason.log to use instead of the fixtures)
#
# Test: this IS the test. Portability: bash 3.2 (macOS) and bash 5 (Linux).

set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
fix="${1:-$here/test-data/kani-prove}"
work="$(mktemp -d "${TMPDIR:-/tmp}/kani_prove_selftest.XXXXXX")"
trap 'rm -rf -- "$work"' EXIT
alt="$work/altered.log"
fail=0

# check <name> <clean|okerr|reason> <exit status> <log> <wanted output prefix>
check() {
    local out rc=0 want_rc=1
    [[ "$5" == PASS* ]] && want_rc=0
    out="$("$here/kani_prove.sh" "--judge=$2" "$3" "$4" 2>&1)" || rc=$?
    if [[ $rc -eq $want_rc && "$out" == "$5"* ]]; then
        echo "ok   $1 -> $out"
    else
        echo "BAD  $1: exit $rc, '$out'; want exit $want_rc, '$5'"
        fail=1
    fi
}

# alter <log> <name suffix> <status> <failed count>: writes $alt, a copy of
# <log> where the first check whose name ends in <name suffix> has <status> and
# the summary reports <failed count>, so only that check gives the copy away.
alter() {
    awk -v suffix="$2" -v status="$3" -v failed="$4" '
        /^Check [0-9]+: / { hit = !done && substr($0, length($0) - length(suffix) + 1) == suffix }
        hit && /- Status: / { sub(/Status: .*/, "Status: " status); hit = 0; done = 1 }
        / of [0-9]+ failed/ { $2 = failed; $0 = " " $0 }
        { print }
        END { exit !done }' "$1" > "$alt"
}

own="verdict_proofs::validate_ok_iff_spec.assertion"
clean="$fix/clean.log" okerr="$fix/okerr.log" reason="$fix/reason.log"

check "real proof" clean 0 "$clean" "PASS"
check "real revise fault" okerr 1 "$okerr" "PASS"
check "real swap fault" reason 1 "$reason" "PASS"

check "fault not noticed" okerr 0 "$clean" "FAIL (okerr) expected assertion did not fail"
check "faulty log as proof" clean 1 "$okerr" "FAIL (clean) check failed: $own.2"
check "swap log as revise" okerr 1 "$reason" "FAIL (okerr) check failed: $own.3"
check "revise log as swap" reason 1 "$okerr" "FAIL (reason) check failed: $own.2"
check "timeout" okerr 124 "$okerr" "FAIL (okerr) timed out"
check "proof with a failing exit" clean 1 "$clean" "FAIL (clean) unexpected exit status 1"

alter "$okerr" "$own.2" SUCCESS 1; cp "$alt" "$work/none.log"
alter "$work/none.log" "$own.1" FAILURE 1
check "wrong assertion fails" okerr 1 "$alt" "FAIL (okerr) check failed: $own.1"
alter "$okerr" "$own.3" FAILURE 2
check "second check fails" okerr 1 "$alt" "FAIL (okerr) check failed: $own.3"
alter "$okerr" "memcmp.unwind.0" FAILURE 2
check "loop bound also fails" okerr 1 "$alt" "FAIL (okerr) check failed: memcmp.unwind.0"
alter "$work/none.log" "memcmp.unwind.0" FAILURE 1
check "only the loop bound fails" okerr 1 "$alt" "FAIL (okerr) check failed: memcmp.unwind.0"
alter "$reason" "$own.2" UNDETERMINED 1
check "undecided check" reason 1 "$alt" "FAIL (reason) check is UNDETERMINED: $own.2"
alter "$clean" "$own.3" UNREACHABLE 0
check "assertion never reached" clean 0 "$alt" "FAIL (clean) check is UNREACHABLE: $own.3"
alter "$clean" ".unsupported_construct.1" FAILURE 1
check "unsupported construct reached" clean 1 "$alt" "FAIL (clean) unsupported construct reached"

alter "$clean" ".cover.9" UNSATISFIABLE 0
sed 's/9 of 9 cover/8 of 9 cover/' "$alt" > "$work/covers.log"
check "8 of 9 covers" clean 0 "$work/covers.log" "FAIL (clean) cover is UNSATISFIABLE"
awk '/^Check / {sub(/validate_ok_iff_spec\.cover\.9$/, "other.assertion.1"); other = /other\.assertion/}
    other {sub(/SATISFIED/, "SUCCESS")}
    / of [0-9]+ failed/ {$4++; $0 = " " $0}
    {sub(/9 of 9 cover/, "8 of 8 cover"); print}' "$clean" > "$alt"
check "a cover was deleted" clean 0 "$alt" "FAIL (clean) covers: 8, expected 9"

awk '{line[NR] = $0} END {for (i = 1; i <= NR / 2; i++) print line[i]}' "$okerr" > "$alt"
check "cut in the checks" okerr 1 "$alt" "FAIL (okerr)"
grep -v '^Complete - ' "$okerr" > "$alt"
check "no final line" okerr 1 "$alt" "FAIL (okerr) final line missing"
sed '/^SUMMARY:/,$d' "$okerr" > "$alt"
check "no summary" okerr 1 "$alt" "FAIL (okerr) summary missing"
sed 's/ 1 of \([0-9]* failed\)/ 2 of \1/' "$okerr" > "$alt"
check "changed summary" okerr 1 "$alt" "FAIL (okerr) summary missing or not matching"
sed 's/8 of 9 cover/9 of 9 cover/' "$okerr" > "$alt"
check "changed cover summary" okerr 1 "$alt" "FAIL (okerr) cover summary missing or not matching"
sed 's/^VERIFICATION:- FAILED/VERIFICATION:- SUCCESSFUL/' "$okerr" > "$alt"
check "changed verdict" okerr 1 "$alt" "FAIL (okerr) verdict missing or unexpected"
alter "$okerr" ".cover.1" UNDETERMINED 1
check "undecided cover" okerr 1 "$alt" "FAIL (okerr) cover is UNDETERMINED"
awk '/^Check 3: / {skip = 1} /^Check 4: / {skip = 0} !skip' "$okerr" > "$alt"
check "a check is missing" okerr 1 "$alt" "FAIL (okerr) incomplete check list"
printf 'error[E0004]: non-exhaustive patterns\nerror: could not compile\n' > "$alt"
check "build error" okerr 1 "$alt" "FAIL (okerr) harness not selected, or the build failed"

if [[ $fail -ne 0 ]]; then echo "kani_prove_selftest: FAILED"; exit 1; fi
echo "kani_prove_selftest: all cases ok"
