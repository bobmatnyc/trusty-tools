#!/usr/bin/env bash
#
# ci-affected-test-plan.sh — turn a PR's change set into the leg matrix for
#   ci.yml's `Rust tests (affected crates)` job.
#
# Why: the pre-publish shards (`cargo nextest run --workspace`) do not run on
#   pull requests (#4179, #5407), so a PR executes no test at all before it
#   merges. Owner ruling 2026-09-23: a PR runs `cargo test --no-fail-fast` for
#   the crates it touches plus their dependents. The crate set comes from
#   scripts/select-test-crates.sh; this script only adds the three things a
#   workflow needs on top of that list — the Cargo-inert short-circuit, the
#   headless-runner exclusions, and a split into parallel legs so a
#   workspace-wide change still finishes inside one leg's timeout.
#
# What:
#   1. `--docs-only true` (the `changes` job's `docs_only` verdict) -> no crates,
#      `trusty_common=false`. On a pull request the selector still checks that
#      every path has a rule (`--classify-only`, no selection): a README in a
#      directory without a crate is Cargo-inert and unclassified, and holds the
#      plan as in 3 (#14240). A push names no paths, so it checks none.
#      select-test-crates.sh maps a changelog fragment or a crate README to its
#      owning crate; detect-docs-only.sh already rules those Cargo-inert, and the two answers must agree with every other job
#      in ci.yml. This applies to a pull_request AND a push/dispatch run alike.
#   2. `--event-name <name>` where `<name> != pull_request` (push, workflow_dispatch,
#      schedule, ...) -> no crates, `trusty_common=true`: the pre-publish shards
#      test the whole workspace but never cover trusty-common (#8236), so its
#      lanes job still needs to run. Checked AFTER `--docs-only`, so a docs-only
#      push still answers false; an empty/missing `--docs-only` value (e.g. the
#      `changes` job failed) is read as "not docs-only" and falls through to
#      `trusty_common=true` (fail closed: run the lanes rather than skip them).
#   3. Otherwise (a pull_request run) run select-test-crates.sh with every
#      argument after `--`. Its own rules apply unchanged: a root
#      Cargo.toml/Cargo.lock, deny.toml, rust-toolchain or .cargo/** change
#      selects ALL crates; this job's own inputs select the trusty-common +
#      trusty-mpm canary; any other scripts/** or .github/** path selects only
#      the crates whose Rust source names it literally, often none (#7777); and
#      its FAIL OPEN applies on any detection error.
#   4. Drop the Tauri UI crates. The headless runner has no WebKit2GTK, and
#      each has its own dedicated job in ci.yml (see that file's header).
#      Drop trusty-common too, and report it as `trusty_common=true`: its empty
#      default feature set means no single `-p trusty-common` run covers it, so
#      ci.yml's `trusty-common-lanes` job runs its coverage lanes instead.
#   5. Split the rest into at most `--max-legs` legs (default 8, the shard
#      count), greedy longest-first on a weight of the crate's `#[test]` /
#      `#[tokio::test]` attribute count, so trusty-mpm (~8k tests) gets a leg
#      to itself when everything is selected.
#   6. WEIGHT_FLOORS lifts a crate whose runtime outruns its test count.
#   7. FEATURE_PASSES (#10465): a crate whose CI runs a second, feature-gated
#      `cargo test` gets that pass planned as its own pseudo-entry
#      `<crate>:features`, weighed at a fixed share of the crate's weight, so
#      the split places it on a light leg and it runs beside the default pass.
#      It appears in `matrix` only — never in `crates` or `count`. ci.yml's leg
#      steps read the token: they skip it when building the default `-p` list
#      and run the feature pass when it is present.
#
# Output: `key=value` lines on stdout, also appended to $GITHUB_OUTPUT when set:
#   count=<n>  crates=<space-separated>  reason=<one line>
#   matrix={"include":[{"leg":1,"total":L,"crates":"a b"},...]}
#   trusty_common=true|false|held   (selected; left out of `crates` and `matrix`)
#
# Exit: 0 on every answer, including "no crates". 10 when the selector holds
#   (#14240: its exit 10, a changed path no rule knows): no `count`, `crates` or
#   `matrix`, `trusty_common=held`, and the paths with the next step in the log
#   and in $GITHUB_STEP_SUMMARY when set. Otherwise non-zero only when
#   select-test-crates.sh itself exits non-zero (a malformed invocation) or on
#   a malformed invocation of this script, so the caller's job goes red rather
#   than guessing.
#
# Test: scripts/ci-affected-test-plan-selftest.sh

