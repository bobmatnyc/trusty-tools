# tm-workflow — test scope by stage

## Test Scope Widens by Stage

The project risk/stage test ladder takes precedence. Where it defines no
ladder, use the following stage defaults; widen for affected consumers and
high-risk contracts, not simply for an engineer-to-QA handoff.

| Stage | Scope |
|---|---|
| Developing | tests covering the new or changed code only |
| Merging | the full test files that changed |
| Publishing | the full corpus, on the exact release candidate commit |

- **Developing** is the inner loop: the targeted test that proves the change,
  re-run as you edit. Nothing wider is owed while the code is still moving.
- **Merging** defaults to whole affected test files. Every test
  file the diff touched runs in full, including the cases you did not edit. A
  normally-skipped test is not owed merely because it lives in one of those
  files; "Ignored tests on a high-risk change" below says which must run. A change to a
  public interface or to shared test infrastructure alters what a dependent
  package's test files mean, so those files count as changed even though the
  diff never opened them.
  - **Fixture-of-record files widen the same way.** A seed fixture, Terraform
    demo-data file, or content YAML that another package's tests read
    directly is "changed" for every package that reads it, not just the one
    that owns it. Before the critic verdict, grep for the file's consumers
    and run their suites, or state in the review that none exist — gating on
    the changed file's own language tooling (`terraform validate`, `bash -n`)
    alone missed a consumer whose test asserted a fixed row count (#7750).
- **Publishing** is the only stage that owes the whole corpus, plus whatever
  release gates the project defines. The next section says when it runs.

**Ignored (skipped-by-default) tests on a high-risk change** (#14240,
2026-12-25). Before a high-risk PR merges, only the ignored tests that check the
changed behaviour must run. A test that merely runs a changed line does not
count. The reviewer names those tests, or states that there are none. The PR
lists the ignored tests that did not run.

This is the two-phase doctrine at finer grain: developing is SPRINT; merging and
publishing are two different widths inside HARDEN, and merging is the narrower.
A green merge gate is therefore not a release gate.

Stage and rigour are separate axes and both bind. The stage decides how *wide* a
gate runs; the project's risk labels and test ladder decide how *hard* it is
applied and which gates run at all. Pick the rung from the project's `CLAUDE.md`,
then read the stage off where you are in the delivery chain.

<!-- rule:tm-workflow/regression-at-release-only -->
## When the Full Regression Runs

A full regression run is the project's whole test corpus. These rules hold for
every project (#14240):

1. **Compatible PRs land as a batch.** The batch gets one combined CI run: the
   tests its changes affect, plus every required merge check. In the lock file, a
   version change of the project's own packages affects those packages and their
   dependents. A toolchain change or a change to an external package affects
   every package, so the CI run covers all of them. If the test selection cannot
   tell the two apart, it covers every package. `SKILL.md`, "Rollup Merge",
   holds the procedure.
2. **The full regression runs before a version is published.** It runs on the
   exact release candidate commit. Publishing needs passing regression evidence
   at that commit. A changed commit needs a new run. For a patch release of one
   package with no high-risk change (security, persisted state, process
   lifecycle, release tooling, a user interface, HTTP route or tool schema),
   complete green CI at the exact release commit counts as that run; no separate full regression is
   needed (#14240, 2026-12-25). A patch release that has such a change is
   treated as a large release and needs the full run. A project may define more
   cases as large. A large release also runs the full set of ignored tests on
   that commit. For a patch release of one package with no high-risk change, they
   need not run; the release notes list that package's ignored tests that did not run.
   The full set means every ignored test that checks something. Helpers,
   measurements and demos are not part of it. Each paid test is either run or
   listed as not run, and its cost goes to the owner first. An internal
   test build (a build for internal testers only) is not a publish and needs no
   regression run (#14240, 2026-12-25).
3. **No shared regression run on a single PR or an ordinary batch.** A PR still
   runs its own tests at the merging scope above.

These rules change nothing else. Branch rules, required checks, critic rounds,
scans, pins, holds and release authorization stay as they are.

**A project without versions** has no release to tie the run to. Its gate must
name when the full regression runs. Until it does, ask the owner; do not assume
a rule.

A consequence for branch protection: a full-corpus CI job is a publish gate, so a
project may leave it off the required pre-merge contexts. `tm pr merge` still
refuses while it runs (#8614); merge before it settles only when the brief
waives it by name, via `--allow-failing <check>`. A **failing** check blocks the
merge at every stage. The PM may waive a pre-existing or unrelated failure of a
non-required check; a branch-caused failure is never waived.

🔴 **Widening by stage is never licence to skip.** Choosing the narrower scope is
a claim about blast radius that you must be able to prove. It is never licence to
make a red gate green by deleting a test, marking it skipped or ignored, gating
it out of the build, or excluding it from the run. That hard line ("Sprint, then
Harden") is unchanged.
