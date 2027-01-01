#!/usr/bin/env bash
#
# check-ci-helpers-selftest.sh — regression fixtures for the CI helper scripts
# (issues #4179, #4468, #4421, #4688, #5407, #5657, #6478).
#
# Why: the three helpers this covers each encode a decision that is invisible
#   until it is WRONG in production — a cancelled run reported as green, a
#   compiled-in asset classified as documentation and skipped, a drifted crate
#   waved through. None of that shows up in a diff review, and none of it is
#   reachable by `cargo test`. Same rationale as
#   scripts/check_line_cap_selftest.sh, which exists because a silent counting
#   bug in the SLOC gate is worse than no gate.
#
# What: asserts the exact mapping each helper produces:
#   classify-ci-results: every conclusion value, alone and in precedence pairs
#   detect-docs-only:    docs-only / code-only / mixed / embedded-asset / empty
#   check-pr-version-bump: registry-decision branches, via the stub oracle, plus
#                        the #4688 attribution pair — one tree run twice, once
#                        from a frozen stale base (misattributes) and once from
#                        the live base branch (does not) — and the workflow
#                        wiring that decides which of the two CI gets, plus the
#                        #6478 oversized-[package] pair, whose manifests are
#                        large enough to break a sed-into-grep pipe.
#   ci.yml `changes` job: that every gate verdict comes from a diff, never from
#                        the PR activity type, and that the push path's
#                        no-before-SHA arms still fail closed (#5407).
#   ci.yml concurrency:  `edited` and `ready_for_review` never cancel an
#                        in-flight run, and the group stays ref-keyed (#9189).
#   check-red-main-coverage: which trigger shapes count as push-to-main, the
#                        fail-closed answer for a trigger block it cannot parse,
#                        and that the live repo leaves no push-to-main workflow
#                        unwatched by a red-main notifier (#5657).
#   semver-checks.yml surface profile: step placement and gates, and the live
#                        step's run body executed against a stub gate, so an
#                        informational break stays green and a fault fails (#9278).
#
# Usage: bash scripts/check-ci-helpers-selftest.sh
# Exit: 0 when every case matches; 1 on the first mismatch, printing both sides.

set -uo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "${REPO_ROOT}"

FAILURES=0
CASES=0

fail() {
  FAILURES=$((FAILURES + 1))
  echo "  FAIL: $*"
}

# assert_eq <label> <expected> <actual>
assert_eq() {
  CASES=$((CASES + 1))
  if [ "$2" = "$3" ]; then
    printf '  ok   %-58s -> %s\n' "$1" "$3"
  else
    fail "$1: expected '$2', got '$3'"
  fi
}

# ---------------------------------------------------------------------------
# classify-ci-results.sh
# ---------------------------------------------------------------------------
verdict_of() {
  CI_JOB_RESULTS="$1" EVENT_NAME="${2:-}" bash scripts/classify-ci-results.sh 2>/dev/null |
    sed -n 's/^verdict=//p'
}

echo "classify-ci-results:"
assert_eq "success"                       "green"        "$(verdict_of 'test=success')"
assert_eq "failure"                       "red"          "$(verdict_of 'test=failure')"
assert_eq "cancelled"                     "inconclusive" "$(verdict_of 'test=cancelled')"
assert_eq "skipped"                       "inconclusive" "$(verdict_of 'test=skipped')"
assert_eq "timed_out"                     "red"          "$(verdict_of 'test=timed_out')"
assert_eq "unknown value"                 "inconclusive" "$(verdict_of 'test=neutral')"
assert_eq "empty input (fail closed)"     "inconclusive" "$(verdict_of '')"
assert_eq "all success"                   "green"        "$(verdict_of 'a=success b=success c=success')"
assert_eq "success + cancelled"           "inconclusive" "$(verdict_of 'a=success b=cancelled')"
assert_eq "success + skipped"             "inconclusive" "$(verdict_of 'a=success b=skipped')"
assert_eq "failure outranks cancelled"    "red"          "$(verdict_of 'a=cancelled b=failure')"
assert_eq "failure outranks skipped"      "red"          "$(verdict_of 'a=skipped b=failure')"
# Both cases above put `failure` LAST, so they pass even without the
# red-precedence guard in classify-ci-results.sh. These assert the other
# direction: once red, nothing downgrades it. Order-independence is the actual
# contract, and only these cases hold the guard in place.
assert_eq "cancelled cannot downgrade red" "red"         "$(verdict_of 'a=failure b=cancelled')"
assert_eq "skipped cannot downgrade red"   "red"         "$(verdict_of 'a=failure b=skipped')"
assert_eq "success+cancelled after red"    "red"         "$(verdict_of 'a=failure b=success c=cancelled')"
assert_eq "the #4179 live run shape"      "inconclusive" \
  "$(verdict_of 'fmt=success clippy=cancelled test=cancelled msrv=cancelled smoke=cancelled')"

# #14170: a push to main skips the full tests by design. That skip passes on
# `push` for those three jobs alone; a skipped nightly test run is never green.
full_skipped='fmt=success test=skipped test-shard=skipped test-doc=skipped ci-gate=success'
assert_eq "full tests skipped on push"                 "green"        "$(verdict_of "$full_skipped" push)"
assert_eq "full tests skipped on schedule"             "inconclusive" "$(verdict_of "$full_skipped" schedule)"
assert_eq "full tests skipped on workflow_dispatch"    "inconclusive" "$(verdict_of "$full_skipped" workflow_dispatch)"
assert_eq "full tests skipped, no event (fail closed)" "inconclusive" "$(verdict_of "$full_skipped")"
assert_eq "another job skipped on push"                "inconclusive" "$(verdict_of "$full_skipped clippy=skipped" push)"
assert_eq "full tests cancelled on push"               "inconclusive" "$(verdict_of 'fmt=success test=cancelled' push)"
assert_eq "full tests failed on push"                  "red"          "$(verdict_of 'fmt=success test-shard=failure' push)"
assert_eq "clippy red on push beside the skip"         "red"          "$(verdict_of "$full_skipped clippy=failure" push)"
assert_eq "a red nightly shard"                        "red"          "$(verdict_of 'fmt=success test=failure test-shard=failure' schedule)"
assert_eq "a skip is reported as a skip, not a success" "1" \
  "$(CI_JOB_RESULTS='test=skipped' EVENT_NAME=push bash scripts/classify-ci-results.sh 2>/dev/null |
    grep -c '^summary=test: skipped (pass, not run on push)$')"

# #5998, both halves of the same live run (32154560958, head 41fee6ac6): two of
# eight shards cancelled by a newer push to the same concurrency group, every
# other job green. Laundered through the `test` aggregator — which exits 1 on
# any non-success matrix result — it arrives as `failure` and reads red; taken
# from the shard job itself it arrives as `cancelled` and reads inconclusive.
# The script is right either way, so the defect is entirely in WHICH of the two
# it is handed, which is why the ci.yml wiring is asserted below.
assert_eq "superseded shards, raw conclusions"   "inconclusive" \
  "$(verdict_of 'fmt=success clippy=success test=cancelled test-shard=cancelled test-doc=success msrv=success')"
assert_eq "superseded shards, laundered (#5998)" "red" \
  "$(verdict_of 'fmt=success clippy=success test=failure msrv=success')"
# The other direction: a shard that genuinely FAILED is still red, and a red
# shard beside a cancelled sibling stays red.
assert_eq "a genuinely failed shard is still red" "red" \
  "$(verdict_of 'fmt=success clippy=success test=failure test-shard=failure test-doc=success msrv=success')"
assert_eq "a failed doctest job is still red"     "red" \
  "$(verdict_of 'fmt=success clippy=success test=failure test-shard=success test-doc=failure msrv=success')"

# The wiring that decides which of the two shapes above the notifier produces.
# Same guard pattern as the #4688 / #5407 ones further down: the script being
# correct in isolation proves nothing while the workflow hands it a laundered
# conclusion.
notify_job="$(sed -n '/^  notify-main-failure:/,$p' .github/workflows/ci.yml)"
assert_eq "notify waits on the shard matrix itself" "1" \
  "$(grep -c '^        test-shard,$' <<<"${notify_job}" || true)"
assert_eq "notify waits on the doctest job itself" "1" \
  "$(grep -c '^        test-doc,$' <<<"${notify_job}" || true)"
assert_eq "notify classifies the shard result directly (#5998)" "1" \
  "$(grep -cF "test-shard=\${{ needs['test-shard'].result }}" <<<"${notify_job}" || true)"
assert_eq "notify classifies the doctest result directly (#5998)" "1" \
  "$(grep -cF "test-doc=\${{ needs['test-doc'].result }}" <<<"${notify_job}" || true)"
assert_eq "a cancelled shard is not laundered into red (#5998)" "1" \
  "$(grep -cF "needs['test-shard'].result == 'cancelled'" <<<"${notify_job}" || true)"

# shellcheck disable=SC2016  # a literal `${{ }}` expression, matched as text
assert_eq "notify hands the classifier the event name (#14170)" "1" \
  "$(grep -c '^          EVENT_NAME: \${{ github\.event_name }}$' <<<"${notify_job}" || true)"
assert_eq "notify never closes the red-main issue (#14170)" "0" \
  "$(grep -cE "issues\.update|state: 'closed'" <<<"${notify_job}" || true)"

# #5657: `notify-main-failure`'s `needs:` cannot name a job in another workflow
# file, so every sibling with its own `push: branches: [main]` trigger is
# invisible to it. `test-pointers.yml` sat red on main for over 24 hours (runs
# 31587713536 to 31688534235) with no `ci-red-main` issue; `capabilities-drift.yml`
# repeated it on 2026-08-31 (run 33395306170). One notifier now watches all of
# them over `workflow_run`, which is the one trigger that crosses workflow files.
# Asserted by grep for the same reason the ci.yml wiring above is: the script
# being correct proves nothing while no workflow calls it.
red_main_notify=".github/workflows/red-main-notify.yml"
assert_eq "the sibling notifier exists (#5657)" "1" \
  "$([ -f "${red_main_notify}" ] && echo 1 || echo 0)"
assert_eq "it triggers on workflow_run, the only cross-file trigger" "1" \
  "$(grep -c '^  workflow_run:$' "${red_main_notify}" || true)"
assert_eq "on completion, so a failure is seen at all" "1" \
  "$(grep -cF 'types: [completed]' "${red_main_notify}" || true)"
assert_eq "it classifies through classify-ci-results.sh" "1" \
  "$(grep -c 'bash scripts/classify-ci-results\.sh' "${red_main_notify}" || true)"
assert_eq "it files on the same ci-red-main label" "1" \
  "$(grep -cF "const label = 'ci-red-main';" "${red_main_notify}" || true)"
# Not-success is not success: the job must fire on cancelled and skipped too,
# never on an equality test against 'failure' alone (#4179).
assert_eq "it fires on any non-success conclusion" "1" \
  "$(grep -cF "github.event.workflow_run.conclusion != 'success'" "${red_main_notify}" || true)"
assert_eq "it scopes to push-to-main runs" "1" \
  "$(grep -cF "github.event.workflow_run.head_branch == 'main'" "${red_main_notify}" || true)"
# And the run's own conclusion must follow the verdict, the same rule ci.yml's
# notifier enforces — otherwise a notifier that just reported a red sibling ends
# green itself.
assert_eq "it fails the run on a non-green verdict" "1" \
  "$(grep -c 'Fail this job on any non-green verdict' "${red_main_notify}" || true)"
# The two workflows deliberately absent from its list notify themselves. Both
# must still carry the job that earns the exemption, or the coverage gate below
# is asserting a hole.
assert_eq "ci.yml still notifies itself" "1" \
  "$(grep -c '^  notify-main-failure:$' .github/workflows/ci.yml || true)"
assert_eq "version-parity.yml still notifies itself" "1" \
  "$(grep -c '^  notify-main-drift:$' .github/workflows/version-parity.yml || true)"
# test-pointers.yml's own notifier is GONE, and must stay gone: it is watched
# centrally now, and keeping both would file twice for one red lint.
assert_eq "test-pointers.yml no longer notifies separately" "0" \
  "$(grep -c '^  notify-main-failure:$' .github/workflows/test-pointers.yml || true)"
# The gate that keeps the list honest has to actually run somewhere.
assert_eq "ci.yml runs the coverage gate on every PR" "1" \
  "$(grep -c 'bash scripts/check-red-main-coverage\.sh' .github/workflows/ci.yml || true)"

# ---------------------------------------------------------------------------
# check-red-main-coverage.sh
#
# The `--detect` half, over fixtures. The audit's whole verdict rests on which
# workflows it calls push-to-main, and that decision is a line-based parser, so
# it is exercised against the shapes this repo actually contains plus the
# malformed ones it must refuse to wave through.
# ---------------------------------------------------------------------------
echo
echo "check-red-main-coverage:"

# No EXIT trap here: STUB_DIR further down sets one, and a second `trap ... EXIT`
# replaces the first rather than adding to it. This section removes its own
# fixtures at the end instead.
RMC_TMP="$(mktemp -d)"

detect_field() {
  bash scripts/check-red-main-coverage.sh --detect "$1" 2>/dev/null |
    sed -n "s/^$2=//p"
}

printf 'name: Bare push\non:\n  push:\njobs: {}\n' >"${RMC_TMP}/bare.yml"
printf 'name: Branches main\non:\n  push:\n    branches: [main]\njobs: {}\n' >"${RMC_TMP}/inline-main.yml"
printf 'name: Branches list\non:\n  push:\n    branches:\n      - main\n      - release\njobs: {}\n' >"${RMC_TMP}/list-main.yml"
printf 'name: Other branch\non:\n  push:\n    branches: [release]\njobs: {}\n' >"${RMC_TMP}/other-branch.yml"
printf 'name: Tags only\non:\n  push:\n    tags:\n      - "*-v*"\njobs: {}\n' >"${RMC_TMP}/tags.yml"
printf 'name: PR only\non:\n  pull_request:\n    branches: [main]\njobs: {}\n' >"${RMC_TMP}/pr.yml"
printf 'name: Paths under main\non:\n  push:\n    branches: [main]\n    paths:\n      - "src/**"\n  pull_request:\n    branches: [main]\njobs: {}\n' >"${RMC_TMP}/paths.yml"
printf 'name: Inline on\non: [push, pull_request]\njobs: {}\n' >"${RMC_TMP}/inline-on.yml"
printf 'name: No triggers\njobs: {}\n' >"${RMC_TMP}/no-on.yml"
printf 'name: Ignore list\non:\n  push:\n    branches-ignore: [gh-pages]\njobs: {}\n' >"${RMC_TMP}/ignore.yml"
printf 'name: "Quoted name"\non:\n  push:\n    branches: [main]\njobs: {}\n' >"${RMC_TMP}/quoted.yml"

assert_eq "bare push: covers main"            "true"  "$(detect_field "${RMC_TMP}/bare.yml" push_main)"
assert_eq "branches: [main]"                  "true"  "$(detect_field "${RMC_TMP}/inline-main.yml" push_main)"
assert_eq "multi-line branch list with main"  "true"  "$(detect_field "${RMC_TMP}/list-main.yml" push_main)"
assert_eq "another branch only"               "false" "$(detect_field "${RMC_TMP}/other-branch.yml" push_main)"
assert_eq "tags-only push is not push-to-main" "false" "$(detect_field "${RMC_TMP}/tags.yml" push_main)"
assert_eq "pull_request only"                 "false" "$(detect_field "${RMC_TMP}/pr.yml" push_main)"
assert_eq "paths filter does not hide main"   "true"  "$(detect_field "${RMC_TMP}/paths.yml" push_main)"
# Fail closed. An unreadable trigger block is a parse failure, and a parse
# failure that answered `false` is exactly the silence #5657 is about.
assert_eq "inline on: form (fail closed)"     "true"  "$(detect_field "${RMC_TMP}/inline-on.yml" push_main)"
assert_eq "no on: block at all (fail closed)" "true"  "$(detect_field "${RMC_TMP}/no-on.yml" push_main)"
assert_eq "branches-ignore (fail closed)"     "true"  "$(detect_field "${RMC_TMP}/ignore.yml" push_main)"
# workflow_run matches on the NAME, so the name has to come out exactly.
assert_eq "name is read verbatim"             "Branches main" "$(detect_field "${RMC_TMP}/inline-main.yml" name)"
assert_eq "a quoted name is unquoted"         "Quoted name"   "$(detect_field "${RMC_TMP}/quoted.yml" name)"

# The audit itself, against the real workflow directory. This is the assertion
# that catches a new sibling: it fails the moment one is added unwatched.
bash scripts/check-red-main-coverage.sh >/dev/null 2>&1
assert_eq "the live repo has no uncovered push-to-main workflow" "0" "$?"

