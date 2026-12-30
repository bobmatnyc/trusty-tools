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
#   ci-gate-verdict:   pass, fail, ordered skip, unordered skip, PR-only skip, failed
#                      classifier, missing need, unusable input;
#   ci.yml wiring:     the ci-gate job's `needs:` equals the verdict table,
#                      each job carries the context name the table claims,
#                      the job-level filters fail closed, the moved
#                      workflows are gone (no second check run per name),
#                      and trusty-common is tested only by its lanes job;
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
# #10631: the pre-publish `test` aggregate runs only off pull_request.
assert_eq "test succeeded on push"                      "0" "$(verdict_on push test=success)"
assert_eq "test failed on push"                         "1" "$(verdict_on push test=failure)"
assert_eq "test failed on pull_request"                 "1" "$(verdict_on pull_request test=failure)"
assert_eq "test cancelled on push"                      "1" "$(verdict_on push test=cancelled)"
assert_eq "test missing from needs"                     "1" "$(verdict_on push drop:test)"
assert_eq "test skipped on push"                        "1" "$(verdict_on push test=skipped)"
assert_eq "test skipped on workflow_dispatch"           "1" "$(verdict_on workflow_dispatch test=skipped)"
assert_eq "test skipped on pull_request (by design)"    "0" "$(verdict_on pull_request test=skipped)"
assert_eq "test skipped on merge_group (by design)"     "0" "$(verdict_on merge_group test=skipped)"
assert_eq "test failed on merge_group"                  "1" "$(verdict_on merge_group test=failure)"
assert_eq "test skipped on an unknown event"            "1" "$(verdict_on schedule test=skipped)"
assert_eq "clippy skipped on merge_group (not pr_skip)" "1" "$(verdict_on merge_group clippy=skipped)"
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
# shellcheck disable=SC2016  # a literal `${{ }}` expression, matched as text
gate_name="    name: \${{ inputs.base != '' && 'CI gate (dispatch base)' || 'CI gate' }}"
assert_eq "ci-gate reports as \"CI gate\" only without a base" "1" \
  "$(printf '%s\n' "$gate_job" | grep -cxF "$gate_name")"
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
echo "dispatch base:"
# #14760: the manual run's `base` input, wiring first.
assert_eq "workflow_dispatch declares the base input" "1" \
  "$(sed -n '/^  workflow_dispatch:$/,/^[a-z]/p' "$ci" | grep -c '^      base:$')"
assert_eq "all three base readers take the input first" "3" \
  "$(printf '%s\n' "$cf_job" | grep -cE "^          (BASE|[A-Z_]+_BASE): \\$\{\{ inputs\.base && \(steps\.base-ref\.outputs\.sha \|\| 'refs/dispatch-base-unresolved'\) \|\|")"
assert_eq "a given base is resolved by the script" "1" \
  "$(printf '%s\n' "$cf_job" | grep -c '^            exec bash scripts/ci-dispatch-base\.sh$')"
# shellcheck disable=SC2016  # a literal `${{ }}` expression, matched as text
assert_eq "the input reaches the shell through env only" "0" \
  "$(grep -E '\$\{\{ *(github\.event\.)?inputs\.base' "$ci" | grep -vxF "$gate_name" |
    grep -vcE '^          [A-Z_]+: \$\{\{ (github\.event\.)?inputs\.base')"
assert_eq "a base on a main dispatch is refused" "1" \
  "$(grep -cF "github.event_name == 'workflow_dispatch' && inputs.base != '' && github.ref == 'refs/heads/main'" "$ci")"
assert_eq "the main refusal fails the step" "1" \
  "$(awk '/- name: Refuse a dispatch base on main/ { s = 1; next } s && /^      - / { exit } s' "$ci" |
    grep -cx '          exit 1')"
