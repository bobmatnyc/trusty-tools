# Content releases (`content-vX.Y.Z`)

Instructional content — agents, skills, PM instruction sections, output
styles — ships on its own release channel, separate from every crate
([ADR-0064](../adr/0064-instructional-content-tracked-separately-from-code.md),
epic [#8378](https://github.com/bobmatnyc/trusty-tools/issues/8378)). A
content release is a GitHub Release tagged `content-vX.Y.Z` that carries one
tarball and its sha256. It never publishes to crates.io and never builds a
crate.

## Cutting a release

Releases are cut by `local-ops` with supervisor sign-off, by dispatching
`.github/workflows/content-release.yml` against `main`:

First merge a PR that sets `[bundle].version` in `content/manifest.toml` to
the version you are about to cut and rolls the pending fragments into
`content/CONTENT-CHANGELOG.md` (see "Versioning and changelog" below).

```bash
# 1. Start a full CI run on main's tip and wait until it is green. Merges may go on.
gh workflow run ci.yml --ref main
gh run list --workflow ci.yml --event workflow_dispatch --limit 5 \
  --json databaseId,headSha,status,conclusion
# 2. Name the commit that run tested: its headSha, all 40 characters.
sha=<headSha of the green run>
#    This must print nothing. If it prints a file, this workflow cannot release
#    the commit: go back to step 1.
git fetch origin && git diff --name-only "$sha" origin/main -- .github/workflows
# 3. Dry run: package, run the selftest, upload a workflow artifact. No release.
gh workflow run content-release.yml --ref main -f version=0.1.0 -f commit="$sha"
# 4. Read the dry-run summary (commit, manifest, sha256), then cut for real.
gh workflow run content-release.yml --ref main -f version=0.1.0 -f commit="$sha" -f dry_run=false
```

A real cut needs a finished, green, full `ci.yml` run, workspace shards
included, at its exact commit (#14243). The workflow checks this and does not
wait. Only push, dispatch and nightly runs count. A green nightly run is
evidence for the commit it ran on, so that commit needs no new run.

**Naming a commit.** `commit` takes a full 40-character sha that was once the
tip of `main`. Without it, the workflow releases the tip of `main` at dispatch
time, which then needs its own green run. `--ref` is always `main`.

| Taken from the released commit | Taken from `main`, always |
|---|---|
| `content/`, with the version in its manifest | the workflow, `scripts/`, the leak patterns, the packager |
| the CI run the `evidence` job looks up | the evidence script |
| the release tag and the commit in the notes | |

An older commit therefore meets today's gates. If its content fails one of
them, the release stops: name a newer commit. This also holds for a commit
older than the gates themselves.

**Workflow files must equal `main`'s.** GitHub does not let a workflow's own
token create a release at a commit whose `.github/workflows/` files differ from
the default branch
([REST reference](https://docs.github.com/en/rest/releases/releases#create-a-release)).
The real cut of such a commit fails at its last step and publishes no release.
Step 2 above shows the check. If it prints a file, test and name a commit from
after the last workflow change. The run itself, dry run included, only warns, and
it compares with `main` as it was at dispatch: a workflow change merged later
still makes the cut fail. Repeat the check just before the real cut.

**After a release of an older commit,** `main` can hold newer content under the
version just released. This lasts until the next content change, which the bump
gate refuses without a new bundle version.

The workflow refuses to run when:

- the version is not SemVer `X.Y.Z[-pre]` (no leading `v`), checked against
  the whole string, so a value holding a newline or carriage return fails;
- `commit` is not a full lowercase 40-character sha, was never the tip of
  `main`, or is named in a run on another ref, dry runs included (#14243);
- the tag already exists, because a published content release is immutable;
- `content/manifest.toml` declares another version, or fails
  `python3 scripts/check_content.py tree` (#8388);
- `python3 scripts/check_content.py leaks` fails (#14243);
- a real cut has no such CI run for the released commit, or the run is red,
  unfinished or cannot be read (#14243); there is no override;
- a real cut (`dry_run=false`) was dispatched against any ref but `main`;
- the packager selftest fails.

The `release` job is the only one with `contents: write`. It re-verifies the
sha256, then checks the tag once more: only a 404 from
`gh api repos/<repo>/git/ref/tags/<tag>` lets it continue, and any other
status stops the job. It then runs `gh release create`, which creates the tag
at the released commit. The release is created with `--latest=false`, so it
never replaces a crate release as the repository's "Latest". A pre-release
version (`X.Y.Z-pre`) is published with `--prerelease`.

🔴 **Never push a `content-v*` tag by hand.** `release.yml`,
`pre-publish.yml` and `semver-checks.yml` exclude `content-v*` from their
`*-v*` tag triggers (Refs #8389), so a hand-pushed tag starts nothing. It
still uses up the version: this workflow refuses a tag that already exists,
so no release can be cut for it. Pick the next version.

## Versioning and changelog (#8388)

The content tree is `content/instructions/`, `content/agents/` and
`content/skills/` (owner ruling 2026-10-01). Output styles are files inside
`instructions/`, and product prompts sit in a subfolder of `instructions/`.
Beside the three classes, `content/` holds only `manifest.toml`,
`CONTENT-CHANGELOG.md` and `changelog.d/`.

**Member versions.** Every agent (`content/agents/**/*.md`, including the
compose-only `BASE-*.md` sources) and every skill entry point
(`content/skills/<name>.md` or `content/skills/<name>/SKILL.md`) declares its
version as `metadata: {version: "x.y.z"}` in frontmatter. The block form,
`metadata:` with an indented `version:` line, is accepted too. Any other `.md`
under the three classes may opt in the same way. A top-level `version:` is
refused, because it collides with the claude-mpm marker in
`crates/trusty-agents-common/src/agents/agent_schema.rs`.

**Which bump a content change needs (#8974).** Bump the changed member's
`metadata.version` by what the change does to its guidance:

| Change | Bump |
|---|---|
| Correction: fixes wrong or unclear text, and adds no new guidance | patch |
| New guidance: adds a rule, check, step or section | minor |
| Removal: deletes guidance | major |

**The manifest.** `content/manifest.toml` declares the bundle version, the
bundle `schema_major` (equal to `SCHEMA_MAJOR` in `scripts/package_content.sh`)
and one `[[member]]` table, `path` and `version`, per versioned file.
`python3 scripts/check_content.py sync` rewrites the member tables from the
tree.

**The changelog.** A PR that changes a file under the three classes adds
`content/changelog.d/<issue-or-pr-number>-<slug>.md`, in the crate fragment
format. `bash scripts/assemble-changelog.sh content <version>` rolls the
fragments into `content/CONTENT-CHANGELOG.md` and deletes them, as it does for a
crate.

**The gates.** The `Per-PR changelog fragment` job in
`.github/workflows/ci.yml` runs these on every PR, after
`scripts/check_content_selftest.sh`. The job is part of `CI gate`, so a failure
blocks merge:

| Check | Fails when |
|---|---|
| `python3 scripts/check_content.py tree` | the manifest is missing, is not valid TOML, has an unknown key, or a non-SemVer version; `schema_major` differs from the packager's; a path sits outside the three classes, is a symlink, or has a name outside `[A-Za-z0-9._/-]` (git would quote it past the other two gates); a frontmatter block is unterminated; a required member has no `metadata.version` or has a top-level `version:`; the member tables differ from the tree; the bundle version is below any member's |
| `python3 scripts/check_content.py bump` | the bundle version went down; or a member file changed while the bundle version is already a `content-v<version>` tag; or the checkout has no `content-v*` tag to decide that; or the manifest is gone at HEAD |
| `bash scripts/check_changelog_fragment.sh` | a member file changed with no content fragment, or a content fragment fails the assembler |

The bump gate mirrors `check-pr-version-bump.sh`: a version no release has used
yet may collect the changes of several PRs, so concurrent PRs do not each bump
and conflict on one line. The release workflow then refuses any version the
manifest does not declare.

## Compatibility (#8390)

ADR-0064 decision 6: an asset works with any harness version, and nothing in
the load path gates on a version. Three mechanisms back that rule.

**`requires:` is advisory.** An asset may map a harness to a SemVer
requirement, in flow or block form:

```yaml
requires: {tm: ">=1.9.0", tcode: ">=0.5"}
```

Deploy and load never read it. The `tm doctor` row `content_requires` checks
the `tm` entry against the running binary and WARNS naming each asset it does
not satisfy, or whose block does not parse. The row is never FAIL. Entries for
other harnesses are counted and left to that harness.

**Probe, then degrade.** A shared asset that runs a harness command checks the
command exists and says what to do without it, in the paragraph of its first
use or earlier:

> Check `command -v tm` first; if `tm` is absent, poll the same condition in a
> bounded shell loop instead.

A fenced line such as `command -v tm >/dev/null || exit 0` also counts.
`python3 scripts/check_content.py tree` enforces the rule through
`scripts/content_probe_lint.py`: a command is a fenced code line that starts
with `tm`, `tcode` or `tagent`, or an inline span after "run", "use", "call",
"invoke", "execute", "try" or "poll with" that no "never" or "not" precedes in
its sentence. A harness's own assets are exempt for that harness: `tm` owns the
`tm` and `tm-*` skills and `instructions/` except `instructions/trusty-code/`,
`instructions/trusty-review/` and `instructions/harness_understanding/`;
`tcode` owns `agents/trusty-code/` and `instructions/trusty-code/`; `tagent`
owns `agents/trusty-agents/`.

**The compatibility matrix.** `cargo test -p trusty-mpm --lib
content::compat_matrix_tests` packages `content/` with
`scripts/package_content.sh`, installs and resolves the bundle, and
dry-run-deploys every file against the oldest supported binary (tm 1.7.10,
bundle `schema_major` 1). It prints one PASS or FAIL row per asset and fails
on any FAIL row. It checks the manifest's `schema_major`, strict frontmatter
and a readable `requires:` on every asset a strict reader sees as written, that
JSON and TOML assets parse, that both agent rosters compose through the shared
deployer, that every skill entry point declares `name` and `description` and
deploys, and that the instructions load. It has a row in
`scripts/asset-content-tests.tsv`, so `capabilities-drift.yml` runs it on a
content-only PR as well as on a code PR.

## Installing a release (`tm content`)

`tm` pins one release in `~/.trusty-mpm/content/content-lock.toml` (tag and
sha256) and keeps the bundle beside it as `<tag>.tar.gz`. Nothing is compiled
in (#8974), so a host with no cache and no network must install a bundle by
hand.

| Command | What it does |
|---|---|
| `tm content update` | Installs the newest published `content-v*` release and re-pins to it. "Published" means the highest `content-v*` tag (found through one unpaged `git/matching-refs` request) whose `releases/tags/<tag>` release is not a pre-release; a pre-release is passed over, and so is a draft or a tag with no release (GitHub answers 404 for both, #10749); a 403 or 5xx on that lookup is an error. Sends `GITHUB_TOKEN`, else `GH_TOKEN`, when non-empty (60 requests/hour otherwise). A failed or empty listing is an error, and the previous pin stays in force. |
| `tm content update --content-ref content-vX.Y.Z` | Pins exactly that release. |
| `tm content install --from content-vX.Y.Z.tar.gz` | Offline. The `.sha256` sidecar must sit beside the bundle. |
| `tm content status` | Prints the source (`dev`, `bundle` or `none`), the pinned tag and sha256, and the binary version. With nothing installed it prints an `info:` line and exits 0 while `tm` still compiles its content in; otherwise it exits non-zero when nothing serves. |

The pin changes only when one of these commands runs. The `.sha256` sidecar
is required by both `update` and `install`. It proves the transfer only: it
comes from the same release as the bundle, so it catches a corrupt or
truncated download, not a release replaced together with its sidecar. Trust is
on first use: the pinned sha256 is what every later read checks, and a
re-fetch of the currently pinned tag that returns other bytes is refused. Only
the current pin is checked.

Every write fails closed. A bundle is pinned only after it matches its
sidecar and passes the checks `content::resolve` applies at run time. It is
stored before `content-lock.toml` names it, and every write holds an exclusive
lock on `.update.lock`. A sha256 mismatch, a missing sidecar, a tag missing
upstream, a re-fetch of the pinned tag that returns other bytes, a newer or missing
`schema_major` or an unreachable host leaves the previous pin in force.
`tm doctor`'s `content` row reports the same facts as `tm content status`.
With nothing installed it reports INFO while `tm` still compiles its content
in, and WARN once ADR-0064 PHASE_1 removes it.

## What the bundle holds

`scripts/package_content.sh --version X.Y.Z` writes two files:

| File | Contents |
|---|---|
| `content-vX.Y.Z.tar.gz` | `bundle-manifest.toml` first, then the three content class directories, `agents/`, `skills/` and `instructions/` |
| `content-vX.Y.Z.tar.gz.sha256` | `<hex>  content-vX.Y.Z.tar.gz`, checkable with `sha256sum -c` |

The bundle's top level is the same three classes that `content/` holds (owner
ruling 2026-10-01, [#8378](https://github.com/bobmatnyc/trusty-tools/issues/8378)).
Bundle destinations and where they are read from today:

| Destination | Source directory |
|---|---|
| `agents` | `content/agents/` (#9011) |
| `skills` | `content/skills/` |
| `instructions` | `content/instructions/` |
| `instructions/output-styles` | `content/instructions/output-styles/` |
| `instructions/sm_instructions` | `content/instructions/sm_instructions/` |
| `instructions/harness_understanding` | `content/instructions/harness_understanding/` (#9011) |

`content-v0.1.0` predates this layout: it carries `output-styles/`,
`sm_instructions/` and `harness_understanding/` as top-level directories.
Bundles built after #8378 carry them under `instructions/`.

PHASE_1 (PR-D, [#8387](https://github.com/bobmatnyc/trusty-tools/issues/8387))
moves these to `content/<destination>/`. The packager then changes one line,
`DEFAULT_SOURCE_ROOT="content"`, and the archive layout stays the same, so a
consumer of the bundle sees no difference. The walk of `content/instructions/`
skips each subfolder another row packages, so no file is packaged twice; two
sources that put the same path in the bundle fail the run.

`bundle-manifest.toml`:

```toml
# Generated by scripts/package_content.sh (ADR-0064). Do not edit.
bundle_version = "X.Y.Z"
tag = "content-vX.Y.Z"
schema_major = 1
file_count = 230

[[class]]
name = "agents"
files = 43
# ... one [[class]] table per class: agents, skills, instructions

[[source]]
path = "instructions/output-styles"
source = "content/instructions/output-styles"
files = 4
# ... one [[source]] table per row of the table above, in that order
```

`schema_major` starts at 1. It changes only when the archive layout or the
manifest keys change in a way an older reader cannot handle.
A reader ignores manifest tables it does not know; a new table is not a schema change.

## Determinism

The resolver pins a bundle by sha256, so the same tree must give the same
bytes on every run. Every archive entry has mtime 0, uid/gid 0, empty owner
names, and mode 0644 (files) or 0755 (directories). Entries are sorted by
path. The gzip header has mtime 0 and no file name. Dot-files are skipped.

The packager refuses to write a bundle, and exits 1, when a class directory
is missing, holds no files, or holds a symlink or other non-regular file.
It also deletes a bundle left in the output directory by an earlier run, so
a failed run leaves nothing a later step could upload.

`scripts/package_content_selftest.sh` proves all of the above. It runs in
`ci.yml`'s `changes` job on every PR and again before packaging in the
release workflow.