# MUTATION CASES. A gate that cannot fail makes its own green meaningless —
# same rule as the scan-floor selftest test-pointers.yml runs before its lint.
# Each mutation copies the real workflow directory and breaks exactly one thing.
audit_exit() {
  RED_MAIN_WORKFLOWS_DIR="$1" bash scripts/check-red-main-coverage.sh >/dev/null 2>&1
  echo "$?"
}

RMC_COPY="${RMC_TMP}/wf"
cp -R .github/workflows "${RMC_COPY}"
assert_eq "an unmodified copy still passes" "0" "$(audit_exit "${RMC_COPY}")"

# 1. The #5657 bug itself, recurring: a new sibling nobody watches.
cp -R .github/workflows "${RMC_TMP}/new-sibling"
printf 'name: Brand new gate\non:\n  push:\n    branches: [main]\njobs: {}\n' \
  >"${RMC_TMP}/new-sibling/brand-new-gate.yml"
assert_eq "a new unwatched push-to-main workflow fails the gate" "1" \
  "$(audit_exit "${RMC_TMP}/new-sibling")"

# 2. A rename. `workflow_run` matches on name, so renaming a watched workflow
#    drops its coverage silently — the gate has to say so.
cp -R .github/workflows "${RMC_TMP}/renamed"
sed -i.bak 's/^name: Line cap$/name: Line cap v2/' "${RMC_TMP}/renamed/line-cap.yml"
rm -f "${RMC_TMP}/renamed/line-cap.yml.bak"
assert_eq "renaming a watched workflow fails the gate" "1" \
  "$(audit_exit "${RMC_TMP}/renamed")"

# 3. A self-notifying workflow that loses its own notify job. It is exempt from
#    the watch list only because it reports for itself; without that job it is
#    unwatched by anything.
cp -R .github/workflows "${RMC_TMP}/no-self-notify"
sed -i.bak 's/^  notify-main-failure:$/  notify-something-else:/' \
  "${RMC_TMP}/no-self-notify/ci.yml"
rm -f "${RMC_TMP}/no-self-notify/ci.yml.bak"
assert_eq "ci.yml losing its own notifier fails the gate" "1" \
  "$(audit_exit "${RMC_TMP}/no-self-notify")"

rm -rf "${RMC_TMP}"

# ---------------------------------------------------------------------------
# detect-docs-only.sh
# ---------------------------------------------------------------------------
docs_only_of() {
  printf '%s' "$1" | bash scripts/detect-docs-only.sh 2>/dev/null |
    sed -n 's/^docs_only=//p'
}

echo
echo "detect-docs-only:"
assert_eq "docs/ tree"            "true"  "$(docs_only_of 'docs/specs/foo.md')"
assert_eq "docs/ nested asset"    "true"  "$(docs_only_of 'docs/a/b/c/diagram.svg')"
assert_eq "root markdown"         "true"  "$(docs_only_of 'README.md')"
assert_eq "root CHANGELOG"        "true"  "$(docs_only_of 'CHANGELOG.md')"
assert_eq "LICENSE"               "true"  "$(docs_only_of 'LICENSE')"
assert_eq "crate README"          "true"  "$(docs_only_of 'crates/trusty-mpm/README.md')"
assert_eq "crate CHANGELOG"       "true"  "$(docs_only_of 'crates/trusty-mpm/CHANGELOG.md')"
assert_eq "changelog fragment"    "true"  "$(docs_only_of 'crates/trusty-mpm/changelog.d/4468-x.md')"
assert_eq "issue template"        "true"  "$(docs_only_of '.github/ISSUE_TEMPLATE/bug.md')"
assert_eq "PR template"           "true"  "$(docs_only_of '.github/PULL_REQUEST_TEMPLATE.md')"
assert_eq "docs-only multi-file"  "true"  "$(docs_only_of 'docs/a.md
README.md
crates/trusty-mpm/changelog.d/1-x.md')"
assert_eq "website/ tree"         "true"  "$(docs_only_of 'website/src/routes/+page.svelte')"
assert_eq "website/ nested asset" "true"  "$(docs_only_of 'website/static/img/logo.svg')"
assert_eq "website-only multi-file" "true" "$(docs_only_of 'website/package.json
docs/a.md')"

assert_eq "rust source"           "false" "$(docs_only_of 'crates/trusty-mpm/src/lib.rs')"
assert_eq "Cargo.toml"            "false" "$(docs_only_of 'Cargo.toml')"
assert_eq "Cargo.lock"            "false" "$(docs_only_of 'Cargo.lock')"
assert_eq "workflow file"         "false" "$(docs_only_of '.github/workflows/ci.yml')"
assert_eq "script"                "false" "$(docs_only_of 'scripts/check_line_cap.sh')"
assert_eq "ADR checker"           "true"  "$(docs_only_of 'scripts/check_adr.sh')"
assert_eq "doc-number checker"    "true"  "$(docs_only_of 'scripts/check_doc_numbers.sh')"
assert_eq "doc-number allowlist"  "true"  "$(docs_only_of '.doc-number-allowlist.tsv')"
assert_eq "doc-number workflow"   "true"  "$(docs_only_of '.github/workflows/doc-numbers.yml')"
assert_eq "SLD workflow wiring"   "true"  "$(docs_only_of '.github/workflows/sld-lint.yml')"
assert_eq "SLD checker"           "true"  "$(docs_only_of 'scripts/check_sld.sh')"
assert_eq "optional token gate"   "true"  "$(docs_only_of '.github/workflows/token-drift.yml')"
assert_eq "capabilities wrapper"  "true"  "$(docs_only_of 'scripts/check_capabilities.sh')"
assert_eq "UI source"             "false" "$(docs_only_of 'crates/trusty-agents/ui/src/App.svelte')"
# The trap this denylist exists to avoid: markdown UNDER a crate's src/ is a
# bundled agent/skill/instruction asset compiled in via include_dir!.
assert_eq "embedded .md asset"    "false" "$(docs_only_of 'crates/trusty-code/src/assets/agents/ops.md')"
# #8378 / ADR-0064: instruction content under crates/trusty-mpm/src/assets
# and content/** (the agents' home since #9011) is inert when ADDED or MODIFIED, and code when deleted, renamed
# (a D half under --no-renames), type-changed, or given without a status.
tab="$(printf '\t')"
assert_eq "instruction asset modified"   "true"  "$(docs_only_of "M${tab}content/agents/BASE-AGENT.md")"
assert_eq "instruction asset added"      "true"  "$(docs_only_of "A${tab}crates/trusty-mpm/src/assets/skills/tm/SKILL.md")"
assert_eq "content/ added"               "true"  "$(docs_only_of "A${tab}content/agents/qa.md")"
assert_eq "instruction asset deleted"    "false" "$(docs_only_of "D${tab}crates/trusty-mpm/src/assets/skills/tm/SKILL.md")"
assert_eq "instruction asset renamed"    "false" "$(docs_only_of "D${tab}crates/trusty-mpm/src/assets/a.md
A${tab}crates/trusty-mpm/src/assets/b.md")"
assert_eq "instruction asset type change" "false" "$(docs_only_of "T${tab}crates/trusty-mpm/src/assets/a.md")"
assert_eq "content/ deleted"             "false" "$(docs_only_of "D${tab}content/agents/qa.md")"
assert_eq "asset without a status"       "false" "$(docs_only_of 'crates/trusty-mpm/src/assets/a.md')"
assert_eq "non-.md asset (manifest)"     "false" "$(docs_only_of "M${tab}crates/trusty-mpm/src/assets/framework-manifest.toml")"
assert_eq "asset mod.rs"                 "false" "$(docs_only_of "M${tab}crates/trusty-mpm/src/assets/mod.rs")"
assert_eq "forked tcode agent, modified" "false" "$(docs_only_of "M${tab}crates/trusty-code/src/assets/agents/qa.md")"
assert_eq "status form keeps docs inert" "true"  "$(docs_only_of "D${tab}docs/old.md")"
assert_eq "asset + .rs is code"          "false" "$(docs_only_of "M${tab}crates/trusty-mpm/src/assets/a.md
M${tab}crates/trusty-mpm/src/lib.rs")"
assert_eq "nested fragment"       "false" "$(docs_only_of 'crates/x/changelog.d/sub/1.md')"
assert_eq "mixed docs + code"     "false" "$(docs_only_of 'docs/a.md
crates/trusty-mpm/src/lib.rs')"
assert_eq "mixed website + code"  "false" "$(docs_only_of 'website/src/routes/+page.svelte
crates/trusty-mpm/src/lib.rs')"
assert_eq "empty (fail closed)"   "false" "$(docs_only_of '')"
# #8378: the asset-content definition check_asset_test_filter.py and the
# capabilities-drift relevance step both read.
assert_eq "--instruction-assets keeps only inert instruction content" \
  "crates/trusty-mpm/src/assets/skills/a.md content/agents/qa.md content/agents/qa.json " \
  "$(printf '%s\n' crates/trusty-mpm/src/assets/skills/a.md crates/trusty-mpm/src/assets/hooks/pre-push \
    content/agents/qa.md crates/trusty-code/src/assets/agents/qa.md \
    content/agents/qa.json docs/a.md crates/trusty-mpm/src/lib.rs |
    bash scripts/detect-docs-only.sh --instruction-assets | tr '\n' ' ')"

# ---------------------------------------------------------------------------
# detect-embedder-cuda-relevant.sh
# ---------------------------------------------------------------------------
cuda_relevant_of() {
  printf '%s' "$1" | bash scripts/detect-embedder-cuda-relevant.sh 2>/dev/null |
    sed -n 's/^embedder_cuda_relevant=//p'
}

echo
echo "detect-embedder-cuda-relevant:"
assert_eq "trusty-common source"     "true"  "$(cuda_relevant_of 'crates/trusty-common/src/embedder/mod.rs')"
assert_eq "trusty-common manifest"   "true"  "$(cuda_relevant_of 'crates/trusty-common/Cargo.toml')"
assert_eq "workspace manifest"       "true"  "$(cuda_relevant_of 'Cargo.toml')"
assert_eq "workspace lockfile"       "true"  "$(cuda_relevant_of 'Cargo.lock')"
assert_eq "Cargo configuration"      "true"  "$(cuda_relevant_of '.cargo/config.toml')"
assert_eq "CI workflow"              "true"  "$(cuda_relevant_of '.github/workflows/ci.yml')"
assert_eq "scope detector"           "true"  "$(cuda_relevant_of 'scripts/detect-embedder-cuda-relevant.sh')"
assert_eq "unrelated Rust crate"     "false" "$(cuda_relevant_of 'crates/trusty-mpm/src/main.rs')"
assert_eq "trusty-search CUDA code"  "false" "$(cuda_relevant_of 'crates/trusty-search/src/main.rs')"
assert_eq "documentation"            "false" "$(cuda_relevant_of 'docs/adr/0001-example.md')"
assert_eq "mixed relevant changes"   "true"  "$(cuda_relevant_of 'docs/adr/0001-example.md
crates/trusty-common/src/lib.rs')"
assert_eq "empty diff (fail closed)" "true"  "$(cuda_relevant_of '')"

cuda_job="$(sed -n '/^  embedder-cuda-check:/,/^  # ui-checks:/p' .github/workflows/ci.yml)"
assert_eq "CI exports CUDA relevance" "1" \
  "$(grep -c '^      embedder_cuda_relevant:.*steps.detect-cuda' .github/workflows/ci.yml || true)"
assert_eq "CUDA job is gated by crate relevance" "1" \
  "$(grep -c "needs.changes.outputs.embedder_cuda_relevant != 'false'" <<<"$cuda_job" || true)"
assert_eq "CUDA job no longer uses broad docs-only gate" "0" \
  "$(grep -c 'needs.changes.outputs.docs_only' <<<"$cuda_job" || true)"
assert_eq "main notifier treats an intentional CUDA skip as green" "1" \
  "$(grep -c "embedder-cuda-check=.*embedder_cuda_relevant != 'false'" .github/workflows/ci.yml || true)"

# ---------------------------------------------------------------------------
# check-pr-version-bump.sh — decision branches with the registry stubbed.
# ---------------------------------------------------------------------------
echo
echo "check-pr-version-bump:"

STUB_DIR="$(mktemp -d)"
trap 'rm -rf "${STUB_DIR}"' EXIT

# Oracle: "pinned-crate 1.0.0" is published; everything else is not.
cat >"${STUB_DIR}/published.sh" <<'STUB'
#!/usr/bin/env bash
[ "$1" = "pinned-crate" ] && [ "$2" = "1.0.0" ] && exit 0
exit 1
STUB
cat >"${STUB_DIR}/notpublished.sh" <<'STUB'
#!/usr/bin/env bash
exit 1
STUB
cat >"${STUB_DIR}/unreachable.sh" <<'STUB'
#!/usr/bin/env bash
exit 2
STUB
chmod +x "${STUB_DIR}/published.sh" "${STUB_DIR}/notpublished.sh" \
  "${STUB_DIR}/unreachable.sh"

# Build a throwaway repo so the gate sees a real merge base and a real diff.
make_fixture_repo() {
  local dir="$1" version_at_head="$2" publish_line="$3" pad_lines="${4:-0}"
  rm -rf "${dir}"
  mkdir -p "${dir}/crates/pinned-crate/src"
  git -C "${dir}" init -q
  git -C "${dir}" config user.email ci@example.com
  git -C "${dir}" config user.name ci
  cat >"${dir}/crates/pinned-crate/Cargo.toml" <<EOF
[package]
name = "pinned-crate"
version = "1.0.0"
${publish_line}
EOF
  # #6478: filler INSIDE the [package] block. The readers this gate used to
  # carry piped sed into an early-exiting grep, and the pipe only broke once
  # the block outgrew the buffer between the two processes — so a fixture that
  # bites has to exceed it. GNU sed flushes at 4 KiB; the pipe buffer itself is
  # 64 KiB on both Linux and macOS, which is what BSD sed needs to fail too.
  if [ "${pad_lines}" -gt 0 ]; then
    awk -v n="${pad_lines}" \
      'BEGIN { for (i = 0; i < n; i++) print "# release-note filler that grows the [package] block" }' \
      >>"${dir}/crates/pinned-crate/Cargo.toml"
  fi
  echo "// base" >"${dir}/crates/pinned-crate/src/lib.rs"
  git -C "${dir}" add -A
  git -C "${dir}" commit -qm base
  git -C "${dir}" branch -q base-ref

  echo "// drifted" >>"${dir}/crates/pinned-crate/src/lib.rs"
  sed -i.bak "s/^version = .*/version = \"${version_at_head}\"/" \
    "${dir}/crates/pinned-crate/Cargo.toml"
  rm -f "${dir}/crates/pinned-crate/Cargo.toml.bak"
  git -C "${dir}" add -A
  git -C "${dir}" commit -qm head
}

# run_gate <dir> <stub> [base-ref]  — base defaults to the `base-ref` branch.
run_gate() {
  local dir="$1" stub="$2" base="${3:-base-ref}"
  # #5765: the gate sources scripts/lib/source_class.sh from its OWN directory,
  # so the library travels with it into the throwaway repo. Copying the gate
  # alone leaves it unable to start, and every case that expects exit 0 fails
  # for a reason that has nothing to do with what it is testing.
  mkdir -p "${dir}/scripts/lib"
  cp scripts/check-pr-version-bump.sh "${dir}/scripts/check-pr-version-bump.sh"
  cp scripts/lib/source_class.sh "${dir}/scripts/lib/source_class.sh"
  cp scripts/lib/require_full.sh "${dir}/scripts/lib/require_full.sh"
  (
    cd "${dir}" &&
      PR_VERSION_BUMP_BASE="${base}" \
        PR_VERSION_BUMP_REGISTRY_STUB="${stub}" \
        bash scripts/check-pr-version-bump.sh >/dev/null 2>&1
    echo "$?"
  )
}

make_fixture_repo "${STUB_DIR}/drift" "1.0.0" ""
assert_eq "src changed, version published, no bump -> fail" "1" \
  "$(run_gate "${STUB_DIR}/drift" "${STUB_DIR}/published.sh")"

make_fixture_repo "${STUB_DIR}/bumped" "1.0.1" ""
assert_eq "src changed, version bumped -> pass" "0" \
  "$(run_gate "${STUB_DIR}/bumped" "${STUB_DIR}/published.sh")"

make_fixture_repo "${STUB_DIR}/unpub" "1.0.0" ""
assert_eq "src changed, version not published -> pass" "0" \
  "$(run_gate "${STUB_DIR}/unpub" "${STUB_DIR}/notpublished.sh")"

