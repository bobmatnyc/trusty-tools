#!/usr/bin/env bash
#
# ci-gate-selftest.sh — fixtures for the `CI gate` job's two scripts and its
#   ci.yml wiring (#8378).
#
# Why: `CI gate` is the required context standing in for
#   the others. Its failure modes are silent: a relevance rule that
#   answers `false` for a real input skips a gate, a verdict that accepts an
#   unordered skip reports green on nothing, and a `needs:` list that drifts
#   from the covered-context table drops a gate from the verdict entirely.
# What: asserts
#   ci-gate-relevance: each mode's inputs, non-inputs, self-inclusion and
#                      every fail-closed arm;
#   ci-gate-verdict:   pass, fail, ordered skip, unordered skip, event-only skip, failed
#                      classifier, missing need, unusable input;
#   ci.yml wiring:     the ci-gate job's `needs:` equals the verdict table,
#                      each job carries the context name the table claims,
#                      the job-level filters fail closed, the full tests and
#                      the red-main notifier run on the right events, the moved
#                      workflows are gone (no second check run per name),
#                      and trusty-common is tested only by its lanes job;
#   changelog diff scope: the diff gates are skipped only for a dispatch on a
#                      commit main contains, and run on every unknown;
#   vmtest-harness:    its pull_request trigger carries a `paths:` filter.
# Usage: bash scripts/ci-gate-selftest.sh
# Exit: 0 when every case matches; 1 otherwise, printing each mismatch.
# Test: this IS the test. CI runs it in ci.yml's `changes` job.

set -uo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "${REPO_ROOT}" || exit 1

FAILURES=0
CASES=0

assert_eq() {
  CASES=$((CASES + 1))
  if [ "$2" = "$3" ]; then
    printf '  ok   %-62s -> %s\n' "$1" "$3"
  else
    FAILURES=$((FAILURES + 1))
    echo "  FAIL: $1: expected '$2', got '$3'"
  fi
}

# ---------------------------------------------------------------------------
echo "ci-gate-relevance:"
rel() { printf '%s' "$2" | env -u EVENT_NAME -u GITHUB_OUTPUT bash scripts/ci-gate-relevance.sh "$1" 2>/dev/null; }

