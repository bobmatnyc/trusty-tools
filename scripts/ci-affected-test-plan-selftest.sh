#!/usr/bin/env bash
#
# ci-affected-test-plan-selftest.sh — fixtures for scripts/ci-affected-test-plan.sh.
#
# Why: the plan decides whether `Rust tests (affected crates)` runs any test at
#   all. A plan that drops a crate, or answers "nothing" for a Rust change,
#   turns that check green without testing anything.
#
# What: runs a copy of the plan next to a STUB select-test-crates.sh that
#   prints a fixed crate list (or fails), so the Cargo-inert short-circuit, the
#   Tauri UI exclusion, the trusty-common split, the leg split and the error
#   arms are checked without depending on this repo's live dependency graph.
#   Three `--event-name` cases (#8236) check the push/dispatch arm the selector
#   never reaches: docs-only push -> trusty_common=false, code push ->
#   trusty_common=true, and a missing/empty docs-only signal on push -> true
#   (fail closed). Four live cases at the end run the real selector against
#   this checkout: a docs-only path and an unreferenced script each select
#   nothing, a CI helper script selects the canary, and a trusty-common path
#   selects trusty-common (for its lanes job) plus its dependents and no Tauri
#   crate.
#
# Test: this file is the test; ci.yml's `affected-plan` job runs it before
#   the step that consults the plan.

set -uo pipefail

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
WORK="$(mktemp -d)" || exit 1
trap 'rm -rf "$WORK"' EXIT
cp "${REPO}/scripts/ci-affected-test-plan.sh" "${WORK}/ci-affected-test-plan.sh"
mkdir "${WORK}/lib"
cp "${REPO}/scripts/lib/require_full.sh" "${WORK}/lib/"

fails=0
pass() { echo "ok   - $1"; }
fail() {
  echo "FAIL - $1"
  fails=$((fails + 1))
}

# stub <exit-code> <crate>... — the stub selector prints the crates and exits.
stub() {
  local rc="$1"
  shift
  {
    echo '#!/usr/bin/env bash'
    echo "echo \"\$*\" >'${WORK}/stub-called'"
    for c in "$@"; do echo "echo '$c'"; done
    echo "exit $rc"
  } >"${WORK}/select-test-crates.sh"
  chmod +x "${WORK}/select-test-crates.sh"
  rm -f "${WORK}/stub-called"
}

plan() { (cd "$REPO" && GITHUB_OUTPUT="" GITHUB_STEP_SUMMARY="${SUMMARY:-}" "${WORK}/ci-affected-test-plan.sh" "$@" 2>/dev/null); }
field() { printf '%s\n' "$1" | awk -v k="$2=" 'index($0, k) == 1 { print substr($0, length(k) + 1) }'; }

# 1. docs_only=true plans no crate, whatever the selector prints. It asks only
# whether every path has a rule (#14240), never for a selection.
stub 0 trusty-mpm
out="$(plan --docs-only true -- --range a..b)"
if [ "$(field "$out" count)" = 0 ] && [ "$(field "$out" trusty_common)" = false ] &&
  [ "$(cat "${WORK}/stub-called" 2>/dev/null)" = "--classify-only --range a..b" ]; then
  pass "docs_only=true -> count=0, trusty_common=false, paths classified only"
else fail "docs_only=true: selector called with '$(cat "${WORK}/stub-called" 2>/dev/null)': $out"; fi
stub 3
if plan --docs-only true -- --files x >/dev/null; then fail "docs_only=true: a check without an answer passed"
else pass "docs_only=true, no answer from the selector -> non-zero exit"; fi

# 2. An empty selection is count=0 with an explicit reason.
stub 0
out="$(plan --docs-only false -- --files docs/x.md)"
if [ "$(field "$out" count)" = 0 ] && [ "$(field "$out" matrix)" = '{"include":[]}' ] &&
  field "$out" reason | grep -q 'maps to no workspace crate'; then
  pass "empty selection -> count=0, empty matrix"
else fail "empty selection: $out"; fi

# 3. Only Tauri UI crates selected -> nothing for the headless runner.
stub 0 trusty-code-gui
out="$(plan -- --files x)"
if [ "$(field "$out" count)" = 0 ] && field "$out" reason | grep -q 'Tauri'; then
  pass "Tauri-only selection -> count=0"
