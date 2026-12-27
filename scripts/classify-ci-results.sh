#!/usr/bin/env bash
#
# classify-ci-results.sh — honest verdict for a set of CI job conclusions
# (issue #4179).
#
# Why: `ci.yml`'s "Notify on red main" job asked `contains(needs.*.result,
#   'failure')`. `cancelled` is not `failure`, so a run whose every build and
#   test job was CANCELLED skipped the alarm and the job reported success —
#   the merge commit read verified when nothing had been verified. That is not
#   a rare edge: 19 of 60 sampled push-to-main runs (32%) concluded
#   `cancelled`, because every workflow used `cancel-in-progress: true` on a
#   group keyed to `github.ref`, which on a push is `refs/heads/main` for every
#   merge — so each merge killed the previous merge's verification. Live
#   instance: run 30720348101 (head b4b91af9), four jobs cancelled, notifier
#   green.
#
#   The concurrency change in ci.yml (per-commit group on push) stops the
#   cancellations at the source. This script is the second layer: even when a
#   run IS cancelled for some other reason — a manual cancel, a runner
#   eviction — the verdict it produces refuses to call that green.
#
# What: reads `<job>=<conclusion>` pairs (whitespace- or newline-separated)
#   from $CI_JOB_RESULTS or argv and folds them into ONE verdict:
#
#     conclusion  | class         | contributes
#     ------------|---------------|-------------------------------------------
#     success     | pass          | nothing
#     failure     | red           | verdict=red
#     timed_out   | red           | verdict=red
#     cancelled   | inconclusive  | verdict=inconclusive (unless already red)
#     skipped     | inconclusive  | verdict=inconclusive (unless already red)
#     <anything>  | inconclusive  | verdict=inconclusive (unless already red)
#
#   Precedence is red > inconclusive > green. Only an all-`success` set is
#   green. `timed_out` is accepted even though GitHub's `needs.<job>.result`
#   collapses a timed-out job into `failure` and never emits it: the same
#   mapping is then correct if it is ever fed raw check-run conclusions, where
#   `timed_out` is a real value.
#
#   ONE EXPECTED SKIP (#14170): a push to main does not run the full tests, so
#   `skipped` is a pass for `test`, `test-shard` and `test-doc` when
#   $EVENT_NAME is exactly `push`. On any other event, unset included, it stays
#   inconclusive, and so does any other skipped job.
#
# FEED IT RAW CONCLUSIONS, NEVER A LAUNDERED ONE (#5998). This script can only
#   classify what it is handed, so a caller that hands it an AGGREGATOR job's
#   conclusion has already decided the verdict. `ci.yml`'s `test` job is one:
#   it reads the shard matrix's result and `exit 1`s on anything that is not
#   `success`, so two shards CANCELLED by a newer push to the same concurrency
#   group reached this script as `test=failure` and were folded into red — run
#   32154560958 on 41fee6ac6 filed a false alarm on the `ci-red-main` issue
#   while the superseding run on 2875e1f9d was fully green. The fix is upstream
#   of the mapping: `notify-main-failure` now classifies `test-shard` and
#   `test-doc` directly, so a cancellation arrives as `cancelled` (inconclusive)
#   and a genuine shard failure still arrives as `failure` (red). This is the
#   mirror of #4179, which fixed cancelled-hides-a-failure; both hold only while
#   the conclusions handed in are the jobs' own.
#
# Outputs (stdout, and appended to $GITHUB_OUTPUT when set):
#   verdict=green|red|inconclusive
#   summary=<one-line per-job breakdown>
#
# Exit: 0 always. The verdict is data for the caller; deciding whether to fail
#   the run belongs to the workflow, not here.
#
# Test: scripts/check-ci-helpers-selftest.sh (`classify-ci-results:` cases)
#   asserts the verdict for every conclusion value above, individually and in
#   precedence combinations, the #14170 push-only skip, plus the #5998 pair — the raw superseded-shard set
#   and the laundered one — and the ci.yml wiring that decides which of the two
#   this script is handed.

set -euo pipefail

# classify_one <job> <conclusion> — echoes `pass`, `red`, or `inconclusive`.
classify_one() {
  case "${EVENT_NAME:-}:$1:$2" in
    push:test:skipped | push:test-shard:skipped | push:test-doc:skipped)
      echo "pass, not run on push"
      return
      ;;
  esac
  case "$2" in
    success) echo "pass" ;;
    failure | timed_out) echo "red" ;;
    *) echo "inconclusive" ;;
  esac
}

main() {
  local raw="${CI_JOB_RESULTS:-$*}"

  local verdict="green"
  local summary=""
  local count=0
  local pair job conclusion class

  for pair in $raw; do
    [ -n "$pair" ] || continue
    count=$((count + 1))
    job="${pair%%=*}"
    conclusion="${pair#*=}"
    class="$(classify_one "$job" "$conclusion")"

    case "$class" in
      red) verdict="red" ;;
      inconclusive) [ "$verdict" = "red" ] || verdict="inconclusive" ;;
    esac

    summary="${summary}${summary:+, }${job}: ${conclusion} (${class})"
    echo "  ${job} = ${conclusion} -> ${class}" >&2
  done

  # No inputs at all means the caller could not read the job results. That is
  # not evidence of success — fail closed, same rule as detect-docs-only.sh.
  if [ "$count" -eq 0 ]; then
    verdict="inconclusive"
    summary="no job results supplied"
    echo "classify-ci-results: no inputs — verdict=inconclusive (fail closed)" >&2
  fi

  echo "classify-ci-results: verdict=${verdict}" >&2
  echo "verdict=${verdict}"
  echo "summary=${summary}"
  if [ -n "${GITHUB_OUTPUT:-}" ]; then
    echo "verdict=${verdict}" >>"${GITHUB_OUTPUT}"
    echo "summary=${summary}" >>"${GITHUB_OUTPUT}"
  fi
}

main "$@"