assert_eq "teardown: trusty-search source"      "true"  "$(rel teardown-guard 'crates/trusty-search/src/service/reindex/semaphore.rs')"
assert_eq "teardown: its manifest"              "true"  "$(rel teardown-guard 'scripts/teardown-guard-manifest.tsv')"
assert_eq "teardown: its methods table"         "true"  "$(rel teardown-guard 'scripts/teardown-guard-methods.tsv')"
assert_eq "teardown: the awk it sources"        "true"  "$(rel teardown-guard 'scripts/lib/sloc_awk.sh')"
assert_eq "teardown: the hosting workflow"      "true"  "$(rel teardown-guard '.github/workflows/ci.yml')"
assert_eq "teardown: this classifier"           "true"  "$(rel teardown-guard 'scripts/ci-gate-relevance.sh')"
assert_eq "teardown: docs only"                 "false" "$(rel teardown-guard 'docs/a.md')"
assert_eq "teardown: another crate's source"    "false" "$(rel teardown-guard 'crates/trusty-mpm/src/lib.rs')"
assert_eq "teardown: trusty-search tests dir"   "false" "$(rel teardown-guard 'crates/trusty-search/tests/x.rs')"
assert_eq "tmux: rust source"                   "true"  "$(rel tmux-targets 'crates/trusty-mpm/src/lib.rs')"
assert_eq "tmux: shell script"                  "true"  "$(rel tmux-targets 'scripts/foo.sh')"
assert_eq "tmux: svelte"                        "true"  "$(rel tmux-targets 'website/src/routes/+page.svelte')"
assert_eq "tmux: instruction asset"             "true"  "$(rel tmux-targets 'crates/trusty-mpm/src/assets/skills/tm/SKILL.md')"
assert_eq "tmux: content-tree asset (#9011)"     "true"  "$(rel tmux-targets 'content/agents/BASE-AGENT.md')"
assert_eq "tmux: its allowlist"                 "true"  "$(rel tmux-targets 'scripts/tmux-exact-targets-allowlist.tsv')"
assert_eq "tmux: docs only"                     "false" "$(rel tmux-targets 'docs/a.md
README.md')"
assert_eq "tmux: node_modules is not scanned"   "false" "$(rel tmux-targets 'website/node_modules/x/y.js')"
assert_eq "tmux: website content"               "false" "$(rel tmux-targets 'website/src/content/tools/x.md')"
assert_eq "sled: its Dockerfile (#11156)"       "true"  "$(rel sled-static 'docker/sled/Dockerfile')"
assert_eq "sled: its proxy config"              "true"  "$(rel sled-static 'docker/sled/proxy/squid.conf')"
assert_eq "sled: the static check"              "true"  "$(rel sled-static 'scripts/check_sled_tailscale_isolation.sh')"
assert_eq "sled: the launch test"               "true"  "$(rel sled-static 'scripts/check_sled_launch.sh')"
assert_eq "sled: the launch test's stub docker" "true"  "$(rel sled-static 'scripts/test-data/sled-launch/docker')"
assert_eq "sled: other test data"               "false" "$(rel sled-static 'scripts/test-data/doc-paths/x')"
assert_eq "sled: the hosting workflow"          "true"  "$(rel sled-static '.github/workflows/ci.yml')"
assert_eq "sled: B3 gateway test (#11156)"      "true"  "$(rel sled-static 'scripts/check_sled_v1_gateway.sh')"
assert_eq "sled: B4 tarball test (#11156)"      "true"  "$(rel sled-static 'scripts/check_sled_pinned_tarballs.sh')"
assert_eq "sled: cloudtest Dockerfile (B4 reads)" "true" "$(rel sled-static 'docker/cloudtest/Dockerfile')"
assert_eq "sled: cloudtest entrypoint is not read" "false" "$(rel sled-static 'docker/cloudtest/entrypoint.sh')"
assert_eq "sled: docs only"                     "false" "$(rel sled-static 'docs/a.md')"
assert_eq "install-sh: install.sh (#13997)"     "true"  "$(rel install-sh 'install.sh')"
assert_eq "install-sh: an install test"         "true"  "$(rel install-sh 'tests/test-install-path.sh')"
assert_eq "install-sh: its runner"              "true"  "$(rel install-sh 'scripts/check_install_sh_tests.sh')"
assert_eq "install-sh: the doc fda-note reads"  "true"  "$(rel install-sh 'docs/reference/release-workflow.md')"
assert_eq "install-sh: the hosting workflow"    "true"  "$(rel install-sh '.github/workflows/ci.yml')"
assert_eq "install-sh: another test"            "false" "$(rel install-sh 'tests/test-other.sh')"
assert_eq "install-sh: a nested install.sh"     "false" "$(rel install-sh 'crates/x/install.sh')"
assert_eq "C-quoted path (fail closed)"         "true"  "$(rel teardown-guard '"crates/caf\303\251.rs"')"
assert_eq "empty change set (fail closed)"      "true"  "$(rel tmux-targets '')"
assert_eq "no usable base (fail closed)" "true" \
  "$(env -u GITHUB_OUTPUT EVENT_NAME=push PUSH_BEFORE='' bash scripts/ci-gate-relevance.sh teardown-guard 2>/dev/null)"
assert_eq "schedule has no base (fail closed, #14170)" "true" \
  "$(env -u GITHUB_OUTPUT EVENT_NAME=schedule PUSH_BEFORE='' bash scripts/ci-gate-relevance.sh tmux-targets 2>/dev/null)"
assert_eq "unresolvable base (fail closed)" "true" \
  "$(env -u GITHUB_OUTPUT EVENT_NAME=pull_request BASE_REF=no-such-branch-8378 bash scripts/ci-gate-relevance.sh tmux-targets 2>/dev/null)"
out="$(mktemp)"
printf 'docs/a.md' | env -u EVENT_NAME GITHUB_OUTPUT="$out" bash scripts/ci-gate-relevance.sh tmux-targets >/dev/null 2>&1
assert_eq "writes <mode>_relevant to GITHUB_OUTPUT" "tmux_targets_relevant=false" "$(cat "$out")"
rm -f "$out"
bash scripts/ci-gate-relevance.sh bogus </dev/null >/dev/null 2>&1
assert_eq "unknown mode is a usage error" "2" "$?"

