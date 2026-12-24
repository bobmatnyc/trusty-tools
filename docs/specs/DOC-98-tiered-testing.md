# DOC-98 — Tiered testing

**Status:** Draft
**Subsystem:** test gates (GitHub CI and the gate rows on the build hosts)
**Owner:** owner
**Last-updated:** 2026-12-24
**Spec ID:** `SPEC-TESTTIERS-01~draft` (DOC-98)
**Cross-ref:** [#14170](https://github.com/bobmatnyc/trusty-tools/issues/14170); [test ladder](../reference/test-ladder-baseline.md); [CI gates](../reference/ci-gates.md)

## 1. Tiers {#SPEC-TESTTIERS-01~draft}

**ID:** SPEC-TESTTIERS-01~draft

| Tier | Applies to | Tests that run | May skip |
|---|---|---|---|
| 1 | one PR that changes one crate | the changed crate | tests of all other crates |
| 2 | a combined merge row, on the combined commit | the changed crates and every crate that depends on them | crates outside that set |
| 3 | nightly on `main`, and before every release | the full workspace, fresh build | nothing |

Every tier also requires:

- `fmt`;
- `clippy` on the CI toolchain with `-D warnings`;
- the MSRV check;
- the secret scan;
- every red-then-green proof the issue requires.

`ci.yml` has no secret-scan job. A green `CI gate` does not show that the scan ran.

## 2. Which dependents count

GitHub CI selects all transitive reverse dependents, over normal, dev and build dependencies, with `scripts/select-test-crates.sh`. Rung 4 of the test ladder in `CLAUDE.md` says direct dependents. The two differ. See open question 1.

A GitHub PR run therefore tests the dependents too, including for a one-crate change.

## 3. Reuse of a passing result

This rule applies to gate rows on the build hosts. GitHub CI reuses no results.

A pass of crate C at commit A may stand at commit B only if all of these hold:

1. `scripts/select-test-crates.sh --range A..B` does not list C.
2. The command, features, toolchain, environment and host are equal.
3. The pass at A was complete.

On any doubt, run again. A selector run that exits non-zero is doubt, even if it lists nothing.

A reused result is logged as reused, with the row it came from.

The rule uses the selector, not one hash over the inputs. A hash of crate directories misses the reads across crates that the selector covers, such as one crate's test reading a script or another crate's file.

The selector reads the changed paths and the repository. It does not see:

- the toolchain;
- environment variables and host state;
- the setup of the test checkout, for example a missing `origin` remote.

These stay part of the equality test in item 2.

Known gap: the rule can reuse a `trusty-installer` pass wrongly. See [section 4.1](#41-known-selector-gap).

## 4. GitHub events

| Event | Tests | `CI gate` when the full tests are skipped |
|---|---|---|
| `pull_request`, `merge_group` | affected crates and all their dependents; `trusty-common` lanes when selected | passes: `skipped: runs nightly and on dispatch only` |
| `push` to `main` | no full tests and no affected-crate tests; `trusty-common` lanes unless the change is docs-only | passes, with the same note |
| `schedule` (08:17 UTC) | full workspace shards, doctests, `trusty-common` lanes | red: a skip is not allowed |
| `workflow_dispatch` | the same as `schedule` | red: a skip is not allowed |

`fmt`, `clippy` and the MSRV check run on all four rows. On a docs-only change their Cargo steps are skipped. `schedule` and `workflow_dispatch` run every job in full.

The CI jobs restore the Cargo cache. See open question 2.

A red push to `main` or a red nightly opens or updates the `ci-red-main` issue. A skipped full test job on the nightly does not count as green.

### 4.1 Known selector gap

A new file in `crates/trusty-architect/src/bin`, with no `Cargo.toml` edit, does not select `trusty-installer`. A `trusty-installer` test lists those binaries through `cargo metadata`, but the selector declares only the `trusty-architect` manifest as its input. So a gate row can reuse a `trusty-installer` pass wrongly, and a PR run does not run that test. The nightly run finds the failure.

## 5. Accepted limit

A push to `main` runs no full tests. A break between two merged PRs is found up to 24 hours later, by the nightly at 08:17 UTC.

## 6. Release

A release needs a full run on the exact release commit, started by a manual dispatch. A green push run is not enough. Follow [release-workflow.md, step 4a](../reference/release-workflow.md#release-steps).

## 7. Miss log

A miss is a failure that a later run finds and an earlier tier or reused result did not. The log is the comments on [issue #14170](https://github.com/bobmatnyc/trusty-tools/issues/14170). The owner of the GitHub CI tiers writes each entry.

| Class | Meaning |
|---|---|
| skipped test | the tier did not select the failing test |
| reused result | a reused pass stood where a fresh run fails |
| flaky | the same commit both passes and fails |
| already on main | the failure was on `main` before the change |

Each entry states:

- the date and the run that found the failure;
- the failing test or check;
- the commit and PR that caused it, or "unknown";
- the class;
- the tier that missed it, and for a reused result the source row;
- the rule change, or why none is needed.

A miss tightens the rule. A `skipped test` or `reused result` entry stays open until the selector or this spec covers the case.

## 8. How the criteria are tested

| Criterion | Test |
|---|---|
| Crate selection, all dependents | `scripts/select-test-crates_selftest.sh` |
| PR leg plan; no legs on other events | `scripts/ci-affected-test-plan-selftest.sh` |
| `CI gate` accepts or rejects a skip by event | `scripts/ci-gate-selftest.sh` |
| Red-main verdict for skipped full tests | `scripts/check-ci-helpers-selftest.sh` |
| Publish gate needs a full run on the release commit | `scripts/check-ci-parity-selftest.sh` |

Tests that a changed dependency, test file, flag, lockfile or toolchain forces a fresh row run belong to the row scripts. This repository holds only the selector tests.

### Regression replay

The replays ran the selection only. The test failures come from the historical logs and issues.

| Case | Broken by, fixed by | Failing crate and test | Selector replay | Caught by |
|---|---|---|---|---|
| Dependent crate | [#8075](https://github.com/bobmatnyc/trusty-tools/pull/8075) (`f2af4904da`), [#8118](https://github.com/bobmatnyc/trusty-tools/pull/8118); issue [#8107](https://github.com/bobmatnyc/trusty-tools/issues/8107) | `trusty-code`, a dependent of `trusty-agents-common`: `embedded_agent_skill_pointers_open_with_read_file` | `7f6a667129..7954f5eed6` lists `trusty-code` | tier 1 PR selection |
| No Cargo edge | [#12624](https://github.com/bobmatnyc/trusty-tools/pull/12624) (`f0444a1346`), [#12636](https://github.com/bobmatnyc/trusty-tools/pull/12636); issue [#12633](https://github.com/bobmatnyc/trusty-tools/issues/12633) | `trusty-console`: `the_wire_structs_match_the_source` | `e081f09511..b313b1447a` lists `trusty-console`, through the declared-reader list that [#12649](https://github.com/bobmatnyc/trusty-tools/pull/12649) added after the failure | PR selection, today |
| Two PRs, each green alone | [#12328](https://github.com/bobmatnyc/trusty-tools/pull/12328) (`09c5e53439`) with [#12270](https://github.com/bobmatnyc/trusty-tools/pull/12270) (`bcd69fdf4b`), [#12334](https://github.com/bobmatnyc/trusty-tools/pull/12334) | `trusty-installer`: `architect_binaries_match_src_bin_and_release_yml` | `baf54947f2..10386acbeb` and `6940ac4a4f..29c82574f7` both list `trusty-installer` | only a combined tree or the nightly: neither PR tree had both the test and the new binaries |

## 9. Open questions

1. Dependents: all transitive (GitHub CI) or direct (`CLAUDE.md`, rung 4)?
2. Tier 3 asks for a fresh build. The nightly and dispatched runs restore the Cargo cache. Is that accepted?
3. The selector misses some tests that read files at run time. Then the reuse rule in section 3 can allow a wrong reuse, and a PR run can skip the test. Two known cases:
   - a change under `docs/` or to a root `.md` file selects nothing, but some crate tests read those files;
   - the `trusty-search` test `no_tcp_search_client_9214` reads every crate's source, but a change in another crate does not select `trusty-search`.