else fail "Tauri-only selection: $out"; fi

# 4. Tauri crates are dropped, everything else kept, one leg per crate.
stub 0 alpha trusty-code-gui beta gamma
out="$(plan -- --files x)"
m="$(field "$out" matrix)"
if [ "$(field "$out" count)" = 3 ] && [ "$(field "$out" crates)" = "alpha beta gamma" ] &&
  [ "$(printf '%s' "$m" | jq -r '.include[0].total')" = 3 ] &&
  ! printf '%s' "$m" | grep -q trusty-code-gui; then
  pass "mixed selection -> 3 crates, 3 legs, Tauri crate dropped"
else fail "mixed selection: $out"; fi

# 4b. trusty-common never lands in a leg; the plan reports it for the lanes job.
stub 0 alpha trusty-common
out="$(plan -- --files x)"
if [ "$(field "$out" count)" = 1 ] && [ "$(field "$out" crates)" = "alpha" ] &&
  [ "$(field "$out" trusty_common)" = true ] &&
  ! field "$out" matrix | grep -q trusty-common; then
  pass "trusty-common selected -> left out of the legs, trusty_common=true"
else fail "trusty-common split: $out"; fi

# 4b-push. #8236: a docs-only push/dispatch skips the trusty-common lanes too.
stub 0 trusty-mpm
out="$(plan --docs-only true --event-name push -- --files x)"
if [ "$(field "$out" count)" = 0 ] && [ "$(field "$out" trusty_common)" = false ] &&
  [ ! -e "${WORK}/stub-called" ]; then
  pass "docs-only push -> trusty_common=false, selector not called"
else fail "docs-only push: $out"; fi

# 4b-code. A non-docs-only push runs the lanes (the shards never cover them).
stub 0 trusty-mpm
out="$(plan --docs-only false --event-name push -- --files x)"
if [ "$(field "$out" count)" = 0 ] && [ "$(field "$out" trusty_common)" = true ] &&
  [ ! -e "${WORK}/stub-called" ]; then
  pass "code push -> trusty_common=true, selector not called"
else fail "code push: $out"; fi

# 4b-missing. A missing/failed docs-only signal on push fails closed to true.
stub 0 trusty-mpm
out="$(plan --docs-only "" --event-name push -- --files x)"
if [ "$(field "$out" count)" = 0 ] && [ "$(field "$out" trusty_common)" = true ]; then
  pass "push with empty docs-only signal -> trusty_common=true (fail closed)"
else fail "push with empty docs-only signal: $out"; fi

# 4c. trusty-common alone plans zero legs but still reports itself.
stub 0 trusty-common
out="$(plan -- --files x)"
if [ "$(field "$out" count)" = 0 ] && [ "$(field "$out" trusty_common)" = true ] &&
  field "$out" reason | grep -q 'coverage lanes'; then
  pass "trusty-common alone -> count=0, trusty_common=true"
else fail "trusty-common alone: $out"; fi

# 5. More crates than legs -> capped at 8, every crate exactly once.
names=(c01 c02 c03 c04 c05 c06 c07 c08 c09 c10 c11 c12)
stub 0 "${names[@]}"
out="$(plan -- --files x)"
m="$(field "$out" matrix)"
got="$(printf '%s' "$m" | jq -r '.include[].crates' | tr ' ' '\n' | sort | tr '\n' ' ')"
want="$(printf '%s\n' "${names[@]}" | tr '\n' ' ')"
if [ "$(printf '%s' "$m" | jq '.include | length')" = 8 ] &&
  [ "$(printf '%s' "$m" | jq -r '[.include[].total] | unique | .[0]')" = 8 ] &&
  [ "$got" = "$want" ]; then
  pass "12 crates -> 8 legs, each crate exactly once"
else fail "12 crates: got '$got' matrix $m"; fi

# 6. --max-legs bounds the split.
stub 0 a b c d e
out="$(plan --max-legs 2 -- --files x)"
if [ "$(field "$out" matrix | jq '.include | length')" = 2 ]; then
  pass "--max-legs 2 -> 2 legs"
else fail "--max-legs 2: $out"; fi