# ---------------------------------------------------------------------------
echo
echo "ci-gate-verdict:"
# needs_json [<key>=<result> ...] [out:<name>=<value> ...] — every covered job
# `success` and `changes` `success` unless overridden.
needs_json() {
  local keys k v arg
  keys="$(bash scripts/ci-gate-verdict.sh --list | cut -d'|' -f1)"
  local json='{"changes":{"result":"success","outputs":{}}'
  for k in $keys; do json="${json},\"${k}\":{\"result\":\"success\",\"outputs\":{}}"; done
  json="${json}}"
  for arg in "$@"; do
    case "$arg" in
      out:*)
        k="${arg#out:}"; v="${k#*=}"; k="${k%%=*}"
        json="$(printf '%s' "$json" | jq -c --arg k "$k" --arg v "$v" '.changes.outputs[$k] = $v')" ;;
      drop:*)
        json="$(printf '%s' "$json" | jq -c --arg k "${arg#drop:}" 'del(.[$k])')" ;;
      *)
        k="${arg%%=*}"; v="${arg#*=}"
        json="$(printf '%s' "$json" | jq -c --arg k "$k" --arg v "$v" '.[$k].result = $v')" ;;
    esac
  done
  printf '%s' "$json"
}
# env -u: a fixture verdict must not append its table to the real job summary,
# and must not read the CI runner's own EVENT_NAME (unset is the fail-closed
# default). verdict_on <event> pins the event.
verdict() { env -u GITHUB_STEP_SUMMARY -u EVENT_NAME NEEDS_JSON="$(needs_json "$@")" bash scripts/ci-gate-verdict.sh >/dev/null 2>&1; echo "$?"; }
verdict_on() {
  local ev="$1"; shift
  env -u GITHUB_STEP_SUMMARY EVENT_NAME="$ev" NEEDS_JSON="$(needs_json "$@")" bash scripts/ci-gate-verdict.sh >/dev/null 2>&1; echo "$?"
}

assert_eq "every context succeeded"                     "0" "$(verdict)"
assert_eq "clippy failed (probe 7)"                     "1" "$(verdict clippy=failure)"
assert_eq "affected legs cancelled"                     "1" "$(verdict affected=cancelled)"
assert_eq "trusty-common lanes failed"                  "1" "$(verdict trusty-common-lanes=failure)"
assert_eq "trusty-common lanes skipped (never allowed)" "1" "$(verdict trusty-common-lanes=skipped)"
assert_eq "classifier failed (probe 8, fail closed)"    "1" "$(verdict changes=failure)"
assert_eq "teardown skipped, classifier said false"     "0" "$(verdict teardown-guard=skipped out:teardown_guard_relevant=false)"
assert_eq "teardown skipped, classifier said true"      "1" "$(verdict teardown-guard=skipped out:teardown_guard_relevant=true)"
assert_eq "teardown skipped, classifier said nothing"   "1" "$(verdict teardown-guard=skipped)"
assert_eq "tmux skipped under the teardown verdict"     "1" "$(verdict tmux-exact-targets=skipped out:teardown_guard_relevant=false)"
assert_eq "an unfiltered job skipped (Clippy)"          "1" "$(verdict clippy=skipped out:docs_only=true)"
assert_eq "a covered job missing from needs"            "1" "$(verdict drop:website-corpus)"
# #10631, #14170: the pre-publish `test` aggregate runs nightly and on a
# dispatch; its skip passes on pull_request, merge_group and push alone.
assert_eq "test succeeded on push"                      "0" "$(verdict_on push test=success)"
assert_eq "test failed on push"                         "1" "$(verdict_on push test=failure)"
assert_eq "test failed on pull_request"                 "1" "$(verdict_on pull_request test=failure)"
assert_eq "test cancelled on push"                      "1" "$(verdict_on push test=cancelled)"
assert_eq "test missing from needs"                     "1" "$(verdict_on push drop:test)"
assert_eq "test skipped on push (by design, #14170)"    "0" "$(verdict_on push test=skipped)"
assert_eq "clippy skipped on push (not event_skip)"     "1" "$(verdict_on push clippy=skipped)"
for ev in schedule workflow_dispatch; do
  assert_eq "test succeeded on ${ev}" "0" "$(verdict_on "$ev" test=success)"
  for r in skipped cancelled failure ''; do
    assert_eq "test '${r}' on ${ev} (#14170)" "1" "$(verdict_on "$ev" test="$r")"
  done
  assert_eq "test missing from needs on ${ev}" "1" "$(verdict_on "$ev" drop:test)"