# The script, in a clone of a fixture: `side` is two commits ahead of `main`.
DB="$(mktemp -d)"
trap 'rm -rf "$DB"' EXIT
dbg() { git -C "$DB/repo" -c user.name=selftest -c user.email=selftest "$@" >/dev/null 2>&1; }
git init -q "$DB/repo"
dbg checkout -b main
dbg commit --allow-empty -m one
dbg checkout -b side
dbg commit --allow-empty -m two
dbg commit --allow-empty -m three
dbg checkout --orphan lone
dbg commit --allow-empty -m lone
dbg checkout side
git clone -q "file://$DB/repo" "$DB/clone" >/dev/null 2>&1
# Tagged after the clone, so the script has to fetch the tags itself.
dbg tag v1 main
dbg tag vtip side
dbg tag vlone lone
# dbase <input>: "ok <sha>", or "fail: <reason>".
dbase() {
  : >"$DB/out"
  if (cd "$DB/clone" && DISPATCH_BASE="$1" GITHUB_OUTPUT="$DB/out" \
    "$REPO_ROOT/scripts/ci-dispatch-base.sh" >/dev/null 2>"$DB/err"); then
    printf 'ok %s' "$(sed -n 's/^sha=//p' "$DB/out")"
  else
    printf 'fail%s: %s' "$(cat "$DB/out")" "$(sed -n 's/^::error::dispatch base .*: //p' "$DB/err")"
  fi
}
git -C "$DB/clone" checkout -q --detach origin/side
base_sha="$(git -C "$DB/repo" rev-parse main)"
assert_eq "tagged base, full SHA" "ok ${base_sha}" "$(dbase "$base_sha")"
assert_eq "tagged base, abbreviated SHA" "ok ${base_sha}" "$(dbase "${base_sha:0:12}")"
assert_eq "tagged base, branch name" "ok ${base_sha}" "$(dbase main)"
assert_eq "tagged base, tag name" "ok ${base_sha}" "$(dbase v1)"
assert_eq "untagged ancestor (HEAD~1)" "fail: no tag points at it" \
  "$(dbase "$(git -C "$DB/repo" rev-parse side~1)")"
assert_eq "unknown SHA" "fail: origin does not supply it" "$(dbase 0123456789012345678901234567890123456789)"
assert_eq "unknown ref" "fail: origin does not supply it" "$(dbase no-such-branch)"
assert_eq "empty input" "fail: not a commit SHA or a safe ref name" "$(dbase '')"
assert_eq "option-shaped input" "fail: not a commit SHA or a safe ref name" "$(dbase '--upload-pack=x')"
assert_eq "shell metacharacters" "fail: not a commit SHA or a safe ref name" "$(dbase 'main;echo')"
assert_eq "refspec" "fail: not a commit SHA or a safe ref name" "$(dbase 'main:refs/heads/x')"
assert_eq "base equal to HEAD" "fail: it is HEAD, so there is no diff to check" "$(dbase side)"
assert_eq "base shares no history" "fail: it shares no history with HEAD" "$(dbase lone)"
git -C "$DB/clone" checkout -q --detach "$base_sha"
assert_eq "base ahead of HEAD" "fail: it is not an ancestor of HEAD" "$(dbase side)"
git -C "$DB/clone" checkout -q --detach origin/side
# A git that errors on `--is-ancestor` alone: no real repository state does.
mkdir "$DB/bin"
# shellcheck disable=SC2016  # the shim text is written out unexpanded
printf '#!/bin/sh\n[ "$2" = --is-ancestor ] && exit 128\nexec "%s" "$@"\n' "$(command -v git)" >"$DB/bin/git"
chmod +x "$DB/bin/git"
assert_eq "git cannot compare" "fail: git cannot compare it with HEAD" \
  "$(PATH="$DB/bin:$PATH" dbase main)"

# ---------------------------------------------------------------------------
echo
echo "vmtest-harness:"
vm_pr="$(sed -n '/^  pull_request:$/,/^[a-z]/p' .github/workflows/vmtest-harness.yml)"
assert_eq "pull_request is path-filtered to the harness" "1" \
  "$(printf '%s\n' "$vm_pr" | grep -c '^      - "vmtest-harness/\*\*"$')"
assert_eq "pull_request filter includes the workflow itself" "1" \
  "$(printf '%s\n' "$vm_pr" | grep -c '^      - ".github/workflows/vmtest-harness.yml"$')"

echo
if [ "$FAILURES" -gt 0 ]; then
  echo "ci-gate-selftest: ${FAILURES}/${CASES} case(s) FAILED"
  exit 1
fi
echo "ci-gate-selftest: all ${CASES} cases passed"