# 6b. #10465: trusty-mpm plans its features pass as a pseudo-entry on a leg of
# its own. It is in `matrix` exactly once, never in `crates`/`count`, and never
# shares a leg with the default pass when a second leg exists.
stub 0 alpha trusty-mpm
out="$(plan -- --files x)"
m="$(field "$out" matrix)"
feat_legs="$(printf '%s' "$m" | jq -r '[.include[] | select(.crates | split(" ") | index("trusty-mpm:features"))] | length')"
same_leg="$(printf '%s' "$m" | jq -r '[.include[] | select((.crates | split(" ") | index("trusty-mpm:features")) and (.crates | split(" ") | index("trusty-mpm")))] | length')"
if [ "$feat_legs" = 1 ] && [ "$same_leg" = 0 ] && [ "$(field "$out" count)" = 2 ] &&
  [ "$(field "$out" crates)" = "alpha trusty-mpm" ] &&
  [ "$(printf '%s' "$m" | jq -r '.include | length')" = 3 ]; then
  pass "trusty-mpm selected -> features pass on its own leg, count/crates unchanged"
else fail "features pass: $out"; fi

# 6c. No trusty-mpm, no features pass.
stub 0 alpha beta
out="$(plan -- --files x)"
if ! field "$out" matrix | grep -q ':features'; then
  pass "trusty-mpm not selected -> no features pass"
else fail "features pass without trusty-mpm: $out"; fi

# 6d. --max-legs 1 keeps both passes, in the one leg (each still runs).
stub 0 trusty-mpm
out="$(plan --max-legs 1 -- --files x)"
if [ "$(field "$out" matrix | jq -r '.include[0].crates')" = "trusty-mpm trusty-mpm:features" ]; then
  pass "--max-legs 1 -> both trusty-mpm passes in the single leg"
else fail "--max-legs 1 features pass: $out"; fi

# 7. A failing selector fails the plan instead of answering "nothing".
stub 2
if plan -- --files x >/dev/null; then fail "selector exit 2 was swallowed"; else pass "selector failure -> non-zero exit"; fi

# 7b. #14240: the selector's hold (exit 10) is its own answer: exit 10, no crate
# list, `trusty_common=held` for the lanes job, the paths in the log and in the
# step summary. A crate the selector printed all the same is not planned.
{
  echo '#!/usr/bin/env bash'
  echo 'echo trusty-mpm'
  echo 'echo "select-test-crates: unclassified path: odd/new file.x" >&2'
  echo 'echo "select-test-crates: unclassified path: z.y" >&2'
  echo 'echo "select-test-crates: HOLD: next step text" >&2'
  echo 'exit 10'
} >"${WORK}/select-test-crates.sh"
: >"${WORK}/summary.md"
out="$(cd "$REPO" && GITHUB_OUTPUT="" GITHUB_STEP_SUMMARY="${WORK}/summary.md" \
  "${WORK}/ci-affected-test-plan.sh" -- --files x 2>"${WORK}/hold.log")"
rc=$?
docs_out="$(plan --docs-only true -- --files x)"
docs_rc=$?
if [ "$docs_rc" -eq 10 ] && [ "$docs_out" = "$out" ]; then
  pass "docs_only=true, selector hold -> the same hold"
else fail "docs_only=true, selector hold: exit ${docs_rc}: $docs_out"; fi
if [ "$rc" -eq 10 ] && [ "$(field "$out" trusty_common)" = held ] &&
  field "$out" reason | grep -q '^held: 2 unclassified' &&
  ! printf '%s\n' "$out" | grep -qE '^(count|crates|matrix)='; then
  pass "selector hold -> exit 10, trusty_common=held, no crate list"
else fail "selector hold: exit ${rc}: $out"; fi
held=0
for want in 'odd/new file.x' 'z.y' 'next step text'; do
  grep -qF "$want" "${WORK}/hold.log" && grep -qF "$want" "${WORK}/summary.md" && held=$((held + 1))
done
if [ "$held" -eq 3 ] && grep -q '^::error::' "${WORK}/hold.log"; then
  pass "selector hold -> the paths and the next step are in the log and the summary"
else fail "selector hold report: log '$(cat "${WORK}/hold.log")' summary '$(cat "${WORK}/summary.md")'"; fi