set -uo pipefail

MAX_LEGS=8
DOCS_ONLY=""
EVENT_NAME=""
UI_CRATES="trusty-code-gui"
# Tested by ci.yml's `trusty-common-lanes` job, never by a leg.
LANES_CRATE="trusty-common"
TRUSTY_COMMON=false
# `<pseudo-entry> <owning crate> <weight % of the owning crate's weight>`. The
# share is the feature pass's runtime relative to the default pass (~16.6 of
# ~19.1 min on the trusty-mpm leg) scaled down so the pass lands on a leg that
# is lighter than the default pass's, not beside it.
FEATURE_PASSES="
trusty-mpm:features trusty-mpm 45
"
# `<crate> <weight>`: a crate whose runtime outruns its test count. trusty-memory
# runs ~32 min on ~2.9k tests (the engine tests moved from the lanes job, #9271),
# so its test count alone lets the splitter stack other crates on its leg (#10465:
# adding the feature-pass entry shifts every filler leg). A floor keeps it near-alone.
WEIGHT_FLOORS="
trusty-memory 5000
"

usage() {
  echo "Usage: ci-affected-test-plan.sh [--docs-only true|false] [--event-name NAME] [--max-legs N] -- <select-test-crates.sh args>" >&2
}

while [ $# -gt 0 ]; do
  case "$1" in
    --docs-only)
      [ $# -ge 2 ] || { usage; exit 2; }
      DOCS_ONLY="$2"
      shift 2
      ;;
    --event-name)
      [ $# -ge 2 ] || { usage; exit 2; }
      EVENT_NAME="$2"
      shift 2
      ;;
    --max-legs)
      [ $# -ge 2 ] && [ "$2" -ge 1 ] 2>/dev/null || { usage; exit 2; }
      MAX_LEGS="$2"
      shift 2
      ;;
    --)
      shift
      break
      ;;
    *)
      usage
      exit 2
      ;;
  esac
done

emit() {
  printf '%s=%s\n' "$1" "$2"
  if [ -n "${GITHUB_OUTPUT:-}" ]; then
    printf '%s=%s\n' "$1" "$2" >>"$GITHUB_OUTPUT"
  fi
}

finish_empty() {
  emit count 0
  emit crates ""
  emit matrix '{"include":[]}'
  emit reason "$1"
  emit trusty_common "$TRUSTY_COMMON"
  exit 0
}

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
selector_err="$(mktemp)" || exit 1
trap 'rm -f "$selector_err"' EXIT
selected=""
# select_crates <select-test-crates.sh args> — sets `selected`; ends the plan
# when the selector holds or fails.
select_crates() {
  local rc reason
  selected="$("${HERE}/select-test-crates.sh" "$@" 2>"$selector_err")"
  rc=$?
  cat "$selector_err" >&2
  # #14240: a hold is neither "no crates" nor "all crates": someone has to look
  # at the paths before any test leg runs.
  if [ "$rc" -eq 10 ]; then
    reason="held: $(grep -c '^select-test-crates: unclassified path: ' "$selector_err") unclassified path(s), no test leg started"
    emit reason "$reason"
    emit trusty_common held
    echo "::error::${reason}. The lines above name each path and the next step." >&2
    if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then
      # Indented: a code block, whatever a path holds.
      printf '## Affected-crate plan: %s\n\n%s\n' "$reason" "$(sed 's/^/    /' "$selector_err")" >>"$GITHUB_STEP_SUMMARY"
    fi
    exit 10
  fi
  if [ "$rc" -ne 0 ]; then
    echo "::error::select-test-crates.sh failed — cannot plan the affected-crate test run" >&2
    exit 1
  fi
}

if [ "$DOCS_ONLY" = "true" ]; then
  if [ -z "$EVENT_NAME" ] || [ "$EVENT_NAME" = "pull_request" ]; then
    select_crates --classify-only "$@"
  fi
  finish_empty "no affected crates: Cargo-inert change set (docs_only=true)"
fi

