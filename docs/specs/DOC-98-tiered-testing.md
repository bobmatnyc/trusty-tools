# DOC-98 — Tiered testing

**Status:** Draft
**Subsystem:** test gates (GitHub CI and the gate rows on the build hosts)
**Owner:** owner
**Last-updated:** 2026-12-25
**Spec ID:** `SPEC-TESTTIERS-01~draft` (DOC-98)
**Cross-ref:** [#14170](https://github.com/bobmatnyc/trusty-tools/issues/14170); [test ladder](../reference/test-ladder-baseline.md); [CI gates](../reference/ci-gates.md)

## 1. Tiers {#SPEC-TESTTIERS-01~draft}

**ID:** SPEC-TESTTIERS-01~draft

| Tier | Applies to | Tests that run | May skip |
|---|---|---|---|
| 1 | one PR | GitHub CI: the changed crates and all their transitive dependents. A gate row on a build host, for a one-crate change: the changed crate | GitHub CI: crates outside that set. The gate row: tests of all other crates |
| 2 | a batch of changes, on the combined commit | GitHub CI, once: the changed crates and all their transitive dependents, and the required checks. The remote run of the batch: only what CI does not run | GitHub CI: crates outside that set. The remote run: everything that CI runs |
| 3 | nightly on `main`, and before every release | the full workspace, in a fresh full run (a restored Cargo cache is allowed); before a LARGE release, also the plain workspace run and the additions in [release-workflow.md, "Release lane"](../reference/release-workflow.md#dev-lane-and-release-lane) | nightly: the plain workspace run and those additions. Before a LARGE release: nothing. Before a SMALL release ([section 6](#6-release)): the plain workspace run and those additions, the ignored tests included |

The shards and doctests exclude `trusty-code-gui`, because it needs WebKit2GTK on Linux. Its clippy and tests run in the separate job `trusty-code-gui clippy` of the same run, with a plain `cargo test`.

Every tier also requires:

- `fmt`;
- `clippy` on the CI toolchain with `-D warnings`;
- the MSRV check;
- the secret scan;
- every red-then-green proof the issue requires;
- for a high-risk change, the `#[ignore]` tests that check the changed behaviour ([ignored tests](../reference/test-ladder-baseline.md#ignored-tests), #14240, 2026-12-25).

A docs-only PR is exempt from `fmt`, `clippy` and the MSRV check in tier 1 ([section 4.2](#42-docs-only-prs)). Tiers 2 and 3 have no such exemption.

`ci.yml` has no secret-scan job. A green `CI gate` does not show that the scan ran.

### 1.1 Order in a batch

In a batch (tier 2), a comparison gate between two implementations runs first in the remote run, before the combined CI run starts. A red result stops the batch: no CI run starts (owner order of 2026-12-24, [#14240](https://github.com/bobmatnyc/trusty-tools/issues/14240)). The procedure is in [tm-workflow, "Rollup Merge"](../../content/skills/tm-workflow.md).

In this repository it is the ledger comparison (parity) gate of `trusty-architect` with the Python scripts it ports.

It applies when the change since the merge base touches one of these:

- `crates/trusty-architect/**`;
- a `.py` file under `python/trusty-architect/scripts/`, subfolders included.

The script copies under `crates/trusty-mpm/src/assets/architect/scripts/` are outside this trigger. The trigger counts for changes that start after `scripts/parity_gate_applies.sh` is on `main`.

An unreadable or empty file list counts as yes. When the gate does not apply, the PR text says why.

`scripts/parity_gate_applies.sh <base> <head>` makes this check. It prints `YES` and exits 1, or prints `NO` with the reason and exits 0.

Its tests are `il_parity`, `ledger_fresh`, `dashboard_two_writers` and `ledger_factory_store`. Run them with the gate variable set:

```bash
ARCHITECT_PARITY_GATE=1 \
ARCHITECT_SCRIPTS=<folder with the current scripts> \
TRUSTY_ARCHITECT_DATG_PY=<a datg.py with the act-gap rule> \
cargo test -p trusty-architect --test il_parity --test ledger_fresh \
  --test dashboard_two_writers --test ledger_factory_store \
  --no-fail-fast -- --nocapture
```

- With `ARCHITECT_PARITY_GATE` set, a missing input or a writer with no compared case fails ([#14227](https://github.com/bobmatnyc/trusty-tools/pull/14227)). Without it, a test can skip the comparison and still pass. Such a run, the CI run included, is no evidence for this gate.
- The script copies bundled in this repository differ from the current scripts ([#13518](https://github.com/bobmatnyc/trusty-tools/issues/13518)). They lack the act-gap rule and the rule that a task needs a goal and projects. For this gate they are report-only: a comparison against them neither passes nor fails the gate. The gate runs against the current scripts.
- Green means exit 0 and every wanted comparison line, 13 at the time of writing.

`scripts/test_gate.py` does not plan this gate.

## 2. Which dependents count

GitHub CI selects all transitive reverse dependents, over normal, dev and build dependencies, with `scripts/select-test-crates.sh`. For a batch (tier 2) it tests the same set. The tier `combined` of `test_gate.py` ([section 9](#9-the-test-gate)) still plans these tests and checks for the row. Rung 4 of the test ladder in `CLAUDE.md` still says direct dependents. That text is unchanged for now.

A GitHub PR run therefore tests the dependents too, including for a one-crate change.

## 3. Reuse of a passing result

This rule applies to gate rows on the build hosts. GitHub CI reuses no results.

A pass of crate C at commit A may stand at commit B only if all of these hold:

1. `scripts/select-test-crates.sh --range A..B` does not list C.
2. The command, features, toolchain, environment and host are equal.
3. The pass at A was complete.

The selector runs in a checkout of commit B. On any doubt, run again. A selector run that exits non-zero, or that prints nothing because of an error, is doubt, so the check runs again.

A reused result is logged as reused, with the row it came from.

The rule uses the selector, not one hash over the inputs. A hash of crate directories misses the reads across crates that the selector covers, such as one crate's test reading a script or another crate's file.

The selector reads the changed paths and the repository. It does not see:

- the toolchain;
- environment variables and host state;
- the setup of the test checkout, for example a missing `origin` remote.

These stay part of the equality test in item 2.

The passes of two crates have a stricter rule, because their tests scan the real tree. The selector does not cover these scans; the nightly does. The rule holds even when the selector does not list the crate.

- A `trusty-search` pass is never reused across a source change in another crate. Its test `no_tcp_search_client_9214` scans the sources of all crates.
- A `trusty-sld-lint` pass is never reused across a source change in another crate or a change under `docs/specs/`. Its tests `lints_real_tree_clean_default_mode` and `gap_report_runs_on_real_tree` scan both.

[Section 4.1](#41-closed-selector-gaps) lists the selector gaps that are closed, and what remains.

## 4. GitHub events

| Event | Tests | `CI gate` when the full tests are skipped |
|---|---|---|
| `pull_request`, `merge_group` | affected crates and all their dependents; `trusty-common` lanes when selected | passes: `skipped: no full tests on <event>; they run nightly and on dispatch` |
| `push` to `main` | no full tests and no affected-crate tests; `trusty-common` lanes unless the change is docs-only | passes, with the same note |
| `schedule` (08:17 UTC) | full workspace shards, doctests, `trusty-common` lanes | red: a skip is not allowed |
| `workflow_dispatch` | the same as `schedule` | red: a skip is not allowed |

`fmt`, `clippy` and the MSRV check run on all four rows. On a docs-only change their Cargo steps are skipped. `schedule` and `workflow_dispatch` run in full, with these exceptions:

- The affected-crate legs do not run. The full shards replace them.
- The job `Per-PR changelog fragment` does nothing on `schedule` and on a dispatch on `main`, because it compares a branch with `main`. On a dispatch on another ref whose commit `main` already contains, it skips only the two gates that need a diff.
- The red-main notifier does not run on a dispatch.

The nightly and dispatched runs may restore the Cargo cache. Such a run counts as the fresh full run of tier 3, because it reuses build output and no test result.

A red push to `main` or a red nightly opens or updates the `ci-red-main` issue. A skipped full test job on the nightly does not count as green.

### 4.1 Closed selector gaps

[#14170](https://github.com/bobmatnyc/trusty-tools/issues/14170) closed these gaps. `scripts/select-test-crates_selftest.sh` proves each one.

A `trusty-installer` test, `architect_binaries_match_src_bin_and_release_yml`, lists the binaries of `trusty-architect` through `cargo metadata`. The selector declared only the `trusty-architect` manifest as its input, so a new file in `crates/trusty-architect/src/bin` did not select `trusty-installer`. Now any file added, edited, deleted or renamed under that directory selects it.

Five documents are read by crate tests at run time, and a change to one selected nothing. Now each document selects the crate that reads it:

| Document | Crate | Test |
|---|---|---|
| `docs/reference/guard-policies.md` | `trusty-mpm` | `policy_doc_matches_table` |
| root `CLAUDE.md` | `trusty-mpm` | `this_repos_claude_md_carries_the_build_and_test_rules` |
| `docs/specs/SPEC-PMINSTR-01-p1-p2-instruction-restructure.md` | `trusty-mpm` | `the_docs_name_every_safety_core_member` |
| `docs/specs/DOC-82-portfolio-intent-ledger-dashboard.md` | `trusty-architect` | `doc82_names_the_dashboard_methods_with_the_mpm_prefix` |
| `docs/specs/DOC-74-secrets-integration.md` | `trusty-secrets` | `granted_docs_drop_the_pipe_limit` |

Two rules selected every crate without need. Both are narrower now, and the selector prints the reason of each on stderr:

- **Member versions in `Cargo.lock`.** A change selects only the changed members and their dependents when the two sides differ in nothing but the `version` of workspace members, including that version in dependency lists. Any other difference still selects every crate: an external package, a dependency set, the lock format, a member added or removed, or a comment alone. So does a side that is absent or cannot be parsed, and a `python3` older than 3.11.
- **`assistants-app-native/`.** No crate source, build script or manifest names the Swift app, so its files select no crate. One Python test of `trusty-assistants`, `test_session_parity.py`, imports `assistants-app-native/NativeSession`; a change there selects `trusty-assistants`. A file that names a launchd label still selects `trusty-common`.

`scripts/ci-crate-relevance.sh` did not change. It still counts every `Cargo.lock` change as relevant, so the `trusty-code-gui` job runs for one.

### 4.2 Docs-only PRs

A PR that changes only documents runs no crate tests in GitHub CI. Its `fmt`, `clippy` and MSRV jobs report green without running the check. `ci.yml` classifies it as docs-only and does not ask the selector for crates; it only checks that every path has a rule ([section 4.3](#43-unclassified-paths)). The nightly covers such a PR. A break found that way goes into the [miss log](#7-miss-log). The second such miss reopens this decision.

### 4.3 Unclassified paths

A changed path that no selector rule knows is held ([#14240](https://github.com/bobmatnyc/trusty-tools/issues/14240)). Someone investigates it before any costly run. The path is never skipped and never green.

- The selector prints no crate, names each such path on stderr and exits 10. The other changed paths do not matter.
- In GitHub CI the plan job fails, no test leg or `trusty-common` lane starts, and `CI gate` is red.
- `test_gate.py plan` holds the tiers `pr` and `combined` with exit 5. The tier `full` does not depend on the selection, so it is not held. In every tier `impact.unclassified_paths` lists the paths.

A docs-only PR ([section 4.2](#42-docs-only-prs)) is held in the same way. An example is a `README.md` in a directory under `crates/` that holds no crate. GitHub CI only checks its paths (`--classify-only`) and still selects no crate. If this check gives no answer, the plan job fails.

To release a hold, find what reads the path, for example with `git grep`. Then add a rule to `scripts/select-test-crates.sh` and a case to its selftest, and plan again. A rule names the crates that read the path, every crate, or none.

Both sides of a rename and the path of a deleted file are classified too. Rules match names, so a rule for a former directory or a removed crate releases the hold. This also covers a changelog or README that a removed crate leaves behind. While such a file is still in `crates/<name>/` without a `Cargo.toml`, cargo cannot read the workspace. So first delete the file, or exclude its directory in the root `Cargo.toml`; then add the rule. It can be removed when no range under test contains the deletion.

A failure that is not about one path still selects every crate: an unreadable `Cargo.lock`, no `python3`, a failed `git grep` or `cargo metadata`. The selftest fails when a tracked path has no rule. The nightly is unchanged.

## 5. Accepted limit

A push to `main` runs no full tests. A break between two merged PRs is found up to 24 hours later, by the nightly at 08:17 UTC. A nightly that never starts raises no alarm.

## 6. Release

A release needs a full run on the exact release commit, started by a manual dispatch. A green push run is not enough. For a SMALL release, as [release-workflow.md, "Release scale"](../reference/release-workflow.md#release-scale-small-or-large) defines it, complete green CI at the exact release commit counts as the regression run. No separate full regression is required. A one-package patch release that the table there classes as LARGE is LARGE ([#14240](https://github.com/bobmatnyc/trusty-tools/issues/14240), 2026-12-25). For a LARGE release, the plain `cargo test --workspace --no-fail-fast` run is required too; the full CI run is additional ([#14240](https://github.com/bobmatnyc/trusty-tools/issues/14240), 2026-12-24). Follow [release-workflow.md, step 4a](../reference/release-workflow.md#release-steps).

The [full set of ignored tests](../reference/test-ladder-baseline.md#ignored-tests) runs on the release commit before a LARGE release only. For a SMALL release the ignored tests need not run, and the release notes list that crate's ignored tests that did not run. The SMALL rule and the meaning of "full set" are the Architect's reading of the owner's answers, not the owner's words.

An internal TestFlight build is not a publish and needs no regression run ([#14240](https://github.com/bobmatnyc/trusty-tools/issues/14240), 2026-12-25).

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
| The test gate plans and refuses as section 9 says | `scripts/test_gate_selftest.sh` |

Tests that a changed dependency, test file, flag, lockfile or toolchain forces a fresh row run belong to the row scripts. This repository holds only the selector tests.

### Regression replay

The replays ran the selection only. The test failures come from the historical logs and issues.

| Case | Broken by, fixed by | Failing crate and test | Selector replay | Caught by |
|---|---|---|---|---|
| Dependent crate | [#8075](https://github.com/bobmatnyc/trusty-tools/pull/8075) (`f2af4904da`), [#8118](https://github.com/bobmatnyc/trusty-tools/pull/8118); issue [#8107](https://github.com/bobmatnyc/trusty-tools/issues/8107) | `trusty-code`, a dependent of `trusty-agents-common`: `embedded_agent_skill_pointers_open_with_read_file` | `7f6a667129..7954f5eed6` lists `trusty-code` | tier 1 PR selection |
| No Cargo edge | [#12624](https://github.com/bobmatnyc/trusty-tools/pull/12624) (`f0444a1346`), [#12636](https://github.com/bobmatnyc/trusty-tools/pull/12636); issue [#12633](https://github.com/bobmatnyc/trusty-tools/issues/12633) | `trusty-console`: `the_wire_structs_match_the_source` | `e081f09511..b313b1447a` lists `trusty-console`, through the declared-reader list that [#12649](https://github.com/bobmatnyc/trusty-tools/pull/12649) added after the failure | PR selection, today |
| Two PRs, each green alone | [#12328](https://github.com/bobmatnyc/trusty-tools/pull/12328) (`09c5e53439`) with [#12270](https://github.com/bobmatnyc/trusty-tools/pull/12270) (`bcd69fdf4b`), [#12334](https://github.com/bobmatnyc/trusty-tools/pull/12334) | `trusty-installer`: `architect_binaries_match_src_bin_and_release_yml` | `baf54947f2..10386acbeb` and `6940ac4a4f..29c82574f7` both list `trusty-installer` | only a combined tree or the nightly: neither PR tree had both the test and the new binaries |

## 9. The test gate

`scripts/test_gate.py` turns the tier rules into one plan and one verdict ([#14204](https://github.com/bobmatnyc/trusty-tools/issues/14204)). It runs no check. GitHub CI does not call it yet; `ci.yml` runs only its selftest.

```bash
python3 scripts/test_gate.py plan --repo <checkout> --base <sha> --head <sha> --tier pr|combined|full --out plan.json
python3 scripts/test_gate.py verify --plan plan.json --results results.json --out verdict.json
```

Two options of `plan` can be repeated:

- `--proof <red-commit> <test> <command>` declares a red-then-green proof. The verdict shows the number of declared proofs.
- `--reuse-from <sha>` names a commit, besides the base, whose crate results the row may reuse.

**Plan.** The checkout must be clean and at the head commit, and the base must be an ancestor of the head. The gate may come from another checkout, but its selector files must equal those of the tree under test; otherwise the plan is held with exit 5 and names them. A changed path that no selector rule knows holds the tiers `pr` and `combined` in the same way ([section 4.3](#43-unclassified-paths)). Git settings of the user and the repository do not change the plan. A file hidden from `git status` (assume-unchanged, skip-worktree) also holds the plan. The crate scope comes from `scripts/select-test-crates.sh`. The toolchains, and the clippy and MSRV commands, come from `ci.yml` in the tree under test. The same inputs give the same bytes.

The `env` of a check holds the variables that its `ci.yml` step sets and that change which code is built or which tests run: `SKIP_UI_BUILD`, `TRUSTY_OKF_REQUIRE_SANDBOX` and `CI`. An empty `CI` equals an unset one. Variables that change only output, speed, debug info, credentials, a host path or a git transfer timeout are listed with their reasons in `inputs.env_not_compared`. A result does not owe them and they are not compared, with two exceptions: `RUSTC_WRAPPER` must be `sccache`, and `RUSTUP_TOOLCHAIN` must not contradict the toolchain unless the command has a `+toolchain`. A variable of the step on neither list, or a value the gate cannot read, holds the plan with exit 5. Any other variable in a result makes it stale.

When every crate is selected, `impact.wide_paths` names the paths that cause it. `selector.notes` holds the reasons the selector gives for its rules, and `selector.warnings` its detection failures. To ask about `Cargo.lock` alone, the gate passes the two commits with `--lock-range`.

Each entry in `checks` has `id`, `command`, `toolchain`, `env`, `scope`, `reason`, `required` and `accepts`. In every tier the plan requires what `ci.yml` requires of the checks it covers:

- the extra commands of the clippy and MSRV jobs;
- the test feature passes of each selected crate, and the coverage lanes when `trusty-common` is selected;
- the clippy and tests of `trusty-code-gui`, when `scripts/ci-crate-relevance.sh` or the selector names it.

One case has checks that are not required: a docs-only change in the `pr` tier. As in `ci.yml`, only the secret scan is then required, and there are no crate tests. The `combined` and `full` tiers have no such exemption. A planned check that ran red fails the verdict, required or not.

**Results.** One JSON file per row: `schema` (`row-results/0` or `/1`, with any prefix), `host` and a list `steps`. Each step has `step`, `command`, `toolchain`, `env`, `tested_commit`, `tested_tree`, `merged_main`, `rc`, `start`, `end`, `passed`, `failed`, `ignored`, `failing`, `fresh`, `reused_from` and `log_out`. The secret scan is a step of `kind` `secret-scan`. Its `log_out` is the scan report and `sha256` is the digest of that file; `end` and `toolchain` may be null. The report must have one line `range: <base>..<head>`, with the full head sha and at least 10 digits of the base, exactly one result line, `result: PASS`, and exactly one line of the scan tool that starts with `PASS:`. Without the tool line the scan is missing. A line that reports a failure, a leak, a nonzero exit or another head, base or commit refuses it. The path on the `worktree` line, `0 failed` and `no error found` do not count as a failure. An optional `check` holds the plan id. A step with that id that is red on the planned tree fails the check, with any command, environment or toolchain and also beside a green step. A green step with that id and another command is stale. An optional `per_crate` holds counts per crate; a failure there makes the step red. A row whose own `verdict` is not `GREEN` while none of its steps is red fails.

**What counts.** A result counts only when its tested commit and tree equal those of the check. A step that ran merged with a newer `main` is stale; to accept it, plan that merge commit. Toolchain `1.94` accepts any `1.94.x`. `stable` accepts any release from the clippy toolchain on. Only these other commands are accepted:

| Rule | Check | Accepted command |
|---|---|---|
| `same-command` | any | the same options in another order, with or without `--locked` |
| `fmt-at-virtual-root` | `fmt` | `cargo fmt --check`, while every path dependency is a workspace member |
| `wider-package-set` | `clippy`, `msrv`, `test:workspace` | the same command without `--exclude trusty-code-gui` |
| `leaf-crate-in-workspace` | clippy of `trusty-code-gui`; its tests in the `full` tier | the workspace command. The tests also need `per_crate` counts for the crate |
| `reports-every-failure` | tests of `trusty-code-gui` | the same command with `--no-fail-fast` |
| `scan-evidence` | `secret-scan` | any scan whose report meets the rules above |

A workspace test run does not stand for a per-crate test check, because it unifies features across crates.

**Reuse.** The gate checks the evidence of [section 3](#3-reuse-of-a-passing-result) and does not decide the reuse. For the base and each `--reuse-from` commit, the plan records the tree, the changed paths and the selector's crates up to the head; evidence that differs is refused. `reused_from` holds `row`, `log`, `commit`, `tree`, `merged_main`, `fresh`, `reused_from`, `command`, `toolchain`, `env`, `host`, `rc`, `verdict`, `passed`, `failed`, `failing`, `changed_paths` and `selector` (`range`, `rc`, `crates`, `stderr`). A line of that `stderr` that is not a selector note refuses the evidence. The source must be a fresh green run on its own commit, without a merged `main`. `tested_commit` and `tested_tree` of the step name the source commit and tree; `commit` and `tree` name the planned head. The `full` tier accepts no reused result.

**Verdict.** The verdict file has the state, scope, reason, source (fresh or reused), counts, log and times of each check, and lists the steps the plan does not know in `extra_steps`. When several apply, the first of 5, 1, 4, 3 decides.

| Exit | State | Meaning |
|---|---|---|
| 0 | pass | every required check has a counting pass |
| 1 | failed | a planned check is red, a report contradicts its pass, or no test ran where tests are expected |
| 2 | none | wrong command line |
| 3 | missing | a required check has no accepted result, or its evidence is incomplete |
| 4 | stale | the result is for another commit, tree, command, toolchain or environment, or its reuse is refused |
| 5 | unknown | the impact is unknown, or the plan or results cannot be read |

**Known limits.**

- Only `#[test]` and `#[<path>::test]` attributes count as tests. A crate whose only tests use another macro, such as `#[rstest]`, is not expected to run tests, so zero tests pass there.
- `stable` is not tied to one release. The label `stable` and any release from the clippy toolchain on are accepted.
- Under bash 3 the selector selects every crate, so the plan is wider than under bash 4.
- A red step that the plan does not know, and that names no planned check, is shown and does not decide, also when it is a workspace test run.
- `base` and `head` at the top of a results file are not compared with the plan. The tested commit and tree of each step are.
- The gate trusts the counts and exit codes of a results file. It opens the scan report and no other log.
- The plan covers the `fmt`, `clippy`, `msrv`, `code-gui`, affected-test and `trusty-common` jobs. The other `ci.yml` jobs are outside it.
- The CI gate still enforces the jobs outside the tiers, and the test gate does not plan them: rustdoc links, the `trusty-search` daemon smoke test, public-leaks and the changelog fragment. The UI checks also run outside the plan, but the CI gate does not wait for them.
- Host needs are not checked. Some feature passes need Linux with bubblewrap, and `trusty-code-gui` needs WebKit2GTK.