# 8. An unknown argument is a usage error.
plan --bogus >/dev/null
if [ $? -eq 2 ]; then pass "unknown argument -> exit 2"; else fail "unknown argument not rejected"; fi

# Live: the real selector against this checkout.
cp "${REPO}/scripts/select-test-crates.sh" "${WORK}/select-test-crates.sh"
out="$(plan -- --files docs/reference/ci-gates.md)"
if [ "$(field "$out" count)" = 0 ]; then pass "live: docs path -> count=0"; else fail "live docs: $out"; fi
# #14240: the real selector's hold reaches the plan as a hold.
plan -- --files crates/trusty-mpm/src/lib.rs odd/new.x >/dev/null
rc=$?
if [ "$rc" -eq 10 ]; then pass "live: an unclassified path -> exit 10"; else fail "live unclassified path: exit ${rc}"; fi
out="$(plan --docs-only true -- --files docs/a.md crates/newthing/README.md)"
rc=$?
if [ "$rc" -eq 10 ] && [ "$(field "$out" trusty_common)" = held ]; then
  pass "live: a docs-only change with an unclassified README -> exit 10"
else fail "live docs-only unclassified README: exit ${rc}: $out"; fi
out="$(plan --docs-only true -- --files docs/a.md README.md .github/x.md crates/trusty-mpm/README.md crates/trusty-mpm/changelog.d/1.md)"
rc=$?
if [ "$rc" -eq 0 ] && [ "$(field "$out" count)" = 0 ] && [ "$(field "$out" trusty_common)" = false ]; then
  pass "live: a real docs-only change -> no crate, no lanes"
else fail "live docs-only: exit ${rc}: $out"; fi
# trusty-mpm compiles vendor/hnsw_rs only in its feature pass.
out="$(plan -- --files vendor/hnsw_rs/src/lib.rs)"
if [ "$(field "$out" matrix | jq '[.include[].crates | split(" ")[] | select(. == "trusty-mpm:features")] | length')" = 1 ]; then
  pass "live: vendor/hnsw_rs -> the trusty-mpm feature pass runs"
else fail "live vendor/hnsw_rs: $out"; fi
# #7777 ruling 2026-09-23 23:17Z: the job's helper scripts select the canary.
out="$(plan -- --files scripts/ci-free-disk-space.sh)"
if [ "$(field "$out" count)" = 1 ] && [ "$(field "$out" crates)" = "trusty-mpm" ] &&
  [ "$(field "$out" trusty_common)" = true ]; then
  pass "live: ci-free-disk-space.sh -> canary trusty-mpm leg + trusty-common lanes"
else fail "live ci-free-disk-space.sh: $out"; fi
# #7777 ruling (c): a script no crate names plans zero crates, same as docs.
out="$(plan -- --files scripts/bump-version.sh)"
if [ "$(field "$out" count)" = 0 ] && [ "$(field "$out" matrix)" = '{"include":[]}' ]; then
  pass "live: unreferenced script -> count=0, empty matrix"
else fail "live unreferenced script: $out"; fi
# #12023: a scripts-only diff that a trusty-mpm test reads through a computed
# path (`the_repo_gate_scripts_allow_8879` joins the bare gate name) selects
# trusty-mpm. The literal scan cannot see it; SCRIPT_READERS declares it.
out="$(plan -- --files scripts/lib/run_or_cargo.sh)"
if [ "$(field "$out" count)" = 1 ] && [ "$(field "$out" crates)" = "trusty-mpm" ]; then
  pass "live: scripts/lib/run_or_cargo.sh (scripts-only diff) -> trusty-mpm"
else fail "live scripts-only run_or_cargo.sh: $out"; fi
# Bounded: a script no test reads still selects nothing (no ALL fallback).
out="$(plan -- --files scripts/lib/vite-stamp-bundle.mjs)"
if [ "$(field "$out" count)" = 0 ]; then
  pass "live: unread lib script -> count=0 (over-selection bounded)"
