# Public-API / SemVer gate

> **Versioning policy (owner ruling, 2026-09-26; stands until the owner
> revokes it).** Every trusty-tools crate follows the project's internal
> numbering scheme, not Cargo SemVer's break-forces-major rule. A release that
> adds features bumps the minor version, and a release of bug fixes only bumps
> the patch version, following the milestone the work belongs to. A
> public-API break never forces a major version. The semver gate
> (`preflight-publish.sh` CHECK 5) still runs on every publish. It detects
> breaks, prints a record of them, and writes that record outside the working
> tree for the operator to land in the post-release PR. It never blocks on a
> computed break: it does not fail the publish and it does not choose the
> version. An infrastructure fault still stops it. A major version is cut only
> when the owner says so. trusty-mpm 2.0.0 is reserved for the supervisor
> milestone.

`scripts/check_semver.sh` (issue
[#5050](https://github.com/bobmatnyc/trusty-tools/issues/5050)). It runs at
**release time**, not on pull requests —
[#5149](https://github.com/bobmatnyc/trusty-tools/issues/5060) moved it.

## Where it runs

| Caller | When | Blocks a publish? |
|---|---|---|
| `scripts/preflight-publish.sh` CHECK 5 | immediately before `cargo publish` | Only on an infrastructure fault (comparison could not run) — never on a computed break (owner ruling 2026-09-26) |
| `.github/workflows/semver-checks.yml` | on a `<crate>-v<version>` tag push | No — reports |
| `bash scripts/check_semver.sh --crate <crate>` | on demand, any time | n/a |
| `bash scripts/check_semver.sh --crate <crate> --profile <name>` | on demand; in `semver-checks.yml` for trusty-memory `engine-nodefault`, only when trusty-memory is under release | No — informational; see [Surface profiles](#surface-profiles-9278) |

**Internal consistency is the bar — do not deliberate over external SemVer.**
Keep the workspace self-consistent; what a third-party crates.io consumer
would experience is not a question to weigh, hold work over, or write an
analysis about. That governs deliberation, not the gate: CHECK 5 still runs on
every publish and still stops it when the COMPARISON itself could not run
(missing tool, unreachable registry, a run that examined zero crates) — that
is an infrastructure fault, not a break. A computed break is never one of the
things CHECK 5's nonzero exit means any more.

`cargo publish` for this workspace is run locally by a human (`local-ops`), so
no CI job can stop an upload. `preflight-publish.sh` still runs as the last
step before `cargo publish`, and a nonzero exit is still the absolute stop for
the checks that can still produce one (merged-main, identity, clean-tree,
version-not-live, an infrastructure-fault CHECK 5, tag/publish-commit parity).
A computed public-API break is no longer among them: CHECK 5 records it
(`semver_record_break`, outside the working tree — see
[Breaks are recorded, outside the working tree](#breaks-are-recorded-outside-the-working-tree-8699))
and continues, before the upload happens. That record makes the break visible,
in place of the red exit that used to be the only way to force a human to look
at it.

A zero exit from `check_semver.sh` is **not** the mirror of a permit, and
reading it as one is how a blind gate shipped a release
([#5620](https://github.com/bobmatnyc/trusty-tools/issues/5620)). What CHECK 5
concludes from a given run is in
[Reading the gate's result](#reading-the-gates-result).

The tag-push workflow is a second, independent report. In this project's
sequence the tag is pushed *before* `cargo publish` (steps 4 then 6), so a red
run there is still visible in time to call the release off. Same
blocking-vs-independent split as `release.yml`'s `publish-dry-run` job.

## What is not protected, and when

Between releases, nothing checks this. A breaking public-API change can merge to
main on a patch-versioned crate and sit there; the gate catches it at the release
that would ship it. That is the deliberate trade #5149 made: as a `pull_request`
gate it installed the pinned tool and warmed a cold `target/semver-checks` cache
before crate selection had even decided whether the PR was exempt — 20+ minutes
on every PR, including the docs-only ones. A SemVer break only becomes a defect
when something is published, so the cost belongs at the publish.

The consequence to know: the break surfaces at release time, on the release
critic path, not in the PR that introduced it. Fixing it then means bumping the
breaking position or reworking the API with the release already in motion.

## What it prevents

[#4088](https://github.com/bobmatnyc/trusty-tools/issues/4088). `trusty-common`
0.22.5 added a required public field — `DaemonBridgeConfig.no_spawn_hint` — and
published it as a patch bump. `DaemonBridgeConfig` had neither
`#[non_exhaustive]` nor a `Default`, so every cross-crate struct literal that
omitted the new field became an E0063 compile error. A fresh `cargo install` has
no lockfile, re-resolved a `^0.22` floor to 0.22.5, and paired pre-field source
with post-field dependency. `trusty-analyze` 0.7.3 was yanked over it.

A workspace `cargo check` cannot see this. The root `Cargo.toml` path override
always compiles local source against the local dependency, and those always
agree. The break is only visible against the registry, which is what this gate
compares to.

## What it does not compare: types

`cargo-semver-checks` 0.50.0 **compares no types**. Its lints ask whether an item
still exists at its path, whether its kind still matches, whether its parameter
and generic *counts* still match, and what its attributes and trait impls are.
Substitute any type and the item still exists, with the same name and the same
arity, so every lint passes. Its only return-type lints concern the `()`
boundary specifically.

Measured against a 9-break probe crate at `--release-type patch`, the strictest
setting the tool has: **2 caught, 7 missed**. The two it caught were a removed
`pub fn` and an added enum variant. All seven misses were type substitutions —
method return, method parameter, free-fn return, free-fn parameter, struct field,
`pub const`, trait-method return.

The instance on record is `trusty-common` 0.32.0 → 0.33.0, which changed
`KgStoreRedb::count_active_triples` from `u64` to `Result<u64>` and the
`KnowledgeGraph` wrapper from `usize` to `Result<usize>`:

```
$ bash scripts/check_semver.sh --crate trusty-common
     Checked [   0.133s] 196 checks: 196 pass, 58 skip
     Summary no semver update required
```

Both items are `visibility: public`, in a fully public module chain, with
`memory-core` enabled and no exclusion touching either. The tool had the delta in
its rustdoc JSON and had no lint that looks at it.

### The differ that does compare them

`scripts/check_semver_types.sh` reads the rustdoc JSON `cargo-semver-checks`
already cached under `<target_directory>/semver-checks/` (the directory `cargo
metadata` reports; `<repo>/target` unless a config redirects it) and compares the
types: every public
fn/method parameter and return, struct and enum-variant fields, `const` and
`static` types, `type` aliases, and associated consts and types. It builds
nothing — a cold cache is a `NO VERDICT`, never a pass.

```
$ bash scripts/check_semver_types.sh --crate trusty-common
CHANGED fn trusty_common::…::KgStoreRedb::count_active_triples -> : u64 -> Result<u64>
```

**`preflight-publish.sh` CHECK 5 runs it** on every publish, immediately after
`cargo-semver-checks` populates the cache it reads, on its own `semver-types:`
output line. It is **advisory and cannot block the publish** — a type change
prints `[WARN]` and the publish proceeds.

It runs **only when the gate actually compared the crate that run**. Every SKIP
branch in `check_semver.sh` returns before `cargo-semver-checks` is invoked, so a
skipped crate gets no fresh rustdoc — and a `target/semver-checks/` directory
left by an earlier out-of-band run at the same version string would otherwise be
diffed against source that is not HEAD. `trusty-mpm` was the live case until
#8341 deleted its exclusion row; the file carries no rows now, so the exclusion
branch reaches this only if a new one is added. A run that compared nothing
prints `[WARN] semver-types: NOT RUN` and reads no cache.
For a permanently-excluded crate the only route is two hand-built documents
passed to `--baseline-json` / `--current-json`.

The cache must also sit where the differ looks. `check_semver.sh` unsets
`CARGO_TARGET_DIR` and `CARGO_BUILD_TARGET_DIR` for the `cargo-semver-checks`
subprocess. It cannot unset a `build.target-dir` set in a `.cargo/config.toml`
above the checkout: the cache then sits under `<target-dir>/semver-checks/`, and
cargo writes the current crate's JSON flat, to `<target-dir>/doc/<crate>.json`,
leaving the per-version `local-*` directory without one. The differ finds the
cache through `cargo metadata`'s `target_directory`, run with the same two
variables unset, and reads the flat document only when its `crate_version`
equals the package version and the file is newer than the cached baseline
document it is compared against. Any other version, a document that does not
parse, an empty package version, or a flat file that is not newer than the
baseline (or whose age cannot be read) is `NO VERDICT` (#13958). The version
is not bumped between commits, so the age check is what keeps a same-version
file from an earlier build out of the comparison. The flat file is shared by every build in that
target directory, so the version check cannot tell two same-version builds with
different feature sets apart. Version slugs in the cache paths map every
character outside `[A-Za-z0-9]` to `_`, so `2.0.0-rc.3` is `2_0_0_rc_3`.

That is a deliberate posture, not an oversight. The differ compares *rendered*
types, so a lifetime rename or a re-export path shift is a real signature
difference no caller has to care about. Giving that a veto over `cargo publish`
would buy a release-blocking gate its first false positive, and a release gate
people learn to override is worth less than no gate. What changed is that it
**executes** every release instead of being a command named in a `[PASS]` line
for someone to remember to run.

Two things it does not cover, both deliberate:

- **Added and removed items** are counted and never failed on. That is
  `cargo-semver-checks`' half of the job, and it does that half correctly.
- **A behavioural change under an unchanged signature.** A function whose
  precondition moved — `latest_trusty_mpm_snapshot` is the shape on record —
  renders identically on both sides. No static differ can see it, this one
  included.

`async fn` needs no special handling and gets none. rustdoc records it
UN-DESUGARED — `sig.output` holds the inner type, not the `impl Future` the
source implies — so an async `Vec<T>` -> `Result<Vec<T>>` is an ordinary return
position and reports like any other. Pinned by the `S::async_ret` row of the
format-61 fixture pair.

Self-test: `scripts/check_semver_types_selftest.sh`, 15 cases.

### The staleness this cannot detect

The differ reads one schema at a time: `SUPPORTED_FORMAT_VERSIONS` in
`scripts/check_semver_types.sh` lists the rustdoc-JSON `format_version` values it
understands, and anything else is a `NO VERDICT`. That guard is correct and it is
also the failure mode.

It shipped listing only 57 while every rustdoc on the machine emitted 61, so
`--crate <anything>` exited 3 and it compared nothing on any real crate. Nothing
reported this, because the only thing that runs the differ is its own self-test
and that reads committed format-57 fixtures. The tool was inert and its tests
were green.

Three things now stand against a repeat, and none of them is a mechanical stop:

- A **format-61 fixture pair** covers the version the toolchain currently emits,
  and self-test case 15 fails if a version is added to
  `SUPPORTED_FORMAT_VERSIONS` without a pair behind it.
- Both fixtures are still **frozen**. They prove the differ reads the versions
  they were captured at. They cannot notice the toolchain moving past them — at
  `format_version` 62 the differ goes inert again and the self-test stays green.
- **CHECK 5 runs the differ on every publish**, against rustdoc JSON the current
  toolchain just produced. That is the one place the staleness becomes visible:
  a schema bump turns the `semver-types:` line into `[WARN] … NO VERDICT` naming
  the format version it did not understand.

The gap that remains is that this is a **`[WARN]` a human has to read**, not a
stop. A release published over it proceeds exactly as before, and nothing else
runs the differ — `.github/workflows/semver-checks.yml` runs its self-tests, not
the differ against a crate. So the practical guarantee is: at every publish the
type comparison either happens or says out loud that it did not, and acting on
either is the operator's job.

Check by hand at any time with:

```
$ bash scripts/check_semver.sh --crate <crate>        # warms the cache
$ bash scripts/check_semver_types.sh --crate <crate>
```

An exit of 3 mentioning `format_version` means the list is stale, not that the
crate is clean.

## What runs

For the named crate, the gate resolves the **previous release** — the greatest
non-yanked **stable** crates.io version strictly below the crate's declared
version — and runs `cargo semver-checks` against it. `--crate` accepts either the package name
(`tga`) or the `crates/` directory name (`trusty-git-analytics`), because a
release tag's prefix can be either
([#1128](https://github.com/bobmatnyc/trusty-tools/issues/1128)).

### Why the previous release and not the latest ([#5296](https://github.com/bobmatnyc/trusty-tools/issues/5296))

The baseline used to be crates.io's *latest* release, which is the previous one
only while the crate is still unpublished. The tag-push workflow fires on
`<crate>-v<version>`, takes minutes to install its tools and reach the registry,
and the human `cargo publish` takes seconds — so the version under test was
usually already the latest release by the time the job looked. The crate was
compared against itself and reported no change, every time. Observed on
`trusty-agents-common` 0.5.0, `trusty-progress` 0.3.0 and `tga` 2.12.0 during the
1.3.5 cut, and still reproducible on `main`:

```
$ bash scripts/check_semver.sh --probe trusty-search   # before
probe trusty-search: baseline=0.45.0                   # declared version: 0.45.0
```

"Greatest published below the declared version" is the same version at preflight
time and the right one after the publish, so the verdict no longer depends on
where in the release sequence the gate happens to run.

### Pre-releases are never a baseline

A pre-release is excluded from baseline selection outright — not merely ordered
correctly below the version it shadows. Nothing resolves `^1.0` to `1.0.0-rc1`
unless someone names it exactly, so a break measured against a pre-release is one
no ordinary dependent can experience, while the real break against the stable
release it shadows goes unreported. `release_type` also strips the suffix, so
`1.0.1-beta → 1.0.1` computes as `none` and the gate would demand a bump over a
version nobody uses.

This was live: `key()` stripped the pre-release suffix before parsing, `1.0.0-rc1`
and `1.0.0` both keyed to `(1, 0, 0)`, and the tie went to whichever the index
listed first.

```
history ["0.9.9", "1.0.0-rc1", "1.0.0", "1.0.1-beta"], declared 1.0.1
  before:  baseline=1.0.0-rc1
  after:   baseline=1.0.0   (pre-release below=1.0.1-beta, recorded, not used)
```

When the **only** release below the declared version is a pre-release, the gate
skips and names the version it refused — it does not share the generic "nothing
below" message, which would hide a rejection behind a fact. A crate with no
stable predecessor has no dependent to break.

`--probe <crate> --probe-version <X>` answers "what would you compare against if
this crate declared X?" without editing a `Cargo.toml`. It is read only by
`--probe`, which prints and exits, so it cannot reach a verdict.

With no arguments the gate still selects crates by diffing `crates/*/src/**`
against a base ref. Nothing calls it that way now; it is kept because it is the
right shape for a local "what would this branch break" check.

`cargo-semver-checks` must be installed — `cargo install
cargo-semver-checks@0.50.0 --locked`. Its absence is a hard failure with that
remedy, never a skip: on the release path this gate is the last barrier, so a
missing tool reporting green would put the repo back where #4088 found it. CI
installs the same pinned version as a prebuilt binary.

### Native prerequisites on Linux ([#5440](https://github.com/bobmatnyc/trusty-tools/issues/5440))

The gate builds rustdoc with `--only-explicit-features`, so every feature that
is not in `scripts/semver-checks-feature-exclusions.tsv` is on and its build
scripts run. That makes the crate's native dependencies the gate's
prerequisites too, and a missing one aborts the build before a single API is
compared — exit 3, NO VERDICT, which is not a pass.

On Debian/Ubuntu, running the gate over `trusty-common` needs:

```bash
sudo apt-get install -y libdbus-1-dev
```

`keyring-store` pulls `libdbus-sys`, whose `build.rs` calls `pkg-config dbus-1`
and panics when the headers are absent. The panic names the pkg-config package
and never the cargo feature, which is what made #5440 hard to read.

macOS needs nothing: `keyring` resolves to `security-framework` there and
`libdbus-sys` is not in the dependency graph, so the local publish path
(`preflight-publish.sh` CHECK 5, run on the maintainer's Mac) never wanted it.
`.github/workflows/semver-checks.yml` installs the package on `ubuntu-latest`
before the gate runs; run `32789222713` is the first release-tag run to compare
under it, reporting `196 checks: 196 pass, 58 skip` for `trusty-common` 0.43.1.

A native dependency a runner cannot supply at all is a different problem — see
[#5690](https://github.com/bobmatnyc/trusty-tools/issues/5690) for
`trusty-search`'s `cuda` feature, which wants `nvcc`.

## Skips, and why each one is a fact rather than an excuse

| Condition | Behaviour |
|---|---|
| `cargo-semver-checks` not installed | **hard failure** |
| listed in `scripts/semver-checks-crate-exclusions.tsv` | skip — no library consumer to protect; see below |
| `publish = false` | skip — never reaches crates.io |
| no library target | skip — a bin-only crate has no API surface to compare |
| crates.io returns 404 | skip — never published, so no baseline exists |
| only yanked versions | skip — no installable baseline |
| no non-yanked **stable** release below the declared version | skip — no stable predecessor; a pre-release below it is named in the skip line |
| declared version is already a major bump over the baseline | **inventory** — advisory, see below |
| **registry probe fails any other way** | **hard failure** |

The last row is the point. A SemVer gate that reports green because it could not
reach crates.io is worse than no gate, and "the failure branch advances state
anyway" is this repo's most-repeated defect shape. A network error, a 5xx, or a
malformed index entry exits non-zero and names `TOOL ERROR`.

Every skip prints its reason, and the final line reports how many crates were
checked versus skipped, so a run that verified nothing says so.

### Crate exclusions, and the assumption each one rests on

`scripts/semver-checks-crate-exclusions.tsv` names crates the gate must not
compare, one per row, each carrying a written reason. It is keyed by package
name (`tga`), not the `crates/` directory name.

**The file carries no rows today.** `tga` lost its row in #6300 and `trusty-mpm`
in #8341, both for the same reason: the claim each rested on stopped being true.
Every crate in the workspace is gated.

The gate protects **library** consumers: a dependent that re-resolves a version
floor on a lockfile-free `cargo install` and stops compiling. That is #4088, and
it mattered because `trusty-common` has 17 in-repo consumers. A binary user gets
a whole new executable on every install, so the library API a binary-only crate
happens to expose is not part of what they consume, and comparing it protects
nobody. That was `trusty-mpm`'s row, and it held until
`crates/trusty-crate-contracts` declared a normal `trusty-mpm` dependency to host
a cross-crate test (#8341).

A row is therefore a claim about consumption, not about the API — **no crate
depends on this one as a library** — and it is checkable two ways: from the
manifests via `cargo metadata --no-deps`, which the gate itself re-runs, and
against crates.io for out-of-repo consumers, which it cannot see.

Every row is a coverage hole, so a reason has to be a fact about how the crate is
consumed. "It is slow", "it always fails", and "we are mid-refactor" are not
reasons; the remedy for a firing gate is still to bump the breaking position.

**The gate re-checks the assumption before it honours the skip.** It asks
`cargo metadata` whether any workspace package declares a dependency on the
excluded crate. One does, and the skip is refused: the run exits 3 (`NO VERDICT`)
naming the dependent, so `preflight-publish.sh` CHECK 5 stops the publish rather
than approving one it verified nothing about. Removing the row restores full
gating and is the intended fix.

```
FAIL: EXCLUSION NO LONGER HOLDS — trusty-mpm is excluded from the SemVer gate
      because nothing depends on its library, but these workspace crates now do:
        - trusty-crate-contracts
```

That is the verbatim #8341 run: the guard fired the day the dependency landed,
and the fix was to delete the row, not to re-word it.

What that guard cannot see is an **out-of-repo consumer**: a crate on crates.io
depending on `trusty-mpm` as a library is invisible to a workspace-local check,
and nothing here detects one appearing. That is a stated assumption, re-checkable
in one command:

```bash
curl -s https://crates.io/api/v1/crates/trusty-mpm/reverse_dependencies | head -c 200
```

Pinned by `check_semver_selftest.sh` cases 23-24: an excluded crate is skipped
without attempting a comparison, and an exclusion whose premise has died refuses
the skip instead of granting it.

## A build failure is not a verdict (#5289)

`cargo-semver-checks` must build rustdoc for both sides before it can compare
anything, and that build has its own ways to fail. Until #5289 every one of them
exited non-zero into the same "a public API change requires a matching version
bump" remediation, so a rustdoc error was presented as a SemVer verdict and the
two were indistinguishable from the output.

The gate now concludes only from **positive evidence**: a verdict exists when
`cargo-semver-checks` printed its own per-crate summary line (`Checked … N
checks: …`). No summary line means no comparison happened — whatever the exit
status was, *including exit 0* — and that is reported as `NO VERDICT` on its own
exit status.

### Zero checks executed is not a pass ([#5440](https://github.com/bobmatnyc/trusty-tools/issues/5440))

The summary line alone was not enough. `cargo-semver-checks` skips its whole lint
set when the baseline → current delta already permits breakage, and prints a
summary saying so at exit 0:

```
Checking trusty-common v0.31.0 -> v0.30.1 (major change)
 Checked [   0.000s] 0 checks: 0 pass, 254 skip
 Summary no semver update required
```

The leading `0 checks:` is the number of lints that **ran**; the trailing
`254 skip` is what the tool declined to run. Keying on the line's presence read
that as a pass, so `preflight-publish.sh` CHECK 5 approved the publish having
verified nothing. Measured on `trusty-common` under rustc 1.94.1; the gate failed
closed on that machine only because a newer installed toolchain crashed rustdoc
instead, which produced no summary at all.

The gate now parses the count and requires it to be at least 1. A summary whose
count is zero, or does not parse, is `NO VERDICT` (exit 3) and says which of the
two happened — "executed no checks" and "never completed a check run" have
different remedies.

| Exit | Meaning |
|---|---|
| 0 | every checked crate is clean, or is a recorded skip |
| 1 | a verdict was computed **and it says break** — the only status that means "the API changed" |
| 2 | usage error |
| 3 | **no verdict** — rustdoc build failure, a run that executed zero checks, unreachable registry, missing tool, a diff that scanned nothing, or a crate exclusion whose premise has died. Nothing was compared, so nothing may be concluded. |

`scripts/preflight-publish.sh` CHECK 5 and `.github/workflows/semver-checks.yml`
both report exit 3 separately from exit 1. Both still stop the publish: a
non-verdict is not a pass. What changes is that neither one tells you to bump a
version on evidence that does not exist.

### A dependency that does not compile ([#6740](https://github.com/bobmatnyc/trusty-tools/issues/6740))

`cargo-semver-checks` builds through a generated placeholder project under
`target/semver-checks/`, and it **regenerates that project's `Cargo.lock` on
every run**. The resolution therefore ignores this workspace's pins and takes the
newest semver-compatible release of every transitive dependency. Seeding the
scratch lockfile does not help: the tool rewrites it before it builds. Measured
on 2026-09-03 — a scratch lockfile seeded from this workspace's `Cargo.lock`
resolved `tinyvec` 1.11.0 and built clean under a direct `cargo doc`, and the
tool's next run had moved it back to 1.13.0 twenty-three seconds in.

That is how a broken upstream release reaches the gate while every ordinary
build in this repo stays green. `tinyvec` 1.13.0 calls `vec![]` while importing
only the `alloc::vec` **module**, so it fails to compile for every consumer of
its `alloc` feature; this workspace pins 1.11.0, so `cargo build` and `cargo
test` never saw it, and only `trusty-common` and `trusty-memory` — the two crates
whose graphs reach it, through `memory-core` → `unicode-normalization` — lost
their verdict.

The gate now names the package before the generic help block gets a chance to
send the reader after a toolchain:

```
NO VERDICT trusty-common: cargo semver-checks exited 101 and never completed a check run.
           No public API comparison against baseline 0.47.1 was performed.
SCRATCH RESOLUTION trusty-common: the scratch project cargo-semver-checks builds in
           ignores this workspace's Cargo.lock and regenerates its own on every
           run, so it takes the NEWEST semver-compatible release of each
           transitive dependency. These failed to compile there:
             tinyvec — scratch 1.13.0, this workspace pins 1.11.0
```

**The classification does not move.** This is still exit 3, still `NO VERDICT`,
and still not a pass — nothing was compared. What a release may do about it, in
order:

1. **Wait for a fixed or yanked release.** A crate that fails for every consumer
   of a default-ish feature is corrected upstream in hours, and the gate then
   passes with no change here.
2. **Disclose it at release time** with `PREFLIGHT_SEMVER_UNVERIFIED="<reason>"`
   (see [The override, and what it is not for](#the-override-and-what-it-is-not-for)).
   A broken upstream release is transient, which is exactly what that lever is
   for, and what it is not for is a standing gap.

A feature-exclusion row is **not** the answer here, even though it is the lever
for a standing gap. The only feature that reaches `tinyvec` is `memory-core`, and
excluding it would leave the whole memory API — the surface `trusty-memory`
publishes against — permanently uncompared to buy back a verdict on a transient
upstream break. A crate-exclusion row is not available either: the gate re-checks
that premise on every run and would refuse the skip, `trusty-common` having 17
in-repo dependents.

Note (2026-10-12, #9271): the memory engine moved from trusty-common to
`trusty-memory`, and trusty-common's `memory-core` feature is now a no-op.
`unicode-normalization` left trusty-common's dependency graph with the engine
and is a direct dependency of `trusty-memory`. The two paragraphs above record
the state when this incident was triaged.

## Which toolchain the gate runs under (#5289)

`cargo-semver-checks` resolves dependencies in a scratch project that **ignores
this workspace's `Cargo.lock`**, so it can pick a newer transitive dependency
than the lockfile pins and inherit that dependency's MSRV. That is not
hypothetical: the scratch resolution took `takecell` 0.1.2 (`rust-version` 1.96)
where `Cargo.lock` pins 0.1.1 via `teloxide-core`, and rustdoc then refused to
build under this repo's MSRV 1.94. `takecell` reaches every default build of
`trusty-mpm` through `cli` → `telegram`, so this was the normal case, not an edge
one — the gate simply could not run.

So the gate runs under the **newest rustc it can find**, not the pinned one:
`check_semver.sh` scans `$RUSTUP_HOME/toolchains/*/bin` and prepends the highest
version when it beats the ambient one; CI installs `stable` for the same reason.
Pinning the offending dependency instead would fix one name until the next
dependency raises its floor.

This costs no coverage. The gate compares the public API of our source against
the registry, and which rustc renders the rustdoc JSON does not change what that
API is. MSRV compliance is a separate CI job (`dtolnay/rust-toolchain@1.94`) and
is untouched.

It also cannot manufacture a pass, which is the property that matters: the only
thing a wrong toolchain choice can do is fail the rustdoc build, and that is now
`NO VERDICT` with a non-zero exit. A machine with no newer toolchain installed
keeps the ambient one and degrades to exactly that honest path.

`SEMVER_GATE_TOOLCHAIN_BIN=<dir>` pins the rustc/cargo explicitly; set but empty
keeps the ambient toolchain. Note that `RUSTUP_TOOLCHAIN` does **not** work here
— where rustc and cargo resolve through mise shims, the shim execs a pinned
toolchain directly and never consults rustup, so the variable is silently
ignored. Prepending the toolchain's own `bin` directory is the mechanism that
works under both mise and a plain rustup install.

### An already-breaking bump gets an inventory, not a skip ([#5297](https://github.com/bobmatnyc/trusty-tools/issues/5297))

When the declared version already carries a breaking bump, no bump requirement
can be violated, and `cargo-semver-checks` left to itself runs zero lints:

```
Checking trusty-common v0.28.1 -> v0.29.0 (major change)
 Checked 0 checks: 0 pass, 254 skip
 Summary no semver update required
```

The gate used to stop there. Under Cargo's 0.x rule that fires on **every minor
bump of a `0.y.z` crate** — `trusty-search` 0.44.0 is where it was noticed — so
the releases most likely to break something by accident were exactly the ones
getting no coverage at all.

So the run happens anyway, with `--release-type minor` forcing the full
breaking-change lint set to apply, and its result is reported as an `INVENTORY`:
the list of what this release breaks, for a human to read against what they meant
to break.

It is **advisory and cannot fail the gate**. A major release is entitled to break
its API; reddening over a permitted break would only teach people to ignore the
gate. The pass/fail verdict still comes from the version comparison, which is
complete on its own — the inventory adds information, not a condition. An
inventory that could not be computed prints `NO INVENTORY` and is counted
separately in the summary line, so "no inventory" never reads as "inventory
clean".

**It cannot fail the gate, but it can stop a publish**
([#5620](https://github.com/bobmatnyc/trusty-tools/issues/5620)). Those two are
different questions and used to be answered by the same number. `check_semver.sh`
exits 0 on a blind inventory and still does: whether an already-breaking release
is *permitted* is settled by its version numbers, not by an advisory run. But for
a `0.y.z` crate every minor bump is major under Cargo's rules, so the pass/fail
arm never fires and **the inventory is the only coverage that release ever gets**
— and an inventory that did not run is no coverage at all. Whether to publish on
no coverage is `preflight-publish.sh`'s question, and CHECK 5 now reads the
gate's counts rather than its exit status alone. See
[Reading the gate's result](#reading-the-gates-result) below.

What it costs is roughly four minutes of rustdoc, on already-breaking releases
only. What it buys is the one question the skip could not answer: did an
unintended break ride along with the intended one?

## Features

`cargo-semver-checks` defaults to enabling every feature, which here means
building CUDA and CoreML backends no CI runner can build. `--default-features`
is not the fix — it is theatre: `trusty-common` declares `default = []` and
`DaemonBridgeConfig` lives behind `mcp`, so the real #4088 break passes clean
under it (196 checks, 196 pass, 0 fail).

So the gate enumerates every declared feature and subtracts only what
`scripts/semver-checks-feature-exclusions.tsv` lists, each row carrying a written
reason. An excluded feature's public API is unchecked, so every row is a real
coverage hole and has to earn its place. "It is slow" is not a reason.

## Surface profiles ([#9278](https://github.com/bobmatnyc/trusty-tools/issues/9278))

The default run never builds a crate with no features. trusty-memory's 1.x
contract freezes exactly that build: every item reachable as
`trusty_memory::engine::*` under `--no-default-features`
([ADR-0066](../adr/0066-trusty-memory-1x-compatibility-contract.md) D1.4, D4).
A surface profile compares that one surface:

```bash
bash scripts/check_semver.sh --crate trusty-memory --profile engine-nodefault
```

The profile is a row in `scripts/semver-surface-profiles.tsv`, six
TAB-separated columns:

| Column | Values |
|---|---|
| `crate` | package name |
| `profile` | `[a-z0-9][a-z0-9-]*` |
| `features` | `-` for none (`--only-explicit-features` with nothing named, which is the `--no-default-features` build), else a comma-separated list |
| `mode` | `informational` or `blocking` |
| `baseline` | `auto` (the greatest non-yanked stable release below the declared version, the same rule as the default run) or a pinned stable `X.Y.Z` |
| `reason` | non-blank text |

The one row today is `trusty-memory  engine-nodefault  -  informational  auto`.

**Informational mode.** A computed break is printed, counted in the summary
and reported on the `semver-gate-profile:` line, and the run exits 0. This is
Architect ruling D4 (2026-10-13): until a release carries the audited engine
surface, a comparison against 0.35.0 measures the move of `engine` out of
trusty-common, not the audit, so it must not block. The output still says that
the profile ran, which release it compared against and whether it found
breaks:

```text
PROFILE trusty-memory/engine-nodefault: surface = no features — the --no-default-features build; mode = informational
PROFILE trusty-memory/engine-nodefault: compared v0.35.1 against v0.35.0 (auto: greatest stable release below v0.35.1), minor release
PROFILE trusty-memory/engine-nodefault: INFORMATIONAL — breaking change(s) listed above against v0.35.0. Not blocking: ...
semver-gate-profile: crate=trusty-memory profile=engine-nodefault mode=informational features=none baseline=0.35.0 baseline_source=auto release=minor result=break blocking=no
```

`result` is `clean`, `break` or `no-verdict`; `blocking` is `yes` only for a
break in `blocking` mode. `semver-gate-verdict:` and the summary line keep their
default-run format.

**Informational covers a computed break only.** Every fault exits 3 in either
mode, the same rule CHECK 5 follows (owner ruling 2026-09-26):

| Fault | Message |
|---|---|
| the table does not exist | `PROFILE FILE MISSING` |
| any row anywhere in the table is malformed (field count, mode, baseline, features, blank reason, duplicate) | `PROFILE FILE UNPARSABLE`, with the line number |
| no row for a requested crate and profile; checked for every `--crate` before any comparison | `NO PROFILE ENTRY` |
| the crate is `publish = false` or has no library target | `PROFILE TARGETS NO PUBLISHED LIBRARY` |
| `auto`, and nothing stable is published below the declared version | `NO BASELINE FOR PROFILE` |
| a pinned baseline that is not a non-yanked release | `PINNED BASELINE NOT AVAILABLE` |
| a pinned baseline at or above the declared version | `PINNED BASELINE NOT BELOW` |
| the registry is unreachable, the tool is missing, rustdoc fails, or the run executed no checks | the default run's `TOOL ERROR` / `NO VERDICT` messages |

`--profile` needs `--crate` and does not combine with `--probe` (exit 2).
Without `--profile` the gate issues exactly the command it issued before: the
profile arm is a separate branch at the top of the per-crate loop
(`scripts/lib/semver_profile.sh`), and the profile table is not read.

A profile run does not consult the crate or feature exclusion tables. The
profile's own feature list is the whole feature set, and the profile is an
explicit request for one crate.

An already-breaking delta (a pinned 0.34.0 against a declared 0.35.1, say) adds
`--release-type minor` so every lint still runs, as the INVENTORY arm does. A
break found there is reported and never blocks, whatever the mode.

**The type differ shares the cache, so order matters.** A profile run writes
the crate's current rustdoc JSON under `target/semver-checks/` like any run.
`check_semver_types.sh --crate trusty-memory` then finds the no-features build,
or, when the all-features build is also cached, two
`local-trusty_memory-<ver>-*` directories, and refuses the second case as
ambiguous (exit 3). To diff the all-features build, run
`check_semver_types.sh --crate` BEFORE the profile run. To diff the
`--no-default-features` build, or when both builds are cached, name the pair
with `--baseline-json` and `--current-json`.

### The pin step

D4 pins the baseline at the first trusty-memory release that carries the
audited engine surface (the release cut after the #9278 NARROW and typed-error
PRs land). The pin is one PR that edits the row:

1. `baseline`: `auto` -> that release, e.g. `0.38.0`. The gate then refuses the
   run if the version is not a non-yanked release below the declared one.
2. `mode`: `informational` -> `blocking`, once the Architect rules the engine
   surface guarded. A break then exits 1, and `preflight-publish.sh` CHECK 5
   treats it by its own rule if it ever runs the profile.
3. Verify with `bash scripts/check_semver_profile_selftest.sh` and one live
   `--profile` run.

At 1.0.0, ADR-0066 D4 compares against the last 1.x release; set `baseline`
back to `auto` then.

### Where it runs

`.github/workflows/semver-checks.yml` runs two profile steps in its
`semver-checks` job (`Public API / SemVer`, not a required context):

| Step | When | Result |
|---|---|---|
| `Surface-profile selftest (an informational profile must still fail closed)` | the selftests' trigger: a release, or a PR that changes the gate's machinery | `bash scripts/check_semver_profile_selftest.sh`; a failure fails the job |
| `SemVer surface profile — trusty-memory engine-nodefault (informational)` | after Enforce, when trusty-memory is under release: a PR that bumps its version, its tag push, or a dispatch naming it | see below |

The live step runs
`bash scripts/check_semver.sh --crate trusty-memory --profile engine-nodefault`
and reads `result=` from the `semver-gate-profile:` line:

| Gate outcome | Step |
|---|---|
| exit 0, `result=clean` | `::notice::`, green |
| exit 0, `result=break` | `::warning::`, green — informational |
| exit 1 (a `blocking` row found a break) | `::error::`, red |
| any other nonzero exit (a fault, `NO VERDICT`) | `::error::`, red |
| exit 0 with no `clean` or `break` result | `::error::`, exit 3, red |

Every case writes the `semver-gate-profile:` line to the step summary. The
step carries no `continue-on-error`: a fault is no verdict, not a pass. The
`verdict` job's check name reports the Enforce run only. Ordinary PRs never run
the live step, so its first run is the first trusty-memory release PR, unless a
`workflow_dispatch` names trusty-memory earlier. CI never runs
`check_semver_types.sh` on a real crate, so the cache ordering above does not
apply there.

`preflight-publish.sh` CHECK 5 calls the gate without `--profile`; its
behaviour is unchanged.

## When it fires

At release time (CHECK 5) it no longer fires anything to fire AT — see the
policy paragraph at the top of this document. A break is REPORTED: printed,
and recorded outside the working tree (below), never a reason to bump a version or rework
an API on THIS gate's account. Bump the breaking position, or make the change
non-breaking with `#[non_exhaustive]` (the fix #4088 asked for), only when the
release's own plan calls for it — not because CHECK 5 demands it.

```bash
cargo semver-checks --explain constructible_struct_adds_field
```

`PREFLIGHT_SEMVER_UNVERIFIED` still covers a gate that could not RUN (an
infrastructure fault); it plays no role for a computed break, because a
computed break no longer needs covering.

### Breaks are recorded, outside the working tree (#8699)

A computed break is `check_semver.sh` exit 1 **and** a `VERDICT: BREAK` line
**and** a break list that parses completely — one `--- failure <lint>:` block
per failed lint, each with `Failed in:` entries, and no `NO VERDICT` line. Any
other exit 1 is a gate malfunction: `[FAIL]`, nothing recorded, the publish
stops.

For a computed break, CHECK 5 calls `semver_record_break`
(`scripts/preflight-publish.sh`). It writes **nothing inside the git working
tree**: a file there would fail CHECK 3 (clean tree) and CHECK 9 (a stranded
`changelog.d/` fragment) and dirty the tree `cargo publish` packages. Instead it:

1. prints the record on stdout, between `--- semver break record` and
   `--- end semver break record ---`;
2. writes it under `$PREFLIGHT_SEMVER_RECORD_DIR/<package>-<version>/`
   (default `${XDG_STATE_HOME:-$HOME/.local/state}/trusty-tools/semver-breaks`),
   laid out by the repository path each file lands at:
   - `scripts/semver-accepted-breaks/<package>-<version>.txt` — crate, version,
     a reason, and one `accept <lint> <item>...` row per computed entry.
     Format:
     [`scripts/semver-accepted-breaks/README.md`](../../scripts/semver-accepted-breaks/README.md).
   - `crates/<dir>/changelog.d/8699-semver-break-<version>.md` — a proposed
     `Breaking` fragment.
3. prints `[WARN] semver: RECORDED BREAK` with that directory and every entry.

The files are regenerated from this run's gate output, so a re-run writes
byte-identical bytes. The operator lands them in the post-release PR. The
record directory must be an absolute path that resolves outside the
repository. A relative path, a `..` component, a path inside the checkout, or
any failed `mkdir`, write or `mv` prints `[FAIL] semver: break computed but
record could not be written` and stops the publish.

A committed `scripts/semver-accepted-breaks/<package>-<version>.txt` is never
written or modified. When one exists, CHECK 5 reports whether it covers every
computed entry and lists the ones it does not.

The final summary lists every recorded entry and never says "Safe to publish".

### The pull-request-time check is unchanged

The **Public API / SemVer** PR check
(`.github/workflows/semver-checks.yml` → `scripts/semver_ci_accept.sh`) still
follows the 2026-09-22 declare-first ruling and is OUT OF SCOPE for the
2026-09-26 policy above: a PR still cannot merge an unbumped break with no
committed declaration on its base, `scripts/semver_ci_accept.sh` still reads
that declaration through the same `semver_accept_present` /
`semver_accept_decide` functions in
`scripts/lib/semver_accepted_breaks.sh`, and every rule below still governs
that check alone.

A release that ships a break without a breaking bump, at PR time, still
carries a committed declaration, `scripts/semver-accepted-breaks/<package>-<version>.txt`,
naming the crate, the exact version, a reason, and one `accept <lint>
<item>...` row per accepted break — the same format as the record CHECK 5
writes outside the tree at release time, so the operator can land that record
here. When it covers the gate's
output, the PR check passes with the `ACCEPTED BREAK` warning; every rule
below is this check's alone, not CHECK 5's:

- the gate computed a break the declaration does not list — every `Failed in:`
  entry needs a row for its lint whose item tokens match as whole tokens;
- the file inside names a different crate or version, or the only declaration is
  for another version;
- the declared version is not the one the gate compared. `check_semver.sh`
  compares the manifest version, so a declaration for a hypothetical version
  argument accepts nothing;
- the `reason` row is missing or blank, a row is unknown, or no `accept` row
  exists;
- the break list does not parse completely: the tool's failed-lint count and the
  failure blocks disagree, a block has no entries, or the gate also reported NO
  VERDICT.

A declaration never covers a blind gate there either. The file is the audit
trail: it must be a plain tracked file (git mode 100644), read from the commit
at HEAD (`git cat-file`), not through the filesystem. A symlink, any other
mode, an untracked file, or a working copy that differs from HEAD fails that
check. It names one release, so a later version needs a new file.

**Declare first, for the PR check.** It cannot accept its own break: the same
file, byte-identical, must already be on the PR's base — the first parent of
the merge commit it checks out. A declaration that exists only on the PR
branch, or that the PR changes, stays `[FAIL]` there. A tag or
`workflow_dispatch` run has no base, so it reads the file at the checked-out
commit and accepts it only when that commit is on `main`.

## Reading the gate's result

`check_semver.sh` answers "did the API break?". `preflight-publish.sh` CHECK 5
answers "do we publish?", and those are not the same question — the gate exits 0
both when it compared a crate and found nothing wrong and when it compared
nothing at all. Until
[#5620](https://github.com/bobmatnyc/trusty-tools/issues/5620) CHECK 5 read only
that status, so the trusty-review 0.16.0 publish printed

```
[PASS] semver: semver gate: scanned (explicit); 0 crate(s) checked, 0 skipped,
       1 inventory NOT computed — OK.
```

and proceeded. `cargo-semver-checks` had exited 101 without comparing anything:
0.15.0 cannot be documented, because `pipeline/mapreduce/reduce.rs` imports a
`profile`-gated item unconditionally, so rustdoc never built the baseline. The
gate said exactly that, on its own line and in its summary. The loss was in the
decision laid over it, where "0 examined" and "0 wrong" were rendered with the
same word.

CHECK 5 now reads the gate's counts. **`0 compared` and `[PASS]` are unreachable
together**, and each outcome gets its own label:

| Label | When | Publish |
|---|---|---|
| `[PASS]` | ≥ 1 crate compared — a pass/fail run or an inventory that ran — and no unbumped break | proceeds |
| `[SKIP]` | 0 compared because no comparison was *possible*: no baseline on crates.io, no library target, or a row in `semver-checks-crate-exclusions.tsv` | proceeds |
| `[WARN]` | 0 compared because the gate was blind (an infrastructure fault), and `PREFLIGHT_SEMVER_UNVERIFIED` named a reason | proceeds |
| `[WARN] … RECORDED BREAK` | a computed break (owner ruling 2026-09-26) — recorded outside the working tree, see [Breaks are recorded, outside the working tree](#breaks-are-recorded-outside-the-working-tree-8699) | proceeds |
| `[FAIL]` | a blind gate (infrastructure fault) with no override; a gate that malfunctioned, including an exit 1 that is not a readable `VERDICT: BREAK`; or a break whose record could not be written | stops |

`[PASS]` states how many crates it compared. `[SKIP]` permits without an override
because the reason is a fact about the crate that is already recorded in a
reviewable file — but it says `NOT VERIFIED`, because nothing looked at the API.
A computed break is in the `[FAIL]` row only when its record cannot be
written: `[WARN] … RECORDED BREAK` needs no override, and `PREFLIGHT_SEMVER_UNVERIFIED`
plays no role in it — that variable still means "the comparison could not
run", not "a comparison ran and found a break".

### The same question, asked of the GitHub check ([#5688](https://github.com/bobmatnyc/trusty-tools/issues/5688))

The four labels above were CHECK 5's alone. The `Public API / SemVer` check on a
pull request had none: a run that compared a crate and found nothing wrong and a
run that never looked both rendered as `Public API / SemVer — pass`, same name,
same colour, the distinction visible only inside a job log nobody opens on a
green tick. [PR #5686](https://github.com/bobmatnyc/trusty-tools/pull/5686)
shipped a real break under that tick — a public field added to `SearchAppState`
without `#[non_exhaustive]` — and a human caught it, not the gate.

`check_semver.sh` now prints its tallies in a fixed shape beside the human
summary, and `semver-checks.yml` turns them into a sentence:

```
semver-gate-verdict: compared=1 examined=1 skipped=0 inventoried=0 blind=0
```

`compared` is the number of crates whose public API was actually examined — the
pass/fail arm and the advisory inventory arm both examine one. That sentence
becomes the name of a second, deliberately **unrequired** `verdict` job, so it
reads in `gh pr checks` and in the merge box without opening anything:

| Check name | What happened |
|---|---|
| `SemVer: no comparison ran — this branch declares no version bump` | the #5311 short-circuit. Nothing examined the API |
| `SemVer: N crate(s) compared, no break` | a real comparison, clean |
| `SemVer: N crate(s) compared — M advisory inventory (breaking bump)` | compared, and the findings are permitted by the declared bump |
| `SemVer: INCOMPLETE — N crate(s) could not be compared` | reached `cargo-semver-checks` and got no inventory back (exit 101, a missing native toolchain) |
| `SemVer: NO COMPARISON — every selected crate was skipped` | every selection was a recorded skip |
| `SemVer: BREAK` / `SemVer: NO VERDICT` | the gate job's own two failure states |

The gate job keeps the name `Public API / SemVer` and keeps reporting `success`
on the no-bump path. That name is the branch-protection context, and a context
whose name moves is a context that never reports — which is the deadlock #5311
exists to avoid. The sentence rides on the extra job instead.

### The override, and what it is not for

```bash
PREFLIGHT_SEMVER_UNVERIFIED="0.15.0 baseline references the profile module removed in #5611" \
  bash scripts/preflight-publish.sh trusty-review
```

It takes a **reason, not a boolean**, echoed verbatim into the `[WARN]` line and
into the run's final summary. `=1` would record that a publish was allowed
without recording why, and why is the entire content of the disclosure; a stale
reason string also reads as obviously stale where a stale `1` reads as normal.
Set with no reason, it is refused rather than honoured.

**A permanent capability gap is not what it is for.** When a machine class can
never build a crate's feature set — no CUDA for `trusty-search`'s `cuda` feature,
no libdbus — the lever is a row in
`scripts/semver-checks-feature-exclusions.tsv`: durable, reviewable in a diff,
greppable a year later. Route a standing gap through the environment variable and
within a week it lives in a Makefile target or a shell profile and the `[WARN]`
scrolls past every publish. An override that is always set is not an override.

This does loosen one arm. A gate that fails for an environmental reason
([#5440](https://github.com/bobmatnyc/trusty-tools/issues/5440): libdbus absent,
`cargo-semver-checks` aborts, exit 3) used to block unconditionally — the wrong
reason, but a safe outcome. It is now override-able, so such a machine can
publish with a `[WARN]` and an unverified delta. The trade: a gate that blocks
good publishes for reasons the operator cannot fix gets routed around eventually,
and a disclosed `[WARN]` beats an undisclosed workaround.

## Running it locally

```bash
bash scripts/check_semver.sh --crate trusty-common  # one crate — the release path
bash scripts/check_semver.sh --probe trusty-common  # what would it compare to?
bash scripts/check_semver.sh                        # every crate changed vs origin/main
bash scripts/check_semver.sh --crate trusty-memory --profile engine-nodefault
                                                    # the frozen engine surface (#9278)
```

Or through the blocking caller, which also reports the other four publish
guards:

```bash
bash scripts/preflight-publish.sh --check-only trusty-common
```

To run it in CI without cutting a release, dispatch the workflow:

```bash
gh workflow run semver-checks.yml -f crate=trusty-common
```

The type differ takes the same two forms, and needs the cache the command above
warms:

```bash
bash scripts/check_semver_types.sh --crate trusty-common
bash scripts/check_semver_types.sh --baseline-json <a.json> --current-json <b.json>
```

## Self-test

Four files. `scripts/check_semver_profile_selftest.sh` covers
[surface profiles](#surface-profiles-9278) and runs no cargo at all: a stub
`cargo` answers `metadata` from a synthetic workspace and replays the captured
runs under `scripts/test-data/semver-gate/`, and a stub index serves release
histories with yanked versions. It pins that an informational break exits 0
and names its baseline and result, that a blocking break exits 1, that the
no-features build passes `--only-explicit-features` and no `--features`, that a
run without `--profile` is unchanged, and that each fault in the table above
exits 2 or 3. Every profile case failed against the gate before #9278, which
rejected `--profile` as an unknown argument. Mutation runs that turned each
fault branch into a pass each turned at least one case red; the registry
re-raise is backed by the `release_type` guard, so only a mutant without both
exits 0 (the unreachable-index case catches it). `--gate <path>`
runs it against another copy of the gate. `semver-checks.yml` runs it as the
`Surface-profile selftest` step (Surface profiles, "Where it runs"), and
`scripts/check-ci-helpers-selftest.sh` pins that step and the live profile
step's exit status for each result.

The other three predate profiles. `scripts/check_semver_types_selftest.sh` covers the type differ: the
seven substitutions `cargo-semver-checks` misses are each asserted by name
against the probe crate's real rustdoc JSON, and every way the differ can fail to
understand a document is pinned to exit 3.

The other two are one per side of the CHECK 5 seam.
`scripts/check_semver_selftest.sh` drives
the gate over captured `cargo-semver-checks` output;
`scripts/preflight-check5-selftest.sh` drives CHECK 5's *decision* over captured
gate output. The second exists because the decision was the half that had no test
— running the real gate costs four minutes of rustdoc per case — and the half
that was wrong in #5620. Its twelve cases pin every way the gate can conclude
against the label and the permit/stop it must produce, including the
trusty-review 0.16.0 run verbatim as case 3. `PREFLIGHT_SELFTEST_SCRIPT` points
it at another revision of `preflight-publish.sh`, which is how the red-then-green
is shown: against `main` before the fix, case 3 permits the publish. Its
recorded-break cases (r1)-(r7) run against the real trusty-mpm 1.6.3 -> 1.6.4
break (`break-lints.out`). Case (r5) runs CHECK 5, CHECK 9 and CHECK 3 together
in a scratch git repo and proves the publish is permitted with a clean tree;
(r3), (r6) and (r7) prove a malformed exit 1 and an unwritable record stop it.

`scripts/check_semver_selftest.sh` runs first in CI. Cases 1-4 cover the gate's
original fail-open surfaces — an unscanned diff and an unreachable or erroring
index — plus the 404 case, which must stay a clean skip so the other cases are
known to fail for the right reason.

Cases 9-12 (#5296, #5297) pin baseline selection and the inventory arm: a crate
whose declared version is already on crates.io must still be compared against the
release *before* it; a crate with nothing published below its declared version is
a recorded skip that attempts no comparison; an already-breaking bump must produce
an inventory rather than a skip and must stay green doing it; and an inventory
that could not run must say so in both its own line and the summary. Cases 9, 11
and 12 fail against the pre-#5296 gate, which is what makes them regression tests
rather than descriptions of current behaviour.

Cases 13-15 pin pre-release handling, case 13 running the reproduction on record
verbatim (`["0.9.9", "1.0.0-rc1", "1.0.0", "1.0.1-beta"]`, declared 1.0.1). Case
14 pins that a *nearer* pre-release still loses to the last stable release, and
case 15 that a skip caused by the exclusion names what it refused.

Cases 5-8 (#5289) pin the verdict/non-verdict split: a real break must report
`BREAK` and exit 1; a rustdoc build error must report `NO VERDICT`, exit 3, and
never reach the version-bump remediation; an exit-0 run that compared nothing
must still fail; and a genuinely clean run must exit 0, which is what proves the
other three fail on classification rather than because the gate is broken
outright.

Cases 20-21 (#5440) pin the other way a completed run says nothing: a summary
reporting `0 checks: 0 pass, 254 skip` at exit 0 must be `NO VERDICT` in the
pass/fail arm and a blind inventory in the advisory one, never "no breaking
changes found". Both fail against the pre-fix gate, which exits 0 on the first
and reports an empty inventory on the second. Their fixture, `all-skipped.out`,
is the former `clean.out` — the case that was supposed to prove the gate can pass
a crate was itself being satisfied by a run that checked nothing.

Cases 23-24 pin the crate-exclusion arm: an excluded crate must be skipped with
its reason on the line and no comparison attempted, and an exclusion listing a
crate that a workspace package actually depends on must refuse the skip and exit
3. Both drive a fixture exclusions file rather than the real one. Case 23 picks
its crate from `cargo metadata` — any publishable lib crate with no workspace
dependent, so the premise check grants the skip; case 24 names
`trusty-agents-common`, which three crates do depend on, so it fails the moment
the dependent check is removed. Case 23 named `trusty-mpm` until #8341 and broke
when that crate gained a dependent, which is why it picks now.
Case 8 is what keeps the exclusion from leaking: it runs a non-excluded crate
through a full clean comparison against the real exclusions file.

Those four replace only the `cargo semver-checks` subprocess, via a stub `cargo`
on `PATH` that forwards everything else to the real one — so crate resolution,
the registry probe, feature enumeration, classification, the messages and the
exit status are all the gate's own code. The replayed output is captured
verbatim from real runs; see
[`scripts/test-data/semver-gate/README.md`](../../scripts/test-data/semver-gate/README.md)
for how each fixture was taken and how to refresh one.

The self-test is only worth its runtime if it can fail, so it was checked by
mutation: deleting the classification makes cases 6 and 7 fail (reproducing the
original defect — a build error reported as a required version bump, and a
silent no-op reported as a pass); making the no-verdict status 0 fails five
cases; and forcing the classifier to always answer "no verdict" fails cases 5
and 8.