done
assert_eq "test skipped on pull_request (by design)"    "0" "$(verdict_on pull_request test=skipped)"
assert_eq "test skipped on merge_group (by design)"     "0" "$(verdict_on merge_group test=skipped)"
assert_eq "test failed on merge_group"                  "1" "$(verdict_on merge_group test=failure)"
assert_eq "test skipped on an unknown event"            "1" "$(verdict_on repository_dispatch test=skipped)"
assert_eq "clippy skipped on merge_group (not event_skip)" "1" "$(verdict_on merge_group clippy=skipped)"
assert_eq "test skipped, EVENT_NAME unset (fail closed)" "1" "$(verdict test=skipped)"
assert_eq "test skipped, EVENT_NAME empty (fail closed)" "1" "$(verdict_on '' test=skipped)"
assert_eq "NEEDS_JSON not an object"                    "2" \
  "$(env -u GITHUB_STEP_SUMMARY NEEDS_JSON='[]' bash scripts/ci-gate-verdict.sh >/dev/null 2>&1; echo "$?")"
assert_eq "NEEDS_JSON unset"                            "2" \
  "$(env -u NEEDS_JSON -u GITHUB_STEP_SUMMARY bash scripts/ci-gate-verdict.sh >/dev/null 2>&1; echo "$?")"
summary="$(mktemp)"
NEEDS_JSON="$(needs_json out:docs_only=true)" GITHUB_STEP_SUMMARY="$summary" \
  bash scripts/ci-gate-verdict.sh >/dev/null 2>&1
assert_eq "summary states the Cargo-inert verdict" "1" "$(grep -c 'Classifier: \*\*Cargo-inert\*\*' "$summary")"
assert_eq "summary lists every covered context" "$(bash scripts/ci-gate-verdict.sh --list | wc -l | tr -d ' ')" \
  "$(grep -cE '^\| .* \| (success|skipped.*) \| ok \|$' "$summary" | awk '{print $1 - 1}')"
rm -f "$summary"

# ---------------------------------------------------------------------------
echo
echo "ci.yml wiring:"
ci=".github/workflows/ci.yml"
gate_job="$(sed -n '/^  ci-gate:$/,/^  # ----/p' "$ci")"
needs_list="$(printf '%s\n' "$gate_job" | sed -n '/^    needs:$/,/^      \]$/p' |
  sed -n 's/^        \([a-z0-9-]*\),$/\1/p' | grep -v '^changes$' | sort)"
table_keys="$(bash scripts/ci-gate-verdict.sh --list | cut -d'|' -f1 | sort)"
assert_eq "ci-gate needs == the verdict's covered table" "$table_keys" "$needs_list"
assert_eq "ci-gate also needs the classifier" "1" \
  "$(printf '%s\n' "$gate_job" | grep -c '^        changes,$')"
# shellcheck disable=SC2016  # a literal `${{ }}` expression, matched as text
assert_eq "ci-gate runs whatever its needs did" "1" \
  "$(printf '%s\n' "$gate_job" | grep -c '^    if: \${{ always() }}$')"
assert_eq "ci-gate reports as \"CI gate\"" "1" \
  "$(printf '%s\n' "$gate_job" | grep -c '^    name: CI gate$')"
# shellcheck disable=SC2016  # a literal `${{ }}` expression, matched as text
assert_eq "ci-gate verdict reads the event name (#10631)" "1" \
  "$(printf '%s\n' "$gate_job" | grep -c '^          EVENT_NAME: \${{ github\.event_name }}$')"
mismatch=""
while IFS='|' read -r key context _; do
  [ -n "$key" ] || continue
  name="$(sed -n "/^  ${key}:\$/,/^    name:/p" "$ci" | sed -n 's/^    name: //p')"
  [ "$name" = "$context" ] || mismatch="${mismatch}${key}:'${name}' "
done <<EOF
$(bash scripts/ci-gate-verdict.sh --list)
EOF
assert_eq "each covered job carries the context name the table claims" "" "$mismatch"
assert_eq "teardown-guard skips only on an explicit false" "1" \
  "$(grep -cF "if: \${{ !cancelled() && needs.changes.outputs.teardown_guard_relevant != 'false' }}" "$ci")"
assert_eq "tmux-exact-targets skips only on an explicit false" "1" \
  "$(grep -cF "if: \${{ !cancelled() && needs.changes.outputs.tmux_targets_relevant != 'false' }}" "$ci")"
assert_eq "sled-static skips only on an explicit false" "1" \
  "$(grep -cF "if: \${{ !cancelled() && needs.changes.outputs.sled_static_relevant != 'false' }}" "$ci")"