make_fixture_repo "${STUB_DIR}/private" "1.0.0" "publish = false"
assert_eq "publish = false -> skipped, pass" "0" \
  "$(run_gate "${STUB_DIR}/private" "${STUB_DIR}/published.sh")"

make_fixture_repo "${STUB_DIR}/offline" "1.0.0" ""
assert_eq "registry unreachable -> warn, pass" "0" \
  "$(run_gate "${STUB_DIR}/offline" "${STUB_DIR}/unreachable.sh")"

# --- Oversized [package] block (#6478) ----------------------------------------
# The gate read manifests through `sed -n '/^\[package\]/,/^\[[^p]/p' | grep`.
# grep exits on its first match, sed's remaining writes hit the closed pipe, and
# `set -o pipefail` promotes that to a failed pipeline — exit 4 from GNU sed,
# 141 from BSD sed. The gate died mid-run, before any verdict, once a crate's
# [package] block outgrew the buffer between the two: trusty-common's hit 6755
# bytes and took PR #6474's required check down twice. Exit code alone is not
# the assertion — a gate can exit 0 having printed nothing — so each case also
# demands the verdict line the crate has earned.
#
# 4000 filler lines is ~216 KiB, past the 64 KiB pipe buffer, so these bite on
# BSD sed as well as GNU sed rather than passing on a developer's Mac.
PAD_LINES=4000

# gate_output <dir> <stub> — the gate's combined output for one fixture repo.
gate_output() {
  local dir="$1" stub="$2"
  mkdir -p "${dir}/scripts/lib"
  cp scripts/check-pr-version-bump.sh "${dir}/scripts/check-pr-version-bump.sh"
  cp scripts/lib/source_class.sh "${dir}/scripts/lib/source_class.sh"
  cp scripts/lib/require_full.sh "${dir}/scripts/lib/require_full.sh"
  (
    cd "${dir}" &&
      PR_VERSION_BUMP_BASE=base-ref \
        PR_VERSION_BUMP_REGISTRY_STUB="${stub}" \
        bash scripts/check-pr-version-bump.sh 2>&1
  )
}

make_fixture_repo "${STUB_DIR}/oversized" "1.0.1" "" "${PAD_LINES}"
assert_eq "oversized [package] block -> pass, not exit 4" "0" \
  "$(run_gate "${STUB_DIR}/oversized" "${STUB_DIR}/published.sh")"
assert_eq "oversized [package] block -> bump verdict printed" "1" \
  "$(gate_output "${STUB_DIR}/oversized" "${STUB_DIR}/published.sh" |
    grep -c 'version bumped 1.0.0 -> 1.0.1' || true)"

make_fixture_repo "${STUB_DIR}/oversized-private" "1.0.0" "publish = false" "${PAD_LINES}"
assert_eq "oversized [package] block, publish = false -> skip verdict" "1" \
  "$(gate_output "${STUB_DIR}/oversized-private" "${STUB_DIR}/published.sh" |
    grep -c 'SKIP.*publish = false' || true)"

# Closure condition 1 of #6478, asserted on the shape as well as the behavior:
# no manifest read may reintroduce the sed-into-grep pipe at a size that happens
# to fit the buffer. Comment lines are stripped first — the gate's own header
# quotes the retired sed range to explain why it went.
assert_eq "no sed-into-grep manifest read remains" "0" \
  "$(grep -vE '^[[:space:]]*#' scripts/check-pr-version-bump.sh |
    grep -cF 'package\]/,/' || true)"

# --- Attribution (#4688) ------------------------------------------------------
# The shape that failed docs-only PR #4666: the base branch itself changes a
# published crate's src, and an unrelated branch is checked out as a MERGE REF
# (`refs/pull/N/merge`) whose first parent is that same base tip. The PR's own
# diff contains no crate source at all, so the gate must clear it. It used to
# fail, because the base it diffed from was a frozen `base.sha` predating the
# base branch's own commits rather than the branch tip.
make_misattribution_repo() {
  local dir="$1"
  rm -rf "${dir}"
  mkdir -p "${dir}/crates/pinned-crate/src" "${dir}/docs"
  git -C "${dir}" init -q -b base-ref
  git -C "${dir}" config user.email ci@example.com
  git -C "${dir}" config user.name ci
  cat >"${dir}/crates/pinned-crate/Cargo.toml" <<'EOF'
[package]
name = "pinned-crate"
version = "1.0.0"
EOF
  echo "// base" >"${dir}/crates/pinned-crate/src/lib.rs"
  echo "docs" >"${dir}/docs/readme.md"
  git -C "${dir}" add -A
  git -C "${dir}" commit -qm "shared ancestor"
  # An unrelated branch forks HERE, touching documentation only...
  git -C "${dir}" branch -q pr-branch
  # ...and this is the base tip a `base.sha` snapshot would have frozen.
  git -C "${dir}" branch -q shared-ancestor
  # ...then the base branch drifts pinned-crate's src with no version bump.
  echo "// changed on the base branch" >>"${dir}/crates/pinned-crate/src/lib.rs"
  git -C "${dir}" add -A
  git -C "${dir}" commit -qm "base branch changes pinned-crate/src"
  git -C "${dir}" checkout -q pr-branch
  echo "more docs" >>"${dir}/docs/readme.md"
  git -C "${dir}" add -A
  git -C "${dir}" commit -qm "docs only"
  # What actions/checkout hands the job on a pull_request event.
  git -C "${dir}" checkout -q --detach base-ref
  git -C "${dir}" merge -q --no-ff --no-edit pr-branch
}

make_misattribution_repo "${STUB_DIR}/misattributed"
# The two halves of #4688, on ONE tree, so the difference is the base ref alone.
# `shared-ancestor` stands in for a frozen `github.event.pull_request.base.sha`
# that the base branch has since moved past: the gate then sweeps the base
# branch's own commit into the PR's diff and blames it. Asserted as a FAILURE on
# purpose — it is the defect, and it is why the workflow must never pass a
# frozen SHA (guarded below by `workflow passes a base BRANCH, not base.sha`).
assert_eq "frozen stale base -> misattributes (the #4688 defect)" "1" \
  "$(run_gate "${STUB_DIR}/misattributed" "${STUB_DIR}/published.sh" shared-ancestor)"
assert_eq "live base branch -> docs-only PR not blamed" "0" \
  "$(run_gate "${STUB_DIR}/misattributed" "${STUB_DIR}/published.sh" base-ref)"

# Wiring guard: the behavioural fix above is only delivered if the workflow
# actually hands the gate a branch. Assert the wiring, not just the script.
version_parity_wf=".github/workflows/version-parity.yml"
assert_eq "workflow passes a base BRANCH, not base.sha" "1" \
  "$(grep -c 'PR_VERSION_BUMP_BASE: origin/\${{ github.event.pull_request.base.ref }}' \
    "${version_parity_wf}" || true)"
assert_eq "workflow no longer passes the frozen base.sha" "0" \
  "$(grep -c 'PR_VERSION_BUMP_BASE: \${{ github.event.pull_request.base.sha }}' \
    "${version_parity_wf}" || true)"
assert_eq "main-side parity also runs on a schedule (#4688)" "1" \
  "$(grep -c '^  schedule:' "${version_parity_wf}" || true)"

# Same #4688 staleness class, found live on PR #4960: ci.yml's own `changes`
# job (the docs-only classifier every gated job in ci.yml consumes) fed
# detect-docs-only.sh a frozen `github.event.pull_request.base.sha`. On a
# repo merging this often, the gap between "when the PR event fired" and
# "when this job runs" routinely spans several unrelated main merges, so
# `git merge-base <stale-sha> HEAD` resolved to the stale snapshot itself and
# swept every file touched by those merges into the diff — PR #4960 (4 files,
# all docs/) was classified as 23 changed paths and ran full Clippy/Test/MSRV/
# search-daemon-smoke. Same wiring guard as version-parity.yml above: assert
# the fix is actually wired, not just that detect-docs-only.sh is correct in
# isolation.
ci_wf=".github/workflows/ci.yml"
assert_eq "ci.yml passes a base BRANCH, not base.sha" "1" \
  "$(grep -c 'DOCS_ONLY_BASE="origin/\${{ github.event.pull_request.base.ref }}"' \
    "${ci_wf}" || true)"
assert_eq "ci.yml no longer passes the frozen base.sha" "0" \
  "$(grep -c 'DOCS_ONLY_BASE: \${{ github.event.pull_request.base.sha }}' \
    "${ci_wf}" || true)"
assert_eq "ci.yml classifies the push range instead of forcing full Cargo" "1" \
  "$(grep -c 'DOCS_ONLY_BASE="\$before" bash scripts/detect-docs-only.sh' \
    "${ci_wf}" || true)"

# #5407: the `changes` job decided from the EVENT, not the diff — activity type
# `edited` with a null `changes.base` short-circuited to `docs_only=true` and
# `embedder_cuda_relevant=false`, so a retitle on a Rust PR no-opped every gated
# step and still reported `Test` SUCCESS in ~14 s. `cancel-in-progress` excludes
# `edited`, so that run coexisted with the real one, and GitHub shows only the
# later-completing check-run per context name: the unrun green superseded the
# real verdict everywhere, `gh pr checks` included. The two guards below are
# deliberately structural rather than string-matched on the old wording — the
# short-circuit was written twice, and a third detector would inherit it.
changes_job="$(sed -n '/^  changes:/,/^  fmt:/p' "${ci_wf}")"
assert_eq "changes job never branches on the activity type (#5407)" "0" \
  "$(grep -c 'github\.event\.action' <<<"${changes_job}" || true)"
# Only the FAIL-OPEN verdicts are banned as literals: a skip must be something a
# detector concluded from a diff. The fail-CLOSED literals on the push path
# (docs_only=false, embedder_cuda_relevant=true) stay, and are asserted below.
assert_eq "no hardcoded skip verdict in the changes job (#5407)" "0" \
  "$(grep -cE 'docs_only=true|embedder_cuda_relevant=false' <<<"${changes_job}" || true)"
assert_eq "a push with no before SHA still fails closed" "1" \
  "$(grep -c 'echo "docs_only=false" >> "\$GITHUB_OUTPUT"' <<<"${changes_job}" || true)"
assert_eq "a push with no before SHA still runs the CUDA check" "1" \
  "$(grep -c 'echo "embedder_cuda_relevant=true" >> "\$GITHUB_OUTPUT"' <<<"${changes_job}" || true)"

# capabilities-drift is a REQUIRED context since 2026-09-11 (owner ruling;
# #7471, #7472 both merged with this job never having run under its old
# `paths:`-filtered, non-required form). It classifies relevance inside its
# own first step instead of a separate `changes:` job — the #5311 wiring
# block below asserts the rest of that shape (no paths filter, no job-level
# `if:`).
capabilities_wf=".github/workflows/capabilities-drift.yml"
assert_eq "capabilities-drift.yml has no duplicate classifier" "0" \
  "$(grep -c '^  changes:' "${capabilities_wf}" || true)"

# ADR consistency is a pure-shell document gate. Keep it beside document
# allocation rather than installing Rust in the SLD workflow for ADR-only PRs.
# #10081: the gate line is matched by its first flag, because the --self-test
# and --verify-self steps share the `run: bash scripts/check_adr.sh` prefix.
assert_eq "doc-numbers owns the ADR consistency step" "1" \
  "$(grep -c 'run: bash scripts/check_adr.sh --require-metadata-from' .github/workflows/doc-numbers.yml || true)"
assert_eq "doc-numbers proves the repo check_adr.sh is the content copy" "1" \
  "$(grep -c 'run: cmp scripts/check_adr.sh content/skills/tm-adr/scripts/check_adr.sh' .github/workflows/doc-numbers.yml || true)"
assert_eq "SLD no longer runs the ADR consistency step" "0" \
  "$(grep -c 'run: bash scripts/check_adr.sh' .github/workflows/sld-lint.yml || true)"

# ---------------------------------------------------------------------------
# ci-free-disk-space.sh (#5325)
#
# The step it replaces spent 147s deleting SDKs on a runner that already had
# 87G free against a ~27G peak. The gate that stops that is a threshold
# comparison, and a threshold comparison is exactly the kind of thing that
# silently inverts. Drive every branch with injected measurements; --dry-run so
# nothing is actually deleted while this runs on a live runner.
# ---------------------------------------------------------------------------
disk_decision() { # disk_decision <avail_gb> [<avail_after_purge_gb>]
  CI_DISK_AVAIL_GB="$1" CI_DISK_AVAIL_AFTER_GB="${2:-}" \
    bash scripts/ci-free-disk-space.sh --dry-run 2>/dev/null |
    sed -n 's/^decision=//p'
}

echo
echo "ci-free-disk-space:"
assert_eq "87G observed on the measured run -> no work" "skip-all" "$(disk_decision 87)"
assert_eq "at the purge floor exactly"                  "skip-all" "$(disk_decision 45)"
assert_eq "just below the purge floor"                  "purge"    "$(disk_decision 44 44)"
assert_eq "purge frees enough to skip the prune"        "purge"    "$(disk_decision 30 60)"
assert_eq "purge leaves under the prune floor"          "purge+prune" "$(disk_decision 30 24)"
assert_eq "at the prune floor exactly"                  "purge"    "$(disk_decision 30 25)"
assert_eq "empty disk takes both tiers"                 "purge+prune" "$(disk_decision 1 2)"

# The CI_DISK_AVAIL_GB override short-circuits the `df` call, so every case
# above leaves the real measurement path untested. These drive it, by putting a
# stub `df` ahead of the real one on PATH. Without this the numeric guard in
# measure_avail_gb could be deleted and nothing here would go red.
# CI_DISK_AVAIL_AFTER_GB is pinned so only the FIRST measurement varies.
disk_decision_real_df() { # disk_decision_real_df <what df prints>
  local tmp
  tmp="$(mktemp -d)"
  { printf '#!/bin/sh\ncat <<"STUB_EOF"\n%s\nSTUB_EOF\n' "$1" > "${tmp}/df"; } 2>/dev/null
  chmod +x "${tmp}/df"
  PATH="${tmp}:${PATH}" CI_DISK_AVAIL_GB="" CI_DISK_AVAIL_AFTER_GB=999 \
    bash scripts/ci-free-disk-space.sh --dry-run 2>/dev/null |
    sed -n 's/^decision=//p'
  rm -rf "${tmp}"
}

# 125829120 KiB = 120G, 31457280 KiB = 30G — the real arithmetic, not an override.
assert_eq "real df, 120G free"          "skip-all" "$(disk_decision_real_df 'Avail
125829120')"
assert_eq "real df, 30G free"           "purge"    "$(disk_decision_real_df 'Avail
31457280')"
# An unreadable disk must read as FULL and reclaim, never as roomy and skip.
assert_eq "df prints a non-number"      "purge"    "$(disk_decision_real_df 'Avail
not-a-number')"
assert_eq "df prints nothing at all"    "purge"    "$(disk_decision_real_df '')"
assert_eq "df prints only a header"     "purge"    "$(disk_decision_real_df 'Avail')"

# Wiring: the script being correct proves nothing if a job still inlines the
# ungated `rm -rf`. Every job that reclaims disk must route through it.
#
# 4 -> 5: the `test-doc` job was split out of `test-shard` (the doctests used
# to be a `matrix.shard == 1` step). It does its own full workspace build and
# so carries the same disk pressure the other four do, which is why it calls
# the helper rather than being exempted from this count.
#
# 5 -> 6: the `rustdoc-links` job (#5973) builds the whole workspace's
# documentation, so it carries that disk pressure too.
#
# 6 -> 7: the `affected-test` legs (#7777) run `cargo test` for up to the
# whole workspace, the same build `test-shard` does.
#
# 7 -> 8: the `trusty-common-lanes` job builds trusty-common four times,
# one per coverage lane, including the bundled ONNX Runtime (ruling 2026-09-27).
assert_eq "ci.yml has no inlined SDK purge left" "0" \
  "$(grep -c 'sudo rm -rf /usr/share/dotnet' "${ci_wf}" || true)"
assert_eq "all eight disk-reclaim jobs call the helper" "8" \
  "$(grep -c 'bash scripts/ci-free-disk-space.sh' "${ci_wf}" || true)"

# ---------------------------------------------------------------------------
# ci-apt-install.sh (#5999)
#
# The step this replaces had no retry and no timeout: a stalled mirror printed
# nothing and consumed the job's whole 30-minute budget. Both halves of the fix
# are branch logic that only runs when apt is already misbehaving, which is
# exactly the code nobody exercises before it matters. Drive every branch with a
# stubbed `apt-get` (and a stubbed `sudo`, so the real invocation path including
# the sudo prefix is what runs) rather than waiting on a real mirror.
# ---------------------------------------------------------------------------
echo
echo "ci-apt-install:"