# #8236: a push/dispatch run never narrows by crate — the pre-publish shards
# test the whole workspace — but those shards never cover trusty-common's
# lanes, so this plan alone gates whether the lanes job runs. Checked after
# the docs-only short-circuit above, so a docs-only push already answered
# false; anything else here (a real code push, or a missing/failed docs-only
# signal) fails closed to true.
if [ -n "$EVENT_NAME" ] && [ "$EVENT_NAME" != "pull_request" ]; then
  TRUSTY_COMMON=true
  finish_empty "no affected crates: ${EVENT_NAME} run — the pre-publish shards test the whole workspace"
fi

select_crates "$@"

crates=()
dropped=()
for c in $selected; do
  if [ "$c" = "$LANES_CRATE" ]; then
    TRUSTY_COMMON=true
    continue
  fi
  case " ${UI_CRATES} " in
    *" ${c} "*) dropped+=("$c") ;;
    *) crates+=("$c") ;;
  esac
done

if [ ${#dropped[@]} -gt 0 ]; then
  echo "Tauri UI crates left to their dedicated ci.yml jobs: ${dropped[*]}" >&2
fi
if [ ${#crates[@]} -eq 0 ]; then
  if [ "$TRUSTY_COMMON" = "true" ]; then
    finish_empty "no affected-crate legs: only trusty-common, tested by the trusty-common coverage lanes job"
  fi
  if [ ${#dropped[@]} -gt 0 ]; then
    finish_empty "no affected crates: only Tauri UI crates (${dropped[*]}), tested by their own jobs"
  fi
  finish_empty "no affected crates: the change set maps to no workspace crate"
fi

# Weight each crate by its test-attribute count. Any lookup failure weighs 1:
# balance gets worse, the crate set does not change.
meta="$(cargo metadata --no-deps --format-version 1 --offline 2>/dev/null ||
  cargo metadata --no-deps --format-version 1 2>/dev/null || true)"
root="$(printf '%s' "$meta" | jq -r '.workspace_root // empty' 2>/dev/null)"
weighted=()
for c in "${crates[@]}"; do
  w=1
  dir="$(printf '%s' "$meta" | jq -r --arg n "$c" --arg r "${root}/" \
    '.packages[] | select(.name == $n) | .manifest_path | rtrimstr("/Cargo.toml") | ltrimstr($r)' 2>/dev/null)"
  if [ -n "$dir" ]; then
    n="$(git grep -c -E '^[[:space:]]*#\[(tokio::)?test' -- "${dir}/*.rs" 2>/dev/null |
      awk -F: '{ s += $NF } END { print s + 0 }')"
    [ "${n:-0}" -gt 0 ] && w="$n"
  fi
  while read -r fc fw; do
    [ "$fc" = "$c" ] && [ "$w" -lt "$fw" ] && w="$fw"
  done <<<"$WEIGHT_FLOORS"
  weighted+=("${w} ${c}")
  while read -r pseudo owner pct; do
    [ "$owner" = "$c" ] && weighted+=("$((w * pct / 100)) ${pseudo}")
  done <<<"$FEATURE_PASSES"
done

legs=${#weighted[@]}
[ "$legs" -gt "$MAX_LEGS" ] && legs="$MAX_LEGS"
loads=()
members=()
for ((i = 0; i < legs; i++)); do
  loads[i]=0
  members[i]=""
done

# Longest-processing-time greedy: heaviest crate first, into the lightest leg.
while read -r w c; do
  best=0
  for ((i = 1; i < legs; i++)); do
    [ "${loads[i]}" -lt "${loads[best]}" ] && best=$i
  done
  loads[best]=$((loads[best] + w))
  members[best]="${members[best]:+${members[best]} }${c}"
done < <(printf '%s\n' "${weighted[@]}" | sort -k1,1nr -k2,2)

matrix="$(for ((i = 0; i < legs; i++)); do
  # shellcheck disable=SC2086 # split the space-joined crate names on purpose
  printf '%s\t%s\n' "$((i + 1))" "$(printf '%s\n' ${members[i]} | sort | tr '\n' ' ' | sed 's/ $//')"
done | jq -R -s -c --argjson total "$legs" \
  '{include: [split("\n")[] | select(length > 0) | split("\t") | {leg: (.[0] | tonumber), total: $total, crates: .[1]}]}')"

sorted="$(printf '%s\n' "${crates[@]}" | sort | tr '\n' ' ' | sed 's/ $//')"
emit count "${#crates[@]}"
emit crates "$sorted"
emit matrix "$matrix"
emit reason "${#crates[@]} affected crate(s) over ${legs} leg(s)"
emit trusty_common "$TRUSTY_COMMON"