assert_eq "install-sh-tests skips only on an explicit false" "1" \
  "$(grep -cF "if: \${{ !cancelled() && needs.changes.outputs.install_sh_relevant != 'false' }}" "$ci")"
assert_eq "changes exports all four relevance outputs" "4" \
  "$(grep -cE '^      (teardown_guard|tmux_targets|sled_static|install_sh)_relevant: \$\{\{ steps\.detect-shell-gates\.outputs\.' "$ci")"
# #14170: which events run a job, read from its `if:`. The three names the
# conditions use are substituted and bash evaluates the rest, which shares
# `==`, `!=`, `&&`, `||` and `( )` with a GitHub expression. A missing or
# unreadable condition prints `unreadable`, never an answer.
# runs_on <job> <event> [ref]
runs_on() {
  local cond
  cond="$(sed -n "/^  $1:\$/,/^    steps:/p" "$ci" | sed -n 's/^    if: //p' |
    sed -e 's/^\${{ *//' -e 's/ *}}$//' -e 's/!cancelled()/x/g' -e 's/always()/x/g' \
      -e "s/github\.event_name/'$2'/g" -e "s#github\.ref#'${3:-refs/heads/main}'#g")"
  if [ -z "$cond" ] || printf '%s' "$cond" | grep -qE 'github\.|needs\.|[$`;]' ||
    ! bash -nc "[[ $cond ]]" 2>/dev/null; then
    echo unreadable
  elif bash -c "[[ $cond ]]"; then
    echo run
  else
    echo skip
  fi
}
for job in test-shard test-doc test; do
  for ev in pull_request merge_group push; do
    assert_eq "${job} on ${ev}" "skip" "$(runs_on "$job" "$ev")"
  done
  for ev in schedule workflow_dispatch repository_dispatch; do
    assert_eq "${job} on ${ev}" "run" "$(runs_on "$job" "$ev")"
  done
done
for ev in push schedule; do
  assert_eq "notify-main-failure on ${ev} to main" "run" "$(runs_on notify-main-failure "$ev")"
  assert_eq "notify-main-failure on ${ev} off main" "skip" "$(runs_on notify-main-failure "$ev" refs/heads/x)"
done
for ev in pull_request workflow_dispatch; do
  assert_eq "notify-main-failure on ${ev}" "skip" "$(runs_on notify-main-failure "$ev")"
done
assert_eq "one nightly schedule, 08:17 UTC (#14170)" '    - cron: "17 8 * * *" # 08:17 UTC' \
  "$(sed -n '/^  schedule:$/,/^  [a-z#]/p' "$ci" | grep 'cron:')"
# shellcheck disable=SC2016  # a literal `${{ }}` expression, matched as text
assert_eq "nightly and dispatch runs share no concurrency group" "1" \
  "$(grep -cF "(github.event_name == 'schedule' || github.event_name == 'workflow_dispatch') && github.run_id || github.ref }}" "$ci")"
# #13997: the job must run the real suite and the mutation selftest.
ish_job="$(sed -n '/^  install-sh-tests:$/,/^  # /p' "$ci")"
assert_eq "install-sh-tests runs the runner" "1" \
  "$(printf '%s\n' "$ish_job" | grep -c '^        run: \./scripts/check_install_sh_tests\.sh$')"
assert_eq "install-sh-tests runs the mutation selftest" "1" \
  "$(printf '%s\n' "$ish_job" | grep -c '^        run: \./scripts/check_install_sh_tests\.sh --selftest$')"
assert_eq "install-sh-tests skipped, classifier said true" "1" \
  "$(verdict install-sh-tests=skipped out:install_sh_relevant=true)"
assert_eq "install-sh-tests skipped, classifier said false" "0" \
  "$(verdict install-sh-tests=skipped out:install_sh_relevant=false)"
assert_eq "install-sh-tests failed" "1" "$(verdict install-sh-tests=failure)"
# Owner ruling 2026-09-27: trusty-common is tested by its coverage lanes and
# nowhere else, so no single `-p trusty-common` run can pass for the crate.
lanes_job="$(sed -n '/^  trusty-common-lanes:$/,/^  # ----/p' "$ci")"
assert_eq "trusty-common-lanes runs the lanes script" "1" \
  "$(printf '%s\n' "$lanes_job" | grep -c '^        run: \./scripts/test_trusty_common_lanes\.sh$')"