# apt_stub_dir <script-body> — a PATH dir holding a fake apt-get with that body,
# a `sudo` that just runs its arguments, and a `dpkg` whose `--configure -a`
# clears the `broken` marker the install stub can set (#6064). The dpkg stub is
# unconditional so no case reaches the host's real dpkg.
#
# The 2026-11-11 outage fix added two routes ahead of `apt-get update`, so the
# stub models a runner more closely:
#   - `dpkg-query` reports a package `ok installed` only when it is a line of
#     `<dir>/installed`. That file starts absent, so nothing is installed and
#     no case reaches the host's real dpkg database.
#   - `apt-get` is a wrapper. Every call is logged to `<dir>/apt-calls`. An
#     `install` before any successful `update` fails with `Unable to locate
#     package`, as it does on a runner with no package lists, unless
#     `<dir>/updated` exists. Only after that gate does the case's own body run
#     (from `<dir>/apt-get-body`, so `${0%/*}` in it is still the stub dir).
apt_stub_dir() {
  local dir
  dir="$(mktemp -d "${TMPDIR:-/tmp}/aptstub.XXXXXX")"
  printf '#!/usr/bin/env bash\n%s\n' "$1" > "${dir}/apt-get-body"
  cat > "${dir}/apt-get" <<'APT_STUB'
#!/usr/bin/env bash
d="${0%/*}"
echo "$*" >> "${d}/apt-calls"
if [ "$1" = "install" ] && [ ! -f "${d}/updated" ]; then
  echo "E: Unable to locate package build-essential" >&2
  exit 100
fi
rc=0
bash "${d}/apt-get-body" "$@" || rc=$?
[ "$1" = "update" ] && [ "$rc" -eq 0 ] && : > "${d}/updated"
exit "$rc"
APT_STUB
  printf '#!/usr/bin/env bash\nexec "$@"\n' > "${dir}/sudo"
  cat > "${dir}/dpkg" <<'DPKG_STUB'
#!/usr/bin/env bash
d="${0%/*}"
if [ "$1" = "--configure" ]; then
  echo "configure" >> "${d}/dpkg-calls"
  rm -f "${d}/broken"
fi
exit 0
DPKG_STUB
  cat > "${dir}/dpkg-query" <<'DPKG_QUERY_STUB'
#!/usr/bin/env bash
d="${0%/*}"
pkg="${!#}"
if [ -f "${d}/installed" ] && grep -qxF "$pkg" "${d}/installed"; then
  echo "install ok installed"
  exit 0
fi
echo "dpkg-query: no packages found matching ${pkg}" >&2
exit 1
DPKG_QUERY_STUB
  chmod +x "${dir}/apt-get" "${dir}/sudo" "${dir}/dpkg" "${dir}/dpkg-query"
  echo "${dir}"
}

# apt_run <stub-dir> — exit code of the wrapper, with the stub ahead on PATH.
# Retry delay 0 and small ceilings so the failing cases cost nothing. A caller
# that asserts an exact attempt COUNT raises the ceiling first: at 2s a loaded
# machine can take long enough to start the stub that a healthy attempt is
# killed as a stall, which would add an attempt the case did not ask for.
#
# CI_APT_LISTS_DIR is pinned to the stub directory for EVERY case, not only the
# ones that assert on it (#7288). The wrapper purges that directory after a hash
# mismatch, and this file runs on Linux developer machines where the default
# would be the host's real /var/lib/apt/lists.
#
# GITHUB_OUTPUT is likewise pinned per case, so the rows the wrapper writes for
# a workflow to read are observable here instead of landing in the runner's real
# output file.
#
# CI_APT_SOURCES_DIR and CI_APT_FALLBACK_MIRRORS are pinned the same way: the
# sources come from `<dir>/etc-apt` (absent unless a case writes it, so no
# fallback route), and the fallback mirror is a name no real host answers.
#
# apt_run <stub-dir> [<package> ...] — packages default to build-essential.
apt_run() {
  local dir="$1" rc=0 install_s="${CI_APT_INSTALL_TIMEOUT_S:-2}"
  shift
  [ "$#" -gt 0 ] || set -- build-essential
  # Actions creates $GITHUB_OUTPUT before the step runs and the wrapper only
  # ever appends, so create it here too — a case that asserts NOTHING was
  # written needs a file to read, not a missing one.
  : >"${dir}/github-output"
  PATH="${dir}:${PATH}" CI_APT_RETRY_DELAY_S=0 CI_APT_ATTEMPTS=3 \
    CI_APT_UPDATE_TIMEOUT_S="${CI_APT_UPDATE_TIMEOUT_S:-2}" \
    CI_APT_INSTALL_TIMEOUT_S="${install_s}" \
    CI_APT_CACHED_INSTALL_TIMEOUT_S="${install_s}" \
    CI_APT_LISTS_DIR="${dir}/lists" \
    CI_APT_SOURCES_DIR="${dir}/etc-apt" \
    CI_APT_FALLBACK_MIRRORS="http://mirror.test/ubuntu" \
    GITHUB_OUTPUT="${dir}/github-output" \
    bash scripts/ci-apt-install.sh "$@" \
    >"${dir}/out" 2>&1 || rc=$?
  echo "$rc"
}

# Every case that asserts an exact attempt COUNT, or an exact classified
# REASON, runs at a 6s ceiling rather than the 2s default — the same reason the
# dpkg case below already raises it. These stubs exit instantly, so the wider
# ceiling costs nothing, while a healthy attempt killed at a tight ceiling on a
# loaded machine adds an attempt the case did not ask for and, since #7288, is
# classified `stall` instead of the signature under test. The stall case resets
# it, because the ceiling is the thing it tests.
CI_APT_UPDATE_TIMEOUT_S=6
CI_APT_INSTALL_TIMEOUT_S=6

# Always succeeds — the ordinary path, and proof the wrapper is transparent.
ok_dir="$(apt_stub_dir 'exit 0')"
assert_eq "a healthy mirror installs, exit 0" "0" "$(apt_run "${ok_dir}")"
assert_eq "  and it does not retry a success" "1" \
  "$(grep -c 'apt-get update, attempt' "${ok_dir}/out" || true)"

# Fails twice, then succeeds: the retry the step did not have. The stub counts
# its own invocations through a file so the attempt count is observable.
flaky_dir="$(apt_stub_dir '
count_file="${0%/*}/calls"
n=$(( $(cat "$count_file" 2>/dev/null || echo 0) + 1 ))
echo "$n" > "$count_file"
[ "$1" = "update" ] && [ "$n" -lt 3 ] && exit 100
exit 0')"
assert_eq "two transient failures then success" "0" "$(apt_run "${flaky_dir}")"
assert_eq "  it took three update attempts"     "3" \
  "$(grep -c 'apt-get update, attempt' "${flaky_dir}/out" || true)"

# Never succeeds: bounded, and the failure names the phase rather than being a
# generic job timeout.
dead_dir="$(apt_stub_dir 'exit 100')"
assert_eq "an unreachable mirror fails closed" "1" "$(apt_run "${dead_dir}")"
assert_eq "  after exactly ATTEMPTS attempts"   "3" \
  "$(grep -c 'apt-get update, attempt' "${dead_dir}/out" || true)"
assert_eq "  and says so as a CI error"         "1" \
  "$(grep -c '::error::ci-apt-install: apt-get update failed 3 time' "${dead_dir}/out" || true)"

# THE ISSUE'S OWN CASE: a mirror that accepts the connection and then says
# nothing. Unwrapped this is the 30-minute silent stall; here each attempt must
# die at its 2s ceiling and be reported as a stall, not as a plain failure.
unset CI_APT_UPDATE_TIMEOUT_S CI_APT_INSTALL_TIMEOUT_S
if command -v timeout >/dev/null 2>&1 || command -v gtimeout >/dev/null 2>&1; then
  stall_dir="$(apt_stub_dir 'sleep 300')"
  # 75, not 1, since #7288: a mirror that accepts the connection and then stops
  # answering is an infrastructure failure, and the exit code is what says so.
  assert_eq "a stalled mirror is killed at the ceiling" "75" "$(apt_run "${stall_dir}")"
  assert_eq "  reported as a stall, not a plain failure" "3" \
    "$(grep -c 'STALLED — killed at the 2s ceiling' "${stall_dir}/out" || true)"
  assert_eq "  and classified as infra, reason 'stall'" "1" \
    "$(grep -c '::error::apt-infra: stall ' "${stall_dir}/out" || true)"
  rm -rf "${stall_dir}"

  # #6064: the stall's aftermath. Killing `apt-get install` mid-unpack leaves
  # dpkg interrupted, and every later attempt then exits 100 in seconds — so one
  # stall used to consume the whole three-attempt budget. The stub reproduces
  # that exactly: attempt 1 marks itself broken and hangs, and only a
  # `dpkg --configure -a` between attempts clears the marker.
  dpkg_dir="$(apt_stub_dir '
d="${0%/*}"
[ "$1" = "update" ] && exit 0
if [ -f "${d}/broken" ]; then
  echo "E: dpkg was interrupted, you must manually run dpkg --configure -a" >&2
  exit 100
fi
if [ ! -f "${d}/stalled-once" ]; then
  : > "${d}/stalled-once"
  : > "${d}/broken"
  exec sleep 300
fi
exit 0')"
  # 6s, not the usual 2s: this case counts attempts, so a stub that is merely
  # slow to start must not read as a stall and add one.
  CI_APT_UPDATE_TIMEOUT_S=6
  CI_APT_INSTALL_TIMEOUT_S=6
  assert_eq "an interrupted dpkg is repaired, not inherited" "0" "$(apt_run "${dpkg_dir}")"
  unset CI_APT_UPDATE_TIMEOUT_S CI_APT_INSTALL_TIMEOUT_S
  assert_eq "  the repair ran once, between attempts"        "1" \
    "$(grep -c 'to clear any interrupted dpkg state' "${dpkg_dir}/out" || true)"
  assert_eq "  and dpkg --configure -a was what ran"         "1" \
    "$(wc -l < "${dpkg_dir}/dpkg-calls" | tr -d ' ')"
  assert_eq "  so attempt 2 installed instead of exiting 100" "2" \
    "$(grep -c 'apt-get install, attempt' "${dpkg_dir}/out" || true)"
  rm -rf "${dpkg_dir}"
else
  echo "  skip 'stalled mirror' — no timeout(1) on PATH (GNU coreutils; present on the CI runners)"
fi

rm -rf "${ok_dir}" "${flaky_dir}" "${dead_dir}"

# ---------------------------------------------------------------------------
# ci-apt-install.sh — apt-infrastructure classification (#7288)
#
# One Chrome-mirror `Hash Sum mismatch` killed 8 jobs on PR #7257 inside a
# 24-second window, and each one read as its own code red. The classification
# only ever runs while a mirror is already broken, so every arm is driven here
# against stubbed apt output rather than waited for.
#
# The negative case is the one that matters most: a genuinely broken step must
# keep exiting 1 with no infra token, or the distinction launders real failures.
# ---------------------------------------------------------------------------

CI_APT_UPDATE_TIMEOUT_S=6
CI_APT_INSTALL_TIMEOUT_S=6

# infra_case <label> <stub-body> <expected-reason> — assert that this apt output
# is classified as infrastructure, with the reason, both tokens, and the rows a
# workflow reads.
infra_case() {
  local label="$1" body="$2" reason="$3" dir
  dir="$(apt_stub_dir "${body}")"
  assert_eq "${label}: exits 75, not 1"       "75" "$(apt_run "${dir}")"
  assert_eq "  reason is ${reason}"           "1" \
    "$(grep -c "::error::apt-infra: ${reason} " "${dir}/out" || true)"
  assert_eq "  carries the INFRA-FAIL token"  "1" \
    "$(grep -c 'INFRA-FAIL: apt' "${dir}/out" || true)"
  assert_eq "  one annotation, not one per attempt" "1" \
    "$(grep -c '::error::apt-infra:' "${dir}/out" || true)"
  assert_eq "  \$GITHUB_OUTPUT carries the reason" "1" \
    "$(grep -c "^apt_infra_reason=${reason}\$" "${dir}/github-output" || true)"
  rm -rf "${dir}"
}

# The #7288 failure itself: dl.google.com served an index whose hash did not
# match the Release file every job had.
infra_case "hash sum mismatch" '
[ "$1" = "update" ] || exit 0
echo "E: Failed to fetch https://dl.google.com/linux/chrome/deb/dists/stable/main/binary-amd64/Packages  Hash Sum mismatch" >&2
exit 100' "hash-mismatch"

infra_case "DNS will not resolve" '
[ "$1" = "update" ] || exit 0
echo "Err:1 http://archive.ubuntu.com/ubuntu jammy InRelease" >&2
echo "  Temporary failure resolving '"'"'archive.ubuntu.com'"'"'" >&2
exit 100' "dns"

infra_case "connection refused" '
[ "$1" = "update" ] || exit 0
echo "Err:1 http://archive.ubuntu.com/ubuntu jammy InRelease" >&2
echo "  Could not connect to archive.ubuntu.com:80 (185.125.190.36), connection refused" >&2
exit 100' "connect"

infra_case "mirror answers 4xx" '
[ "$1" = "update" ] || exit 0
echo "Err:5 https://dl.google.com/linux/chrome/deb stable Release" >&2
echo "  403  Forbidden [IP: 142.250.72.174 443]" >&2
exit 100' "mirror-http"

# THE NEGATIVE CASE. A bad package name is not the mirror's fault and must not
# be reported as one: exit 1, the original annotation, and nothing an infra
# classifier would group on.
bad_pkg_dir="$(apt_stub_dir '
[ "$1" = "update" ] && exit 0
echo "E: Unable to locate package build-essential" >&2
exit 100')"
assert_eq "a bad package name is NOT infra: exits 1" "1" "$(apt_run "${bad_pkg_dir}")"
assert_eq "  no apt-infra annotation"                "0" \
  "$(grep -c '::error::apt-infra:' "${bad_pkg_dir}/out" || true)"
assert_eq "  no INFRA-FAIL token"                    "0" \
  "$(grep -c 'INFRA-FAIL: apt' "${bad_pkg_dir}/out" || true)"
assert_eq "  the original annotation still names the phase" "1" \
  "$(grep -c '::error::ci-apt-install: apt-get install failed 3 time' "${bad_pkg_dir}/out" || true)"
assert_eq "  and \$GITHUB_OUTPUT stays empty"        "0" \
  "$(grep -c '^apt_infra=' "${bad_pkg_dir}/github-output" || true)"
rm -rf "${bad_pkg_dir}"

# The purge that makes the retry able to succeed. apt re-reads its cached index,
# so without dropping the lists every attempt reproduces the same mismatch — the
# stub mismatches only while the stale index file is present.
purge_dir="$(apt_stub_dir '
d="${0%/*}"
[ "$1" = "update" ] || exit 0
if [ -e "${d}/lists/stale-index" ]; then
  echo "E: Failed to fetch https://dl.google.com/linux/chrome/deb/dists/stable/InRelease  Hash Sum mismatch" >&2
  exit 100
fi
exit 0')"
mkdir -p "${purge_dir}/lists"
: > "${purge_dir}/lists/stale-index"
assert_eq "a mismatch clears once the lists are purged" "0" "$(apt_run "${purge_dir}")"
assert_eq "  the purge ran, and said so"               "1" \
  "$(grep -c 'purging .* so the retry re-fetches' "${purge_dir}/out" || true)"
assert_eq "  the stale index is gone"                  "absent" \
  "$([ -e "${purge_dir}/lists/stale-index" ] && echo present || echo absent)"
rm -rf "${purge_dir}"

# ---------------------------------------------------------------------------
# ci-apt-install.sh — mirror-outage survival (2026-11-11)
#
# Runs 43037343719 and 43037343501: the runners could not resolve any
# *.ubuntu.com host, and every job that called apt went red — including jobs
# whose packages the runner image already ships.
# ---------------------------------------------------------------------------

# THE REGRESSION CASE. Every package is already installed, and apt itself is
# dead. The pre-fix wrapper ran `apt-get update` regardless and exited 1; the
# fixed one must not call apt at all. build-essential is satisfied by its
# component packages, the way the runner image ships it.
skip_dir="$(apt_stub_dir '
echo "Err:1 http://azure.archive.ubuntu.com/ubuntu noble InRelease" >&2
echo "  Temporary failure resolving '"'"'azure.archive.ubuntu.com'"'"'" >&2
exit 100')"
printf '%s\n' libc6-dev gcc g++ make dpkg-dev pkg-config libssl-dev > "${skip_dir}/installed"
assert_eq "already-installed packages survive a dead apt: exit 0" "0" \
  "$(apt_run "${skip_dir}" build-essential pkg-config libssl-dev)"
