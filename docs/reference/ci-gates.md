# What CI Actually Gates

> Moved out of [`CLAUDE.md`](../../CLAUDE.md) by #7423, which keeps only the
> one-line headline and this pointer. Nothing here changed in the move.
>
> This file answers "which check can block my merge, and what do I do when one
> is red or absent". The per-script inventory — what each `scripts/check_*.sh`
> does and where it runs — is [ci-scripts.md](ci-scripts.md). Which gate a given
> change owes is [test-ladder-baseline.md](test-ladder-baseline.md).

## Read the required-contexts list live

🔴 **Never hand-copy it** — a stale copy cost
[#5836](https://github.com/bobmatnyc/trusty-tools/pull/5836) a merge:

```bash
gh api repos/bobmatnyc/trusty-tools/branches/main/protection \
  --jq '.required_status_checks.contexts'
```

## How the required jobs trigger

- Every required job triggers unconditionally (no `paths:` filters) and
  short-circuits on the `docs_only` boolean from the `changes` job.
- 🟡 **The Tauri UI clippy jobs short-circuit on a second boolean (#7063).**
  The `changes` job also emits `<crate>_relevant` per UI crate, computed by
  `scripts/ci-crate-relevance.sh` from the crate's transitive workspace
  dependency closure, so a PR that cannot reach a UI crate no longer pays
  for its WebKit2GTK apt chain and cargo clippy. The jobs still run and report —
  they are required contexts (#5929, #5935) — and every failure arm of the
  detector answers `true`, so a broken classifier costs a full build.
- `required_status_checks.strict` is `false`: a PR's head need not be current
  with `main` for its checks to count.
- 🟡 The required `Clippy` job runs `--workspace --all-targets` but excludes the
  Tauri UI crates (`ci.yml:34-47`); their dedicated per-crate clippy jobs must
  stay *required* to be gates
  ([#5929](https://github.com/bobmatnyc/trusty-tools/pull/5929),
  [#5935](https://github.com/bobmatnyc/trusty-tools/issues/5935)).

## `CI gate` stands in for its covered contexts (#8378)

🔴 **`CI gate` (`ci.yml`, job `ci-gate`) fails whenever any context it covers
fails.** The covered list is the `CONTEXTS` table in
`scripts/ci-gate-verdict.sh` — Format check, Clippy, MSRV check, Rust tests
(affected crates), the four Tauri UI clippies, the daemon smoke test, the
teardown guard, the tmux exact-target gate, the three release-decision
selftests, the fastembed cache check self-test, Website content corpus, and
Per-PR changelog fragment (the
fragment gate and the #8388 content gates; owner ruling 407). That job has no
`changes` dependency and no skip, so a docs or content PR runs it; its steps run
on a `pull_request` and on a `workflow_dispatch` off main (diffing against
main). `scripts/ci-gate-selftest.sh` holds that table equal to the job's
`needs:`. The job runs under `if: always()` and goes
red on a failed or cancelled need, a failed `changes` classifier, a job
missing from `needs:`, or a skip the classifier did not order. It also
covers `Rust tests (pre-publish gate)` (job `test`, #10631), which runs only
nightly and on a `workflow_dispatch` (#14170): its skip passes on a
`pull_request`, a `merge_group` and a `push`, and fails on any other event, an
unset one included. `test` stays out of the required list.

- **Why the covered jobs live in `ci.yml`.** `needs:` cannot name a job in
  another workflow file, so #8378 moved the teardown guard, the tmux gate, the
  three `Tag/publish parity` selftests and `Website content corpus` into
  `ci.yml`. Every check name is unchanged.
- **Job-level path filters.** `Durable writes hold the teardown guard` and
  `Every tmux -t target is exact` skip at the job level when
  `scripts/ci-gate-relevance.sh` says the diff reaches none of their inputs. A
  job skipped by `if:` still reports, and branch protection counts the skip as
  passing; a `paths:` trigger filter reports nothing. Every error arm of the
  classifier answers `true`.
- **`vmtest harness` is path-filtered at the trigger** on both `push` and
  `pull_request`: `vmtest-harness/**` and its own workflow file. It is not a
  required context, so a missing check run blocks nothing.

## Instruction content is Cargo-inert when added or modified (#8378)

🔴 **Owner ruling 2026-09-27 (ADR-0064).** An ADDED or MODIFIED `.md` under
`crates/trusty-mpm/src/assets/**`, or any added or modified file under
`content/**` (the agents and harness docs since #9011), is Cargo-inert:
`scripts/detect-docs-only.sh` reports `docs_only=true`, and clippy, fmt, MSRV,
the Rust tests, the GUI clippies and the daemon smoke test report success
without building. A DELETE, a rename (a delete plus an add under
`--no-renames`) or a type change is code, because it removes a path an
`include_str!` names. A non-`.md` file under the asset roots is code.

What still runs for such a diff: `tm-capabilities generated-skill drift check`
(both roots are in trusty-mpm's build closure, so the job builds, which also
proves every `include_str!` still compiles), its resident-budget tests, and —
for a Cargo-inert diff that touches an instruction root — the
`Asset-content tests (filtered list, …)` step. It runs exactly the rows of
`scripts/asset-content-tests.tsv`: every test, in any crate and target, that
reads Cargo-inert instruction content — the paths
`scripts/detect-docs-only.sh --instruction-assets` accepts, the same predicate
that routes the diff to this step. A reader of any other asset (a hook script,
a TOML or JSON file, trusty-code's own compiled-in `.md`) is not listed: an
edit to that asset is code, so the affected-crates job runs its crate. One
`cargo test` runs per crate + target with the rows' name filters, and the step
fails on a failing test or on a row that selects no test. The job runs on the
push to main as well, so the merge of an asset-only PR runs the same list
there, where the test shards skip it. The tmux gate also scans
`crates/*/src/assets/**/*.md`, so it runs too.

🔴 **A new test that reads instruction `.md` joins the list in the same PR.**
The same job runs `scripts/check_asset_test_filter.py check` on every diff. It
fails when test code reads such a file outside the list: an `include_str!` of
it or of its directory, a `src/assets` literal naming it, a manifest asset that
names it by path (the PM instruction package), or an asset constant or loader
it derives by search. Add a row naming the test, or its module; `check
--verbose` prints what it found. A test that reaches the `.md` only through a
run-time lookup is invisible to the guard; its row carries a `runtime:` reason.

🔴 **Cargo-inert is not gate-free (#8388).** A change under
`content/{instructions,agents,skills}/` still owes three content gates, run by
the `Per-PR changelog fragment` job of `ci.yml` (required through `CI gate`,
owner ruling 407): a `content/changelog.d/` fragment,
`python3 scripts/check_content.py tree` (manifest and member versions), and
`python3 scripts/check_content.py bump` (a bundle version no `content-v*` tag
has used). Rules and failure cases:
[content-release.md](content-release.md#versioning-and-changelog-8388).

## The agent resident-budget tests gate merge through the drift check

🔴 **The required `tm-capabilities generated-skill drift check` job also runs
the step `Agent resident-budget tests (reuse the build above)`** (#8700). It
runs the three `*_stays_within_its_resident_budget` tests and the #7915 ledger test in
`crates/trusty-mpm/src/core/bundle_tests.rs`, named in full under `--exact`.
The step fails unless exactly those four run, so renaming one fails it;
`scripts/check_test_count.sh` also refuses a zero-test run, and an edit to that
script makes the step run. Before
this, they ran only in the non-required pre-publish shards, and PR #8695 grew
`BASE-AGENT.md` past two budgets and still merged. A PR that pushes a bundled
agent body or the default output style over its budget now fails a required
context. The job's relevance step decides whether the step runs: any change in
trusty-mpm's dependency closure, which includes `trusty-agents-common` and its
agent assets, runs it.

The job builds once. `cargo test -p trusty-mpm --lib --test env_serial
--no-run` builds the lib test harness and the `tm` binary from one dependency
graph; the drift check runs that `tm`, and the budget step compiles nothing.
This replaced a release `cargo install`: the lib tests need trusty-mpm's
dev-dependency features, so a release `tm` shared no build units with them.

## A documentation change owes content gates, never a code test suite

🔴 **Two rules, owner ruling 2026-09-18.** R1: the website's code unit suite
(`Vitest (unit + smoke)`) runs for website CODE changes — anything under
`website/**` except `website/src/content/**` — and not for a changelog
fragment or a documentation change. Two Rust sources join that set because the
suite reads them and pins values out of them:
`crates/trusty-installer/src/commands/stable_set.rs` and
`crates/trusty-installer/src/download/platform.rs`. They are named exactly, not
as a `crates/*/src/**` prefix. R2: a DOCS-ONLY change never has to pass a
code test suite; it may still owe CONTENT validation (fragment format, link
and prose lints, and the changelog corpus check), which is a documentation
gate and keeps running.

**DOCS-ONLY** means every changed path matches one of `docs/**`, a repo-root
`*.md`, `crates/*/changelog.d/**`, `crates/*/README.md`, `crates/*/CHANGELOG.md`,
or `website/src/content/**`. Three path classes are **not** docs-only by
design: anything under `crates/*/src/**` **even when it ends in `.md`**, except the instruction-content case in the #8378 section above —
bundled agent and skill assets are compiled into binaries with `include_str!`
and tests assert on their text — plus `.github/**` and `scripts/**`.
`scripts/detect-docs-only.sh` is the Cargo-side classifier;
`scripts/ci-website-relevance.sh` is the website-side one.

🟡 **`Refuse a test run that ran nothing` (`test-count.yml`) gates the same
way** — it wraps two live `cargo test` invocations, so a Cargo-inert diff
skips the toolchain, the cache and both cargo steps. Its shell fixtures still
run on every PR, and the job still reports. The documentation gates —
`check_sld.sh`, `check_test_pointers.sh`, the changelog-fragment check, the
path-citation lint, the public-docs allowlist — are deliberately NOT gated
this way: they are what a docs change owes.

🟡 **New check name: `Website content corpus`** (`ci.yml` since #8378). Every
website test that reads real repository content — the six-crate changelog
parse, the 27-page docs corpus, the flagship pages, the landing-page claims
grounded in `crates/**` — now lives in `*.corpus.test.ts` files and the vitest
`corpus` project, so the `unit` project walks no repository content at all and
a release PR's fragment no longer drags the whole website suite behind it (PR
#8272, a Rust-only fix, went red on exactly that). `Website content corpus` is
therefore the content gate a `docs/**`, `website/src/content/**`,
`crates/*/changelog.d/**` or `crates/*/CHANGELOG.md` change owes, and the only
website check such a change can turn red; `Vitest (unit + smoke)` stays off
those paths, and reads root `Cargo.toml` only when the diff touches its
`rust-version` line. All three jobs run unconditionally and gate only their
costly steps, so the `paths:` filters are gone; adding `Website content corpus`
to `required_status_checks.contexts` is a branch-protection decision, made by
hand, not by this change.

## The pre-publish shards do not run on a PR or a push to `main`

Test tiers, events and release runs: [DOC-98](../specs/DOC-98-tiered-testing.md).

🔴 **`Rust tests (pre-publish gate)` — the eight shards — does not run on pull
requests, nor on a push to `main` (#14170).** Not required, skipped outright on
both; runs nightly on `main` at 08:17 UTC and on `workflow_dispatch`. Do not wait
for it. A green push run is therefore no proof that the workspace tests pass: a
release commit needs a dispatched run
([release-workflow.md, step 4a](release-workflow.md#release-steps)).

🟡 **The nightly run writes the caches the PR legs restore.** Two jobs write the
`test` cargo cache, both only on `main`: `test-shard` in `ci.yml`, nightly or on
a dispatch, and `ignored-tests` in `pre-publish.yml`, on a dispatch. After a
`Cargo.lock` or stable-toolchain change, or an eviction, PR legs compile the
difference until then. A dispatch on `main` refreshes it at once.

🔴 **Those shards run `cargo nextest`, which gives every test its own PROCESS,
so `#[serial_test::serial]` serializes nothing there (#4162).** The `$HOME`
isolation PR #4120 established survives — a `set_var("HOME")` is process-local,
so nextest's isolation is strictly stronger than an in-process lock for env
state. What lapses is any `#[serial]` guarding a resource shared ACROSS
processes (a fixed path, a fixed port, one real file): use
`#[serial_test::file_serial]` for those, and keep redirecting `$HOME` per test.
Measurements: [test-ladder-baseline.md](test-ladder-baseline.md).

🟡 A PR proves every test target COMPILES, and executes the tests of the crates
it affects (next section); the full workspace suite defers to the nightly run, so run
the ladder rung your change earns before merging. Full suite on a branch:
Actions → CI → "Run workflow".

## `Rust tests (affected crates)` runs on every PR

🟡 **Owner ruling 2026-09-23.** `ci.yml` runs the tests on every pull request
for the crates the PR touches plus their dependents: `cargo nextest run
--profile ci --no-fail-fast`, then `cargo test --doc` for the doctests (#12723).
The `ci` profile's per-test timeout kills a hung test and names it. It is
meant to become a required context once the owner confirms the
branch-protection change; until then it is not required. Check the live list
above.

- **Crate set.** The `affected-plan` job resolves the merge-base of the PR's
  merge commit with the refreshed base branch, then runs
  `scripts/ci-affected-test-plan.sh`, a thin wrapper over
  `scripts/select-test-crates.sh --range <merge-base>..HEAD`. The selector
  returns each crate that owns a changed file, plus that crate's transitive
  reverse-dependency closure (normal, dev and build edges). The wrapper adds
  three rules. A `docs_only=true` verdict from the `changes` job selects
  nothing. The four Tauri UI crates are dropped, because their own jobs test
  them. What is left is split into at most 8 legs, largest test suite first.
- **Workspace-wide inputs select every crate.** A change to the root
  `Cargo.toml` or `Cargo.lock`, `rust-toolchain*`, `.cargo/**`, `clippy.toml`,
  `rustfmt.toml` or `deny.toml` selects every headless crate. One exception (#14170): a `Cargo.lock`
  change that only moves the `version` of workspace members selects those
  members and their dependents.
- **An unclassified path holds the run** (#14240). When no selector rule knows a
  changed path, the plan job fails, its log and step summary name the path, no
  test leg starts, and `CI gate` is red. This includes a docs-only PR, for
  which the plan checks the paths but selects nothing. To release it, add a rule and a
  selftest case to `scripts/select-test-crates.sh` in the same PR. Details:
  [DOC-98, section 4.3](../specs/DOC-98-tiered-testing.md#43-unclassified-paths).
- **The native app selects no crate** (#14170). A path under
  `assistants-app-native/` selects nothing, except
  `assistants-app-native/NativeSession`, which a `trusty-assistants` test
  reads. The plan step's log names each such path and the reason of each
  `Cargo.lock` answer. Details:
  [DOC-98, section 4.1](../specs/DOC-98-tiered-testing.md#41-closed-selector-gaps).
- **`scripts/**` and `.github/**` select narrowly** (owner ruling 2026-09-23,
  #7777). A change to `ci.yml`, `select-test-crates.sh`,
  `ci-affected-test-plan.sh`, their selftests, or the job's helpers
  `ci-create-local-main.sh`, `ci-free-disk-space.sh` and `ci-apt-install.sh`
  selects the canary
  `trusty-common` + `trusty-mpm`, plus each Tauri UI crate
  `ci-crate-relevance.sh` marks relevant (the wrapper then drops those). Any
  other such path selects the crates whose `*.rs` source names it literally
  on a non-comment line, found by `git grep` at plan time — for example
  `scripts/check-ui-bundle-freshness.sh` selects `trusty-console` through its
  `build.rs`. A literal counts only when the
  file exists, or existed at the diff's base (a deleted or renamed script),
  so a test fixture string such as `"scripts/go.sh"` selects nothing. A
  `./`, `../`, `{root}/` or absolute prefix still names the path. Most
  script and workflow PRs therefore select zero crates. A canary crate
  missing from the workspace selects every crate.
- **Codesign scripts select `trusty-common`.** A changed `scripts/<name>.sh`
  directly in `scripts/` (no subdirectory) whose content contains
  `codesign`, on disk or at the diff's base, selects `trusty-common`. The
  rule mirrors the `codesign_scripts` directory scan in
  `crates/trusty-common/src/launchd_labels/tests.rs`, which
  `codesign_scripts_name_identifiers_by_convention` reads; change the two
  together.
- **Nothing to test still reports.** A docs-only PR, a push to `main`, the
  nightly run and a `workflow_dispatch` plan zero crates. The matrix is skipped, and the roll-up
  job, named exactly `Rust tests (affected crates)`, reports success with a
  "no affected crates" line. The roll-up reads the plan's result, never the
  skipped matrix, so a failed plan turns it red.
- **Each leg matches `test-shard`**: the stable toolchain, the same apt
  packages, the .NET SDK, `CARGO_PROFILE_TEST_DEBUG=line-tables-only`, and a
  read of the shared `test` rust-cache and the fastembed model cache. Nothing
  is filtered: no `--lib`, no `--skip`, no `continue-on-error`, and no flake
  list.
- 🟡 **Feature coverage is a subset of the shards'.** Each leg is its own
  `cargo test -p …` invocation, so it resolves features only across that leg's
  crates.
- 🔴 **`trusty-common` never lands in a leg.** No single `--features` set
  covers it (#4901), so the plan reports it as `trusty_common=true` and the
  `trusty-common coverage lanes` job runs
  `./scripts/test_trusty_common_lanes.sh`: every lane in its Cargo.toml's
  `[package.metadata.trusty-test-coverage]`, one after another, with `CI`
  unset so `update::tests::cache_fresh_returns_some_when_newer` runs too. The
  job always reports; when the plan did not select trusty-common its steps
  no-op. A nightly or dispatch run always runs the lanes, and so does a push
  that is not docs-only. `CI gate` covers it.

## A red `main` files an issue

🟡 `ci.yml`'s `notify-main-failure` opens or comments on the
`ci-red-main`-labelled tracking issue, then fails the run. It runs on a push to
`main` and on the nightly run (#14170), and names which one was red. No run
closes the issue: a green push does not clear a red nightly. The branch badge and
"latest run on main" do show only the newest run, so read the issue. A `needs:` list cannot
cross workflow files, so every OTHER push-to-main workflow is watched by
`red-main-notify.yml` over `workflow_run` instead (#5657). Adding a push-to-main
workflow means adding its `name:` to that list —
`scripts/check-red-main-coverage.sh` fails the `changes` job until you do.

## A `pull_request` run examines the merge commit, not the branch

🔴 **`pull_request`-triggered CI builds `refs/pull/N/merge`** — the PR head
merged with the CURRENT `main` tip, refreshed on every push to either side —
never the branch content alone. A local gate run against your branch proves
the branch; it does not prove what CI actually examines. Merge (or rebase
onto) `origin/main` before trusting a local green against a CI red, and expect
a failure whose cause lives in neither the branch nor its merge-base: it can
be a regression landed on `main` after your merge-base, in a crate your PR
never touched. Measured case: `./scripts/check_rustdoc_links.sh` reported 0
broken locally at `1f732b6d5`, while CI's `Rustdoc intra-doc links` job on the
same SHA reported 2 broken, both introduced on `main` by #7603 after the PR's
merge-base, in `trusty-mpm`'s `guided.rs`.

## An Architect-bundle PR must hold main's bundle changes (#11120)

🔴 **`Architect bundle PR is current with main`** (`bundle-pr-current.yml`)
fails a PR that changes an Architect bundle file while `main` has a commit,
absent from the PR head, that changes a bundle file. Two bundle PRs from one
base merge their regenerated `provenance.json` and `seed_history.tsv` into
bytes neither generated; #11236 and #11191 turned `main` red that way. Owner
ruling 2026-11-14.

- A bundle PR that lacks only commits touching no bundle file passes, and the
  message says how many commits behind it is. A TICKETING.md-only commit on
  `main` no longer forces another merge and CI cycle (#11248).
- The check walks each commit in `<head>..main`, not the net diff from the
  merge base, so a bundle file `main` changed and then reverted still fails.
  `seed_history.tsv` is append-only, so a reverted seed asset leaves history
  lines behind anyway. Renames count on both sides, and deletions count.
- A merge commit counts for a file it changes against every parent, and for
  a file it changes against its first parent that the first-parent side also
  changed since the merge base. So a merge that resolves a file both sides
  changed fails the PR even when it keeps one side's bytes. A merge that only
  carries a side's change over does not count; that side's own commits do,
  when the PR head lacks them. A stacked PR whose base PR merged therefore
  passes.
- The bundle path list and the remedy commands are in
  `scripts/check_bundle_pr_current.sh`; its selftest is
  `scripts/check_bundle_pr_current_selftest.sh`.
- It judges the PR head SHA against a freshly fetched `origin/main`, never the
  merge commit, which always contains `main`.
- It fails closed with exit 2 on a failed fetch, an unresolvable ref, a
  shallow repository, no merge base or any git error; it never passes on one.
- No `paths:` filter and no job-level `if:`, so it reports on every PR. A PR
  that changes no bundle file passes at once.
- It runs only for PRs that target `main` (`branches: [main]`). A PR with
  merge conflicts gets no `pull_request` run at all, as with `ci.yml`, so the
  check stays unreported there until the conflict is resolved.
- For bundle PRs this overrides "a `BEHIND` branch merges fine" below, when
  `main` is ahead by a bundle commit.
- It runs when the PR changes or a run is re-requested. When a push to `main`
  changes a bundle path, `Architect bundle PR re-check`
  (`bundle-pr-rerun.yml`, #11342) re-runs its latest run on every open PR
  that targets `main`. The re-run fetches `main` fresh, so a bundle PR that
  another bundle PR overtook turns red. The job's path list is the script's
  `BUNDLE_PATHS`. A PR with no run is logged and not counted. A run still
  in progress that started after the push already fetches the new `main`; one
  that started before is awaited (up to 180 s) and then re-run. A refused
  re-run, or a run not completed by the bound, logs a `::warning::` and
  exits 1. GitHub re-runs only runs from the last 30 days. Its logic is
  `scripts/rerun_bundle_pr_current.sh`, its selftest
  `scripts/rerun_bundle_pr_current_selftest.sh`.
- On `merge_group` it reports success with a message: a queue commit already
  contains `main`. The history check below judges the queue commit.
- Known limit (#11120): a feature branch can merge `main`, keep its own bytes
  for a bundle file, then land. A PR whose head already holds both sides'
  commits for that file passes. Check such a PR by hand, or merge `main` into it.

## The bundle seed history is checked on the merge result (#11342)

🔴 **`Architect bundle history/provenance check`** (`architect-bundle-meta.yml`)
runs `scripts/architect_bundle_meta.py history --check` and
`provenance --check` on the commit the event checks out. On `pull_request`
that is `refs/pull/N/merge`; on `merge_group` it is the queue commit. #11333
and #11334 each recorded their own provenance bytes and were green alone;
squash-merged in sequence, `main` held bytes neither recorded and went red.

- No `paths:` filter and no job-level `if:`, so it reports on every PR in
  seconds. It moved out of `architect-subproject.yml`, whose `paths:` filter
  skipped it, and a skipped workflow can never satisfy a required context.
- `scripts/bundle_merge_result_selftest.sh` runs first. It replays two bundle
  PRs merged in sequence and asserts that `check_bundle_pr_current.sh` fails
  the second PR's head and `history --check` fails the merge of both. Both
  pass once the second PR merges `main` and regenerates the history.
- Without a merge queue, it judges the merge ref at event time only: a
  `pull_request` run, and any re-run of it, reuses that merge SHA. After
  `main` moves, only `Architect bundle PR is current with main` (re-run as
  above) turns the overtaken PR red; this check stays green.
- **Pending, for the owner:** neither context is required in branch
  protection, and no merge queue is enabled. Making
  `Architect bundle history/provenance check` and
  `Architect bundle PR is current with main` required is an owner protection
  change. Until then a red check warns but does not block a merge.

## Merge states, and what each one means

- 🟡 **A `BEHIND` branch merges fine** — use `gh pr merge --squash
  --delete-branch --auto`
  ([#5958](https://github.com/bobmatnyc/trusty-tools/pull/5958)). What blocks is
  `mergeStateStatus` reporting `BLOCKED` (pending or failing checks); updating
  for BEHIND alone restarts CI and can fail to converge. `gh pr update-branch
  <n>` stays correct for a genuine `CONFLICTING` state.
- 🔴 **A PR predating a newly-required job must `update-branch`** — its branch
  lacks the commit that ADDED the job, so it can never produce that check run and
  sits `BLOCKED` with nothing red and the context absent from `gh pr checks`
  ([#5962](https://github.com/bobmatnyc/trusty-tools/pull/5962)). Adding a
  required context wedges every open PR that predates it.
- 🟡 **Do not use `gh pr merge --admin`** — the account is repo owner and the
  flag is not a no-op for `BLOCKED` or `BEHIND`. Every required context passing
  on the PR's own head remains the bar.

## Two red jobs that never block a merge

🟡 **`Public API / SemVer` and `Rustdoc intra-doc links` are not required
contexts** (verified 2026-09-07 against the protection API) — a red run there
never blocks merge. PR #6981 merged with `Public API / SemVer` and its own
break self-test failing; #6981 and #6978 both merged with `Rustdoc intra-doc
links` failing. `preflight-publish.sh` CHECK 5 never blocks on a computed
break; an infrastructure fault still stops it — owner ruling 2026-09-26.

## Running CI's script checks locally (#12542)

`scripts/member-gate-lints.sh --rung <N> [--base origin/main]` is the one local
entry point for the script checks CI runs. Run it after committing, before a
member head is offered to a rollup and before any PR push. It runs every check,
names each failure with the CI step it mirrors, and exits 1 if any failed.

| Check | CI step it mirrors | Scope |
|---|---|---|
| `check_tmux_exact_targets.sh` | `ci.yml` tmux-exact-targets: No bare tmux -t target | always |
| `check_path_literals.py` | `ci.yml` changes: Hard-coded project-home / config-dir path gate | always |
| `check_teardown_guard.sh` | `ci.yml` teardown-guard: Every durable write holds the teardown guard | always |
| `check_context_budget.sh` | `ci.yml` changes: Startup-context budget gate | always |
| `check_engine_import_path.sh` | `ci.yml` changes: Engine import-path gate | always |
| `check_non_exhaustive_errors.sh` | `ci.yml` changes: Non-exhaustive error-enum gate | always |
| `check_line_cap.sh` | `line-cap.yml` line-cap: Enforce SLOC file cap | always |
| `check_generated_regions.sh` | `line-cap.yml` line-cap: Every generated doc region has an owning test | always |
| `check_no_tcp_listeners.sh` | `line-cap.yml` line-cap: No TCP listener outside the allowlist (ADR-0032) | always |
| `check_demo_intentions.sh` | `line-cap.yml` line-cap: Demo test intentions only in declared demo paths | always |
| `check_dev_dep_edges.sh` | `line-cap.yml` dev-dep-edges (#8341) | always |
| `check_rustdoc_links.sh` | `ci.yml` rustdoc-links: cargo doc + broken-link ratchet | rung 3+, `rustdoc-links-scope.sh` |
| `check_okf_boundary.sh` | `line-cap.yml` okf-boundary | rung 3+, `ci-crate-relevance.sh` for trusty-okf or trusty-assistants |

Each check runs with its CI step's command and flags. "Always" checks are
whole-tree scans with no per-crate mode, so they run whole-tree, as CI does.
The rustdoc ratchet is skipped on a Cargo-inert diff, as the CI job skips it,
and otherwise runs workspace-wide. The selftests CI runs before each gate are
not in the list; run a gate's `*_selftest.sh` when the branch edits that gate.

## Running CI's clippy locally

🔴 **A crate-scoped local `cargo clippy -p <crate>` exit 0 is not CI
evidence.** The `clippy` job in
[`.github/workflows/ci.yml`](../../.github/workflows/ci.yml) is the source of
truth for the pin, and today it installs `dtolnay/rust-toolchain@1.98.1` — a
version literal (owner ruling 306) — then lints the whole workspace. A local
pass over one crate, or on a different rustc, proves neither half. PR #5488 is
the incident: local clippy green, CI clippy red.

The local `cargo` may not resolve to CI's toolchain. A mise shim in this repo
injects `RUSTUP_TOOLCHAIN=1.94.1` (the MSRV, from `mise.toml`), and a shell
that exports it sends the rustup proxy at `~/.cargo/bin/cargo` to MSRV too.
Since #8583 a tm-managed session no longer inherits that variable from the
`tm` that launched it, so its proxy follows the project's pin file or
`rustup default`. Check with `rustup show active-toolchain`; `rustup run
<pin>` overrides every case.

```bash
# Confirm which clippy you are about to run. CI pins 1.98.1 (clippy 0.1.98).
rustup run 1.98.1 cargo clippy --version

# The CI job's own invocation, copied from ci.yml's clippy step.
rustup run 1.98.1 cargo clippy --workspace --all-targets \
  --exclude trusty-code-gui -- -D warnings
```

Re-read the pin from `ci.yml` each time rather than trusting this snippet:
the pin is bumped deliberately in its own PR, and the exclude list grows with
each new Tauri UI crate (four today). Use the literal —
`rustup run 1.98.1 cargo clippy …`.