else fail "live unread lib script: $out"; fi
# Drift guard (#12023): every gate the trusty-mpm test names, and every
# scripts/lib file a gate sources, and (one level further) every lib file a
# MAPPED script sources or runs, is covered by the declared map.
MPM_TEST="${REPO}/crates/trusty-mpm/src/bin/tm/commands/pm_guard_secret_script_tests.rs"
gate_fn="$(awk '/fn the_repo_gate_scripts_allow_8879/ { on = 1 } on && /^}/ { exit } on' "$MPM_TEST")"
gates="$(printf '%s\n' "$gate_fn" | grep -oE '\("[A-Za-z0-9_.-]+\.sh", "' | sed -E 's/^\("//; s/", "$//')"
# Independent count: every line of the gate table naming a `.sh`, however
# rustfmt wraps it. A tuple the extraction above missed makes the two differ.
want_gates="$(printf '%s\n' "$gate_fn" | awk '/for \(gate, args\) in \[/ { on = 1; next } /\] \{/ { on = 0 } on' | grep -c '\.sh"')"
n_gates="$(printf '%s\n' "$gates" | grep -c .)"
# Non-comment, non-echo lines only: a usage message naming a script is no source.
lib_refs() { grep -vE '^[[:space:]]*(#|echo )' "$1" | grep -oE 'lib/[A-Za-z0-9_.-]+\.(sh|py)' | sort -u; }
mapped="$(awk '/^SCRIPT_READERS="/ { on = 1; next } on && /^"/ { exit } on && NF { print $2 }' "${REPO}/scripts/select-test-crates.sh")"
paths=""
for g in $gates; do
  paths="${paths} scripts/${g}"
  for l in $(lib_refs "${REPO}/scripts/${g}"); do paths="${paths} scripts/${l}"; done
done
for m in $mapped; do
  [ -f "${REPO}/${m}" ] || continue
  for l in $(lib_refs "${REPO}/${m}"); do paths="${paths} scripts/${l}"; done
done
drift=""
checked=0
for p in $(printf '%s' "$paths" | tr ' ' '\n' | sort -u); do
  checked=$((checked + 1))
  out="$(plan -- --files "$p")"
  case " $(field "$out" crates) " in *" trusty-mpm "*) ;; *) drift="${drift} ${p}" ;; esac
done
if [ "$n_gates" -eq "$want_gates" ] && [ "$n_gates" -gt 0 ] && [ -z "$drift" ]; then
  pass "drift guard: ${n_gates} gate(s) + ${checked} path(s) the trusty-mpm test reaches are all mapped"
else fail "drift guard: gates extracted ${n_gates} of ${want_gates}, checked ${checked}, unmapped:${drift}"; fi
# A SCRIPT_READERS crate that is not a workspace member fails open to ALL crates.
sed 's#^trusty-mpm scripts/lib/run_or_cargo.sh$#no-such-crate scripts/lib/run_or_cargo.sh#' \
  "${REPO}/scripts/select-test-crates.sh" >"${WORK}/select-test-crates.sh"
out="$(plan -- --files scripts/lib/run_or_cargo.sh)"
if [ "$(field "$out" count)" -gt 3 ] && field "$out" crates | grep -q trusty-mpm; then
  pass "live: SCRIPT_READERS non-member crate -> fail open to ALL crates"
else fail "live non-member reader crate: $out"; fi
cp "${REPO}/scripts/select-test-crates.sh" "${WORK}/select-test-crates.sh"
out="$(plan -- --files crates/trusty-common/src/lib.rs)"
crates=" $(field "$out" crates) "
case "$crates" in
  *" trusty-code-gui "* | *" trusty-agents-ui "*)
    fail "live: trusty-common selection kept a Tauri crate: $out" ;;
  *" trusty-common "*)
    fail "live: trusty-common landed in a leg instead of its lanes job: $out" ;;
  *" trusty-mpm "*)
    if [ "$(field "$out" trusty_common)" = true ]; then
      pass "live: trusty-common path -> lanes job + dependents' legs, no Tauri crate"
    else fail "live: trusty-common path did not report trusty_common=true: $out"; fi ;;
  *) fail "live: trusty-common selection: $out" ;;
esac

if [ "$fails" -ne 0 ]; then
  echo "ci-affected-test-plan-selftest: ${fails} case(s) failed"
  exit 1
fi
echo "ci-affected-test-plan-selftest: all cases passed"
