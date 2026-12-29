# Rust Test Ladder — Change Classes, Gate Commands, Baseline-Failure Protocol

> This file is the authoritative answer to "how much testing does this change
> need" for this repo. [`CLAUDE.md`](../../CLAUDE.md) keeps the change-class
> table and the headline rule — run the smallest deterministic gate covering
> the change's blast radius, and scope down but never scope away — and points
> here for the per-rung command table, the stage model, and baseline-failure
> triage (#7423, #7681).

The baseline-failure protocol (establish whose red it is, fix if branch-caused,
hand a pre-existing red to `tm-ticketing` for its disposition, and the literal
report string) lives in `tm-workflow`. It is **not** restated here. What follows is only what that generic version cannot carry.

## Which Rung a Change Lands On

Risk labels map onto the rungs (1–2 Low, 3–4 Normal, 5–6 High).

| # | Change class | Risk | PR gate, in short |
|---|---|---|---|
| 1 | Docs, comments, changelog fragments only | Low | Doc gates only (`check_sld.sh`, `check_test_pointers.sh`, plus doc-numbers / line-cap if touched), plus `scripts/member-gate-lints.sh --rung 1` (the static CI-only scans). No Cargo test by default. |
| 2 | Test-only stabilization — flake fix, fixture, test harness | Low | `fmt --check` + `test -p <crate> --no-fail-fast`, with the flake re-run ~10×, plus `scripts/member-gate-lints.sh --rung 2` |
| 3 | Localized behavior inside one crate | Normal | `fmt --check` + `check` + `clippy` + `test --no-fail-fast`, all `-p <crate>`, plus one regression test that provably failed before, plus doc gates if a doc comment changed (`check_line_cap.sh`, `check_changelog_fragment.sh`, `check_test_pointers.sh`), plus `scripts/member-gate-lints.sh --rung 3` (adds the rustdoc broken-link ratchet and the trusty-okf boundary; rungs 4–6 pass their own number) |
| 4 | **Cross-crate change** — public API or shared library (`trusty-common`, `trusty-embedderd`, …) | Normal → High | Rung 3 on the library, then `check --workspace` + `test -p <consumer> --no-fail-fast` for **each direct dependent** |
| 5 | Cross-crate contract, persistence, security, process lifecycle, **release tooling** | High | Rung 4, plus the [ignored tests](#ignored-tests) that check the changed behaviour, failure-path/concurrency tests, and a `code-critic` round |
| 6 | **UI / API surface** — Svelte UIs, MCP tool schemas, HTTP routes | High | Rung 3 or 4 for the Rust side, plus the UI package's own test/build and one binary smoke run — with direct UI/API evidence, not just crate tests |

- Required tests stay in the implementation PR. Name the rung and paste its
  command in the PR body.
- 🟡 **`scripts/select-test-crates.sh` computes the rung-3/4 crate list
  mechanically** instead of by judgment — it maps a changed-file set to its
  owning crate(s) and each owner's reverse-dependency closure
  (`scripts/select-test-crates.sh --cargo-args` prints `-p a -p b ...` ready to
  paste after `cargo test`/`cargo check`). CI's PR job
  `Rust tests (affected crates)` runs the same selection
  ([ci-gates.md](ci-gates.md)).
- Test tiers and result reuse: [DOC-98](../specs/DOC-98-tiered-testing.md).
- 🔴 **`cargo test --workspace` is not the default inner-loop proof for a
  localized change** — it belongs at the publish boundary; no PR and no
  ordinary batch owes one to merge (#14240,
  [test-scope.md](../../content/skills/tm-workflow/references/test-scope.md)).
- 🔴 **Scope down, never scope away.** A lower rung is a claim about blast radius
  you must be able to prove. Never licence to make a red gate green by deleting,
  `#[ignore]`-ing, `cfg`-gating, `--exclude`-ing, or `--lib`-narrowing coverage.
- **Declared demo/POC work** — declared on the issue or brief, cited in the PR
  body — ships a smoke run plus the core happy path, and records deferred
  coverage as `#[ignore = "intent(demo): <what is owed>"]`. Markers may appear
  only under paths in `scripts/demo-intention-paths.txt`
  (`scripts/check_demo_intentions.sh`); the ignored-test ratchet does not count
  them. An intention is not coverage, never applies to production code, and
  never replaces a failing test; promotion converts every one
  (`git grep -n 'intent(demo):' -- <promoted paths>`). Rule:
  `content/skills/tm-workflow/references/completion-standard.md`, "Demo and POC
  Work".

### The CI-only script checks run in the member gate (#12452, #12542)

Thirteen script checks run in CI and nowhere else, so a rollup member, which
has no PR, reached the rollup without them (#12448, #12538, #12540).
`scripts/member-gate-lints.sh --rung <N>` runs them locally. Run it before a
member head is offered to a rollup, and before any PR push. Every failure fails
the gate; none is a warning. The check list, the CI step each mirrors, and its
scope: [ci-gates.md](ci-gates.md#running-cis-script-checks-locally-12542).

The static scans run at every rung, as CI runs them on every change set. The
two checks that build start at rung 3: the rustdoc ratchet (`cargo doc
--workspace` once per feature lane; it has no per-crate mode, see
[ci-scripts.md](ci-scripts.md)) and the trusty-okf boundary (`cargo check -p
trusty-okf`). Self-test: `scripts/member-gate-lints_selftest.sh`.

## Per-Rung Gate Commands

Run the smallest deterministic gate that covers the change's blast radius. Paste
the command you actually ran into the PR body so a reviewer can see which rung
was exercised.

| # | Development proof | PR gate — the command to run | Hardening / release gate |
|---|---|---|---|
| 1 | Read the rendered file | `bash scripts/check_sld.sh` && `bash scripts/check_test_pointers.sh` (plus `check_doc_numbers.sh` / `check_line_cap.sh` if those surfaces were touched). No Cargo test by default. | CI required checks only |
| 2 | Fail-before / pass-after, repeated: `cargo test -p <crate> <test> -- --exact --nocapture` run ~10× | `bash scripts/check_test_pointers.sh` && `cargo fmt` && `cargo fmt --check` && `cargo test -p <crate> --no-fail-fast`; add `-- --test-threads=1` when the flake is isolation-shaped; add `RUST_LOG=warn` once, up front, for any target that spawns a binary and asserts on its stderr | `cargo test --workspace` at release |
| 3 | One targeted regression test that provably fails before the change | `bash scripts/check_test_pointers.sh` && `cargo fmt` && `cargo fmt --check` && `cargo check -p <crate>` && `cargo clippy -p <crate> -- -D warnings` && `cargo test -p <crate> --no-fail-fast`; add `cargo doc -p <crate> --no-deps` when a doc comment changed or an import was dropped; add `RUST_LOG=warn` once, up front, for any target that spawns a binary and asserts on its stderr | `cargo test --workspace` at release |
| 4 | Targeted regression plus `cargo test -p <lib>` | rung 3 for the library, then `SKIP_UI_BUILD=1 cargo check --workspace` && `cargo test -p <consumer> --no-fail-fast` for **each direct dependent**; add `bash scripts/check_agent_assets.sh` (and `--update` when a deliberately-forked tcode agent's shared source changed) for any change under `content/agents/` | `cargo test --workspace` && `cargo clippy --workspace --all-targets -- -D warnings` at release |
| 5 | Targeted plus failure-path and concurrency tests | rung 4, plus the [ignored tests](#ignored-tests) that check the changed behaviour (`cargo test -p <crate> <test> --no-fail-fast -- --include-ignored`), plus an adversarial review round (`code-critic`) | full workspace, the full set of ignored tests, `cargo audit`, and for release tooling `scripts/check-publish-ready.sh <crate>` && `scripts/preflight-publish.sh <crate>` |
| 6 | Rust crate tests **plus** direct UI/API evidence (curl the route, call the MCP tool, load the page) | rung 3 or 4 for the Rust side, plus `pnpm -C crates/<crate>/ui test` (where the package defines one; otherwise `… build`) and one smoke run of the binary, plus the [ignored tests](#ignored-tests) that check the changed behaviour | full product/e2e gate plus the full set of ignored tests |

`cargo test --workspace` is absent from rungs 1–3 on purpose; "scope down, never
scope away" above is what constrains picking a lower rung.

🔴 **Editing `crates/trusty-console/ui*/index.html` owes the crate's
`*_ui_mount` tests, in addition to rung 6's other gates** —
`cargo test -p trusty-console --test '*_ui_mount'` (`analyze_ui_mount.rs`,
`memory_ui_mount.rs`, `search_ui_mount.rs`). These pin the served shell's
`<title>` and asset references; an `index.html` edit that misses them can pass
every other UI gate green and still fail here (#7593).

A rung chooses the local gates in the dev lane. Releases follow the
SMALL/LARGE release-scale rule instead, in
[release-workflow.md](release-workflow.md#dev-lane-and-release-lane).

### Every rung carries `--no-fail-fast`, and the reason is not politeness

Cargo runs each test target as its own binary and, by default, stops issuing
further targets as soon as one target reports a failing test. It does not run
every target and report the aggregate. A single failing `--lib` test therefore
zeroes out every integration target behind it, and the invocation exits having
covered far less than its counts suggest.

Worked example, on a two-target project whose `--lib` target fails:

```
$ cargo test                      # only the --lib target ran
test result: FAILED. 0 passed; 1 failed; 0 ignored
error: test failed, to rerun pass `--lib`

$ cargo test --no-fail-fast       # the integration target ran as well
test result: FAILED. 0 passed; 1 failed; 0 ignored
error: test failed, to rerun pass `--lib`
test result: ok. 1 passed; 0 failed; 0 ignored
```

This is not hypothetical here. The #5324 implementer found
`--test tm_hook_pm_guard` — the regression test that fix depends on — had never
executed once across a full session of `cargo test -p trusty-mpm` runs, because
the `--lib` target kept failing first; `--no-fail-fast` ran all 46 targets
green. It recurred on PR #5904, where the `execute_doctor_against_test_daemon`
timing flake masked 49 other targets. `bench_stale_assets_for_many` and the
`tm_hook_pm_guard` family (#5914) supply the same trigger.

It also changes what a pasted count proves. `5280 passed; 0 failed` from a run
WITHOUT the flag is evidence about the targets that ran, not about the crate —
so name the flag beside the counts, or a reviewer cannot tell the two apart.

### `#[serial]` does not serialize under nextest

CI's `test-shard` job runs `cargo nextest run --workspace`, and nextest gives
every test its own process. `serial_test`'s `#[serial]` is an in-process lock,
so it serializes nothing there. Measured 2026-08-27: two `#[serial]` tests
sharing a key interleaved across two pids under nextest
(`one ENTER` / `two ENTER` / `two EXIT` / `one EXIT`) and ran strictly one after
the other in a single pid under `cargo test`.

The `$HOME` isolation PR #4120 established is not the casualty #4162 predicted.
A `set_var("HOME")` is process-local, so process-per-test isolation is strictly
STRONGER than the in-process lock for env state — measured, the sibling test
read the real `$HOME` while the mutating test held its own redirect, and it
cannot observe the redirect at all. Running the `$HOME`-touching targets
(`session_manager_mvp`, `local_spawn`) under both runners added no entry to the
real `~/.claude.json`: 2828 projects before and after, both times.

What DOES lapse is any `#[serial]` guarding a resource shared ACROSS processes —
a fixed path, a fixed port, one real file. Guard those with
`#[serial_test::file_serial]`, which takes a filesystem lock and needs
serial_test's `file_locks` feature; `#[serial]` and `#[file_serial]` lock
independently, so a resource must pick one and use it everywhere. And keep
redirecting `$HOME` per test: the redirect is what keeps a test out of the
operator's real config, and always was — `#[serial]` never did that job.

### `-p <crate>` is only a gate when the crate's default features compile the code

Every `-p <crate>` cell above assumes the crate's default feature set compiles
what you changed. `trusty-common` declares `default = []` and gates 25+ modules,
so `cargo test -p trusty-common` used to run 328 of the crate's ~2062 tests and
exit 0 — a green that covered neither `memory_core` (the memory engine, then in
trusty-common) nor `uds` nor `sld`, and held even when a `memory_core` file did
not compile (#4901; PR #4899 shipped on
that green). Since #4901 that form is a `compile_error!` instead. Substitute
these wherever a rung says `cargo test -p trusty-common`:

| What you changed | Command |
|---|---|
| the memory engine (`trusty-common`'s `memory_core` until #9271) | `cargo test -p trusty-memory --no-fail-fast` — the engine is `crates/trusty-memory/src/engine/` now, and trusty-common's `memory-core` feature is a no-op |
| any other gated module | `cargo test -p trusty-common --features <feature>` |
| only unconditional modules | `cargo test -p trusty-common --features unconditional-only` |
| the whole crate (every test, once) | `./scripts/test_trusty_common_lanes.sh` — runs each coverage lane in `[package.metadata.trusty-test-coverage]` with `--no-fail-fast`; CI's `trusty-common coverage lanes` job runs the same command. Name lanes to run a subset: `./scripts/test_trusty_common_lanes.sh core` |

The same shape exists wherever a non-default feature gates real code —
`trusty-common`'s `codex-config` is enabled by no crate in the workspace, so even
`cargo clippy --workspace` never compiles it and CI lints it in a dedicated step
(#5264). Before reading a crate-scoped green as a gate, check whether the module
you edited is behind a `#[cfg(feature = …)]` the command did not enable.

### Why `check_test_pointers.sh` and mutating `cargo fmt` run first

`scripts/check_test_pointers.sh` catches a dangling `Test:` doc-comment
pointer in seconds, with no build — cheap enough to run at rung 1 too, for any
change that edits a doc comment without touching behavior. Run it, and the
mutating `cargo fmt`, before
`cargo check`/`clippy`/`test` — not after — so `cargo fmt --check` CONFIRMS a
tree the mutating pass already formatted instead of DISCOVERING formatting
drift only after a full build/test run has already paid for itself. Same root
cause across #7671, #7674, #7678, #7688: `fmt --check` failing at the end of a
gate chain that had already run the expensive steps.

The lint reads untracked-but-not-ignored `.rs` files for both the citations and
the `fn`/`mod` names they resolve against (#7804), so a new test module needs no
`git add` before its pointers resolve. A pointer written as prose ("Test:
covered by `foo_test` below") is checked too (#7710): its backtick spans resolve
against every identifier in the crate's non-comment code, and one naming
nothing there is reported as a dangling prose pointer.

### A stderr-asserting test needs `RUST_LOG=warn` to match CI

`.github/workflows/ci.yml` exports `RUST_LOG=warn` workspace-wide; a local
shell commonly exports `info` or nothing. A test target that spawns a child
binary and asserts on its stderr output reads a different log level in each
environment, so it can pass locally and fail on every `main` run for the same
commit. Run it once under `RUST_LOG=warn` locally before trusting a local
green. Evidence: #7641 was green locally and red on `main` for two days before
the level mismatch was found.

### A doc-comment or import edit owes `cargo doc -p <crate> --no-deps`

None of `cargo fmt`, `check`, `clippy`, or `test` resolves an intra-doc link
target — only `cargo doc` does. `trusty-mpm` denies broken intra-doc links at
the crate root (`crates/trusty-mpm/src/lib.rs:25`,
`#![deny(rustdoc::broken_intra_doc_links)]`), so a PR that edits a doc comment
or drops an import can pass every other rung-3 gate and still fail
`cargo doc`. Two links broke this way in `crates/trusty-mpm/src/bin/tm/commands/guided.rs`
(merged as 3dbf64d77), reddening the non-required `Rustdoc intra-doc links`
job on every PR built off `main` until fixed. Also flagged on #7351.

### The `tests_behavior_*` modules run through the `tm` bin target

`tests_behavior_*` under `crates/trusty-mpm/src/bin/tm/` are modules of the
`tm` bin target, not standalone integration-test binaries: run them as
`cargo test -p trusty-mpm --bin tm <fn>`, never `cargo test -p trusty-mpm
--test <stem> <fn>`. A `--test '*' <name>` filter against them silently
matches zero tests and exits 0 — the #4307 class of a green run that proved
nothing.

### A `--test` selector does not build the crate's examples (#7951)

`cargo test --test <stem>` builds that one target. A fixture binary living in
`examples/` is therefore whatever copy was compiled last: `cargo test -p
<crate>` builds examples, the `--test` selector does not, so a source change to
the fixture is invisible — a wrong-reason failure or a silent false green.
`crates/trusty-code/tests/mcp_loader_e2e.rs` ran against a stale
`examples/mcp_fixture_server` this way; its `fixture_binary()` now runs `cargo
build --example` into the running test's own target dir and profile before use.
A test that shells out to an example fixture owes the same rebuild.

### A `--path`-included module filters by module path, not source basename (#7866)

`crates/trusty-mpm/src/test_support.rs` pulls in `test_tmux_session.rs` via
`#[path = "test_tmux_session.rs"] pub(crate) mod tmux_session;`, so the
compiled path is `test_support::tmux_session` — the source file's basename
never appears in any test name. `cargo test -p trusty-mpm --lib
test_tmux_session` filters against a path that does not exist and returns `0
passed; 0 failed; 7361 filtered out`: green, same #4307 class as the
`tests_behavior_*` case above, nothing ran. The working invocation filters on
the module name instead: `cargo test -p trusty-mpm --lib tmux_session`.

## The Three Stages in Cargo Terms

`Skill(skill="tm-workflow")` ("Test Scope Widens by Stage") sets the framework
rule for every project: developing runs the tests covering the new or changed
code only, merging runs the full test files that changed, publishing runs the
full corpus. This is what each stage is in this workspace.

| Stage | Cargo scope | Command |
|---|---|---|
| Developing | the changed code's own tests | `cargo test -p <crate> <test-or-module> -- --exact --nocapture` |
| Merging | every crate whose test files the diff changed | `cargo test -p <crate>` for each, alongside the `fmt`/`check`/`clippy` gates the rung calls for |
| Publishing | the workspace | `cargo test --workspace` && `cargo clippy --workspace --all-targets -- -D warnings`, plus `cargo audit`, the publish preflight scripts and, for a LARGE release, the full set of [ignored tests](#ignored-tests) |

**Why merging is `-p <crate>` and not a per-file run.** Cargo has no "run this
file" unit. A `#[cfg(test)] mod tests` compiles into its crate's test binary, and
an integration test under `crates/<crate>/tests/` is its own binary but is still
only addressable through its crate. `cargo test -p <crate>` is the smallest run
that contains every test file the diff touched, so for this workspace it **is**
the merge scope rather than an over-run of it.

## How the Three Stages Compose With the Six Rungs

Two axes, both binding. The rung says how much rigour the change earns — which
gates run at all, whether ignored tests count, whether a `code-critic` round is
owed. The stage says how wide each of those gates runs. Pick the rung from
[`CLAUDE.md`](../../CLAUDE.md), then read the stage off where you are in the
delivery chain.

The per-rung table above already encodes the stages column by column:

- **Development proof** is the developing stage.
- **PR gate** is the merging stage.
- **Hardening / release gate** is the publishing stage.

**A rung-3 change: `cargo test -p <crate>` is the MERGE scope, not the develop
scope.** While developing, run only the targeted regression test that provably
fails before the change — `cargo test -p <crate> <test> -- --exact`. Before
merging, run the crate in full: `cargo fmt --check` && `cargo check -p <crate>`
&& `cargo clippy -p <crate> --all-targets -- -D warnings` && `cargo test -p
<crate>`. A rung-3 change owes the workspace nothing at either stage.

**Rung 4's `cargo check --workspace` stays at merge.** It is a compile gate, not
a test run, so "full corpus only when publishing" does not reach it. Its
companion `cargo test -p <consumer>` for each direct dependent is also merge
scope, for the reason the framework rule gives: changing a shared library's
public API changes what every dependent's test files mean, which makes those
files changed even though the diff never opened them. Rung 4's `cargo test
--workspace` sits in the hardening column precisely because it is the publish
stage.

### Ignored tests

- Before a high-risk PR (rungs 5–6) merges, only the `#[ignore]` tests that
  check the changed behaviour must run. A test that merely runs a changed line
  does not count.
- The reviewer names those tests, or states that there are none.
- The PR lists the ignored tests that did not run.
- The full set of ignored tests runs on the release commit before a LARGE
  release only (#14240, 2026-12-25). For a SMALL release (one crate, patch),
  complete green CI on that commit is the regression run. The ignored tests need
  not run; the release notes list that crate's ignored tests that did not run.
- The full set means every ignored test that checks something. Helpers,
  measurements and demos are not part of it. Each paid test is either run or
  listed as not run, and its cost goes to the owner first.

The last two points are the Architect's reading of the owner's answers, not the
owner's words.

What rung 5 defers to publishing is the workspace run, the full set of ignored
tests, `cargo audit`, and `scripts/check-publish-ready.sh` /
`scripts/preflight-publish.sh`.

**A rung-2 change to shared test infrastructure widens the merge scope to its
users.** Same logic as rung 4's dependents: a change to a shared fixture or test
harness changes what every test file using it means. Run `cargo test -p <crate>
--no-fail-fast` for each crate whose tests use it. The workspace run stays at
release.

**`cargo test --workspace` is keyed to the stage, not the rung.** `CLAUDE.md`
places it at the publish boundary; rungs 4–6 are named there only because they
are the rungs that reach that boundary. No PR owes a workspace test run to merge.

**The pipeline follows from this.** The CI `Rust tests (pre-publish gate)` job is
a pre-build / pre-publish gate, not a pre-merge one, and it is not among `main`'s
required status contexts — the authoritative, current list is always `gh api
repos/bobmatnyc/trusty-tools/branches/main/protection --jq
'.required_status_checks.contexts'`, not a copy enumerated here. It runs
neither on pull requests nor on a push to `main` (#14170): it runs nightly on
`main` at 08:17 UTC, and on demand via `workflow_dispatch` (Actions → CI → "Run
workflow"). A release commit needs its own full run: `pre-publish.yml` rejects a
commit whose only run skipped the full tests, and `preflight-publish.sh` CHECK 8
requires a green `pre-publish.yml` run. Dispatch it as in
[release-workflow.md, step 4a](release-workflow.md#release-steps).

**A failing check still blocks at every stage.** Deferring *when* the workspace
suite runs changes nothing about what a red one means. On `main` a failed push or
nightly run opens or updates the `ci-red-main` tracking issue via `ci.yml`'s `notify-main-failure`
job and fails the run. A sibling workflow's failure does the same through
`.github/workflows/red-main-notify.yml`, which watches every other push-to-main
workflow over `workflow_run` — `needs:` cannot cross workflow files (#5657).

🔴 **Scoping down by stage is a claim you must be able to prove**, exactly as
scoping down by rung is. It is never licence to make a red gate green by
deleting, `#[ignore]`-ing, `cfg`-gating, `--exclude`-ing, or `--lib`-narrowing
coverage. A red gate blocks at every stage; only a *pending* full-corpus check is
tolerated at merge, never a failing one.

## Reproducing a Ranking Regression (`trusty-search`)

A fixture with one long chunk carrying the single literal match, alongside
short and dense decoy chunks, is the reliable shape for reproducing a BM25
ranking regression. BM25's length normalization otherwise buries the true
match under shorter, denser decoys, so a fixture built the other way around
(short truth chunk, long decoys) can fail to reproduce the regression at all.
Found in #7675.

## Asserting a Pinned Value: Equality, Not Shape

When a test injects a pinned value specifically to remove host dependence
(a resolved exe path, a fixed timestamp, a canned ID), assert equality with
that exact pinned value — never a shape or prefix predicate like
`starts_with('/')`. A shape check still passes on a wrong-but-plausible value,
which is exactly what let #7813's defect through: the exact resolved exe path
was wrong, but it still started with `/`, so `starts_with('/')` never caught
it. Refs #7813.

## Formal Proofs (Kani): When a Proof Is Written and When a Test Stays

A Kani proof here is a bounded model check of a production function. It lives
in the same crate under `#[cfg(kani)]` and runs on demand on the Linux build
host through `scripts/kani_prove.sh`, at one pinned Kani version. It is not a CI
gate. A CI job would be a separate proposal. A passing proof covers the inputs
within the harness's stated bounds and assumptions, and nothing outside them.

**Write a proof** for a pure function with a small or finite input domain:
enums, `Option` presence, small integers, short byte strings. Choose a proof
when the unit tests sample a domain that the proof can cover exhaustively
within its bound.

**A test stays** for:
- integration tests and JSON or wire-format tests;
- a regression test for a reported bug;
- anything outside the proof's bound, such as large inputs or string contents;
- IO, time, async or global state;
- any property that no proof asserts.

**Replacement rule.** A unit test is retired only when all five hold:
1. The proof asserts the same property, including the exact error, not only an
   Ok/Err split.
2. The proof passes on the Linux build host.
3. A deliberate fault that the test would catch makes the proof fail.
4. A Kani CI job runs the proof. A proof that runs only on demand retires
   nothing, and no proof is a CI gate today.
5. The retiring commit cites the proof's harness name.

**Non-vacuity.** A proof that cannot reach a branch proves nothing about it.
Every branch reachable inside the bound carries a `kani::cover!`. The runner
fails unless the cover total equals `EXPECTED_COVERS` in `scripts/kani_prove.sh` (9 for the first proof) and
every cover is satisfied. Its fault modes run on a temporary copy of the
function: `--faulty=revise` deletes the `Revise` arm, `--faulty=swap` exchanges
two rejection reasons, and `--faulty=all` runs both. A fault counts as caught
only when exactly one check fails: the Ok/Err assertion for `revise`, the reason
assertion for `swap`. Kani ends a path at its first failed assertion, so
`revise` does not fail the reason assertion too. Run `--faulty=all` before
retiring any test. `scripts/kani_prove_selftest.sh` tests this judging on saved
logs, without Kani.

**First proof:** `verdict_proofs::validate_ok_iff_spec` in
`trusty-delegation-guard`, for `DgVerdict::validate` (#13954). The proof
fully covers two `validate` unit tests: `allow_with_failure_category_is_rejected`
and `revise_without_rule_ref_is_rejected`. It covers `status_and_verdict_must_agree`
for 4 of its 5 cases. The 301-character `mismatch` case lies outside the bound,
so the unit tests (`mismatch_of_301_*`) keep it. All three tests stay until a
Kani CI job exists, because the proof runs only on demand. Loops are bounded at
70 iterations. Measured with Kani 0.68.0, build included: about 160 s and 5.9 GB
peak for the proof, 135 to 170 s for each fault and 6.5 GB peak for both in turn.

## How Much Gate Output the PR Body Owes

A PR body may summarise a **passing** gate as command + counts + scope —
`cargo test -p trusty-mpm — 214 passed, 0 failed` — because the reviewer's
question there is which rung ran, not what scrolled past.

Raw output stays **mandatory** for failures, flakes, performance claims, and
disputed results. Agent-to-PM reporting keeps raw output in all cases
(`BASE-AGENT.md`: never summarise test results in your own words).

## Known-Environmental On This Machine — Expect These, Do Not Re-File Them

| Gate | Where | Why it fails independent of your branch |
|---|---|---|
| The `trusty-search` filesystem-watcher tests (~6; the set drifts) | `crates/trusty-search/src/service/watch_loop.rs`, `watcher.rs`, `watcher_manager.rs` | **Retired as a known-environmental row by #4731** — the six tests no longer carry the timing assumption that produced it. They wait on their condition and re-apply the save once per debounce window (`service::watch_test_support`), so a save lost to an FSEvents queue overflow is retried rather than stranding a fixed 2–3 s deadline. A red run here is now a real signal: file it. One correction to what this row used to say: the earlier candidate mechanism — a save landing *before* OS watch registration finishes — does not apply, because `notify` 6.1.1's FSEvents backend does not return from `watch()` until after `FSEventStreamStart`. The actual loss path is an FSEvents queue overflow: it sets `MustScanSubDirs` on an event whose path is a DIRECTORY to rescan rather than the file that changed, `notify` attaches that directory path (`fsevent.rs` `callback_impl` calls `add_path` on every translated event, Rescan included), `notify-debouncer-mini`'s `DebouncedEvent` keeps only path and kind so `Flag::Rescan` is discarded, and the watcher sees an ordinary modify of a directory — dropped at the consumer's `is_dir()` guard. The specific save is never learned |
| `create_index_cannot_register_while_a_delete_is_tearing_the_id_down` | `crates/trusty-search/src/service/server/tests_3049.rs:522` | Races an async index-DELETE teardown against a subsequent CREATE. Measured on `origin/main` at commit `f87f55377`: 5 pass / 1 fail over 6 runs. Failure assertion: `once teardown is done the recreate is an ordinary create and must succeed`, `left: 500`, `right: 200`. CI reproduced both outcomes on identical head SHA `1e62da13d` (run `31577687366` failed, run `31577755214` succeeded). The `500` status is the create hitting a conflict because teardown has not yet released the index id; `200` is expected once it has |
| `execute_doctor_against_test_daemon` | `crates/trusty-mpm/src/client/executor/tests.rs` | It takes 9–13 s against a 10 s client timeout, so it loses on timing alone under any load |
| `stale_assets_for_many_reads_shared_agent_dir_once_for_the_whole_fleet` | `crates/trusty-mpm/src/` (test-only) | Parallel-run race on `$HOME` mutation between tests. Fails 3 of 5 runs on a clean baseline worktree with no branch changes. Passes under `-- --test-threads=1` |
| `safe_session_cwd_replaces_home_and_missing` | `crates/trusty-mpm/src/` (test-only) | Same `$HOME`-mutation race as `stale_assets_for_many_reads_shared_agent_dir_once_for_the_whole_fleet`, same evidence run (5 runs: 3 failed, 2 passed), same remedy (`-- --test-threads=1`) |
| `meta_run_demo_writes_and_verifies_artifact` | `crates/trusty-mpm/tests/meta_demo_e2e.rs` (`--include-ignored` only) | **ENVIRONMENT-REQUIRED, and it now says so instead of timing out (#7998).** It launches a real Claude Code session, so it needs a logged-in `claude` CLI, tmux, and the installed framework; without them it used to burn 187–220 s and fail `launch_outcome: "timed-out"` on every `--include-ignored` run. It is gated on `TRUSTY_MPM_META_DEMO_E2E=1`: unset, it prints why it skipped and returns in milliseconds; set, the live run is unchanged. `#[ignore]` still keeps it out of a default run. Run it with `TRUSTY_MPM_META_DEMO_E2E=1 cargo test -p trusty-mpm --test integration meta_demo_e2e:: -- --include-ignored` |
| `bench_stale_assets_for_many` | `crates/trusty-mpm/src/` (`--include-ignored` only) | Load-sensitive benchmark: fails under a loaded run, passes in isolation and on a clean `--lib --include-ignored` run (4579 passed, 0 failed) |
| `download::summarizer_release_tests::summarizer_archive_installs_into_a_clean_home` | `crates/trusty-installer/src/download/summarizer_release_tests.rs:354` (`--include-ignored` only) | **ENVIRONMENT-REQUIRED.** Its `#[ignore]` reason reads "needs a built trusty-summarizer and converter". Under `--include-ignored` it panics at its precondition, `build trusty-summarizer first: <path>`, when the target directory holds no built `trusty-summarizer` and converter binary. Seen red on [PR 13722](https://github.com/bobmatnyc/trusty-tools/pull/13722) (head `a02c64b5af`, gate-runner row `tt13722-ii`, 2026-12-18). The reading is from the code; it was not run on bare `main`. Run it with `scripts/check_summarizer_clean_install.sh`, which builds both binaries through the worker workspace (`workers/summarizer-convert`, its own toolchain) and then runs this test |
| `update::tests::run_with_mode_capture_never_leaks_to_parent_stdio_inner` | `crates/trusty-common/src/update/tests.rs:388` (`--include-ignored` only) | **Red by design under `--include-ignored`.** It is the re-entry helper for the wrapper test `run_with_mode_capture_never_leaks_to_parent_stdio` and redirects the process's real stdout fd. In a parallel `--include-ignored` binary other tests write to that fd, and it panics `Capture mode leaked to the parent's real stdout fd`. Seen red on [PR 13722](https://github.com/bobmatnyc/trusty-tools/pull/13722) (same row). The reading is from the code; it was not run on bare `main`. The wrapper runs it alone in a child process (`run_isolated_inner_test`: `--exact --ignored --test-threads=1`) and runs without `--include-ignored`. The module compiles only with the `update-check` feature, so run `cargo test -p trusty-common --features update-check run_with_mode_capture_never_leaks_to_parent_stdio` |
| `ensure_managed_config_dir_emits_the_frozen_skill_warning` | `crates/trusty-mpm/src/` (test-only) | Same `#[serial]`-guard family as `stale_assets_for_many_reads_shared_agent_dir_once_for_the_whole_fleet` above — `#[serial]` only serializes against other `#[serial]` tests, so a parallel non-serial test's globally-installed tracing subscriber can still beat this one's capturing subscriber. Tracked at #4931 |
| `compose_session_instructions_display_matches_live_prompt` | `crates/trusty-mpm/src/` (test-only) | Asserts by diffing two enumerations of the live `~/.claude/agents` directory instead of a fixture; concurrent agent deployment between the two calls changes the diff (observed: 5 user-tier agents — `copyeditor`, `pangram-editor`, `proofreader`, `writer`, `writing-critic`). Passes in isolation. Same race as `compose_session_instructions_display_matches_live_prompt_with_override` below. Tracked at #4937 |
| `compose_session_instructions_display_matches_live_prompt_with_override` | `crates/trusty-mpm/src/` (test-only) | Same live-`~/.claude/agents` race as `compose_session_instructions_display_matches_live_prompt` above. Passes in isolation. Tracked at #4937 |
| The `stale_assets_for_many_*` test family (`daemon::managed_routes::tests`) | `crates/trusty-mpm/src/` (test-only) | Load-sensitive: 2 of 3 full-suite runs failed on a pristine `origin/main` worktree with no local changes (measured 2026-08-06). Mechanism documented in the tests' own doc comments — a process-global deployed-read log (see #4619 review note). No canonical tracking issue exists for this one |

**Parallel-run failures in `trusty-mpm`:** A failure that appears only in
parallel test runs is not evidence your branch broke something. Re-run with
`-- --test-threads=1` to isolate the machinery from parallel interference; if
it goes green, the failure was isolation-specific, not a correctness defect.
Isolation races in this crate are pre-existing and documented above.

🔴 **The correct response is to prove the failure is pre-existing — never to
`#[ignore]`, `cfg`-gate, or `--exclude` a failing test.** If the failing crate
depends on nothing you changed, an empty path list proves it. Otherwise —
across a dependency edge such as `trusty-search` on `trusty-common` — that
path list can come back empty while the branch is still guilty, and the valid
proof is reproducing the failure on `origin/main` (step 2 below; the
shared-crate caveat is at step 5). When the path list is the applicable proof,
paste it in the PR:

<!-- Load-bearing order: keep both branches above this block — moving the
     block ahead of them re-opens the #5594 misreading. -->
```bash
git diff --name-only origin/main...HEAD -- crates/trusty-search/ \
                                           crates/trusty-mpm/src/client/
```

`create_index_cannot_register_while_a_delete_is_tearing_the_id_down` above is a
worked example of that `origin/main` reproduction, measured directly on
`origin/main` (documented by
[#5607](https://github.com/bobmatnyc/trusty-tools/pull/5607)).

## Telling A Pre-Existing Red From One You Caused — Crate-Scoped Confirmation

1. **Re-run the failure alone on your branch**, not the whole suite:
   `cargo test -p <crate> <test> -- --exact --nocapture`. A single named test
   removes ordering and load from the picture.
2. **Run the identical command against `origin/main` in a second worktree** —
   never by mutating the main checkout, and never with `git stash`:
   ```bash
   git worktree add .claude/worktrees/baseline-<n> origin/main
   cd .claude/worktrees/baseline-<n> && cargo test -p <crate> <test> -- --exact
   ```
   Failing on both is the evidence that the branch did not cause it.
3. **Serialize before blaming isolation:** `-- --test-threads=1`. If it still
   fails serialized, parallel interference is not the explanation and "flaky
   under load" is the wrong diagnosis.
4. **Check the path evidence:** if the failing crate depends on nothing you
   changed, an empty `git diff --name-only origin/main...HEAD` for it means the
   red is not yours; otherwise an empty diff proves nothing — see the
   shared-crate caveat next.
5. 🔴 **The shared-crate caveat:** a green `cargo test -p <your-crate>` does
   **not** clear you when you changed `trusty-common`, `trusty-embedderd`, or any
   other shared library. A red in a *dependent* crate is yours until rung 4 of
   the ladder says otherwise. This is the one case where scoping down is
   the wrong instinct.

Report it in the shape `tm-workflow` mandates, naming the crate-scoped gate:
`change-specific gates pass; cargo test -p trusty-search blocked by canonical
issue #N`. Never "all tests pass" while a gate is red, whoever caused it.