# shellcheck disable=SC2016  # a literal `${{ }}` expression, matched as text
assert_eq "trusty-common-lanes steps read the plan's trusty_common" "1" \
  "$(printf '%s\n' "$lanes_job" | grep -c 'SELECTED: \${{ needs\.affected-plan\.outputs\.trusty_common }}')"
# #14240: a held plan (an unclassified path) starts no test leg and turns
# `CI gate` red. The two decisions run here as ci.yml spells them.
# run_block <job key> <step name> — the `run: |` text of one step.
run_block() {
  awk -v job="  $1:" -v name="      - name: $2" '
    $0 == job { in_job = 1; next }
    in_job && /^  [^ #]/ { exit }
    in_job && $0 == name { step = 1; next }
    step && /^      - / { exit }
    step && /^        run: \|/ { run = 1; next }
    run { print substr($0, 11) }' "$ci"
}
# lanes_decide <plan result> <trusty_common> — exit code and the `run` output.
lanes_decide() {
  local out rc
  out="$(mktemp)"
  PLAN_RESULT="$1" SELECTED="$2" GITHUB_OUTPUT="$out" \
    bash -e -c "$(run_block trusty-common-lanes 'Decide whether trusty-common is affected')" >/dev/null 2>&1
  rc=$?
  echo "exit ${rc} $(cat "$out")"
  rm -f "$out"
}
assert_eq "lanes: plan ok, not selected"           "exit 0 run=false" "$(lanes_decide success false)"
assert_eq "lanes: plan ok, selected"               "exit 0 run=true"  "$(lanes_decide success true)"
assert_eq "lanes: plan failed with no answer"      "exit 0 run=true"  "$(lanes_decide failure '')"
assert_eq "lanes: plan failed after its answer"    "exit 0 run=true"  "$(lanes_decide failure false)"
assert_eq "lanes: plan held -> red, nothing runs"  "exit 1 "          "$(lanes_decide failure held)"
rollup() {
  PLAN_RESULT="$1" PLAN_COUNT="$2" PLAN_REASON="$3" LEGS_RESULT="$4" \
    bash -e -c "$(run_block affected 'Require the plan and every leg to have succeeded')" 2>&1
}
assert_eq "roll-up: plan held -> red, names the reason" "1 1" \
  "$(out="$(rollup failure '' 'held: 1 unclassified path' skipped)"; echo "$? $(printf '%s\n' "$out" | grep -c 'held: 1 unclassified path')")"
assert_eq "roll-up: plan of zero crates -> green" "0" "$(rollup success 0 none skipped >/dev/null; echo $?)"
# shellcheck disable=SC2016  # a literal `${{ }}` expression, matched as text
assert_eq "the legs start only after a green plan" "1" \
  "$(grep -c "^    if: \${{ !cancelled() && needs\.affected-plan\.result == 'success' && needs\.affected-plan\.outputs\.count != '0' }}$" "$ci")"
assert_eq "a held plan: CI gate is red" "1" "$(verdict affected=failure trusty-common-lanes=failure)"
assert_eq "a held plan on a docs-only PR: CI gate is red" "1" \
  "$(verdict affected=failure trusty-common-lanes=failure out:docs_only=true)"
assert_eq "a red roll-up alone: CI gate is red" "1" "$(verdict_on pull_request affected=failure)"
# The hold must be read before the selftests: their guard fails on the same
# path, and a plan step skipped by it would answer nothing.
assert_eq "the plan step runs before the crate-selection selftests" "Select affected crates" \
  "$(sed -n '/^  affected-plan:$/,/^  affected-test:$/p' "$ci" | grep -oE '(Select affected crates|Crate-selection selftests)$' | head -n 1)"
assert_eq "no single cargo test -p trusty-common step remains" "0" \
  "$(grep -vE '^[[:space:]]*#' "$ci" | grep -c 'cargo test -p trusty-common')"
assert_eq "changelog-fragment row allows no skip" "1" \
  "$(bash scripts/ci-gate-verdict.sh --list | grep -cx 'changelog-fragment|Per-PR changelog fragment|-')"
assert_eq "changelog-fragment unordered skip fails the gate" "1" \
  "$(verdict changelog-fragment=skipped out:docs_only=true)"
assert_eq "changelog-fragment failed" "1" "$(verdict changelog-fragment=failure)"
assert_eq "public-leaks failed" "1" "$(verdict public-leaks=failure)"
assert_eq "public-leaks skipped (never allowed)" "1" "$(verdict public-leaks=skipped out:docs_only=true)"
assert_eq "changelog-fragment cancelled" "1" "$(verdict changelog-fragment=cancelled)"
cf_job="$(sed -n '/^  changelog-fragment:$/,/^  # ----/p' "$ci")"
assert_eq "changelog-fragment has no job-level if or needs" "0" \
  "$(printf '%s\n' "$cf_job" | grep -cE '^    (if|needs):')"
# One `if:` lacks it: the checkout, which nothing precedes.
assert_eq "every changelog-fragment step after checkout survives an earlier failure" "1" \
  "$(printf '%s\n' "$cf_job" | grep -E '^        if: ' | grep -vc '!cancelled()')"
assert_eq "every changelog-fragment step runs on workflow_dispatch off main" "0" \
  "$(printf '%s\n' "$cf_job" | grep -E '^        if: ' | grep -vc "github.event_name == 'workflow_dispatch' && github.ref != 'refs/heads/main'")"
assert_eq "every changelog-fragment step runs on pull_request" "0" \
  "$(printf '%s\n' "$cf_job" | grep -E '^        if: ' | grep -vc "github.event_name == 'pull_request'")"
assert_eq "no changelog-fragment step carries continue-on-error" "0" \
  "$(printf '%s\n' "$cf_job" | grep -c 'continue-on-error')"
# #14170: a release dispatch on a commit main contains has an empty diff. Only
# the two gates with a scan floor may skip, and only on the script's 'false'.
gate_if() { printf '%s\n' "$cf_job" | grep -A1 -F -- "- name: $1" | grep -c "steps.diff-scope.outputs.run_diff_gates != 'false'"; }
assert_eq "fragment gate reads the diff scope" "1" "$(gate_if 'Enforce per-PR changelog fragment')"
assert_eq "content bump gate reads the diff scope" "1" "$(gate_if 'Enforce content bundle version bump')"
assert_eq "no other changelog-fragment step reads the diff scope" "2" \
  "$(printf '%s\n' "$cf_job" | grep -c 'steps\.diff-scope\.outputs')"

echo
echo "changelog diff scope:"
DS="$(mktemp -d)"
trap 'rm -rf "$DS"' EXIT
dsg() { git -C "$DS/repo" -c user.name=selftest -c user.email=selftest "$@" >/dev/null 2>&1; }
git init -q "$DS/repo"
for c in one two three; do dsg commit --allow-empty -m "$c"; done
dsg update-ref refs/remotes/origin/main HEAD
# scope <event> [dir] [VAR=value]: the script's answer, "<none>" without one.
scope() {
  local out
  out="$(cd "$DS/${2:-repo}" && env -u GITHUB_OUTPUT "EVENT_NAME=$1" "${3:-X=}" \
    "$REPO_ROOT/scripts/ci-changelog-diff-scope.sh" 2>/dev/null)"
  printf '%s' "${out:-<none>}"
}
dsg checkout --detach HEAD~1
assert_eq "dispatch on a commit main has moved past" "run_diff_gates=false" "$(scope workflow_dispatch)"
for ev in pull_request merge_group push schedule ""; do
  assert_eq "same commit on event '${ev}' runs the gates" "run_diff_gates=true" "$(scope "$ev")"
done
assert_eq "dispatch, base ref missing, runs the gates" "run_diff_gates=true" \
  "$(scope workflow_dispatch repo BASE=origin/absent)"
git clone -q --depth 1 "file://$DS/repo" "$DS/shallow" >/dev/null 2>&1
git -C "$DS/shallow" update-ref refs/remotes/origin/main HEAD
assert_eq "dispatch, shallow history, runs the gates" "run_diff_gates=true" \
  "$(scope workflow_dispatch shallow)"
mkdir "$DS/plain"
assert_eq "dispatch, no git repository, runs the gates" "run_diff_gates=true" \
  "$(GIT_CEILING_DIRECTORIES="$DS" scope workflow_dispatch plain)"
dsg commit --allow-empty -m unmerged
assert_eq "dispatch on an unmerged commit runs the gates" "run_diff_gates=true" "$(scope workflow_dispatch)"

echo
echo "ci.yml wiring, continued:"
# #10639: this selftest in a job that skips PRs lets a diverged cache key merge
# green and then fail every main shard.
fc_job="$(sed -n '/^  fastembed-cache-selftest:$/,/^  website-corpus:$/p' "$ci")"
assert_eq "fastembed-cache-selftest row allows no skip" "1" \
  "$(bash scripts/ci-gate-verdict.sh --list | grep -cx 'fastembed-cache-selftest|Fastembed cache check self-test|-')"
assert_eq "fastembed-cache-selftest has no job-level if or needs" "0" \
  "$(printf '%s\n' "$fc_job" | grep -cE '^    (if|needs):')"
assert_eq "fastembed-cache-selftest runs the selftest" "1" \
  "$(printf '%s\n' "$fc_job" | grep -c 'run: bash scripts/check_fastembed_cache_selftest\.sh$')"
assert_eq "no other ci.yml job runs the fastembed selftest" "1" \
  "$(grep -c 'run: .*check_fastembed_cache_selftest\.sh$' "$ci")"
assert_eq "ci.yml triggers carry no path filter" "0" \
  "$(sed -n '/^on:$/,/^[a-z]/p' "$ci" | grep -cE '^[[:space:]]+paths(-ignore)?:')"
for moved in teardown-guard tmux-exact-targets tag-publish-parity changelog-fragment sled-static; do
  assert_eq "${moved}.yml is gone (one check run per name)" "0" \
    "$([ -e ".github/workflows/${moved}.yml" ] && echo 1 || echo 0)"
done
assert_eq "website-tests.yml no longer defines the corpus job" "0" \
  "$(grep -c '^    name: Website content corpus$' .github/workflows/website-tests.yml)"

# ---------------------------------------------------------------------------
echo
echo "vmtest-harness:"
vm_pr="$(sed -n '/^  pull_request:$/,/^[a-z]/p' .github/workflows/vmtest-harness.yml)"
assert_eq "pull_request is path-filtered to the harness" "1" \
  "$(printf '%s\n' "$vm_pr" | grep -c '^      - "vmtest-harness/\*\*"$')"
assert_eq "pull_request filter includes the workflow itself" "1" \
  "$(printf '%s\n' "$vm_pr" | grep -c '^      - ".github/workflows/vmtest-harness.yml"$')"

# ---------------------------------------------------------------------------
# #14750: ci.yml starts no run on a base change, so a retarget must leave the PR
# unmergeable until CI runs against main. That holds while every required
# context comes from a workflow whose pull_request trigger is `branches: [main]`
# (no result from another base can exist at the head) and only ci.yml makes
# `CI gate`. The names mirror branch protection's required contexts on main.
# CI_WF_DIR lets a mutation proof point this section at a scratch copy.
echo
echo "retarget leaves no required result from another base (#14750):"
wf_dir="${CI_WF_DIR:-.github/workflows}"
while IFS= read -r ctx; do
  defs="$(grep -lxF -e "    name: ${ctx}" -e "    name: \"${ctx}\"" "$wf_dir"/*.yml | sort | tr '\n' ' ')"
  assert_eq "a workflow defines \"${ctx}\"" "yes" "$([ -n "$defs" ] && echo yes || echo no)"
  for wf in $defs; do
    assert_eq "$(basename "$wf"): pull_request is branches: [main] only" "    branches: [main]" \
      "$(sed -n '/^  pull_request:$/,/^  [a-z_]*:$/p' "$wf" | grep -E '^    branches:')"
    assert_eq "$(basename "$wf"): no pull_request_target" "0" "$(grep -c 'pull_request_target' "$wf")"
  done
done <<'EOF'
500-line file-size cap
PR version bump vs crates.io (issue #4421)
Doc-comment pointer lint (Why/What/Test)
No leaked AI-generation / tool-call artifacts
tm-capabilities generated-skill drift check
CI gate
Architect bundle PR is current with main
Architect bundle history/provenance check
EOF
assert_eq "only ci.yml makes a CI gate check run" "${wf_dir}/ci.yml " \
  "$(grep -lE '^ +name: "?CI gate"?$' "$wf_dir"/*.yml | sort | tr '\n' ' ')"
bc="${wf_dir}/ci-base-change.yml"
assert_eq "ci-base-change.yml has no permissions" "1" "$(grep -cx 'permissions: {}' "$bc")"
assert_eq "ci-base-change.yml runs only on a base change" "1" \
  "$(grep -cxF '    if: github.event.changes.base != null' "$bc")"
assert_eq "ci-base-change.yml checks out no code" "0" "$(grep -c 'actions/checkout' "$bc")"

echo
if [ "$FAILURES" -gt 0 ]; then
  echo "ci-gate-selftest: ${FAILURES}/${CASES} case(s) FAILED"
  exit 1
fi
echo "ci-gate-selftest: all ${CASES} cases passed"