assert_eq "  and apt-get is never called"           "absent" \
  "$([ -e "${skip_dir}/apt-calls" ] && echo present || echo absent)"
assert_eq "  the log says why"                      "1" \
  "$(grep -c 'ci-apt-install: already installed: build-essential pkg-config libssl-dev' "${skip_dir}/out" || true)"
rm -rf "${skip_dir}"

# The fail-open guard on the skip: ONE missing package (g++, a build-essential
# part) must send the wrapper to apt, not wave the request through.
partial_dir="$(apt_stub_dir 'exit 0')"
printf '%s\n' libc6-dev gcc make dpkg-dev pkg-config > "${partial_dir}/installed"
assert_eq "a missing part is not skipped: apt runs, exit 0" "0" \
  "$(apt_run "${partial_dir}" build-essential pkg-config)"
assert_eq "  no already-installed claim"            "0" \
  "$(grep -c 'already installed' "${partial_dir}/out" || true)"
# Two installs: the cached-index try (no lists yet, so it fails) and the one
# after `apt-get update`.
assert_eq "  build-essential is what apt installs" "2" \
  "$(grep -cx 'install -y --no-install-recommends build-essential' "${partial_dir}/apt-calls" || true)"
assert_eq "  the present pkg-config is not asked for" "0" \
  "$(grep -c 'pkg-config' "${partial_dir}/apt-calls" || true)"
rm -rf "${partial_dir}"

# Route 2: the runner already has package lists, so the install needs no fresh
# `apt-get update` and must not run one.
cached_dir="$(apt_stub_dir '[ "$1" = "update" ] && exit 100
exit 0')"
: > "${cached_dir}/updated"
assert_eq "an install from existing lists needs no update" "0" "$(apt_run "${cached_dir}")"
assert_eq "  apt-get update never ran"              "0" \
  "$(grep -c '^update' "${cached_dir}/apt-calls" || true)"
rm -rf "${cached_dir}"

# fallback_sources <stub-dir> — the runner's deb822 Ubuntu sources, plus a
# non-Ubuntu source the rewrite must leave alone.
fallback_sources() {
  mkdir -p "$1/etc-apt/sources.list.d"
  cat > "$1/etc-apt/sources.list.d/ubuntu.sources" <<'SOURCES'
Types: deb
URIs: http://azure.archive.ubuntu.com/ubuntu/
Suites: noble noble-updates noble-backports
Components: main restricted universe multiverse
Signed-By: /usr/share/keyrings/ubuntu-archive-keyring.gpg

Types: deb
URIs: http://security.ubuntu.com/ubuntu
Suites: noble-security
Components: main restricted universe multiverse
Signed-By: /usr/share/keyrings/ubuntu-archive-keyring.gpg
SOURCES
  echo "deb https://packages.microsoft.com/ubuntu/24.04/prod noble main" \
    > "$1/etc-apt/sources.list.d/microsoft-prod.list"
}

# outage_body — apt as it behaved on 2026-11-11: every *.ubuntu.com host fails
# DNS. When apt is pointed at rewritten sources (SourceParts=...), the stub
# keeps a copy of them and succeeds only if no Ubuntu host is left in them and
# FALLBACK_OK is set; otherwise the mirror fails DNS too.
outage_body() {
  printf '%s\n' "FALLBACK_OK=$1" '
d="${0%/*}"
parts=""
for a in "$@"; do
  case "$a" in Dir::Etc::SourceParts=*) parts="${a#*=}" ;; esac
