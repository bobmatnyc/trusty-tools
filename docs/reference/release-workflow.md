# Release Workflow Reference

Each crate is tagged independently using the pattern `<crate-name>-v<version>`,
e.g. `trusty-mcp-core-v0.2.0`. The version comes from the crate's `Cargo.toml`.

> **`tga` tag aliases (issue #1128) — push ONLY the canonical tag:** push
> `trusty-git-analytics-v<version>` only. Never push a `tga-v*` alias tag.
> Since #6771 landed in trusty-installer 0.13.5 (PR #6799), the installer
> resolves either spelling correctly, and two tags mean two independent
> non-reproducible builds whose digests differ — the installer refuses this as
> TAG-SPLIT (#1128, #6771). If an alias was pushed by mistake, delete its
> GitHub Release object with `gh release delete tga-v<version> --yes` (no
> --cleanup-tag; the tag is immutable and harmless without a Release). Then
> verify `bobmatnyc/homebrew-trusty` Formula/trusty-git-analytics.rb points at
> the canonical release's URLs and digests, because whichever CI run finished
> last wrote the formula. Release tags are immutable (#6178).

## A crate outside `crates/`: `trusty-summarizer-convert`

`trusty-summarizer-convert` is in `workers/summarizer-convert`, a Cargo
workspace of its own (#14506). It gets a release tag like every other published
crate: `trusty-summarizer-convert-v<version>`.

**How the checks find it.** `scripts/lib/crate_lookup.sh` holds the one rule. A
release crate is directly under `crates/`, or it is listed in the root
`Cargo.toml` `[workspace] exclude` and its manifest has its own `[workspace]`
table. The second kind answers to its package name only, and that name is the
tag prefix. A name that matches two crates, a manifest that cannot be read, or
an exclude list that cannot be parsed stops the check.

**What differs in the checks:**

- SemVer (CHECK 5): a recorded skip, because the crate has no library target.
- Changelog (CHECK 9): the crate keeps no `CHANGELOG.md` and no `changelog.d/`,
  so preflight prints `[SKIP]`. If it gets either one, CHECK 9 applies in
  full.
- Package size (CHECK 10): packaged from the crate's own directory.

**What a tag starts.** `release.yml` treats the crate as library-only and builds
no binary, because the worker ships in the `trusty-summarizer` release. Its
publish dry-run covers the crate's workspace dependencies, then the crate. The
contract and SemVer steps record a skip.

**Steps that stay manual.** `scripts/bump-version.sh` serves `crates/` only. Edit
the version in `workers/summarizer-convert/Cargo.toml` and in the crate's own
`Cargo.lock`. Publish `trusty-summarizer` first when its version changes, then:

```bash
cargo publish --manifest-path workers/summarizer-convert/Cargo.toml
```

**0.3.0 has no tag.** It was published before the checks could run for this
crate. Do not add a tag later. `check-publish-ready.sh`,
`check-tag-publish-parity.sh` and a full preflight fail for 0.3.0 with a missing
tag, and preflight CHECK 4 also fails because 0.3.0 is live. That is correct:
0.3.0 cannot be published again. The next version is the first with a tag.

## Dev lane and release lane

Work runs in one of two lanes. The lane decides what counts as evidence.

**Dev lane** (changes being made, PR open):

- Live checks run the build slot's debug `tm`. The build lease prints the
  slot path on stderr; pass that binary explicitly, e.g.
  `scripts/sandbox_daemon.sh --bin <slot>/debug/tm` (or
  `scripts/sandbox_code_daemon.sh --bin <slot>/debug/tcode`). Both launchers
  refuse a build artifact older than its newest source (the workspace crates
  `cargo tree` names, plus the workspace-wide `Cargo.lock`), and print the
  path and mtime of whatever they run (#10755). `--allow-stale` overrides.
- Local gates are set by the change's test ladder rung. Targeted tests are
  enough; there is no local `cargo doc` run.
- CI tests the affected crates on every PR and the full workspace nightly
  (#14170). Nothing in this lane removes a CI check.

**Release lane** (anything that publishes to crates.io or installs a tagged
build):

- The serial `cargo test --no-fail-fast` harness, a release-profile build and
  `cargo install --locked` are the evidence.
- Nextest-only runs, targeted-only runs and a debug binary are never proof.
- A LARGE release requires the plain `cargo test --workspace --no-fail-fast` run.
  The full `ci.yml` run ([step 4a](#release-steps)) at the exact candidate commit
  is additional and does not replace it. That CI run is nextest over the
  workspace, plus the doc tests.
- A LARGE release also adds what the full `ci.yml` run leaves out:
  - the full set of ignored tests
    ([ignored tests](test-ladder-baseline.md#ignored-tests));
  - the live tests;
  - the minimum-toolchain (MSRV) check of `trusty-code-gui`, which the CI job
    excludes; its tests run in their own CI job;
  - the `python/trusty-architect` suite on Python 3.14, the version its users
    run; CI runs it on 3.12;
  - the feature-gated test passes that only the PR job `affected-test` runs:
    - `cargo test -p trusty-mpm --features sm-memory,manager-memory,memory-test-support --no-fail-fast`;
    - `cargo test -p trusty-secrets --features cli-backends --no-fail-fast`;
    - `TRUSTY_OKF_REQUIRE_SANDBOX=1 cargo test -p trusty-okf --features extract-worker --no-fail-fast`,
      on Linux with bubblewrap. Without the variable, a missing sandbox skips
      its tests.
- `affected-test` has two more feature passes, `unrouted-slack-mcp` of
  `trusty-channels` and `search-feed` of `trusty-okf`. They need no addition:
  `trusty-assistants` turns both features on in a workspace test build.

### Release scale: SMALL or LARGE

The larger class wins whenever any condition matches. The scale changes the
gate set only, not what a release must prove.

🔴 **LARGE: the full regression is green at the exact candidate commit before
publish** (#14240). It is the plain `cargo test --workspace --no-fail-fast` run,
the full `ci.yml` run, and the additions listed under "Release lane" above, the
feature-gated test passes included. The candidate commit is the commit that is
tagged and published. A changed commit needs a new run, and the squash merge of
a release PR makes a new commit. Without passing evidence at that commit, do not publish.
`pre-publish.yml` runs only the ignored tests in
`scripts/prepublish-ignored-tests.tsv`. Only the owner may waive this evidence. The rule for every project is in
[test-scope.md](../../content/skills/tm-workflow/references/test-scope.md),
"When the Full Regression Runs".

**SMALL: a release in the SMALL row of the table below.** A one-crate patch
release that matches the LARGE row is LARGE, because the larger class wins. For
a SMALL release, complete green CI at the exact release commit, the full
`ci.yml` run of [step 4a](#release-steps), counts as the regression run (#14240,
2026-12-25). No separate full regression run is required. The ignored tests need
not run; the release notes list only that crate's ignored tests that did not run,
and a test that `pre-publish.yml` runs counts as run. This is
the Architect's reading of the owner's answers, not the owner's words. The gate
set is in the SMALL row.

| Release scale | Gate set |
|---|---|
| **SMALL**: a patch bump of ONE crate, where every change since its last tag is test ladder rung 1-4, and no other published crate changes version | Rung 4 on the crate: `fmt --check`, `check`, `clippy --all-targets -D warnings`, `test -p <crate> --no-fail-fast`, and `test --no-fail-fast` for each direct dependent. Green PR CI. Release notes that list the crate's ignored tests that did not run. The cargo-publish preflight (semver, dry run, parity). Post-publish `cargo install --locked`, then one live check against the installed binary. |
| **LARGE**: a minor or major bump; a multi-crate wave; any rung-5/6 change since the last tag (security, process lifecycle, persistence, release tooling, MCP/HTTP/UI surface); or the trusty-mpm/tm binary itself | Everything in SMALL, plus: the full set of ignored tests on the release commit (the release notes still list any paid test that did not run), a bare `cargo test --workspace --no-fail-fast` publish gate, the additions listed under "Release lane" above, a code-critic round on the release diff, a pre-publish CI run on the exact tag SHA (additional to the bare workspace run, never instead of it), and live checks for every rung-5/6 issue in the release before the tag is announced. |

The SMALL/LARGE classification above is the current release gate.

## Release Steps

1. Bump the crate version in `crates/<name>/Cargo.toml`.
2. Update any dependent crates that pin that version.

> **Convenience helper:** `scripts/bump-version.sh <crate-dir> <major|minor|patch>`
> automates step 1, the Cargo.lock sync, and the changelog staging. It reads
> the current package `version` from `crates/<crate-dir>/Cargo.toml`, computes
> the next semver, rewrites the package version line in place (dependency
> `version =` pins are left untouched), runs
> `cargo update -p <package-name> --precise <next-version>` so the root
> `Cargo.lock` entry for that package matches the bumped manifest (resolving
> `<package-name>` from the crate's `[package] name` field, which can differ
> from the crates/ directory name — see the `tga` note below; this closes
> issue #3199, where every release PR previously failed CI's `--locked` build
> until a human pushed a manual lock-sync follow-up commit), calls
> `scripts/assemble-changelog.sh <crate-dir> <next-version>` to fold the crate's
> per-PR `changelog.d/` fragments into a `## [<next-version>]` `CHANGELOG.md`
> section and delete the consumed fragments (issue #4476 — it pre-flights that
> assembly with `--check` BEFORE touching `Cargo.toml`, so a changelog problem
> never leaves the repo half-bumped), then **prints — but does not run —** the
> `git tag <prefix>-v<version>` and `git push origin <prefix>-v<version>`
> commands. This preserves the manual-tag convention (the human reviews and
> tags). The tag prefix defaults to the crate-dir name, with the one documented
> exception baked in: `trusty-git-analytics` (package name `tga`) releases under
> the `trusty-git-analytics-v*` tag series, NOT `tga-v*`.
>
> ```bash
> scripts/bump-version.sh trusty-search patch
> scripts/bump-version.sh trusty-git-analytics minor
> ```
>
> 🔴 **A bump that is NOT a release cut takes `--no-changelog`** (issue #5674).
> Fragment consumption is correct at a release cut and wrong when the bump lands
> in the same PR as the source change it accompanies — a `cargo-semver-checks`
> BREAK forcing one mid-PR, say. Those fragments belong to work still in flight,
> and eating them makes `scripts/check_changelog_fragment.sh` fail the PR for
> lacking a fragment the bump just deleted. That happened on PR #5673 and was
> repaired by hand (commit `879b5fe2`). `--no-changelog` bumps the manifest and
> syncs `Cargo.lock`, leaves `changelog.d/` untouched, and prints no tag
> command — the release cut still runs the flagless form and assembles the
> fragments this run left behind.
>
> ```bash
> scripts/bump-version.sh trusty-review minor --no-changelog
> ```
>
> The `--suggest` auto-bump-from-commit-types enhancement noted in #1322/#1345
> is intentionally deferred and not yet implemented.
>
> **Stack release (the stable set as one release, such as 2.0.0):** in the same
> bump, edit `STACK_VERSION` in
> [`crates/trusty-installer/src/commands/stable_set.rs`](../../crates/trusty-installer/src/commands/stable_set.rs)
> by hand to the new stack version. `tctl version` reports it as
> `stack_version`. No manifest exists to carry the value, so no script bumps
> it (#12477).
3. Run `cargo test -p <name>` and `cargo clippy --workspace -- -D warnings`.
4. Commit the version bump.
4a. 🔴 **Dispatch the full tests on the exact release commit, and wait for green,
   before you dispatch `pre-publish.yml` or push the tag** (#14170). A push to
   `main` skips the workspace shards and doctests, so its green run does not
   satisfy the pre-publish gate: the job `CI shards already green for this
   commit` fails with `Rust tests (pre-publish gate)=skipped`. The tag push
   starts that gate too. Nothing dispatches this run for you. It takes about 40
   minutes. Skip this step only when the nightly run already went green on this
   same commit.

   ```bash
   sha=$(git rev-parse HEAD)
   # The commit is the tip of a branch on origin (main, or the release branch):
   gh workflow run ci.yml --ref <branch>
   # main has moved past it. A dispatch takes a branch or tag, never a SHA:
   git push origin "$sha:refs/heads/ci-full/<crate>-<version>"
   gh workflow run ci.yml --ref ci-full/<crate>-<version>
   # Confirm the run is on that commit, then wait for it:
   gh run list --workflow ci.yml --commit "$sha" --event workflow_dispatch
   # Afterwards: git push origin --delete ci-full/<crate>-<version>
   ```

   A new run can take some seconds to appear, so if none is listed, look again
   first. Still none means the branch moved before the dispatch; use the second
   form.
   A squash merge makes a new commit, so a run on the release branch does not
   cover the merge commit.

   When that run is green, dispatch the pre-publish gate on the same commit and
   wait for green again. The tag needs this result (step 4c):

   ```bash
   gh workflow run pre-publish.yml --ref <branch> -f crate=<crate> -f sha="$sha"
   ```
4b. Run `scripts/preflight-publish.sh --check-only <crate-name>` — MANDATORY,
   must pass BEFORE tagging (issue #6508). This is the gate that decides
   whether tagging is allowed: tags here are immutable (see
   [Release Tags Are Immutable](#release-tags-are-immutable) below), so a
   preflight failure discovered only after the tag is already pushed burns the
   version rather than being fixable in place — this is what happened to
   trusty-common 0.46.1 and 0.46.3 in one week. Full rationale and the
   `--check-only`/full-mode split:
   [`.claude/skills/cargo-publish/SKILL.md`, "Step 2b"](../../.claude/skills/cargo-publish/SKILL.md#step-2b-pre-tag-gate-mandatory-issue-6508).

   🔴 **A third standard pre-merge non-pass, alongside `merged-main` FAIL and
   `tag-parity TAG-MISSING` SKIP: `prepublish-gate` FAIL.** On an unmerged
   release branch `.github/workflows/pre-publish.yml` has not been dispatched
   at the branch tip yet, so CHECK 8 reports `NO 'Pre-publish gate' run gated
   <sha>` for every crate — expected, not a real failure. Resolve it by
   dispatching the workflow at the branch tip before trusting the check:
   `gh workflow run pre-publish.yml --ref <branch> -f sha=$(git rev-parse
   HEAD)`, then wait for it, then re-run `--check-only`. Do this as the first
   step of phase 1, not after the first red `--check-only` run — evidence:
   identical `prepublish-gate` FAIL across all 7 crates on branch
   `chore/release-trusty-mpm-2026-09-13` at `3951537e2` (2026-09-13).
4c. 🔴 **The order is: dispatch the evidence runs, wait for green, then tag**
   (#14243). A tag push starts `pre-publish.yml` and `release.yml` together, and
   `release.yml` does not wait, so the green pre-publish run must exist before
   the tag. These stops hold, and none of them has a bypass:

   | Where | Stops when |
   |---|---|
   | `release.yml`, job `release-evidence`: tag push, or dispatch with `dry_run` off | no green pre-publish run gated the exact commit being built; the tag is not on origin; or the tag points to another commit |
   | `content-release.yml`, job `evidence`: `dry_run` off | the released commit (`commit`, or main's tip) has no finished, green, full `ci.yml` run, shards included |
   | `content-release.yml`, job `package` | the named `commit` is not a full sha that was once main's tip; or `check_content.py tree` or `leaks` from `main` fails on that commit's `content/` |
   | `scripts/preflight-publish.sh`, CHECK 8 | no green pre-publish run gated `HEAD` |

   A pre-publish run counts only if a push or a dispatch in this repository
   started it, and its own `pre-publish.yml` is the one at the gated commit or its
   commit is on `main`; any other run is ignored and named in the log. A green run
   still counts when another run for the same commit is red.

   Absent, red, pending and unreadable evidence, and evidence for another
   commit, all stop. Read the failed job, get the run green at that commit, then
   rerun the job. To republish a tag by hand, dispatch `release.yml` with
   `--ref <tag>`. A dry run needs no evidence and publishes nothing.

   Only the owner may waive regression evidence, and no waiver method exists yet.
   `PREFLIGHT_GATE_UNVERIFIED` is ignored.

   🔴 **These stops check SMALL-strength evidence only:** the full `ci.yml` run
   and the pre-publish gate. Nothing records the LARGE additions listed under
   [Dev lane and release lane](#dev-lane-and-release-lane). For a LARGE release,
   check those by hand at the release commit before you push the tag.
5. Create the tag: `git tag <crate-name>-v<version>`.
6. Push the tag: `git push origin <crate-name>-v<version>`.
7. Run `scripts/check-publish-ready.sh <crate-name>` (or
   `make publish-check CRATE=<crate-name>`) — must pass before publishing. See
   [Publish-Only-From-Merged-Main Guard](#publish-only-from-merged-main-guard-issue-2227) below.
   Also runs automatically post-merge: `make version-parity-check` (or wait
   for `.github/workflows/version-parity.yml` on the merge commit) — see
   [Version-Parity Guard](#version-parity-guard-issue-3366) below.
7b. Run `scripts/preflight-publish.sh <crate-name>` immediately before step 8 —
   the post-tag counterpart of step 4b, now that the tag exists. Its CHECK 6
   is the one that catches a tag left behind by a fast-forward — see
   [Tag/Publish-Commit Parity Guard](#tagpublish-commit-parity-guard) below.
   🔴 If main moved between steps 5 and 7 and you fast-forwarded this checkout
   to satisfy the merged-main check, the tag from step 5 is now stale. Reset the
   checkout back to the tag (`git reset --hard <crate-name>-v<version>`) and
   publish that commit; do not publish with the two disagreeing, and do not try
   to move the tag — [tags here are immutable](#release-tags-are-immutable).
8. Publish: `cargo publish -p <crate-name>`.
   - **UI-embedding crates** (trusty-search, trusty-memory, trusty-analyze): prefix with `SKIP_UI_BUILD=1`:
     ```bash
     SKIP_UI_BUILD=1 cargo publish -p <crate-name>
     ```
     The committed UI bundle is already in the repo; without this flag, `build.rs` will attempt to invoke `pnpm` inside cargo's verification tarball, which fails because it tries to modify files outside `OUT_DIR`.

     **This is not optional for `trusty-console`** (verified via `cargo package --list`): its `Cargo.toml` `include` list ships only the pre-built bundles, never `ui/src` — so `cargo publish`, with or without `SKIP_UI_BUILD`, can never rebuild the UI from source during packaging. Before running step 8 for any UI-embedding crate, confirm the committed bundle is actually current: `bash scripts/check-ui-bundle-freshness.sh <crate>` compares a digest of the source against the stamp recorded in the bundle (issue #3606) — no rebuild needed. `.github/workflows/ui-bundle-freshness.yml` runs the same check on every push to `main`, and `preflight-publish.sh` CHECK 7 runs it again immediately before publishing. If it reports `BUNDLE-STALE`, regenerate: `cd crates/<crate>/ui && pnpm install --frozen-lockfile && pnpm run build`, then `bash scripts/stamp-ui-bundle.sh <crate>` to record the new source digest — and commit before publishing. Do not rely on `cargo publish --dry-run` to catch this — see the `publish-dry-run` job's header comment in `release.yml` for why it structurally cannot.
9. 🔴 Install the binary from the registry, run from OUTSIDE the workspace
   directory: `cargo install <crate-name> --version <version> --locked` (for
   crates with binaries, e.g. trusty-search, trusty-mpm). **Never `cargo
   install --path`** — per [ADR-0043](../adr/0043-cargo-bin-policy.md), a
   path install carries no provenance once its source worktree is reclaimed,
   which is exactly what happens after this release's PR merges and the
   worktree gets cleaned up; `tm doctor binary_provenance` FAILs on that
   binary from then on ([#8561](https://github.com/bobmatnyc/trusty-tools/issues/8561)).
   No local build step is needed first — the registry install builds from the
   published source.
10. Close the release's milestone the same day it publishes, and move any
   issue still open in it to the next milestone of the same kind (bugfix or
   feature) — the release report names the moved issues (owner ruling
   2026-09-25). An issue whose fix shipped in this release and only awaits
   live verification (Merged, awaiting Deployed) stays in the
   milestone that just closed.

> **Site link (owner ruling):** every crate's `Cargo.toml` `homepage` field
> points at `https://trustytools.dev`, and the `release` job in
> `.github/workflows/release.yml` prepends `Site: https://trustytools.dev` to
> the GitHub Release notes it generates from `cliff.toml`.

### iOS app: internal TestFlight (#13125)

Every numbered build of the iOS app in `assistants-app-native/` goes to internal
TestFlight. It runs on a Mac with a team in Local.xcconfig; CI has none.
An internal TestFlight build is not a publish and needs no regression run
(#14240, 2026-12-25).

1. Bump `CURRENT_PROJECT_VERSION` in `assistants-app-native/project.yml` in a
   PR, then run `xcodegen generate` on the release Mac after it merges.
2. Build the Trusty scheme. Its postAction runs
   `iPhone/Tools/publish-testflight.py <version> <build> --enqueue`, which
   archives, checks the archive's bundle ID, version and build, and uploads with
   `testFlightInternalTestingOnly`. To retry by hand, run
   `python3 iPhone/Tools/publish-testflight.py <version> <build>` from
   `assistants-app-native/`.
3. The credential is the Apple developer account signed in to Xcode on the
   release Mac (login Keychain, managed by Xcode). No App Store Connect API key
   is used.
4. A receipt, `build/ios/TestFlight/<version>-<build>.uploaded` (gitignored),
   makes a repeat build of the same number upload nothing. A checkout with no
   `DEVELOPMENT_TEAM` in `Config/Local.xcconfig` uploads nothing and exits 0.
   Codex built and uploaded build 23 by hand from its own checkout; no build
   has yet been uploaded by the automated step from this tree. Build 22 was
   uploaded from another checkout.
5. Confirm App Store Connect shows the build processed before telling testers.

Details: [`assistants-app-native/iPhone/README.md`](../../assistants-app-native/iPhone/README.md#testflight-releases).

## Publish-Only-From-Merged-Main Guard (issue #2227)

🔴 **Publish only from `main` or a `release/<crate>-<semver>` branch — never an
unmerged feature branch.** Owner ruling D96 on #10388 (2026-10-28) added the
release-branch family; the #2227 intent (2026-07) is unchanged. One script,
`scripts/check-tag-ancestry.sh`, holds the rule for `release.yml`, GUARD 1/2
below and preflight CHECK 1. It fetches `main` and `release/*` and fails closed;
a branch qualifies only when it matches
`^release/[a-z0-9]+(-[a-z0-9]+)*-MAJOR.MINOR.PATCH(-pre)?$`, so `release/d66`
and `release/2026-07-07-workspace` do not. A commit on `main` passes by
reachability. A release `<crate>-vX.Y.Z` from a release branch passes only when
the commit is that branch's TIP and the crate's `Cargo.toml` at that commit
says `version = "X.Y.Z"`; the callers pass the tag or crate and version. `scripts/check-publish-ready.sh <crate-name-or-dir>` (also
exposed as `make publish-check CRATE=<crate-name-or-dir>`) is a mandatory
preflight gate that must pass before running `cargo publish -p <crate-name>`.

It re-fetches the TRUE `origin/main` tip via `git ls-remote origin
refs/heads/main` (never trusting a possibly-stale local
`refs/remotes/origin/main`) and enforces two guards:

1. **GUARD 1 (merged-main)** — current HEAD must be reachable from
   `origin/main` or a qualifying release branch (`check-tag-ancestry.sh`).
2. **GUARD 2 (version tag on main)** — the release tag `<crate>-v<version>`
   must be pushed to origin and its commit must pass the same rule.
   For `trusty-git-analytics`, this is `trusty-git-analytics-v<version>` only.

Either guard failing aborts with an actionable message and a non-zero exit
code; both passing prints an "OK — safe to publish" line and exits 0.

**Why**: issue #2209 — a publish ran from an unmerged feature branch that was
missing a P0 fix. That branch's build became the crates.io "latest" version,
and every concurrent worktree session that subsequently ran
`cargo install <crate>` silently picked up the regressed build until the
mistake was caught. Because this repo routinely runs multiple concurrent
Claude Code worktree sessions, "publish from whatever branch happens to be
checked out" is a correctness hazard, not just a process nicety — this script
turns "publish only from merged main" into a mechanical gate instead of a
convention someone can forget under pressure.

**Escape hatch (rare, deliberate use only)**: setting `ALLOW_UNMERGED_PUBLISH=1`
downgrades both guard failures to a loud warning and exits 0 instead of
failing. Use it only when you have a specific, understood reason to publish
from an unmerged commit; the default path is always "merge to main first."

**The same rule applies to LOCAL installs (issue #4462)**: `tm reinstall
--binary` re-runs `cargo install --path <dir>` against whatever source
directory cargo's ledger recorded, and `tm` is ONE global binary shared by
every managed session on the machine — installing from a worktree that predates
a fix regresses that fix for all of them at once, silently, because the binary's
own version number does not move when its source is merely stale. The command
now refuses when the source's `HEAD` is behind `origin/main`, and names
`TRUSTY_MPM_ALLOW_STALE_INSTALL=1` as the deliberate override. It refuses on
positive evidence only: a source that is not a git repository, has no
`origin/main`, or has no usable `git` warns and installs.

**Independently enforced in CI (issue #3366)**: this same rule is now also a
mechanical gate on the tag-triggered binary-release pipeline itself, not just
something a human is instructed to check before `cargo publish`.
`.github/workflows/release.yml`'s `preflight` job fetches full history and
runs `git merge-base --is-ancestor` on the ACTUAL tagged commit (dereferenced
via `HEAD^{commit}`, never trusting `github.sha` or a naive `github.ref ==
'refs/heads/main'` string comparison — the latter can never match on a tag
push and would silently disable every release) against the true
`origin/main` tip. A tag pushed from an unmerged branch now fails this job
loudly and the whole pipeline — build, release, homebrew-bump, and the
publish-dry-run job below — is skipped rather than silently proceeding.

## Tag/Publish-Commit Parity Guard

🔴 **The release tag must name the commit `cargo publish` actually ships.**
`scripts/check-tag-publish-parity.sh <crate> [version]` enforces it, and
`scripts/preflight-publish.sh` runs it as CHECK 6 with no override — except
that a `TAG-MISSING` finding under `--check-only` is a pass-through `[SKIP]`,
not a failure: no tag is expected to exist yet at the pre-tag gate (issue
#6508). See [`.claude/skills/cargo-publish/SKILL.md`, "Step 2b"](../../.claude/skills/cargo-publish/SKILL.md#step-2b-pre-tag-gate-mandatory-issue-6508).

**The defect it closes.** Nothing bound the tag to the upload. Step 5 tags,
step 8 publishes, and the two gates in between check different things:
`check-publish-ready.sh` GUARD 2 asks whether the tag's commit is an ANCESTOR
of `origin/main`, and `preflight-publish.sh` CHECK 1 asks whether HEAD EQUALS
`origin/main`. A tag several commits behind HEAD satisfies both. That is the
exact state a release run lands in whenever `main` moves between steps 5 and 7
and the run is fast-forwarded to satisfy CHECK 1 — which is the documented way
to satisfy it.

**What happened on 2026-08-11.** `tga-v2.17.0` points at `246e4ca2`; the
published crate's `.cargo_vcs_info.json` records `7d5cf82e1`, two
`trusty-search` commits later. Every gate was green.
A `git diff 246e4ca2 7d5cf82e1` over the crate's directory is empty, so that
tag misrepresents nothing — luck, not design. Had any intervening commit
touched the crate, `git checkout tga-v2.17.0` would show a tree that is not
what shipped. `trusty-review-v0.15.0`, cut at the same `246e4ca2`, is
consistent only because it published before the fast-forward.

**What it checks.** The tag's commit (dereferencing annotated tags, preferring
origin over local refs, accepting both the crate-dir and `tga` alias series)
against `git rev-parse HEAD` — the sha1 `cargo package` writes into
`.cargo_vcs_info.json`. Four named findings: `TAG-MISSING`, `TAG-SPLIT` (the
two alias series disagree), `TAG-DRIFT` (the fast-forward case, whose message
lists the commits added since the tag and tells you to reset the checkout onto
it), and `VCS-INFO-MISMATCH`.

**After publishing**, confirm what cargo recorded rather than what it was
expected to record — this is the only check that still works once the upload
has happened, and it is what made 2026-08-11 provable:

```bash
scripts/check-tag-publish-parity.sh --vcs-info auto <crate>
```

It reads `target/package/<pkg>-<version>/.cargo_vcs_info.json` and fails if it
is absent, unreadable, or records a commit other than the tag's. This is a
separate explicit step rather than part of CHECK 6 because cargo leaves that
artifact on disk indefinitely: reading whatever happens to be there would fail
a legitimate release whose dry-run predated a rebase, and a gate that cries
wolf gets routed around.

**Residual gap, stated plainly.** A human can pass preflight, fast-forward, and
then publish. Closing that needs the tag and the upload to be one command, and
`cargo publish` is not ours to wrap. The post-publish `--vcs-info` run detects
it, before the tag becomes something anyone has relied on.

**Tested by** `scripts/check-tag-publish-parity-selftest.sh` (CI:
`.github/workflows/ci.yml`, job `parity-selftest`), which builds a synthetic repo per
failure and asserts the finding code, not just a non-zero exit. CI runs the
self-test rather than the gate: on a tag push the workflow checkout IS the
tagged commit, so the comparison is true by construction and proves nothing.

## Release Tags Are Immutable

🔴 **A pushed `*-v*` tag cannot be moved, force-updated, or deleted.** An
enforcing GitHub ruleset rejects all three with `GH013`, and `admin: true` on
the account does not lift it. The ruleset does not appear in
`gh api repos/bobmatnyc/trusty-tools/rulesets` or in the branch-protection
endpoint, so the first sign of it is the rejected push.

This repo documented a "re-tag before publishing" recovery for years. It never
worked here. Issue #6178 proved it on 2026-08-22: a force-update and a delete
were both attempted against real stranded tags and both were rejected.

**What to do instead**, by situation:

| Situation | Remedy |
|---|---|
| Tagged, then fast-forwarded; the tagged tree is fine to ship | `git reset --hard <tag>`, re-run preflight, publish. Move the checkout, never the tag. |
| Tagged a commit that can never pass the publish gate | The version number is **burned**. Bump to the next version, tag fresh, publish that. |
| Already published, and `--vcs-info` reports `VCS-INFO-MISMATCH` | The tag permanently misstates what shipped and cannot be corrected. Record it, and bump-and-re-release only if a truthful tag matters more than a spent version number. |

**Proven 2026-08-22.** `trusty-search-v0.49.0` and `trusty-review-v0.24.0` are
stranded at `4af0ef8ee` — a commit whose tree cannot pass the publish gate — so
both version numbers are permanently spent. The release shipped as
`trusty-search-v0.49.1` and `trusty-review-v0.24.1`.

**The cheap prevention** is ordering: tag as late as possible, immediately
before `cargo publish`, once every other gate is already green. A tag that
exists for thirty seconds has nothing to strand.

## Publishing a Pre-release (#13797)

A published GitHub release is immutable here: its files cannot be added or
changed, and deleting it burns the tag name. A version with a `-` (for example
`2.0.0-rc.2`) is published by `scripts/publish-prerelease.sh`, which drafts the
release, uploads the files, compares them with the build matrix and publishes
last.

🔴 **Every platform in the build matrix is required for a pre-release**, legs
marked `best_effort` included. When a file was not built, the job uploads the
others to the draft, fails, and names each missing file. A rerun of the failed
job continues from that draft. A rerun of the `release` job alone builds
nothing, so check that the failed build leg runs again too. If it does not, use
"Re-run all jobs"; files that changed are replaced in the draft.

| The `release` job | What exists | What to do |
|---|---|---|
| Green | The pre-release with all its files, not marked latest | Nothing |
| Red, "Missing file(s), not built" | One draft with the built files | Fix the build leg, then rerun as described above |
| Red, "stays unpublished" | One draft | Fix the cause, then use "Re-run failed jobs". The job continues from the draft |
| Red, "Nothing was created" | No new release | Same |
| Red, "already published" | An immutable release | Compare its files with the build matrix. If one is missing, cut a new version |
| Red, "drafts exist" | Two or more drafts | Delete the wrong drafts by hand, then rerun |
| Red, "unexpected file" | One draft with a file the build did not make | Delete that file or the draft by hand, then rerun |

Only one run publishes a given tag at a time, whatever ref started it; runs for
other tags do not wait. A later run waits for the running `release` job. Then,
for a pre-release, it finds the published release and stops; for a stable tag,
the release action fails instead, because a published release takes no files. A
manual run never cancels a running publish and is never cancelled while its
publish runs, but a third run for one tag may replace a waiting one, which has
written nothing and can be rerun.

🔴 **Cancel the old run before a tag is pushed again.** A second push cancels the
older tag run, but not a manual run for that tag. After the publish call nothing
can repair the release. Before it, a cancelled pre-release leaves a draft, and
the next run replaces the files whose size or sha256 differ.

Do not publish the draft by hand: that skips the comparison. A tag runs the
workflow and the script from its own commit, so a fix here reaches only tags cut
after it. A stable version still goes through `softprops/action-gh-release`,
which drafts first as well. Before that, `publish-prerelease.sh check-stable`
reads the release of the tag. A 404 means "no release yet" and the job goes on;
any other failed or unreadable answer stops the job before anything is written,
and a rerun repeats the check.

## Version-Parity Guard (issue #3366)

🟡 **Cargo's 0.x rule applies: for a `0.y.z` crate the breaking bump is MINOR.**
A `0.y` member's MINOR bump also requires widening its root
`[workspace.dependencies]` row (`version = "0.y"`); a PATCH does not. The gate is
`scripts/check_workspace_dep_versions.sh`, a step of issue #4421's
`pr-version-bump` job — see [ci-scripts.md](ci-scripts.md). (Moved here from
`CLAUDE.md` by #7423.)

🔴 **Before bumping a crate's version, confirm it hasn't already drifted.**
`scripts/check-version-parity.sh` (also `make version-parity-check`) compares
every publishable crate's local `src/` tree against the crates.io tarball for
that crate's CURRENT (pre-bump) `Cargo.toml` version. If that version is
already live and the source no longer matches it, the crate is flagged as
drifted — source changes landed on `main` without a version bump, so the
version number on crates.io no longer describes what's actually in the repo.

This runs automatically on every push to `main`
(`.github/workflows/version-parity.yml`), so drift is caught right after it
merges instead of being discovered later as a `cargo publish --dry-run`
failure (which is exactly how issue #3366 was found: `trusty-common` and
`trusty-agents-common` had each drifted this way, and `cargo publish -p
trusty-mpm --dry-run` failed with "symbol not found" errors for symbols that
only existed in the unpublished, drifted source).

The check fails CLOSED: if a crate's live/local comparison can't be verified
(registry unreachable, unexpected response), that counts as a failure, never
a silent pass. See `crates/trusty-publish-guard` for the underlying engine.

For the cross-crate publish-ORDERING hazard (a related but distinct problem —
publishing a crate before a sibling it depends on is live), see
`scripts/publish-dry-run-order.sh` / `make publish-dry-run-order`, documented
in `.claude/skills/cargo-publish/SKILL.md` under "Cross-Crate Publish
Ordering." This ALSO now runs automatically and independently of human
memory: every `*-v*` tag push runs it via `.github/workflows/release.yml`'s
`publish-dry-run` job, scoped to just the tagged crate and its publishable
dependency closure (not the whole workspace, and not on every PR — see that
job's header comment for the cost/scope tradeoff). It is deliberately NOT a
dependency of the binary build/release jobs (a failing crates.io dry-run says
nothing about whether the GitHub binary tarball is safe to build), but its
own failure still turns the tag's workflow run red.

## Preflight Build Acceleration

The preflight's one compiling step is CHECK 5, which runs `cargo semver-checks`
through `scripts/check_semver.sh`. It builds rustdoc for the crate under test
and for its whole dependency closure. A fresh worktree has no `target/`, so it
compiles `openssl-sys` and the rest of the closure from zero — and this repo's
worktree discipline makes fresh worktrees the normal case.

When `sccache` is on PATH, that subprocess runs under `RUSTC_WRAPPER=sccache`.
sccache caches compiler outputs keyed by input hash, so a worktree cargo has
never seen still gets its dependency closure from cache instead of recompiling
it. `scripts/lib/build_accel.sh` resolves it; `scripts/check_semver.sh` prints
one `build-accel:` line per run saying which mode it is in.

| Knob | Default | Turn it off with |
|---|---|---|
| `RUSTC_WRAPPER=sccache` on the semver-checks subprocess | on when `sccache` is on PATH | `PREFLIGHT_NO_SCCACHE=1` |

`PREFLIGHT_NO_SCCACHE=0` is **not** an opt-out — only a non-empty value other
than `0` disables the wrapper.

**One-time per-machine prerequisite.** sccache is not vendored and nothing
installs it for you. On a laptop that wants the speedup:

```bash
brew install sccache
```

Nothing else to configure. A machine without it runs the preflight exactly as
before and says so in the `build-accel:` line; that is not a warning to act on.

Measured on this workspace, `bash scripts/check_semver.sh --crate
trusty-embedderd` (196 checks, gate green in every row):

| State | Wall clock |
|---|---|
| Cold `target/`, cold sccache | 49.8s |
| Cold `target/`, warm sccache — 347 of 347 compile requests served from cache | 18.9s |
| Warm `target/` (cargo's own reuse, unchanged by this) | 3.1s |

The middle row is what the wrapper buys: a target directory cargo has never seen
still gets its dependency closure from cache rather than rebuilding it. The
third row is cargo's existing behaviour within one checkout and owes nothing to
sccache.

**It cannot change a verdict.** A wrapper changes which process invokes rustc,
not what rustc is invoked on, what the crate's public API is, or what
cargo-semver-checks compares. A cache that served a wrong object would fail the
build; a failed build prints no `N checks:` summary line; and
`check_semver.sh` classifies a missing summary as NO VERDICT (exit 3) — the same
loud stop a rustdoc crash gets, never a skip and never a pass. The `0 compared`
+ `[PASS]`-is-unreachable contract (#5620) is untouched.

**Nothing is exported.** The assignment is built as an `env` prefix on the
`cargo semver-checks` subprocess alone, so the `cargo publish` you run after the
preflight passes inherits nothing from it.

### Why there is no persistent target directory

A persistent `CARGO_TARGET_DIR` for the SemVer gate was built, measured, and
rejected. This section records the measurement so it is not re-attempted.

`cargo-semver-checks` 0.50.0 has **no `--target-dir` flag** — checked against
the installed binary's `check-release --help`. The only mechanism is the
`CARGO_TARGET_DIR` environment variable, and the tool's *inner* `cargo doc`
invocation honours it too. Setting it moves the current crate's rustdoc JSON
out of

```
<target>/semver-checks/local-<pkg>-<ver>-<triple>-<hash>/target/doc/<pkg>.json
```

and into a flat

```
<target>/doc/<pkg>.json
```

keyed by crate **name alone** — no version, no feature-set hash. Verified in
both directions on `trusty-embedderd`: with the variable unset the differ reads
the versioned path and exits 0 having compared 143 public items; with it set the
versioned directory contains only `Cargo.toml`, `lib.rs` and `Cargo.lock`, and
the differ exits 3. Two consequences:

1. `scripts/check_semver_types.sh` globs the versioned path, finds nothing, and
   reports NO VERDICT. Preflight CHECK 5b is advisory, so it does not block a
   publish — it just silently stops covering the type substitutions
   `cargo-semver-checks` is known to miss.
2. The flat path is **shared**. The whole point of a persistent directory is
   that worktrees share it, and this repo runs gates in parallel worktrees. Two
   concurrent runs on the same crate write the same file, so the differ can read
   another worktree's source and report a result about the wrong tree.

The differ's per-version, per-feature-hash directory and its
refuse-on-ambiguity guard are what prevent that mixing, and `CARGO_TARGET_DIR`
flattens both away. A stale cache changing an answer is the one thing this
change was not allowed to introduce, so the knob was dropped. sccache gets the
cross-worktree win without moving any artifact.

The baseline half of the cache (`<target>/semver-checks/cache/`) *is* placed
correctly under `CARGO_TARGET_DIR`; only the current crate's document moves.
That asymmetry is why the problem does not show up as an obvious failure.

**An ambient `CARGO_TARGET_DIR` does the same damage, so the gate unsets it.**
Not setting one ourselves is a weaker guarantee than it looks: an *inherited*
value relocates the rustdoc JSON identically. This repo sanctions exporting one
— DOC-66 §6.2/§6.4 lists a shared `CARGO_TARGET_DIR` as an opt-in disk-saving
strategy for worktrees, and `vmtest-harness/lib/provision.sh` exports one
specifically so it survives into cargo's children — so a developer who adopts
either would silently lose CHECK 5b. `semver_checks_run` therefore neutralises
it for that one subprocess.

It uses `env -u CARGO_TARGET_DIR`, **not** `CARGO_TARGET_DIR=`. An empty value
is not "use the default" to cargo, it is a hard error:

```
error: the target directory is set to an empty string in the `CARGO_TARGET_DIR` environment variable
```

(verified against `cargo metadata`, exit 101). The empty spelling would turn an
ambient variable into a failed gate. Verified end to end: with
`CARGO_TARGET_DIR=/tmp/ambient-ctd` exported, the gate passes, the rustdoc JSON
lands at the versioned path under `<repo>/target/semver-checks/`, the differ
compares 143 items and exits 0, and `/tmp/ambient-ctd/doc/` is never created.

**Tested by** `scripts/build_accel_selftest.sh` (detection, the opt-out, the
mode line, and an assertion that the library sets no `CARGO_TARGET_DIR`) and
`scripts/check_semver_selftest.sh` cases 25-27 (the wiring: that the wrapper
reaches the cargo subprocess and `CARGO_TARGET_DIR` does not, that the opt-out
reaches it, and that a build failure under the wrapper still exits 3). Both run
in `.github/workflows/semver-checks.yml`.

## macOS Code-Signing Critical Alert

🔴 **Never `cp target/release/<binary> ~/.cargo/bin/<binary>` on macOS.**

`cargo build` ad-hoc ("linker-signed") signs every release binary, and the
kernel's code-signing cache is keyed by the executable's `cdhash`. A plain
`cp` over an existing on-PATH binary can leave the kernel with a stale
cached identity, so the next exec is SIGKILL'd with
`EXC_CRASH / CODESIGNING — Taskgated Invalid Signature` **before any code
runs** — the process dies with `zsh: killed` and zero output, which looks
exactly like an OOM kill but is not. `cargo install` writes to a temp path
and renames atomically, which keeps the cache consistent. If you must copy
manually, follow it with `codesign --force --sign - ~/.cargo/bin/<binary>`
to regenerate the ad-hoc signature against the final file.

## Developer ID Signing for Persistent macOS TCC Grants (fixes #873, #2558)

### TCC Scope Summary — read this before re-granting anything

🟢 **Full Disk Access scope: `trusty-search` and external-volume daemons
only.** `trusty-mpm` / `tm` does **NOT** require FDA re-granting — the daemon
manages tmux sessions and git worktrees under `$HOME` only and never reads
TCC-protected or external (`/Volumes/…`) paths. `trusty-memory` and
`trusty-analyze` read `$HOME` locations only and also do NOT require FDA.

🟢 **App Data TCC scope: `trusty-mpm` IS in scope — a *different* category
than FDA above** (owner-authorized extension, #2558, 2026-07-14). `tm` reads
other apps' `$HOME` containers (Claude config dirs, tmux state), so macOS
re-prompts `'trusty-mpm' would like to access data from other apps` after
every ad-hoc-signed rebuild, for the same cdhash-identity reason FDA does.

🔴 **"No FDA" is not "no signing" — do not read the first bullet as an
exemption from the rest of this section.** Until 2026-08-06 that bullet was
the only mention of `trusty-memory` here, and its absence from
`SIGNABLE_BINARIES` was easy to mistake for a decision it never was. FDA is
one TCC category out of several. `trusty-memory` and `trusty-analyze` need no FDA
*and* need a stable Developer-ID identity, because `trusty-memory setup`,
`trusty-memory migrate`, and `trusty-analyze setup --global` walk `$HOME` to
depth 8 looking for
`.claude/settings*.json` (`trusty_common::claude_config::discover_claude_settings`)
and rewrite the ones they find. That walk skips `Library` and `Applications`
but not `~/Desktop`, `~/Documents`, or `~/Downloads` — the macOS
Files-and-Folders categories, keyed by cdhash exactly like FDA and App Data.
Its own store under `~/Library/Application Support/trusty-memory/` is NOT the
reason; an application's own data directory is not TCC-protected. See
[Signed Install: trusty-memory](#signed-install-trusty-memory) and
[Signed Install: trusty-analyze](#signed-install-trusty-analyze) below.

🟢 **`trusty-review` and `trusty-audit` need no Developer-ID signing — neither
is a persistent daemon.** `trusty-review` runs only as a Claude Code MCP stdio
child per the managed `.mcp.json` (`serve --stdio`,
`crates/trusty-mpm/src/core/mcp_config.rs`), or as a one-shot `report` child of
`tga`/`trusty-audit`; `trusty-audit` itself is a one-shot CLI (`trusty-audit`
and `taudit` are the same `src/main.rs`, no daemon mode). Neither walks `$HOME`
nor touches a TCC-protected category, and each reads only the repository
checkout and the config paths its caller names. Ad-hoc signing is the correct
end state for both — owner ruling 2026-09-07 for `trusty-audit` ("leave ad hoc
for now") and #4750 for `trusty-review` — so neither has a `tctl sign` target
and neither belongs in `SIGNABLE_BINARIES`
(`crates/trusty-installer/src/commands/macos_signing/mod.rs`).

**Do not cross the categories:** granting `trusty-search` Full Disk Access does
nothing for the `trusty-mpm` App-Data prompt, and `trusty-mpm` never needs —
and should never be granted — Full Disk Access. Re-signing with a stable
Developer-ID identity (below) fixes every category permanently, each for
the binary that actually needs it.

### The Problem

`cargo install` produces a new binary with a new **cdhash** every time it
runs (ad-hoc / linker-signed). macOS TCC keys grants by cdhash, so every TCC
category is revoked after every reinstall — Full Disk Access for
`trusty-search` (`#873`), and (owner-authorized scope extension, 2026-07-14,
#2558) App Data access for `trusty-mpm`: `tm` reads other apps' `$HOME`
containers (Claude config dirs, tmux state), so macOS re-prompts `'trusty-mpm'
would like to access data from other apps` on every ad-hoc-signed rebuild. The
workaround for either category is to re-grant/re-approve manually each time —
tedious and easy to forget.

### The Fix: Developer ID Application Signing

Signing with a Developer ID Application certificate + a fixed `--identifier`
per binary makes the **designated requirement (DR)** stable across rebuilds.
TCC matches the DR, not the cdhash, so the grant persists permanently — for
both the FDA (search) and App Data (mpm) categories.

### Single Source of Truth (#2558)

The identifier scheme, signing flags, and guidance text live in exactly one
place: `crates/trusty-installer/src/commands/macos_signing/mod.rs`. Both
`tctl install` (automatic, fail-soft post-install hook) and the standalone
`tctl sign <target>` command (hard-failing, for local-source builds or
re-signing) call into it — there is no second, independently-maintained
implementation. `scripts/install-trusty-search-signed.sh` is a thin wrapper:
it still runs `cargo install` from local source (the one thing `tctl install`
cannot do), then shells out to `tctl sign trusty-search` for the actual
codesign step.

🔴 **Identifier migration notice (PR #2657 review):** #2558 canonicalized
`trusty-search`'s / `trusty-embedderd`'s `--identifier` from the short-form
`com.trusty.search` / `com.trusty.embedderd` (used by the pre-PR `tctl
install` hook) to the full-form `com.trusty.trusty-search` /
`com.trusty.trusty-embedderd` (matching the script and the launchd label
convention). Changing the identifier changes the designated requirement (DR),
which **invalidates any existing FDA/App-Data grant keyed to the old value** —
the same `indexes:2` symptom #873 originally described. To avoid a *silent*
re-break, every signing path (`tctl install`'s hook and `tctl sign`) now reads
the binary's CURRENT on-disk identifier before re-signing
(`macos_signing::current_identifier`, via `codesign -d`) and prints a loud,
distinct notice when it is about to change:

```
trusty-installer: ⚠ IDENTIFIER CHANGE for trusty-search: com.trusty.search -> com.trusty.trusty-search.
Existing macOS Full Disk Access / App Data grants keyed to the old identifier will STOP MATCHING
after this signing — re-grant/re-approve once after this install.
```

If you see this notice, re-grant FDA (search) or re-approve the next App-Data
prompt (mpm) exactly once — subsequent reinstalls will not re-trigger it,
since the identifier is now stable at the canonical value.

🟡 **Hardened Runtime split (PR #2657 review, PM decision):** `--options
runtime --timestamp` (Hardened Runtime) is gated per binary set and signing
context rather than always-on, to preserve BOTH pre-PR behaviors exactly:

| Set | `tctl install` auto-hook | `tctl sign` / wrapper script (explicit) |
|---|---|---|
| `trusty-search` / `trusty-embedderd` | **off** (pre-PR hook behavior) | **on** (pre-PR script behavior) |
| `trusty-mpm` | **on** | **on** |
| `trusty-agents` (`tagent`) | N/A — not a `tctl install` member (#4277) | **on** |
| `trusty-memory` + `trusty-memory-mcp-bridge` | **off** (same ONNX exposure as trusty-search) | **on** |
| `trusty-analyze` | **off** (same ONNX exposure as trusty-search) | **on** |
| `trusty-architect` (37 `trusty-architect-*` binaries, #12265) | **off** (untested under Hardened Runtime) | **on** |

trusty-search/embedderd load an ONNX runtime dylib, and Hardened Runtime's
library-validation restriction has not yet been empirically verified safe for
that load path — flipping the automatic hook to hardened-by-default risked
silently breaking `tctl install trusty-search` on every machine with a
Developer ID cert already installed. trusty-memory and trusty-analyze take the same
conservative side of the split — trusty-memory links `ort`/`fastembed`
through the `trusty-common` `embedder` and `embedder-bundled-ort` features it
names itself (through `memory-core` until #9271), trusty-analyze as
a direct dependency (`cargo tree -p <crate> -i fastembed` confirms each on its
own), so both carry the identical unverified exposure. trusty-mpm and tagent
load no dylibs, so they are hardened unconditionally. **This split does not affect TCC grant stability** —
that depends on `--identifier` + Team ID, not `--options runtime` — only on
notarization eligibility and dylib-validation strictness. See the tracking
issue linked from PR #2657 for lifting this split once ONNX-under-Hardened-
Runtime is verified.

### One-Time Certificate Setup

1. **Enroll in the Apple Developer Program** (if not already enrolled):
   https://developer.apple.com/programs/enroll/

2. **Issue a Developer ID Application certificate** via one of:
   - Xcode → Settings → Accounts → select your Apple ID → Manage
     Certificates → "+" → "Developer ID Application"
   - https://developer.apple.com/account/resources/certificates/list →
     "+" → Developer ID → Developer ID Application → download the `.cer`

3. **Install the certificate** in your login keychain:
   - Double-click the downloaded `.cer` file — Keychain Access opens and
     imports it automatically.
   - Or drag the `.cer` into Keychain Access → login keychain.

4. **Verify the certificate is visible**:
   ```bash
   security find-identity -v -p codesigning | grep 'Developer ID Application'
   # Expected output (identity string varies by account):
   # 1) AABBCCDDEEFF "Developer ID Application: Your Name (TEAM1234)"
   ```

### Signed Install: trusty-search

Use `scripts/install-trusty-search-signed.sh` (or `make install-search-signed`)
instead of bare `cargo install`:

```bash
# From the repo root — installs from source and signs both binaries
scripts/install-trusty-search-signed.sh
# or
make install-search-signed
```

The script:
1. Runs `cargo install --path crates/trusty-search --locked` (installs
   `trusty-search` and the bundled `trusty-embedderd` and `trusty-embedderd-py`
   to `~/.cargo/bin/`; the launcher joined the set in #9468 and #9973).
2. Shells out to `tctl sign trusty-search --dir ~/.cargo/bin`, which:
   - Auto-detects the Developer ID identity from the login keychain (or honours
     `TRUSTY_SIGN_IDENTITY`).
   - Codesigns all three binaries with:
     - `--identifier com.trusty.trusty-search` / `com.trusty.trusty-embedderd` /
       `com.trusty.trusty-embedderd-py`
     - `--options runtime` (Hardened Runtime — required for notarization)
     - `--timestamp` (secure timestamp from Apple's servers)
   - Verifies signatures with `codesign --verify --deep --strict`.
3. Prints daemon restart commands. It prints no FDA step: Full Disk Access is
   needed only for index roots on external or network volumes (#12587); see
   [One-Time FDA Grant](#one-time-fda-grant-after-first-signed-install).

Already have binaries on PATH and just want to (re-)sign them? Skip the cargo
install step entirely:

```bash
tctl sign trusty-search
```

### Signed Install: trusty-mpm (#2558, #2721)

On macOS the preferred local-source install path is
`scripts/install-trusty-mpm-signed.sh` (or `make install-mpm-signed`):

```bash
# From the repo root (or any worktree) — installs from source and signs both binaries
scripts/install-trusty-mpm-signed.sh
# or
make install-mpm-signed
# dry-run (prints every cargo/codesign command without executing):
scripts/install-trusty-mpm-signed.sh --dry-run
```

The script runs `cargo install --path crates/trusty-mpm --locked`, auto-detects
the Developer ID identity (or honours `TRUSTY_SIGN_IDENTITY`), then codesigns
**both** installed binaries with the canonical scheme (`--options runtime
--timestamp`, `--verify --deep --strict`): `~/.cargo/bin/trusty-mpm` with
`--identifier com.trusty.trusty-mpm` and `~/.cargo/bin/tm` with `--identifier
com.trusty.tm`.

🟡 **Script vs. `tctl sign trusty-mpm`?** (#2721) — as of the part-2 fix, `tctl`'s
`SIGNABLE_BINARIES` table covers the **full** trusty-mpm set: both
`trusty-mpm` (`com.trusty.trusty-mpm`) AND the `tm` binary (`com.trusty.tm`).
So `tctl install trusty-mpm` (automatic post-install hook) and
`tctl sign trusty-mpm` (explicit) now sign **both** binaries — closing the gap
where the primary `tm` binary stayed ad-hoc and kept re-triggering the App-Data
prompt on every reinstall. The dedicated script signs the same two binaries and
remains as a cert-guidance-friendly wrapper for local-source installs:

```bash
cargo install --path crates/trusty-mpm --locked
tctl sign trusty-mpm   # signs BOTH trusty-mpm (com.trusty.trusty-mpm) and tm (com.trusty.tm)
```

Both paths print the App-Data-TCC guidance: approve the next `'trusty-mpm'
would like to access data from other apps` prompt once; a stable Developer ID
identity makes that approval persist across every future reinstall.

**tm needs NO Full Disk Access re-grant** — this fixes the distinct *App-Data /
File-Provider* TCC category only; the FDA re-granting guidance above stays
scoped to trusty-search and other external-volume daemons.

### Signed Install: trusty-assistants (#4277)

`trusty-assistants` (formerly `trusty-agents`, renamed in #11632) ships the
`ta` binary. It re-prompts for TCC access on every ad-hoc rebuild. (#11632
also deleted the `Trusty Agents.app` desktop shell this section used to
cover.)

**Install `ta` only (#11650).** The crate still builds a one-release `tagent`
alias, but nothing installs it: the `tagent` already in `~/.cargo/bin` comes
from the older `trusty-agents` package and runs a launchd Slack bot. Never run
`cargo install trusty-assistants` without `--bin ta`.

On macOS the install path is `scripts/install-trusty-assistants-signed.sh`
(or `make install-assistants-signed TA_INSTALL_ARGS=...`):

```bash
# Real install from a commit on merged main (ADR-0043: a pinned, persistent source)
scripts/install-trusty-assistants-signed.sh --git-rev <sha>
# Once trusty-assistants is on crates.io: the default is this checkout's version
scripts/install-trusty-assistants-signed.sh
# Scratch install of this checkout into a temp root (refused for the cargo home)
scripts/install-trusty-assistants-signed.sh --from-source --root "$(mktemp -d)"
# Print every cargo/tctl command without running any:
scripts/install-trusty-assistants-signed.sh --git-rev <sha> --dry-run
```

The script runs `cargo install ... --bin ta --locked --root <root>` and refuses
`--bin` and `tagent` as arguments. It then moves `ta` into a staging directory
under the root, runs `tctl sign trusty-assistants --dir <staging>` there, and
moves it back; both moves are renames. The `trusty-assistants` set in
`SIGNABLE_BINARIES` lists `ta` and `tagent` (it must match the crate's `[[bin]]`
targets), so signing in place would re-sign the bot's binary; the staging
directory holds only `ta`. A `tctl` on PATH that does not accept
`trusty-assistants` (installed before #11632) is skipped, and this checkout's
`trusty-installer` is built and signs instead. The script fingerprints
`<root>/bin/tagent` before and after, and exits 1 if anything changed.

**No Developer ID certificate present is never a hard failure** — `ta` stays
ad-hoc signed with a clear warning and remains fully functional; it simply
re-prompts for TCC access on the next rebuild. The script reads that case from
`tctl sign`'s exit code 3, exits 0, and ends with the line `NOT SIGNED`. Any
other sign failure, such as a locked keychain or a signature with the wrong
Team ID, is an ERROR and exits 1 (#11683).

Already have `ta` installed and just want to (re-)sign it? Re-run the script
with the same source. Do not point a bare `tctl sign trusty-assistants` (or
`trusty-agents`) at `~/.cargo/bin`: it signs every set binary it finds there,
including the bot's `tagent`.

#### slack-mcp for the cto-assistant (#12453)

The same script installs `slack-mcp` into its own root with
`--slack-mcp-root`:

```bash
scripts/install-trusty-assistants-signed.sh \
  --slack-mcp-root ~/.trusty-tools/roots/cto-slack-mcp --git-rev <merged sha>
# Print the cargo and codesign commands without running any:
scripts/install-trusty-assistants-signed.sh \
  --slack-mcp-root <dir> --git-rev <sha> --dry-run
```

It runs `cargo install --git <repo> --rev <sha> trusty-channels --features
unrouted-slack-mcp --bin slack-mcp --locked --root <dir>`, then signs
`<dir>/bin/slack-mcp` with identifier `com.trusty.slack-mcp`. `tctl sign` has
no set for this binary, so the script runs `codesign` with the flags `tctl
sign` uses for `ta` (`--force --options runtime --timestamp`), then `--verify
--deep --strict` against a code requirement and a Developer ID readback. The
identity is `TRUSTY_SIGN_IDENTITY`, else the first Developer ID Application
identity `security find-identity` lists; it must name a Team ID. The
requirement is `identifier "com.trusty.slack-mcp" and anchor apple generic and
certificate leaf[subject.OU] = "<TEAMID>"`, with the identity's Team ID.

- A re-run is a no-op when `<dir>/.crates.toml` records `slack-mcp` at that
  rev and the binary satisfies the requirement. It builds and signs nothing
  and prints `UNCHANGED <path> <sha>`. Recorded at the rev but failing the
  requirement: exit 1 and nothing is signed; remove `<dir>/bin/slack-mcp` and
  re-run to reinstall. There is no sign-only path.
- `TRUSTY_INSTALL_GIT_URL` overrides the source repo in both modes. Only a
  `file://` URL is accepted (any other exits 2), and the run prints
  `source: <url>` before it builds.
- Only `--git-rev` is accepted, and the root may not be the cargo home:
  `slack-mcp` has no route check (#8454), so it stays off `PATH`.
- No identity, or a failed sign or readback, exits 1. There is no
  `NOT SIGNED` soft-pass in this mode.
- It writes nothing outside the root; the cto-assistant config that names
  the binary is not touched.
- Check the result with `<dir>/bin/slack-mcp --version` (needs a rev that
  contains #12453's `--version`) and `codesign --verify --strict`.

### Signed Install: trusty-memory

Owner ruling 2026-08-06. `trusty-memory` was missing from `SIGNABLE_BINARIES`
for no recorded reason — no comment, doc, ADR, or commit message ever gave
one. The table grew one reported symptom at a time (#2558 search, #2721 `tm`,
#2951 the GUI, #4277 `tagent`) and nobody filed the trusty-memory case.

The TCC surface is the `$HOME` walk, not the palace store. `trusty-memory
setup` and `trusty-memory migrate` call
`trusty_common::claude_config::discover_claude_settings`, which recurses
`$HOME` to depth 8 for `.claude/settings*.json` and rewrites what it finds;
the skip-list covers `Library` and `Applications` but not `~/Desktop`,
`~/Documents`, or `~/Downloads`. Every `cargo install` mints a fresh cdhash,
so any grant keyed to the old one stops matching.

🔴 **What signing establishes, and what it does not — read before treating
anything below as verified.** A Developer-ID signature with a fixed
`--identifier` gives the binaries a stable designated requirement in place of
a cdhash that changes on every rebuild. That is the *necessary precondition*
for a durable TCC grant. It is not on its own evidence that one was obtained,
and none of the guidance in this section was validated by an actual signing
run. Two specifics:

- **Responsible-process attribution is unresolved.** macOS attributes
  Files-and-Folders access to the *responsible process*, which for a
  shell-invoked CLI is usually the terminal application rather than the binary
  — and `setup`/`migrate` is exactly that case. If the attribution lands on
  the terminal, signing `trusty-memory` does not change that path's prompting
  at all. The launchd-started daemon is attributed to the binary itself, so a
  stable identity does apply there. Nobody has confirmed which way the CLI
  path resolves on this codebase.
- **Persistence across a reinstall is unconfirmed.** Verify on a machine with
  the Developer ID certificate before relying on it.

The rest of this section describes what the tooling *does*. Treat the TCC
outcome as expected, not established.

`cargo install --path crates/trusty-memory` produces two binaries, and both
must be signed. The former `trusty-bm25-daemon` binary was removed in #5329;
BM25 now runs in-process. The crate manifest and signed-install script define
the current install set:

| Binary | Identifier |
|---|---|
| `trusty-memory` | `com.trusty.trusty-memory` |
| `trusty-memory-mcp-bridge` | `com.trusty.trusty-memory-mcp-bridge` |

```bash
# From the repo root (or a clean deployment worktree) — installs both and signs them
scripts/install-trusty-memory-signed.sh
# or
make install-memory-signed
# dry-run (prints every cargo/tctl command without executing):
scripts/install-trusty-memory-signed.sh --dry-run
```

Already have the binaries on PATH and just want to (re-)sign them:

```bash
tctl sign trusty-memory
```

Like `install-trusty-assistants-signed.sh`, the script delegates the signing step
to `tctl sign` rather than duplicating `codesign` flags, and a missing
Developer ID certificate (`tctl sign` exit 3) is a warning, not a hard failure:
the script exits 0 and its last line is `NOT SIGNED`. Any other sign failure
exits 1 (#11683).

🟡 **Hardened Runtime is applied on explicit signing only** — the same split
trusty-search gets, and for the same reason. `trusty-memory` links
`ort`/`fastembed` through the `trusty-common` `embedder` and
`embedder-bundled-ort` features it names itself (through `memory-core` until #9271)
(`cargo tree -p trusty-memory -i fastembed`), and ONNX dylib loading under
Hardened Runtime's library validation has not been empirically verified. So
`tctl sign trusty-memory` and the script sign with `--options runtime
--timestamp`; the automatic `tctl install` hook would not. TCC grant
stability depends on `--identifier` + Team ID, never on `--options runtime`,
so the split costs nothing here.

🟡 **Signed at install (#11587).** `tctl install` signs every installed trusty
binary in its signing table, trusty-memory included, through one step
(`macos_signing::install_step`), and prints one line per binary. On macOS,
`tm install` signs trusty-browser with `tctl sign trusty-browser`. Signing
happens at install time only: no CI or release workflow signs anything
(#11587). After a local-source install, run the script or
`tctl sign trusty-memory`.

### Signed Install: trusty-analyze

Same owner ruling, 2026-08-06, and it must be judged on its own evidence rather
than by association with trusty-memory. **What is identical:**
`trusty-analyze setup --global`
(`crates/trusty-analyze/src/commands/setup.rs:129`) makes the same
`discover_claude_settings` walk of `$HOME` to depth 8, reaching `~/Desktop`,
`~/Documents`, and `~/Downloads` through the same skip-list gap. It links
`ort`/`fastembed` — directly, not through `trusty-common` — so it sits on
trusty-search's conservative side of the Hardened Runtime split for the same
reason.

**What is weaker, and the distinction is worth keeping:** trusty-memory walks
`$HOME` on its DEFAULT `setup` path. trusty-analyze only does so behind
`--global`; project mode patches `.mcp.json` in the project root and never
leaves it. The exposure is narrower in how often it is reached, and identical
when it is reached.

One binary — the crate's only other target is the `trusty_analyze` library, so
there is no bundled sibling to miss the way `tm` was missed in #2721:

| Binary | Identifier |
|---|---|
| `trusty-analyze` | `com.trusty.trusty-analyze` |

```bash
tctl sign trusty-analyze
```

No dedicated wrapper script and no automatic `tctl install` hook — `tctl sign`
is the whole surface. Everything in the 🔴 callout under
[Signed Install: trusty-memory](#signed-install-trusty-memory) about what
signing does and does not establish applies here unchanged, and applies more
sharply: `setup --global` is a CLI path, so the responsible-process question is
exactly the open one.

🟢 **`trusty-review` was evaluated under the same test and excluded.** It makes
no `$HOME` walk and reads no other application's files — grepping it for
`.claude`, `Desktop`, `Documents`, `Downloads`, `Containers`, and `/Volumes`
returns only Bedrock model-name strings. There is no grant for a stable
identity to preserve, so adding it would be signing for its own sake.

### Signed Install: trusty-secrets (#11587)

A file-based Keychain item trusts the binary that created it by designated
requirement. An ad-hoc `trusty-secrets` has its cdhash as that requirement, so
every upgrade is a new app and every item prompts again (#11786 AC 6). A
Developer ID signature with a fixed identifier keeps the requirement stable
across upgrades.

| Binary | Identifier |
|---|---|
| `trusty-secrets` | `com.trusty.trusty-secrets` |

Install from the registry, then sign (ADR-0043: never `--path`):

```bash
scripts/install-trusty-secrets-signed.sh --version <v>
# equivalent to, with ROOT = $CARGO_INSTALL_ROOT, else $CARGO_HOME:
cargo install trusty-secrets --version <v> --locked --root "$ROOT"
tctl sign trusty-secrets --dir "$ROOT/bin"
```

The script passes `--root` so it signs the file cargo just wrote, even when
`install.root` points elsewhere. It fails when `trusty-secrets` on `PATH` is a
different file.

🔴 **Re-run after every install.** An upgrade that skips the sign step reverts
the binary to ad-hoc with no warning, and the per-item prompts return.

🔴 **Fail-closed.** `tctl sign` reads every signature back with `codesign -dvv`
and exits 1 when it is ad-hoc, has no Team ID, has a non-Developer-ID leaf, or
has a Team ID other than the one in the identity name. This check applies to
every `tctl sign` target, not only trusty-secrets. The script exits non-zero on
any of these, and also when no certificate is found.

🟡 **Hardened Runtime is untested on trusty-secrets.** Explicit signing applies
`--options runtime --timestamp`, as for every target. trusty-secrets loads no
dylib. Its Keychain access goes through `keyring`'s `apple-native` backend over
`security-framework`, the file-based login keychain, which takes no
entitlement. No entitlements are applied, and no signed binary has been run.
`tctl install` has no automatic hook for it.

🟡 **One re-grant after the first signed install.** Items created under the
old ad-hoc cdhash still trust that cdhash, so each prompts once. Checking a
Keychain item's ACL after signing waits on an owner-approved Keychain run.

### TRUSTY_SIGN_IDENTITY Override

If you have multiple Developer ID Application certificates (e.g. personal and
org), specify which one to use:

```bash
TRUSTY_SIGN_IDENTITY="Developer ID Application: Acme Corp (ABCDE12345)" \
  scripts/install-trusty-search-signed.sh
# or, for the standalone signing verb:
TRUSTY_SIGN_IDENTITY="Developer ID Application: Acme Corp (ABCDE12345)" \
  tctl sign trusty-mpm
```

### Install from a Specific crates.io Version

```bash
TRUSTY_INSTALL_VERSION=0.24.10 scripts/install-trusty-search-signed.sh
```

### Install from an Alternate Repo Path

```bash
TRUSTY_INSTALL_PATH=/path/to/trusty-tools scripts/install-trusty-search-signed.sh
```

### Install from a Git Rev

Prefix `cargo install --git https://github.com/bobmatnyc/trusty-tools --rev <sha> <crate> --locked` with `CARGO_NET_GIT_FETCH_WITH_CLI=true`, set per command and not in global cargo config. A global git `insteadOf` rule that rewrites GitHub HTTPS URLs to SSH also applies to cargo. Cargo's built-in libgit2 fetch then fails with "failed to authenticate when downloading repository" when the ssh-agent holds no key; the git CLI succeeds.

`tm build-lease` refuses a `cargo install` run from `$HOME`, because there is no git origin to key a slot. Run the lease from a repo checkout and `cd "$HOME"` inside the leased command, so no workspace `[patch]` applies.

### One-Time FDA Grant (after first signed install)

trusty-search needs Full Disk Access only for index roots on external or
network volumes (#12587). A local-disk index never needs it, and trusty-search
refuses the TCC-protected home folders (`~/Desktop`, `~/Documents`,
`~/Downloads`, `~/Library` and the like) as index roots. Skip this section
unless an index root is on such a volume.

If an index on an external or network volume fails with a permission error
after an update, remove `trusty-search` from the Full Disk Access list, then
follow the steps below.

After the first signed install, grant Full Disk Access once:

1. Open **System Settings → Privacy & Security → Full Disk Access**
2. Click **"+"** and navigate to `~/.cargo/bin/trusty-search`
3. Enable the toggle for `trusty-search`
4. Restart the daemon:
   ```bash
   launchctl bootout  gui/$(id -u) ~/Library/LaunchAgents/<label>.plist
   launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/<label>.plist
   ```

After this one-time grant, future `scripts/install-trusty-search-signed.sh`
reinstalls keep the FDA grant — no re-granting needed.

🔴 **Check for an orphan listener BEFORE `bootout`** (issue #4230). `bootout` is
a silent no-op against a process launchd does not own, and the following
`bootstrap` then crash-loops every ~10 s failing to bind the already-held port
while the orphan keeps serving — so the restart reads as successful and ships
nothing. Run this first:

```bash
launchctl print gui/$(id -u)/<label> | grep -E 'state|pid'   # does launchd own a live PID?
lsof -nP -iTCP:<port> -sTCP:LISTEN                           # who actually holds the port?
lsof -nP -U | grep -F "<socket dir>/" | awk '{print $2}' | sort -u   # socket-only daemon (trusty-mpm since #6288 S3a): who holds the socket?
```

For trusty-mpm, `<socket dir>` is `~/Library/Application Support/trusty-mpm`
on macOS. Filter on the directory: the daemon binds a temporary name there and
renames it, and `lsof` reports the bound name.

If the listener's PID differs from launchd's PID, establish its ownership and
active-request state before stopping anything. An unknown listener is not
permission to terminate another session's service. Once the owned orphan is
confirmed and a quiet restart is coordinated, stop that PID with `kill -TERM`
and verify it releases the listener. Restart the owned launchd service with
`bootout` and `bootstrap` as described in
[Connection-Safe Daemon Restart](#connection-safe-daemon-restart-issue-534).
Do not use `kickstart -k`; it prevents graceful request draining.

🔴 **A 200 `GET /health` right after `bootstrap` is NOT sufficient evidence the
restart succeeded** (issue #2486) — a client racing the restart window (e.g. an
MCP stdio bridge's auto-reconnect) can spawn an orphan daemon that answers
`/health` 200 while missing the plist's `EnvironmentVariables` and running with
the wrong `cwd`. Verify launchd actually owns the new process with one of:

```bash
launchctl print gui/$(id -u)/<label>                        # launchd's own view
printf '{"jsonrpc":"2.0","id":1,"method":"mpm.health","params":{}}\n' \
  | nc -U "$HOME/Library/Application Support/trusty-mpm/trusty-mpm.sock" \
  | jq '.result.supervised'                                 # trusty-mpm only (socket, #6288 S3a); must print true
tm doctor                                                   # trusty-mpm only; `daemon_orphan` must be OK
```

⚠️ **`PPID == 1` is NOT evidence of launchd supervision** (issue #4230). Any
daemon whose spawning parent has exited reparents to PID 1, so the #4230 orphan
reported `PPID 1` while launchd's `com.trusty.mpm` was `not running`. Compare the
listening PID against `launchctl print`'s PID instead — that is the only check
that distinguishes the two.

The same caveat applies to `.supervised` when it reads **true**: that flag's
fallback prong is the identical PPID test, so a reparented orphan can report
`supervised: true`. It is conclusive only when it reads `false`. `tm doctor`'s
`daemon_orphan` check therefore treats it as a fallback and prefers the PID
comparison above.

When that comparison cannot be made, `daemon_orphan` reports `Unknown` — never a
pass, and never a failure that would have you kill the listener. There are two
such states, and neither is evidence of an orphan:

- the responding daemon predates the `pid` field on `/health`, so there is nothing
  to compare; or
- `launchctl` could not be asked — missing from `PATH`, sandboxed, or the unit is
  not visible in the caller's bootstrap domain. `launchctl list <label>` resolves
  against the caller's domain, and a `LimitLoadToSessionType = Aqua` agent is not
  visible from every context, where the lookup exits 113 with the same message it
  gives for a unit that was never loaded.

A hard `Fail` requires a POSITIVE answer from launchd: either a different PID than
the one serving, or launchd confirming the job is down while something still
answers the port.

### Notarization Appendix (Optional — for distributing to OTHER machines)

Notarization is **not required** for local FDA persistence. It is only needed
if you distribute the `trusty-search` binary to other machines that do not
have it in their FDA list already (e.g. sharing a build with a team member).

Notarize a signed binary using `xcrun notarytool`:

```bash
# Option A: Apple ID + app-specific password
xcrun notarytool submit ~/.cargo/bin/trusty-search \
  --apple-id "you@example.com" \
  --team-id "TEAM1234" \
  --password "xxxx-xxxx-xxxx-xxxx" \
  --wait

# Option B: App Store Connect API key (preferred for automation)
xcrun notarytool submit ~/.cargo/bin/trusty-search \
  --key /path/to/AuthKey_KEYID.p8 \
  --key-id "KEYID" \
  --issuer "issuer-uuid" \
  --wait
```

After notarization succeeds, staple the ticket (for offline Gatekeeper checks):

```bash
xcrun stapler staple ~/.cargo/bin/trusty-search
```

> Note: binaries (as opposed to `.app` bundles or `.pkg` installers) cannot
> have a notarization ticket stapled — the ticket must be retrieved online by
> Gatekeeper when the binary first runs on the target machine. For local use
> (your own machine), notarization adds no benefit; Developer ID signing alone
> is sufficient for FDA persistence.

> Installing an unreleased trusty-mpm build on a machine with live sessions
> follows [install-checkpoint.md](install-checkpoint.md): checkpoint every
> session, install from a pinned rev, restart the daemon, relaunch sessions,
> roll back (#9032).

## Connection-Safe Daemon Restart (issue #534)

As of trusty-common 0.10.0, all four HTTP daemons (trusty-memory, trusty-search,
trusty-analyze, trusty-mpm) implement graceful shutdown: they drain in-flight
requests before exiting when they receive SIGTERM. The `serve --stdio` proxy
reconnects automatically with exponential backoff when the daemon restarts (the
`trusty-memory-mcp-bridge` binary is a deprecated shim that forwards to
`serve --stdio`; update your `.mcp.json` to `"command": "trusty-memory", "args":
["serve", "--stdio"]`).

**Use `launchctl bootout` (SIGTERM), not `launchctl kickstart -k` (SIGKILL):**

```bash
# Graceful stop → install → restart
launchctl bootout gui/$(id -u) ~/Library/LaunchAgents/<label>.plist
cargo install <crate> --version <version> --locked   # registry only — never --path (ADR-0043)
launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/<label>.plist
# Re-grant Full Disk Access only for trusty-search (and other external-volume
# daemons) — see the TCC Scope Summary above. trusty-mpm never needs FDA.
```

For verifying the restart actually took (a 200 `GET /health` is not sufficient
evidence, `PPID == 1` is not evidence of supervision, and the orphan-listener
check to run before `bootout`), see the FDA-grant restart playbook above under
[One-Time FDA Grant](#one-time-fda-grant-after-first-signed-install) — the
same verification steps apply regardless of which daemon you restarted.

### launchd domain and restart sequence (verified 2026-10-05, AQ-9c release)

**Domain.** Use the user's GUI domain, `gui/$(id -u)`, as the user who owns the
LaunchAgents. On this machine that is `gui/502` (the owner's account is uid 502), not
`gui/501`. Against the wrong domain, `launchctl bootout` can return 0 and do
nothing, and `launchctl bootstrap` fails with `5: Input/output error` or
`125: Domain does not support specified action`.

**Agent shells.** An agent shell may not be in the user's GUI launchd session.
`launchctl managername` returns `Background`, not `Aqua`, in that case. Run the
restart from the user's own Terminal, or from an unsandboxed session the owner
authorises. Check `id -u` and `launchctl managername` before attempting it.

**Sequence.** Run the command for the service. It unloads the job, waits until
launchd no longer finds it (up to 30 seconds for `com.trusty.mpm`, up to 90 for
`com.trusty.search`, whose shutdown can take 60), then runs `bootstrap` exactly once.
Do not use `kickstart -k`: a forced restart keeps the old service settings and
skips the session drain.

```bash
launchctl bootout gui/$(id -u)/com.trusty.mpm;
for i in $(seq 30); do launchctl print gui/$(id -u)/com.trusty.mpm >/dev/null 2>&1 || break; sleep 1; done;
launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/com.trusty.mpm.plist
```

```bash
launchctl bootout gui/$(id -u)/com.trusty.search;
for i in $(seq 90); do launchctl print gui/$(id -u)/com.trusty.search >/dev/null 2>&1 || break; sleep 1; done;
launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/com.trusty.search.plist
```

Then verify the running daemon's own version, not the binary's `--version`:
`tm status` / `tm doctor` for `com.trusty.mpm`, `search_health` for
`com.trusty.search`.

A bootstrap sent while the old process is still exiting fails with error 5.

**Release order.** Restart the tm daemon first. Check `tm doctor`, the daemon
version, and the session count; record the session count BEFORE the restart.
Only then restart search. Record the registered index count before the search
restart and compare it after. A cold-parked index reloads on first search.

**Failed bootstrap.** If a bootstrap fails after a successful bootout, the
daemon is down. Stop and report, with the tail of the `StandardErrorPath` log.
Do not use `launchctl load` and do not start the daemon by hand.

## Version Management

Every crate manages its own version independently in its own `Cargo.toml`.
The `[workspace.package]` table no longer carries a `version` field (see #343).
When publishing, bump only the crates that actually changed — do not cascade
version bumps to siblings with no functional changes.

### Docker end-to-end validation (release gate)

The Docker E2E harness (`.github/workflows/e2e-docker.yml`, driver `scripts/e2e-docker.sh`, docs `docker/e2e/README.md`) validates that published crates install cleanly from crates.io on a clean Linux image and pass minimal end-to-end scenarios.

**Release gate policy:**
- **On-demand** via `workflow_dispatch` (manual trigger): primary workflow; run anytime from the Actions UI.
- **As a release gate**: when a release batch spans **≥3 crates OR ≥3 PRs**, run the E2E validation manually before declaring the release complete. Smaller releases (1–2 crates, 1–2 PRs) may skip it and rely on standard CI.
- **Nightly schedule**: runs automatically at 02:00 UTC as a regression safety-net, catching published-artifact and crates.io breakage independent of releases.

The workflow is **not** triggered on every PR or every release; it is a deliberate gate. When needed, trigger it from **Actions → e2e-docker → Run workflow** or:
```bash
gh workflow run e2e-docker.yml
```

### Live acceptance (manual) — `trusty-audit`

`trusty-audit`, its live acceptance script and its engagement-pin refresh moved
to [bobmatnyc/trusty-git-analytics](https://github.com/bobmatnyc/trusty-git-analytics)
with the crate (owner ruling 2026-09-28).

## Mutation Testing Before Release

Mutation testing runs on demand only. It has no schedule, no CI gate and no new stored state.

**Scope.** `trusty-secrets` and the guard crates: `trusty-mpm` (the `pm_guard` and `egress_guard` code) and `trusty-delegation-guard`.

**When.** Once per crate per release, before the release is cut. The session preparing the release runs it.

**Command.** Run on the shared Linux build host, through the `evo` wrapper that the Linux build-host skill describes. `cargo-mutants` must be installed on that host; the skill does not list it, so install it first.

```bash
git diff <last-tag> HEAD -- crates/<crate>/src > <scratch>/crate.diff
cargo mutants --in-diff <scratch>/crate.diff --package <crate> --list    # count first
cargo mutants --in-diff <scratch>/crate.diff --package <crate> -j <N> -o <scratch>/mutants
```

`<last-tag>` is the crate's latest `<crate>-v<version>` tag.

**Cap.**
- Run at most about 200 mutants. If `--list` shows more, add `--shard 0/k` and report the run as a sample.
- Time-box the run to 90 minutes of wall time. At the box, stop your own run with SIGINT and report the results as partial.
- Keep scratch and target directories outside the checkout, and remove them afterwards.
- Calibration: the 2026-12 pilot took about 27 s per mutant at `-j 1`, about 108 CPU-minutes and about 395k agent tokens for 111 mutants, confirmation included.

**Proof-covered functions.** A function with a passing Kani proof that asserts its full input-to-output mapping may be excluded from `cargo mutants --in-diff` runs, for example with `--exclude-re`. List each excluded function here with its harness name. Independent mutation sampling still runs for code that no proof covers. Replacement rule and non-vacuity checks: [test-ladder-baseline.md](test-ladder-baseline.md#formal-proofs-kani-when-a-proof-is-written-and-when-a-test-stays).

**Gap to issue.**
1. A finder agent reads the tests nearest each MISSED mutant and proposes at most 5 candidates.
2. A second agent reruns each candidate alone (`-f`/`-F`, one mutant) and agrees or rejects it. Exclude equivalent mutants and code a unit test cannot reach, such as real-Keychain paths.
3. Confirmed gaps become one issue per crate per release. Search for an open one first. Each acceptance criterion names one mutant: "a test fails with mutant N applied". The fix is a tests-only PR.
4. Anything below the fix bar goes in a comment, not an issue.

Example: issue #12725 and PR #12727.

## Bundled Crates — Intentionally Skipped by `release.yml`

`release.yml` only builds standalone distributable binaries. Three crates are
**bundled** under the Single-Install Convention (epic #943) and have no
standalone binary target of their own — when their tags fire, the workflow
skips the build/release/homebrew-bump jobs and exits success:

| Bundled crate | Ships inside |
|---|---|
| `trusty-console` | `trusty-search`, `trusty-memory`, `trusty-analyze`, `trusty-review`, `trusty-mpm` |
| `trusty-bm25-daemon` | `trusty-memory` |
| `trusty-embedderd` | `trusty-search` |

To add a new bundled crate in the future, add it to the `elif` block in the
"Resolve per-crate config" step of `.github/workflows/release.yml`.