done
if [ -n "$parts" ]; then
  cat "$parts"/* > "${d}/seen-sources"
  if [ "$FALLBACK_OK" = 1 ] && ! grep -q "ubuntu\.com" "${d}/seen-sources"; then
    exit 0
  fi
  echo "Err:1 http://mirror.test/ubuntu noble InRelease" >&2
  echo "  Temporary failure resolving '"'"'mirror.test'"'"'" >&2
  exit 100
fi
echo "Err:1 http://azure.archive.ubuntu.com/ubuntu noble InRelease" >&2
echo "  Temporary failure resolving '"'"'azure.archive.ubuntu.com'"'"'" >&2
exit 100'
}

# Route 4 rescues: the primary hosts are dead, the mirror is not.
fb_dir="$(apt_stub_dir "$(outage_body 1)")"
fallback_sources "${fb_dir}"
assert_eq "a dead *.ubuntu.com is survived via the fallback" "0" "$(apt_run "${fb_dir}")"
assert_eq "  the log names the host that failed"   "1" \
  "$(grep -c 'apt-get update attempt 1 failed host(s): azure.archive.ubuntu.com$' "${fb_dir}/out" || true)"
assert_eq "  the log names the fallback mirror"    "1" \
  "$(grep -c 'falling back to mirror http://mirror.test/ubuntu (outside \*.ubuntu.com) — 2 Ubuntu source' "${fb_dir}/out" || true)"
assert_eq "  the rewrite left no ubuntu.com host"  "0" \
  "$(grep -c 'ubuntu\.com' "${fb_dir}/seen-sources" || true)"
assert_eq "  and kept the non-Ubuntu source"       "1" \
  "$(grep -c 'packages.microsoft.com' "${fb_dir}/seen-sources" || true)"
assert_eq "  a rescue leaves no apt-infra annotation" "0" \
  "$(grep -c '::error::' "${fb_dir}/out" || true)"
assert_eq "  and no apt_infra row"                 "0" \
  "$(grep -c '^apt_infra=' "${fb_dir}/github-output" || true)"
rm -rf "${fb_dir}"

# Every route fails: the existing INFRA-FAIL classification, once, naming both
# the primary host and the mirror — never a success.
allfail_dir="$(apt_stub_dir "$(outage_body 0)")"
fallback_sources "${allfail_dir}"
assert_eq "every route failing still exits 75"     "75" "$(apt_run "${allfail_dir}")"
assert_eq "  the fallback was tried"               "1" \
  "$(grep -c 'falling back to mirror http://mirror.test/ubuntu' "${allfail_dir}/out" || true)"
assert_eq "  one annotation, reason dns"           "1" \
  "$(grep -c '::error::apt-infra: dns — INFRA-FAIL: apt' "${allfail_dir}/out" || true)"
assert_eq "  it names both failed hosts"           "1" \
  "$(grep -c 'failed host(s): azure.archive.ubuntu.com mirror.test;' "${allfail_dir}/out" || true)"
assert_eq "  and \$GITHUB_OUTPUT carries the reason" "1" \
  "$(grep -c '^apt_infra_reason=dns$' "${allfail_dir}/github-output" || true)"
assert_eq "  no success line"                      "0" \
  "$(grep -c 'ci-apt-install: installed' "${allfail_dir}/out" || true)"
rm -rf "${allfail_dir}"

# The runner shape of run 43037343501: the Ubuntu sources are one
# `mirror+file:/etc/apt/apt-mirrors.txt` URI, and the list names the hosts.
mirror_file_sources() {
  mkdir -p "$1/etc-apt/sources.list.d"
  cat > "$1/etc-apt/sources.list.d/ubuntu.sources" <<'SOURCES'
Types: deb
URIs: mirror+file:/etc/apt/apt-mirrors.txt
Suites: resolute resolute-updates resolute-backports resolute-security
Components: main restricted universe multiverse
Signed-By: /usr/share/keyrings/ubuntu-archive-keyring.gpg
SOURCES
  printf 'http://azure.archive.ubuntu.com/ubuntu/\tpriority:1\nhttps://security.ubuntu.com/ubuntu/\tpriority:2\n' \
    > "$1/etc-apt/apt-mirrors.txt"
}

# quiet_update_body <fallback-ok> — real apt on a DNS outage: `apt-get update`
# WARNS about the unresolvable host and exits 0, leaving no lists, so the
# install that follows says `Unable to locate package` with no infra signature.
# Against rewritten sources it behaves like outage_body.
quiet_update_body() {
  printf '%s\n' "FALLBACK_OK=$1" '
d="${0%/*}"
parts=""
for a in "$@"; do
  case "$a" in Dir::Etc::SourceParts=*) parts="${a#*=}" ;; esac
done
if [ -n "$parts" ]; then
  cat "$parts"/* > "${d}/seen-sources"
  if [ "$FALLBACK_OK" = 1 ] && ! grep -qE "ubuntu\.com|mirror\+file" "${d}/seen-sources"; then
    exit 0
  fi
  echo "W: Failed to fetch http://mirror.test/ubuntu/dists/resolute/InRelease  Temporary failure resolving '"'"'mirror.test'"'"'" >&2
  exit 100
fi
if [ "$1" = "update" ]; then
  echo "W: Failed to fetch mirror+file:/etc/apt/apt-mirrors.txt/dists/resolute/InRelease  Temporary failure resolving '"'"'security.ubuntu.com'"'"'" >&2
  echo "W: Some index files failed to download. They have been ignored, or old ones used instead." >&2
  exit 0
fi
echo "E: Unable to locate package build-essential" >&2
exit 100'
}

# An update that exits 0 on a DNS failure is still infra, and the mirror+file
# source is rewritten, so route 4 rescues.
quiet_dir="$(apt_stub_dir "$(quiet_update_body 1)")"
mirror_file_sources "${quiet_dir}"
assert_eq "an update exiting 0 on a DNS failure still reaches the fallback" "0" \
  "$(apt_run "${quiet_dir}")"
assert_eq "  the exit-0 update counts as failed"   "3" \
  "$(grep -c 'apt-get update attempt [0-9] exited 0 but logged a fetch failure' "${quiet_dir}/out" || true)"
assert_eq "  the mirror+file source is rewritten"  "1" \
  "$(grep -c 'falling back to mirror http://mirror.test/ubuntu (outside \*.ubuntu.com) — 1 Ubuntu source' "${quiet_dir}/out" || true)"
assert_eq "  no mirror+file URI is left"           "0" \
  "$(grep -c 'mirror+file' "${quiet_dir}/seen-sources" || true)"
assert_eq "  the mirror took its place"            "1" \
  "$(grep -c '^URIs: http://mirror.test/ubuntu/$' "${quiet_dir}/seen-sources" || true)"
rm -rf "${quiet_dir}"

# The same outage with the mirror dead too: infra, exit 75 — never exit 1 for
# the empty-lists `Unable to locate package` the install prints.
quietfail_dir="$(apt_stub_dir "$(quiet_update_body 0)")"
mirror_file_sources "${quietfail_dir}"
assert_eq "an exit-0 DNS update with every route dead exits 75" "75" \
  "$(apt_run "${quietfail_dir}")"
assert_eq "  one annotation, reason dns"           "1" \
  "$(grep -c '::error::apt-infra: dns — INFRA-FAIL: apt — apt-get update failed' "${quietfail_dir}/out" || true)"
assert_eq "  it names both failed hosts"           "1" \
  "$(grep -c 'failed host(s): mirror.test security.ubuntu.com;' "${quietfail_dir}/out" || true)"
rm -rf "${quietfail_dir}"

# An install whose own error is a resolve failure is infra, so route 4 runs.
install_dns_dir="$(apt_stub_dir '
d="${0%/*}"
for a in "$@"; do
  case "$a" in Dir::Etc::SourceParts=*) exit 0 ;; esac
done
[ "$1" = "update" ] && exit 0
echo "E: Failed to fetch https://security.ubuntu.com/ubuntu/pool/main/d/dbus/libdbus-1-dev_1.16.2-2ubuntu4_amd64v3.deb  Temporary failure resolving '"'"'security.ubuntu.com'"'"'" >&2
exit 100')"
fallback_sources "${install_dns_dir}"
assert_eq "an install failing on DNS reaches the fallback" "0" \
  "$(apt_run "${install_dns_dir}" libdbus-1-dev)"
assert_eq "  classified dns on the install"        "3" \
  "$(grep -c 'apt-get install attempt [0-9] failed (exit 100) — apt infrastructure signature: dns' "${install_dns_dir}/out" || true)"
assert_eq "  and installed from the mirror"        "1" \
  "$(grep -c 'installed libdbus-1-dev from fallback mirror http://mirror.test/ubuntu' "${install_dns_dir}/out" || true)"
rm -rf "${install_dns_dir}"
unset CI_APT_UPDATE_TIMEOUT_S CI_APT_INSTALL_TIMEOUT_S

# Wiring: the wrapper helps nobody while a job still inlines the raw pair.
assert_eq "no raw apt-get left in ci.yml" "0" \
  "$(grep -cE '^ *sudo apt-get' .github/workflows/ci.yml || true)"
# 2026-11-11: the release, pre-publish and semver workflows inlined the raw pair
# too, and semver-checks went "verdict unavailable" on the DNS outage.
for wf in semver-checks pre-publish release line-cap; do
  assert_eq "no raw apt-get left in ${wf}.yml" "0" \
    "$(grep -cE '(^|[[:space:]])(sudo )?apt-get (update|install)' ".github/workflows/${wf}.yml" || true)"
done
assert_eq "check_semver.sh's remedy uses the wrapper" "0" \
  "$(grep -cE 'sudo apt-get install' scripts/check_semver.sh || true)"
assert_eq "semver-checks.yml calls the wrapper"     "1" \
  "$(grep -c 'bash scripts/ci-apt-install.sh' .github/workflows/semver-checks.yml || true)"
assert_eq "pre-publish.yml calls the wrapper"       "4" \
  "$(grep -c 'bash scripts/ci-apt-install.sh' .github/workflows/pre-publish.yml || true)"
assert_eq "release.yml calls the wrapper"           "1" \
  "$(grep -c 'bash scripts/ci-apt-install.sh' .github/workflows/release.yml || true)"
# 12 -> 13: the `affected-test` legs (#7777) install test-shard's packages.
# 13 -> 12: the `audit-ui` job left with trusty-audit-ui (owner ruling 2026-09-28).
# 12 -> 13: the `trusty-common-lanes` job (owner ruling 2026-09-27).
# 13 -> 12: the `mpm-gui` job left with trusty-mpm-gui (#7964).
# 12 -> 13: the trusty-okf bubblewrap step in `affected-test` (#10822).
# 13 -> 12: the `agents-ui` job left with trusty-agents-ui (#11632).
# 12 -> 13: the install-sh-tests job (#13997).
assert_eq "every apt step routes through the wrapper" "13" \
  "$(grep -c 'bash scripts/ci-apt-install.sh' .github/workflows/ci.yml || true)"

# ---------------------------------------------------------------------------
# detect-pointer-lint-inputs.sh (#5311)
# ---------------------------------------------------------------------------
pointer_inputs_of() {
  printf '%s' "$1" | bash scripts/detect-pointer-lint-inputs.sh 2>/dev/null |
    sed -n 's/^pointer_inputs_changed=//p'
}

echo
echo "detect-pointer-lint-inputs:"
assert_eq "crate source"              "true"  "$(pointer_inputs_of 'crates/trusty-mpm/src/lib.rs')"
assert_eq "integration test"          "true"  "$(pointer_inputs_of 'crates/trusty-mpm/tests/x.rs')"
assert_eq "build script"              "true"  "$(pointer_inputs_of 'crates/trusty-mpm/build.rs')"
assert_eq "the allowlist"             "true"  "$(pointer_inputs_of '.test-pointer-allowlist.tsv')"
assert_eq "the gate itself"           "true"  "$(pointer_inputs_of 'scripts/check_test_pointers.sh')"
assert_eq "the scan-floor selftest"   "true"  "$(pointer_inputs_of 'scripts/check_scan_floor_selftest.sh')"
assert_eq "this classifier"           "true"  "$(pointer_inputs_of 'scripts/detect-pointer-lint-inputs.sh')"
assert_eq "the workflow wiring"       "true"  "$(pointer_inputs_of '.github/workflows/test-pointers.yml')"
# #7439: shell scripts carry `# Test:` pointers the gate now lints, so a
# shell-only diff must run it — anywhere in the tree, not only under scripts/.
assert_eq "an unrelated shell script" "true"  "$(pointer_inputs_of 'scripts/assemble-changelog.sh')"
assert_eq "a crate-owned shell script" "true" "$(pointer_inputs_of 'crates/trusty-agents/tests/harness/run_regression.sh')"
assert_eq "documentation"             "false" "$(pointer_inputs_of 'docs/adr/0001-example.md')"
assert_eq "website"                   "false" "$(pointer_inputs_of 'website/src/routes/+page.svelte')"
assert_eq "an unrelated workflow"     "false" "$(pointer_inputs_of '.github/workflows/ci.yml')"
assert_eq "a manifest"                "false" "$(pointer_inputs_of 'crates/trusty-mpm/Cargo.toml')"
assert_eq "mixed docs + Rust"         "true"  "$(pointer_inputs_of 'docs/a.md
crates/trusty-mpm/src/lib.rs')"
assert_eq "empty diff (fail closed)"  "true"  "$(pointer_inputs_of '')"

# The trap this classifier exists to avoid, asserted as a difference: the
# Cargo-inert helper calls the lint's own inputs inert (true for a cargo build),
# so reusing it here would skip the gate on exactly the PR that removes a fixed
# allowlist entry — the failure mode check_test_pointers.sh is built to catch.
assert_eq "detect-docs-only calls the allowlist inert" "true" \
  "$(docs_only_of '.test-pointer-allowlist.tsv')"
assert_eq "this classifier does not"                   "true" \
  "$(pointer_inputs_of '.test-pointer-allowlist.tsv')"

# ---------------------------------------------------------------------------
# detect-semver-gate-inputs.sh (#5501)
#
# The second trigger for the SemVer gate's self-tests. The first one —
# detect-version-bumps.sh, whose "source changed, no version bump" case below
# says "" — is the reason it exists: a gate-fix PR changes the gate and bumps
# nothing, so keying the self-tests on the bump stood them down on exactly the
# diff they were needed for.
# ---------------------------------------------------------------------------
gate_inputs_of() {
  printf '%s' "$1" | bash scripts/detect-semver-gate-inputs.sh 2>/dev/null |
    sed -n 's/^semver_gate_inputs_changed=//p'
}

echo
echo "detect-semver-gate-inputs:"
assert_eq "the workflow wiring"       "true"  "$(gate_inputs_of '.github/workflows/semver-checks.yml')"
assert_eq "the gate itself"           "true"  "$(gate_inputs_of 'scripts/check_semver.sh')"
assert_eq "the gate's self-test"      "true"  "$(gate_inputs_of 'scripts/check_semver_selftest.sh')"
assert_eq "the type differ"           "true"  "$(gate_inputs_of 'scripts/check_semver_types.sh')"
assert_eq "the type differ's tests"   "true"  "$(gate_inputs_of 'scripts/check_semver_types_selftest.sh')"
assert_eq "the rustdoc walk it imports" "true" "$(gate_inputs_of 'scripts/lib/rustdoc_walk.py')"
assert_eq "the build-accel resolver"  "true"  "$(gate_inputs_of 'scripts/lib/build_accel.sh')"
assert_eq "the build-accel self-test" "true"  "$(gate_inputs_of 'scripts/build_accel_selftest.sh')"
assert_eq "crate selection"           "true"  "$(gate_inputs_of 'scripts/detect-version-bumps.sh')"
assert_eq "this classifier"           "true"  "$(gate_inputs_of 'scripts/detect-semver-gate-inputs.sh')"
assert_eq "the crate exclusions"      "true"  "$(gate_inputs_of 'scripts/semver-checks-crate-exclusions.tsv')"
assert_eq "the feature exclusions"    "true"  "$(gate_inputs_of 'scripts/semver-checks-feature-exclusions.tsv')"
assert_eq "a replayed tool capture"   "true"  "$(gate_inputs_of 'scripts/test-data/semver-gate/clean.out')"
assert_eq "a rustdoc JSON fixture"    "true"  "$(gate_inputs_of 'scripts/test-data/semver-types/baseline.json')"
assert_eq "the accepted-break step"   "true"  "$(gate_inputs_of 'scripts/semver_ci_accept.sh')"
assert_eq "the accepted-break library" "true" "$(gate_inputs_of 'scripts/lib/semver_accepted_breaks.sh')"
assert_eq "the break it replays"      "true"  "$(gate_inputs_of 'scripts/test-data/preflight-check5/break-lints.out')"
assert_eq "the surface-profile arm"   "true"  "$(gate_inputs_of 'scripts/lib/semver_profile.sh')"
assert_eq "the surface-profile table" "true"  "$(gate_inputs_of 'scripts/semver-surface-profiles.tsv')"
assert_eq "the surface-profile tests" "true"  "$(gate_inputs_of 'scripts/check_semver_profile_selftest.sh')"
assert_eq "crate source"              "false" "$(gate_inputs_of 'crates/trusty-common/src/lib.rs')"
assert_eq "a manifest"                "false" "$(gate_inputs_of 'crates/trusty-common/Cargo.toml')"
assert_eq "documentation"             "false" "$(gate_inputs_of 'docs/reference/semver-gate.md')"
assert_eq "an unrelated workflow"     "false" "$(gate_inputs_of '.github/workflows/ci.yml')"
assert_eq "an unrelated gate script"  "false" "$(gate_inputs_of 'scripts/check_line_cap.sh')"
assert_eq "mixed source + machinery"  "true"  "$(gate_inputs_of 'crates/trusty-common/src/lib.rs
scripts/check_semver.sh')"
assert_eq "empty diff (fail closed)"  "true"  "$(gate_inputs_of '')"

# ---------------------------------------------------------------------------
# detect-version-bumps.sh (#5311)
# ---------------------------------------------------------------------------
# Under STUB_DIR so the EXIT trap set above still cleans it up — a second
# `trap ... EXIT` would replace the first and leak the earlier fixtures.
BUMP_DIR="${STUB_DIR}/versionbumps"
mkdir -p "${BUMP_DIR}"

# make_bump_repo <dir> <head-version-or-DELETE> [extra-crate-head-version]
make_bump_repo() {
  local dir="$1" head_version="$2" extra="${3:-}"
  rm -rf "${dir}"
  mkdir -p "${dir}/crates/alpha/src" "${dir}/crates/beta/src" "${dir}/docs"
  git -C "${dir}" init -q -b base-ref
  git -C "${dir}" config user.email ci@example.com
  git -C "${dir}" config user.name ci
  printf '[package]\nname = "alpha"\nversion = "1.0.0"\n' >"${dir}/crates/alpha/Cargo.toml"
  printf '[package]\nname = "beta"\nversion = "2.0.0"\n' >"${dir}/crates/beta/Cargo.toml"
  echo "// base" >"${dir}/crates/alpha/src/lib.rs"
  echo "// base" >"${dir}/crates/beta/src/lib.rs"
  echo "docs" >"${dir}/docs/readme.md"
  git -C "${dir}" add -A
  git -C "${dir}" commit -qm base
  git -C "${dir}" checkout -q -b pr-branch

  # Every branch changes crate source; only the version line varies. That is the
  # whole point — "source changed" must NOT be what selects a crate here.
  echo "// changed" >>"${dir}/crates/alpha/src/lib.rs"
  if [ "${head_version}" = "DELETE" ]; then
    rm -rf "${dir}/crates/alpha"
  elif [ -n "${head_version}" ]; then
    printf '[package]\nname = "alpha"\nversion = "%s"\n' "${head_version}" \
      >"${dir}/crates/alpha/Cargo.toml"
  fi
  if [ -n "${extra}" ]; then
    printf '[package]\nname = "beta"\nversion = "%s"\n' "${extra}" \
      >"${dir}/crates/beta/Cargo.toml"
  fi
  git -C "${dir}" add -A
  git -C "${dir}" commit -qm head
}

# bumps_of <dir> — the emitted crate list, or `ERR<exit>` when it fails closed.
bumps_of() {
  local dir="$1" out rc=0
  mkdir -p "${dir}/scripts"
  cp scripts/detect-version-bumps.sh "${dir}/scripts/detect-version-bumps.sh"
  out="$(cd "${dir}" && VERSION_BUMP_BASE=base-ref bash scripts/detect-version-bumps.sh 2>/dev/null)" || rc=$?
  if [ "${rc}" -ne 0 ]; then
    echo "ERR${rc}"
    return 0
  fi
  printf '%s' "${out}" | sed -n 's/^bumped_crates=//p'
}

echo
echo "detect-version-bumps:"
make_bump_repo "${BUMP_DIR}/unbumped" ""
assert_eq "source changed, no version bump" "" "$(bumps_of "${BUMP_DIR}/unbumped")"
make_bump_repo "${BUMP_DIR}/bumped" "1.0.1"
assert_eq "version bumped"                  "alpha" "$(bumps_of "${BUMP_DIR}/bumped")"
make_bump_repo "${BUMP_DIR}/multi" "1.0.1" "2.1.0"
assert_eq "two crates bumped"               "alpha beta" "$(bumps_of "${BUMP_DIR}/multi")"
make_bump_repo "${BUMP_DIR}/removed" "DELETE"
assert_eq "crate deleted by the branch"     "" "$(bumps_of "${BUMP_DIR}/removed")"

# A crate this branch ADDS has no base manifest to compare, and that is a bump:
# check_semver.sh then records its own "never published — no baseline" skip
# rather than this classifier guessing on its behalf.
added_repo="${BUMP_DIR}/added"
make_bump_repo "${added_repo}" ""
mkdir -p "${added_repo}/crates/gamma/src"
printf '[package]\nname = "gamma"\nversion = "0.1.0"\n' >"${added_repo}/crates/gamma/Cargo.toml"
echo "// new" >"${added_repo}/crates/gamma/src/lib.rs"
git -C "${added_repo}" add -A
git -C "${added_repo}" commit -qm "add gamma"
assert_eq "crate added by the branch"       "gamma" "$(bumps_of "${added_repo}")"

# An inherited version declares nothing in the crate's own manifest, so there is
# nothing here to compare. Nothing else picks the crate up either: the loop only
# inspects `crates/*/Cargo.toml`, so a root-manifest change is never examined.
# That gap is unreachable in this workspace — #343 removed the workspace
# `version` field and every crate declares a literal one — and this case pins the
# behavior in case one ever starts inheriting.
inherit_repo="${BUMP_DIR}/inherited"
make_bump_repo "${inherit_repo}" ""
printf '[package]\nname = "alpha"\nversion.workspace = true\n' \
  >"${inherit_repo}/crates/alpha/Cargo.toml"
git -C "${inherit_repo}" add -A
git -C "${inherit_repo}" commit -qm "inherit version"
assert_eq "version.workspace = true"        "" "$(bumps_of "${inherit_repo}")"

# SCAN FLOOR: an empty diff means the base ref is wrong or the checkout is
# shallow. "No release under test" must never be the conclusion drawn from a
# lookup that failed, so this exits non-zero instead of reporting a clean set.
empty_repo="${BUMP_DIR}/empty"
make_bump_repo "${empty_repo}" "1.0.1"
git -C "${empty_repo}" checkout -q base-ref
assert_eq "empty diff fails closed"         "ERR2" "$(bumps_of "${empty_repo}")"

# ---------------------------------------------------------------------------
# #5311 wiring: a required context must RUN and REPORT on every PR.
#
# Two ways to break that, and both are invisible in a diff review until a PR
# hangs: a `paths:` filter on the pull_request trigger (GitHub creates no check
# run at all, so the context stays pending forever — observed on #5415/#5416 for
# version-parity) and a job-level `if:` (the job concludes `skipped`, which does
# not satisfy the requirement). Assert the absence of both, structurally.
# ---------------------------------------------------------------------------
echo
echo "required-context wiring (#5311):"

# pr_trigger_block <workflow> — the pull_request trigger's own lines, from
# `  pull_request:` to the next top-level `on:` key or the `concurrency:` block.
#
# awk, not a `sed` range: `\|` alternation is a GNU BRE extension, so a
# sed-range end pattern silently never matches under BSD sed and the "block"
# becomes the whole file — an assertion that passes for the wrong reason on a
# developer's machine and a different one in CI.
pr_trigger_block() {
  awk '
    /^  pull_request:/ { inblk = 1; next }
    inblk && /^[^[:space:]]/ { exit }   # a new top-level key (concurrency:, jobs:)
    inblk && /^  [^[:space:]]/ { exit } # a sibling trigger (push:, workflow_dispatch:)
    inblk { print }
  ' "$1"
}

# One job's block: from `  <name>:` to the next job at the same indent. Scoping
# matters since #5657 gave test-pointers.yml a SECOND job — a notifier whose
# job-level `if:` is required (it must run on push-to-main only, and never on a
# PR). Counting `    if:` across the whole file would read that as the banned
# thing. The ban is about the GATE job, which is a required context and must
# never conclude `skipped`.
job_block() {
  awk -v job="  $2:" '
    $0 == job { inblk = 1; next }
    inblk && /^  [^[:space:]]/ { exit }
    inblk { print }
  ' "$1"
}

for entry in "test-pointers.yml test-pointers" "semver-checks.yml semver-checks"; do
  # shellcheck disable=SC2086  # two fields, both known-safe literals
  set -- ${entry}
  wf=".github/workflows/$1"
  gate="$(job_block "${wf}" "$2")"
  assert_eq "$1: pull_request trigger has no paths filter" "0" \
    "$(grep -cE '^    paths(-ignore)?:' <<<"$(pr_trigger_block "${wf}")" || true)"
  # `    if:` at four-space indent is a JOB-level condition; step-level ones are
  # indented six and are the prescribed mechanism, so they must not be counted.
  assert_eq "$1: no job-level if: can skip the gate" "0" \
    "$(grep -cE '^    if:' <<<"${gate}" || true)"
  assert_eq "$1: has a no-op step that reports success" "1" \
    "$(grep -cE "^      - name: No .* — nothing to (lint|compare)$" <<<"${gate}" || true)"
done

# The other half of that scoping: the ban above cannot be evaded by moving the
# condition onto a new job. The count was 1 while the file carried its own
# notifier; that job moved to red-main-notify.yml (#5657), so no job-level `if:`
# belongs in this file at all any more.
assert_eq "test-pointers.yml: no job-level if: anywhere" "0" \
  "$(grep -cE '^    if:' .github/workflows/test-pointers.yml || true)"

# capabilities-drift.yml (owner ruling 2026-09-11; #7471, #7472) uses the
# OTHER structurally-valid shape for the same #5311 requirement: instead of
# one no-op step gating a single job-wide condition, it follows ci.yml's four
# required Tauri UI clippy jobs (agents-ui and siblings) — a relevance
# verdict computed once in the job's own first step, and every expensive step
# after it individually gated `if: steps.relevance.outputs.relevant !=
# 'false'`. Asserted on its own terms rather than folded into the loop above,
# which checks for a single no-op step this workflow does not have.
# CAP_WF lets a mutation proof point the assertions at a scratch copy.
cap_wf="${CAP_WF:-.github/workflows/capabilities-drift.yml}"
cap_gate="$(job_block "${cap_wf}" "capabilities-drift")"
assert_eq "capabilities-drift.yml: pull_request trigger has no paths filter" "0" \
  "$(grep -cE '^    paths(-ignore)?:' <<<"$(pr_trigger_block "${cap_wf}")" || true)"
assert_eq "capabilities-drift.yml: push trigger has no paths filter" "0" \
  "$(grep -cE '^    paths(-ignore)?:' <<<"$(sed -n '/^  push:/,/^  pull_request:/p' "${cap_wf}")" || true)"
assert_eq "capabilities-drift.yml: no job-level if: can skip the gate" "0" \
  "$(grep -cE '^    if:' <<<"${cap_gate}" || true)"
assert_eq "capabilities-drift.yml has a relevance-classifying step" "1" \
  "$(grep -c '^        id: relevance$' "${cap_wf}" || true)"
assert_eq "capabilities-drift.yml classifies relevance from the diff, not the event" "1" \
  "$(grep -c 'bash scripts/ci-crate-relevance.sh trusty-mpm' "${cap_wf}" || true)"
# FOUR, not three, since PR #8263 added `Install tm` — the step that installs
# the binary `scripts/lib/run_or_cargo.sh` prefers over `cargo run`, so the
# drift check below never takes the shared build lock. The other three:
# Install Rust toolchain, Cache cargo build, and the drift check itself. Every
# one of them is worthless on an inert diff, and the last two would run
# against a binary that was never installed if this count ever drops.
#
# ANCHORED ON `$`, for the same reason the semver-checks assertion below is
# (#5501): unanchored, this is a substring match that a widened condition
# would also satisfy, so it would keep counting the old total and report green
# over the exact regression it exists to catch.
#
# #9123 split the count in two. The credential-test scan must run on any
# crate's Rust change, including diffs where `relevant=false`, so the first
# three gates above were deliberately widened to a folded `if: >-` ending in
# `|| ...credential_scan == 'true'`, and the new scan step carries the same
# clause inside a parenthesised `&&` group (so its line ends in `')`). They no longer
# match the single-line form, which now holds only the drift check. Both
# halves stay anchored on `$`, so a further widening of either shape (an extra
# `||` on the drift step, a fifth folded gate, a dropped continuation line)
# still changes a count and fails here.
assert_eq "capabilities-drift.yml: one single-line relevance gate (the drift check)" "1" \
  "$(grep -cE "if: steps\.relevance\.outputs\.relevant != 'false'$" "${cap_wf}" || true)"
assert_eq "capabilities-drift.yml: three step gates widen by credential_scan (#9123)" "3" \
  "$(grep -cE "\|\| steps\.relevance\.outputs\.credential_scan == 'true'$" "${cap_wf}" || true)"
assert_eq "capabilities-drift.yml: the credential-scan step gate widens the same way" "1" \
  "$(grep -cE "\|\| steps\.relevance\.outputs\.credential_scan == 'true'\)$" "${cap_wf}" || true)"
# The relevance leg of each widened gate: the first line of the folded scalar,
# and the `&& (` line of the scan step. Without these a gate could keep its
# `credential_scan` clause while its `relevant` leg is replaced.
assert_eq "capabilities-drift.yml: the relevance leg of each folded step gate" "3" \
  "$(grep -cE "^ +steps\.relevance\.outputs\.relevant != 'false'$" "${cap_wf}" || true)"
assert_eq "capabilities-drift.yml: the relevance leg of the credential-scan step gate" "1" \
  "$(grep -cE "&& \(steps\.relevance\.outputs\.relevant != 'false'$" "${cap_wf}" || true)"
# Anchored at line start so a commented-out or `: echo` write does not count.
assert_eq "capabilities-drift.yml relevance step emits credential_scan" "2" \
  "$(grep -cE '^ +echo "credential_scan=(true|false)" >> "\$GITHUB_OUTPUT"$' "${cap_wf}" || true)"
# Structural, not string-matched on the old wording (#5407): no JOB the check
# reports from may decide anything from the activity type. `concurrency:` may
# still name `github.event.action` — that decides what gets cancelled, never
# what gets checked — so the assertion is scoped to `jobs:` onward.
assert_eq "no gate in capabilities-drift branches on the activity type" "0" \
  "$(grep -c 'github\.event\.action' <<<"$(sed -n '/^jobs:/,$p' "${cap_wf}")" || true)"

assert_eq "semver-checks runs on pull requests at all" "1" \
  "$(grep -c '^  pull_request:' .github/workflows/semver-checks.yml || true)"
assert_eq "semver-checks selects crates from the diff, not the event" "1" \
  "$(grep -c 'bash scripts/detect-version-bumps.sh' .github/workflows/semver-checks.yml || true)"
assert_eq "test-pointers classifies from the diff, not the event" "1" \
  "$(grep -c 'bash scripts/detect-pointer-lint-inputs.sh' .github/workflows/test-pointers.yml || true)"
# Structural, not string-matched on the old condition: the banned thing is any
# gate verdict taken from the ACTIVITY TYPE (#5407). `concurrency:` may still
# name it — that decides what gets cancelled, never what gets checked — so the
# assertion is scoped to the jobs the checks report from.
assert_eq "no gate in test-pointers branches on the activity type" "0" \
  "$(grep -c 'github\.event\.action' <<<"$(sed -n '/^jobs:/,$p' .github/workflows/test-pointers.yml)" || true)"
assert_eq "no gate in semver-checks branches on the activity type" "0" \
  "$(grep -c 'github\.event\.action' <<<"$(sed -n '/^jobs:/,$p' .github/workflows/semver-checks.yml)" || true)"
# The expensive half of the SemVer gate stays behind the diff verdict — this is
# what keeps #5149's "not 20 minutes on every PR" true while the context reports.
# Four steps have no reason to run when nothing is released: Install system
# dependencies (libdbus for keyring-store, #5440), Install cargo-semver-checks
# (pinned prebuilt), Cache cargo artifacts, Enforce public-API SemVer against
# crates.io.
#
# ANCHORED ON `$` (#5501). Unanchored, this assertion is a substring match that
# the widened `have_work == 'true' || …` condition below also satisfies, so it
# would have kept counting 7 and reported green over the exact regression it is
# here to catch.
assert_eq "semver-checks gates its costly steps on there being work" "4" \
  "$(grep -cE "if: steps\.crate\.outputs\.have_work == 'true'$" .github/workflows/semver-checks.yml || true)"
# #5501: the CHEAP steps run on either trigger — a declared bump, or a change to
# the gate's own machinery. Gating them on the bump alone skipped the self-tests
# on every PR that changed the gate, which is every gate-fix PR (PR #5496 is the
# observed case). The five: Install stable toolchain (two of the self-tests need
# a `cargo` on PATH), SemVer gate selftest, Type-differ selftest, the
# surface-profile selftest (#9278), and the build-acceleration selftest.
assert_eq "semver-checks runs its self-tests when the gate itself changed" "5" \
  "$(grep -c "have_work == 'true' || steps.machinery.outputs.semver_gate_inputs_changed == 'true'" .github/workflows/semver-checks.yml || true)"
assert_eq "semver-checks classifies its own machinery from the diff" "1" \
  "$(grep -c 'bash scripts/detect-semver-gate-inputs.sh' .github/workflows/semver-checks.yml || true)"

# ---------------------------------------------------------------------------
# semver-checks.yml surface-profile steps (#9278)
#
# Two steps: the profile selftest, on the cheap selftest trigger, and the live
# trusty-memory engine-nodefault run, informational, after Enforce. The live
# step's run body is EXECUTED here against a stub check_semver.sh, so the
# fail-closed arms are proven by exit status, not by matching their text: an
# informational break stays green, and a fault or an unparsable verdict line
# fails the step. SEMVER_WF lets a mutation proof point this at a scratch copy.
# ---------------------------------------------------------------------------
echo
echo "semver-checks surface profile (#9278):"

sv_wf="${SEMVER_WF:-.github/workflows/semver-checks.yml}"
sv_gate="$(job_block "${sv_wf}" "semver-checks")"
sv_selftest='Surface-profile selftest (an informational profile must still fail closed)'
sv_live='SemVer surface profile — trusty-memory engine-nodefault (informational)'

# step_after <step name>: the name of the next named step in the gate job.
step_after() {
  sed -n 's/^      - name: //p' <<<"${sv_gate}" | awk -v n="$1" 'prev == n { print; exit } { prev = $0 }'
}
# step_block <step name>: one step's lines, from its `- name:` to the next step.
step_block() {
  awk -v hdr="      - name: $1" '
    $0 == hdr { inblk = 1; print; next }
    inblk && /^      - / { exit }
    inblk { print }
  ' <<<"${sv_gate}"
}
# run_body (stdin: a step block): its `run: |` scalar, dedented. Ends at the
# first non-blank line indented less than the scalar (a comment for the next
# step is indented six).
run_body() {
  awk '
    $0 == "        run: |" { inrun = 1; next }
    inrun && $0 != "" && substr($0, 1, 10) != "          " { exit }
    inrun { sub(/^          /, ""); print }
  '
}

assert_eq "profile selftest runs right after the type-differ selftest" "${sv_selftest}" \
  "$(step_after 'Type-differ selftest (must catch what the lints miss)')"
assert_eq "profile selftest takes its siblings' have_work || machinery gate" \
  "        if: steps.crate.outputs.have_work == 'true' || steps.machinery.outputs.semver_gate_inputs_changed == 'true'" \
  "$(step_block "${sv_selftest}" | sed -n 2p)"
assert_eq "profile selftest is invoked once, by that step" "1" \
  "$(grep -c '^        run: bash scripts/check_semver_profile_selftest.sh$' <<<"${sv_gate}" || true)"
assert_eq "live profile step runs right after Enforce" "${sv_live}" \
  "$(step_after 'Enforce public-API SemVer against crates.io')"
# have_work, because the toolchain, the pinned tool and the cache it needs are
# gated on it; the space-padded contains() is an exact word match on the
# selected crates/ directory names.
assert_eq "live profile step runs on release work that selects trusty-memory" "1" \
  "$(step_block "${sv_live}" | grep -cFx "        if: \${{ !cancelled() && steps.crate.outputs.have_work == 'true' && contains(format(' {0} ', steps.crate.outputs.crates), ' trusty-memory ') }}" || true)"
# A continue-on-error would turn a profile fault (exit 3) into a green tick.
assert_eq "semver-checks job has no continue-on-error" "0" \
  "$(grep -cE '^ +continue-on-error:' <<<"${sv_gate}" || true)"

SV_DIR="${STUB_DIR}/semver-profile"
mkdir -p "${SV_DIR}/scripts"
step_block "${sv_live}" | run_body >"${SV_DIR}/step.sh"
# The stub gate: prints STUB_LINE (when set) and its own argv, exits STUB_RC.
printf '%s\n' '#!/usr/bin/env bash' \
  '[ -n "${STUB_LINE:-}" ] && printf "%s\n" "${STUB_LINE}"' \
  'echo "stub-args: $*"' \
  'exit "${STUB_RC:-0}"' >"${SV_DIR}/scripts/check_semver.sh"

sv_pfx='semver-gate-profile: crate=trusty-memory profile=engine-nodefault mode=informational features=none baseline=0.35.0 baseline_source=auto release=minor'
# sv_case <label> <stub rc> <stub line> <expected step exit> <expected annotation>
# Runs the step body the way a runner runs a `run:` with no `shell:` (bash -e).
sv_case() {
  local out rc=0
  : >"${SV_DIR}/summary.md"
  out="$(cd "${SV_DIR}" && STUB_RC="$2" STUB_LINE="$3" RUNNER_TEMP="${SV_DIR}" \
    GITHUB_STEP_SUMMARY="${SV_DIR}/summary.md" bash -e step.sh 2>&1)" || rc=$?
  assert_eq "profile step, $1: exit status" "$4" "${rc}"
  assert_eq "profile step, $1: annotation" "$5" \
    "$(grep -oE '^::(notice|warning|error)' <<<"${out}" | sed 's/^:://' | paste -sd, -)"
}
sv_case "clean"                    0 "${sv_pfx} result=clean blocking=no"      0 notice
sv_case "informational break"      0 "${sv_pfx} result=break blocking=no"      0 warning
sv_case "fault (no verdict)"       3 "${sv_pfx} result=clean blocking=no"      3 error
sv_case "usage, line says break"   2 "${sv_pfx} result=break blocking=no"      2 error
sv_case "blocking break"           1 "${sv_pfx} result=break blocking=yes"     1 error
sv_case "exit 0, no profile line"  0 ""                                        3 error
sv_case "exit 0, unknown result"   0 "${sv_pfx} result=no-verdict blocking=no" 3 error
assert_eq "profile step calls the gate with the trusty-memory profile" "1" \
  "$(cd "${SV_DIR}" && STUB_RC=0 STUB_LINE="${sv_pfx} result=clean blocking=no" RUNNER_TEMP="${SV_DIR}" \
    GITHUB_STEP_SUMMARY="${SV_DIR}/summary.md" bash -e step.sh 2>&1 |
    grep -cFx 'stub-args: --crate trusty-memory --profile engine-nodefault' || true)"
assert_eq "profile step writes the verdict line to the step summary" "1" \
  "$(grep -cFx "${sv_pfx} result=clean blocking=no" "${SV_DIR}/summary.md" || true)"

# ---------------------------------------------------------------------------
# ci.yml top-level concurrency (#4179, #9189)
#
# A `ready_for_review` run on an unchanged SHA must queue behind the in-flight
# run, never cancel it: a push then `gh pr ready` otherwise leaves the
# cancelled sync run's checks in the PR rollup (#9189). The group must stay
# keyed on `github.ref` for pull requests, so a later push still cancels the
# stale run — a PR-number-plus-head-SHA key would stop that.
# CI_WF lets a mutation proof point the assertions at a scratch copy.
# ---------------------------------------------------------------------------
echo
echo "ci.yml concurrency (#9189):"
ci_conc="$(awk '
  /^concurrency:/ { inblk = 1; next }
  inblk && /^[^[:space:]]/ { exit }
  inblk { print }
' "${CI_WF:-.github/workflows/ci.yml}")"
assert_eq "ready_for_review never cancels an in-flight run (#9189)" "1" \
  "$(grep -cE "^  cancel-in-progress: .*github\.event\.action != 'ready_for_review'" <<<"${ci_conc}" || true)"
assert_eq "edited still never cancels an in-flight run" "1" \
  "$(grep -cE "^  cancel-in-progress: .*github\.event\.action != 'edited'" <<<"${ci_conc}" || true)"
assert_eq "the PR concurrency group stays keyed on the ref" "1" \
  "$(grep -cE '^  group: .*github\.ref' <<<"${ci_conc}" || true)"
assert_eq "the group carries no head-SHA or PR-number key" "0" \
  "$(grep -cE '^  group: .*(head\.sha|pull_request\.number)' <<<"${ci_conc}" || true)"

# The same rule for EVERY pull_request workflow with a top-level
# `cancel-in-progress:` (#9189): the live check found line-cap.yml's required
# check still cancelled by the ready event after ci.yml alone was fixed. One
# case per file, so a workflow added later without the exclusion goes red and
# is named. A literal `false` passes; anything else must carry the exclusion.
# CI_WF_DIR lets a mutation proof point the loop at a scratch copy.
echo
echo "pull_request workflows: ready_for_review never cancels (#9189):"
pr_conc_checked=0
for wf in "${CI_WF_DIR:-.github/workflows}"/*.yml; do
  grep -qE '^[[:space:]]+pull_request:' "${wf}" || continue
  wf_cancel="$(awk '
    /^concurrency:/ { inblk = 1; next }
    inblk && /^[^[:space:]]/ { exit }
    inblk && /^  cancel-in-progress:/ { print }
  ' "${wf}")"
  [ -n "${wf_cancel}" ] || continue
  pr_conc_checked=$((pr_conc_checked + 1))
  wf_ok=no
  if grep -qE "^  cancel-in-progress: (false|.*github\.event\.action != 'ready_for_review')" <<<"${wf_cancel}"; then
    wf_ok=yes
  fi
  assert_eq "$(basename "${wf}"): ready_for_review never cancels" "yes" "${wf_ok}"
done
pr_conc_found=no
if [ "${pr_conc_checked}" -gt 0 ]; then
  pr_conc_found=yes
fi
assert_eq "the loop found pull_request workflows to check" "yes" "${pr_conc_found}"

# ---------------------------------------------------------------------------
# ci.yml pull_request trigger types and draft gating (#10465)
#
# Marking a draft ready fired `ready_for_review` and re-ran the whole workflow
# on a head SHA that already had a complete run (~749 extra job-minutes over 9
# of the last 10 merged PRs). Draft-era runs already report every required
# context, because no job is draft-gated, so the type buys nothing. Assert the
# trigger set is exactly the four types, and that no workflow gates a job on
# draft state: a draft-gated required job would make the draft-era run skip it
# and bring the ready_for_review trigger back as the only way to get a verdict.
# CI_WF lets a mutation proof point the assertions at a scratch copy.
# ---------------------------------------------------------------------------
echo
echo "ci.yml pull_request types and draft gating (#10465):"
ci_pr_types="$(pr_trigger_block "${CI_WF:-.github/workflows/ci.yml}" |
  grep -E '^    types:' | sed -e 's/^[^[]*\[//' -e 's/\].*$//' -e 's/,/ /g' |
  tr -s ' ' '\n' | grep -v '^$' | sort | tr '\n' ' ')"
# #14750: no `edited` — a title/body edit must start no CI run at all.
assert_eq "ci.yml pull_request types are exactly opened/synchronize/reopened" \
  "opened reopened synchronize " "${ci_pr_types}"
assert_eq "ci.yml pull_request trigger does not list ready_for_review" "0" \
  "$(pr_trigger_block "${CI_WF:-.github/workflows/ci.yml}" | grep -cE '^    types:.*ready_for_review' || true)"
# shellcheck disable=SC2126  # `grep -c` over several files prints one count per file
assert_eq "ci.yml gates no job or step on pull_request.draft" "0" \
  "$(grep -hE '^[[:space:]]*(- )?if:.*pull_request\.draft' "${CI_WF:-.github/workflows/ci.yml}" | wc -l | tr -d ' ')"

# Every OTHER pull_request workflow: `ready_for_review` is listed if and only if
# the workflow skips drafts (#12632). A workflow that runs on drafts already
# produced its result, so the ready flip is a redundant run (13-16 per flip). A
# workflow that skips drafts needs the flip, or a draft->ready PR with no push
# never gets that run and a required context stays missing. So a workflow that
# gains a draft gate must regain the type, and one that loses its gate must
# drop it. A draft gate is a job/step `if:` naming `pull_request.draft`, or a
# `uses: ./.github/workflows/` call (a gate there is invisible here, so that
# shape is refused rather than guessed).
echo
echo "pull_request workflows: ready_for_review iff draft-gated (#12632):"
rfr_checked=0
for wf in "${CI_WF_DIR:-.github/workflows}"/*.yml; do
  grep -qE '^[[:space:]]+pull_request:' "${wf}" || continue
  wf_has_gate=no
  if grep -qE '^[[:space:]]*(- )?if:.*pull_request\.draft' "${wf}"; then
    wf_has_gate=yes
  fi
  assert_eq "$(basename "${wf}"): no reusable-workflow call hides a draft gate" "0" \
    "$(grep -cE '^[[:space:]]*uses:[[:space:]]*\./\.github/workflows/' "${wf}" || true)"
  wf_has_rfr=no
  if pr_trigger_block "${wf}" | grep -qE '^    types:.*ready_for_review'; then
    wf_has_rfr=yes
  fi
  assert_eq "$(basename "${wf}"): lists ready_for_review iff draft-gated" \
    "${wf_has_gate}" "${wf_has_rfr}"
  rfr_checked=$((rfr_checked + 1))
done
rfr_found=no
if [ "${rfr_checked}" -gt 0 ]; then
  rfr_found=yes
fi
assert_eq "the loop found pull_request workflows to check" "yes" "${rfr_found}"

# ---------------------------------------------------------------------------
# ci-website-relevance.sh, and website-tests.yml's use of it
#
# Same rule the capabilities-drift family asserts: the jobs whose check names
# a PR reports ALWAYS RUN, and only their COSTLY steps are gated on a
# relevance verdict computed from the diff. A `paths:` filter here would make
# a promoted-to-required context unreachable, and an UNGATED costly step would
# put the whole website suite back on every changelog fragment.
# ---------------------------------------------------------------------------
echo
echo "ci-website-relevance.sh"

relevance_of() { printf '%s\n' "$2" | bash scripts/ci-website-relevance.sh "$1" 2>/dev/null; }

assert_eq "unit: website source is website code" "true" \
  "$(relevance_of unit 'website/src/lib/changelog/site.ts')"
assert_eq "unit: prose content under website/src/content is not" "false" \
  "$(relevance_of unit 'website/src/content/tools/trusty-mpm.md')"
assert_eq "unit: a changelog fragment is not (PR #8272)" "false" \
  "$(relevance_of unit 'crates/trusty-common/changelog.d/8268-x.md')"
assert_eq "unit: a docs/ page is not" "false" \
  "$(relevance_of unit 'docs/reference/ci-gates.md')"
assert_eq "unit: a crate version bump is not" "false" \
  "$(relevance_of unit 'crates/trusty-common/Cargo.toml')"
assert_eq "unit: a sibling directory never matches website/" "false" \
  "$(relevance_of unit 'website-archive/src/app.ts')"
assert_eq "unit: this workflow is its own input" "true" \
  "$(relevance_of unit '.github/workflows/website-tests.yml')"
assert_eq "unit: the classifier is its own input" "true" \
  "$(relevance_of unit 'scripts/ci-website-relevance.sh')"
assert_eq "unit: an empty change set fails closed" "true" "$(relevance_of unit '')"
# The two Rust sources `site.test.ts` pins values out of. They were named in
# website-tests.yml's old `paths:` filter, they are code rather than
# documentation, and a change to either breaks the unit suite directly —
# commit 819f55cc9 did exactly that on 2026-08-16.
assert_eq "unit: stable_set.rs is a unit-suite input" "true" \
  "$(relevance_of unit 'crates/trusty-installer/src/commands/stable_set.rs')"
assert_eq "unit: platform.rs is a unit-suite input" "true" \
  "$(relevance_of unit 'crates/trusty-installer/src/download/platform.rs')"
# …and the list is exact, not a `crates/*/src/**` prefix. A prefix would put
# the whole website suite back on most Rust PRs, which is the cost #8272 paid.
assert_eq "unit: another file in the same crate is not" "false" \
  "$(relevance_of unit 'crates/trusty-installer/src/download/mod.rs')"
assert_eq "unit: another crate's source is not" "false" \
  "$(relevance_of unit 'crates/trusty-common/src/host_metrics.rs')"
assert_eq "unit: a crate CHANGELOG.md is not" "false" \
  "$(relevance_of unit 'crates/trusty-search/CHANGELOG.md')"

assert_eq "corpus: a changelog fragment is" "true" \
  "$(relevance_of corpus 'crates/trusty-common/changelog.d/8268-x.md')"
assert_eq "corpus: a crate CHANGELOG.md is" "true" \
  "$(relevance_of corpus 'crates/trusty-search/CHANGELOG.md')"
assert_eq "corpus: the changelog module is" "true" \
  "$(relevance_of corpus 'website/src/lib/changelog/parse.ts')"
assert_eq "corpus: the flagship list is" "true" \
  "$(relevance_of corpus 'website/src/lib/tools.ts')"
# A nested fragment is already a defect the changelog gate rejects; answering
# "relevant" costs a run rather than hiding it.
assert_eq "corpus: a nested fragment still counts" "true" \
  "$(relevance_of corpus 'crates/trusty-common/changelog.d/sub/x.md')"
assert_eq "corpus: an unrelated website route is not" "false" \
  "$(relevance_of corpus 'website/src/routes/+page.svelte')"
assert_eq "corpus: a crate source file is not" "false" \
  "$(relevance_of corpus 'crates/trusty-common/src/host_metrics.rs')"
# crates/*/src/**/*.md is code, never documentation: those assets compile into
# binaries. It reaches no website suite either way, and says so here.
assert_eq "corpus: a bundled agent asset is not a changelog" "false" \
  "$(relevance_of corpus 'crates/trusty-mpm/src/assets/agents/engineer.md')"

# The corpus job is the CONTENT gate (#8272). Since no test in the `unit`
# project reads repository content any more, a docs, content, fragment or
# crate-CHANGELOG change can only be caught here — and must be.
assert_eq "corpus: a docs/ page is" "true" \
  "$(relevance_of corpus 'docs/reference/ci-gates.md')"
assert_eq "corpus: prose content under website/src/content is" "true" \
  "$(relevance_of corpus 'website/src/content/tools/trusty-mpm.md')"
assert_eq "corpus: the docs library is" "true" \
  "$(relevance_of corpus 'website/src/lib/docs/site.ts')"
assert_eq "corpus: the flagship library is" "true" \
  "$(relevance_of corpus 'website/src/lib/flagship/content.ts')"
assert_eq "corpus: a crate Cargo.toml is (the package name a record claims)" "true" \
  "$(relevance_of corpus 'crates/trusty-common/Cargo.toml')"
assert_eq "corpus: a crate source a fact card counts is" "true" \
  "$(relevance_of corpus 'crates/trusty-memory/src/tools/mod.rs')"
assert_eq "corpus: the project definition is" "true" \
  "$(relevance_of corpus 'website/vite.config.ts')"

# Root Cargo.toml, ONE line of it (#8272). `site.test.ts` pins the advertised
# MSRV against `[workspace.package] rust-version`, and that test stayed in the
# unit project, so the trigger belongs to the unit mode. Listing the whole file
# would put the 7-minute unit suite back on every version-bump PR, because a
# bump edits dependency rows in the same file — the exact trap this removes.
relevance_of_root_cargo() {
  printf 'Cargo.toml\n' |
    ROOT_CARGO_DIFF="$1" bash scripts/ci-website-relevance.sh unit 2>/dev/null
}
assert_eq "unit: a root Cargo.toml dependency-row bump is not" "false" \
  "$(relevance_of_root_cargo '+trusty-common = { version = "0.5.0" }')"
assert_eq "unit: a root Cargo.toml rust-version change is" "true" \
  "$(relevance_of_root_cargo '-rust-version = "1.94"
+rust-version = "1.95"')"
# An indented declaration inside a table still counts; so does a pure deletion.
assert_eq "unit: an indented rust-version line still counts" "true" \
  "$(relevance_of_root_cargo '-  rust-version = "1.94"')"
# No diff to read (no EVENT_NAME, so no base): the same fail-closed rule every
# other error arm follows.
assert_eq "unit: an uncomputable root Cargo.toml diff fails closed" "true" \
  "$(relevance_of unit 'Cargo.toml')"
# The carve-out is the unit mode's alone — root Cargo.toml reaches no corpus
# suite, and a version bump must not pay for the content gate through it.
assert_eq "corpus: root Cargo.toml is not" "false" \
  "$(relevance_of corpus 'Cargo.toml')"

assert_eq "lint: prose content still owes a Prettier run" "true" \
  "$(relevance_of lint 'website/src/content/tools/trusty-mpm.md')"
assert_eq "lint: a changelog fragment does not" "false" \
  "$(relevance_of lint 'crates/trusty-common/changelog.d/8268-x.md')"

assert_eq "an unknown mode is refused" "2" \
  "$(printf '' | bash scripts/ci-website-relevance.sh bogus >/dev/null 2>&1; echo $?)"

web_wf=".github/workflows/website-tests.yml"
assert_eq "website-tests.yml: pull_request trigger has no paths filter" "0" \
  "$(grep -cE '^    paths(-ignore)?:' <<<"$(pr_trigger_block "${web_wf}")" || true)"
assert_eq "website-tests.yml: push trigger has no paths filter" "0" \
  "$(grep -cE '^    paths(-ignore)?:' <<<"$(sed -n '/^  push:/,/^  pull_request:/p' "${web_wf}")" || true)"
assert_eq "website-tests.yml: no job-level if: can skip a reporting job" "0" \
  "$(grep -cE '^    if:' "${web_wf}" || true)"
assert_eq "website-tests.yml classifies relevance in each job" "2" \
  "$(grep -c '^        id: relevance$' "${web_wf}" || true)"
assert_eq "website-tests.yml classifies from the diff, not the event" "2" \
  "$(grep -c 'bash scripts/ci-website-relevance.sh ' "${web_wf}" || true)"
# 11 = 6 in Vitest (unit + smoke) + 5 in Prettier + ESLint. Every
# pnpm/Node/Playwright install and every suite invocation is gated; the two
# cheap steps (checkout-adjacent base refresh, reading the pnpm pin) are not.
# Raise this ONLY together with a costly step that IS gated.
assert_eq "website-tests gates its costly steps on relevance, not the job" "11" \
  "$(grep -cE "if: steps\.relevance\.outputs\.relevant != 'false'\$" "${web_wf}" || true)"
assert_eq "no gate in website-tests branches on the activity type" "0" \
  "$(grep -c 'github\.event\.action' <<<"$(sed -n '/^jobs:/,$p' "${web_wf}")" || true)"
# The check names branch protection can list. Renaming one silently drops its
# required context, so they are pinned here. `Website content corpus` moved to
# ci.yml's `website-corpus` job (#8378) so `CI gate` can wait on it; it keeps
# its name and its five relevance-gated steps there.
assert_eq "website-tests keeps its two check names" "2" \
  "$(grep -cE '^    name: (Vitest \(unit \+ smoke\)|Prettier \+ ESLint)$' "${web_wf}" || true)"
corpus_job="$(sed -n '/^  website-corpus:$/,/^  # ----/p' .github/workflows/ci.yml)"
assert_eq "ci.yml website-corpus keeps the corpus check name" "1" \
  "$(grep -c '^    name: Website content corpus$' <<<"${corpus_job}" || true)"
assert_eq "ci.yml website-corpus classifies from the diff" "1" \
  "$(grep -c 'bash scripts/ci-website-relevance.sh corpus$' <<<"${corpus_job}" || true)"
assert_eq "ci.yml website-corpus gates its costly steps on relevance" "5" \
  "$(grep -cE "if: steps\.relevance\.outputs\.relevant != 'false'\$" <<<"${corpus_job}" || true)"
assert_eq "corpus relevance counts ci.yml, its host workflow (#8378)" "true" \
  "$(printf '.github/workflows/ci.yml' | bash scripts/ci-website-relevance.sh corpus 2>/dev/null)"
# The unit run must not re-acquire the corpus: `pnpm test` names its projects.
assert_eq "the default website test script excludes the corpus project" "1" \
  "$(grep -c '"test": "vitest run --project=unit --project=smoke"' website/package.json || true)"
assert_eq "the corpus project has its own script" "1" \
  "$(grep -c '"test:corpus": "vitest run --project=corpus"' website/package.json || true)"

# test-count.yml is the other job that ran a real `cargo test` on a docs-only
# PR. Same treatment: the job reports unconditionally, the guard's fixtures
# still run, and only the toolchain, the cache and the two LIVE cargo steps
# are gated on the Cargo-inert verdict.
tc_wf=".github/workflows/test-count.yml"
assert_eq "test-count.yml classifies from the diff, not the event" "1" \
  "$(grep -c 'bash scripts/detect-docs-only.sh' "${tc_wf}" || true)"
assert_eq "test-count.yml: no job-level if: can skip the gate" "0" \
  "$(grep -cE '^    if:' "${tc_wf}" || true)"
assert_eq "test-count gates its costly steps on relevance, not the job" "4" \
  "$(grep -cE "if: steps\.relevance\.outputs\.relevant != 'false'\$" "${tc_wf}" || true)"
assert_eq "test-count still runs the guard's fixtures unconditionally" "1" \
  "$(grep -c '^        run: bash scripts/check_test_count_selftest.sh$' "${tc_wf}" || true)"
assert_eq "no gate in test-count branches on the activity type" "0" \
  "$(grep -c 'github\.event\.action' <<<"$(sed -n '/^jobs:/,$p' "${tc_wf}")" || true)"

# ---------------------------------------------------------------------------
# check-checkout-low-speed.sh (#14590)
#
# The live repo must pass, and each mutation of a copy must fail, so the gate
# is shown able to go red. No EXIT trap (see check-red-main-coverage above).
# ---------------------------------------------------------------------------
echo
echo "check-checkout-low-speed:"
CLS_TMP="$(mktemp -d)"
cls_exit() {
  CHECKOUT_LOW_SPEED_WORKFLOWS_DIR="$1" bash scripts/check-checkout-low-speed.sh >/dev/null 2>&1
  echo "$?"
}
bash scripts/check-checkout-low-speed.sh >/dev/null 2>&1
assert_eq "every required workflow sets the low-speed abort" "0" "$?"
cls_copy() { cp -R .github/workflows "${CLS_TMP}/$1"; echo "${CLS_TMP}/$1"; }
cls_dir="$(cls_copy unmodified)"
assert_eq "an unmodified copy still passes" "0" "$(cls_exit "${cls_dir}")"
cls_dir="$(cls_copy no-time)"
grep -v 'GIT_HTTP_LOW_SPEED_TIME' "${cls_dir}/line-cap.yml" >"${cls_dir}/x" && mv "${cls_dir}/x" "${cls_dir}/line-cap.yml"
assert_eq "line-cap.yml without the TIME var fails" "1" "$(cls_exit "${cls_dir}")"
cls_dir="$(cls_copy no-limit)"
grep -v 'GIT_HTTP_LOW_SPEED_LIMIT' "${cls_dir}/ci.yml" >"${cls_dir}/x" && mv "${cls_dir}/x" "${cls_dir}/ci.yml"
assert_eq "ci.yml without the LIMIT var fails" "1" "$(cls_exit "${cls_dir}")"
cls_dir="$(cls_copy wrong-value)"
sed -i.bak 's/GIT_HTTP_LOW_SPEED_TIME: "60"/GIT_HTTP_LOW_SPEED_TIME: "600"/' "${cls_dir}/test-pointers.yml"
assert_eq "a changed TIME value fails" "1" "$(cls_exit "${cls_dir}")"
cls_dir="$(cls_copy job-override)"
printf '    env:\n      GIT_HTTP_LOW_SPEED_LIMIT: "0"\n' >>"${cls_dir}/bundle-pr-current.yml"
assert_eq "a second, overriding setting fails" "1" "$(cls_exit "${cls_dir}")"
cls_dir="$(cls_copy missing-file)"
rm -f "${cls_dir}/architect-bundle-meta.yml"
assert_eq "a missing required workflow fails" "1" "$(cls_exit "${cls_dir}")"
assert_eq "ci.yml runs this selftest, so the gate runs in CI" "1" \
  "$(grep -c '^        run: bash scripts/check-ci-helpers-selftest\.sh$' .github/workflows/ci.yml || true)"
rm -rf "${CLS_TMP}"

echo
if [ "${FAILURES}" -gt 0 ]; then
  echo "check-ci-helpers-selftest: ${FAILURES}/${CASES} case(s) FAILED"
  exit 1
fi
echo "check-ci-helpers-selftest: all ${CASES} cases passed"
