# Documentation Layout Reference

Documentation is organized by audience and authority. Package name alone does
not determine a fixed directory template; lightweight libraries need less
surface area than products with user guides, behavior specs, research, and
release evidence.

## Authority order

When two documents disagree, use this order and repair the lower-authority
surface:

1. Current source and Cargo manifests for implemented behavior and package
   topology.
2. Accepted ADRs for architectural decisions.
3. Behavior-contract specs for intended behavior, with status and revision
   interpreted explicitly.
4. Current crate READMEs and workspace reference/guides for user-facing usage.
5. Dated research, plans, sessions, audits, regression snapshots, and
   changelogs as historical evidence.

Draft specs describe target state, not proof that code has landed. A current
README must not present draft behavior as implemented.

## Current entry points

- `README.md`: workspace orientation; links to the live package map.
- `TICKETING.md`: root ticketing standard of record — taxonomy, lifecycle,
  comment conventions, and the `ticketing` agent's behaviour settings.
- `crates/<directory>/README.md`: required package entry point for top-level
  workspace members; installation/usage or library quick start belongs here.
- Rustdoc in `crates/<directory>/src/`: public API contract.
- `docs/<product>/README.md`: optional extended index for products that need
  more than a crate README.
- `docs/getting-started/`, `docs/reference/`, `docs/architecture/`, and
  `docs/distribution/`: cross-package current guidance.

Use [crate-map.md](crate-map.md) for the package-to-code-to-doc mapping.

## Normative engineering records

### Behavior-contract specs

Workspace specs live under [`docs/specs/`](../specs/README.md). New specs follow
[DOC-38 — Spec-Linked Documentation](../specs/spec-linked-documentation.md),
including stable section IDs and explicit status. `scripts/check_sld.sh`
validates declared references; the `sld-lint gap-report` command reports
unmapped code units and spec sections but is not itself a completeness gate.

### Architecture decisions

Workspace ADRs live under [`docs/adr/`](../adr/README.md). They record why a
hard-to-reverse choice was made. The `tm-adr` skill's
[`adr-standard.md`](../../content/skills/tm-adr/references/adr-standard.md)
defines the format, [DOC-46](../specs/DOC-46-adr-standard.md) holds the
trusty-tools-only rules, and `scripts/check_adr.sh` enforces corpus consistency.
Package-local decision records may live under `docs/<product>/decisions/`.

## Historical evidence

The following are point-in-time records and are not silently rewritten to look
current:

- `research/`: investigations and evaluated alternatives.
- `plans/`: intended implementation sequences.
- `sessions/`: engineering-session narratives.
- `regression-testing/`: measurements tied to a version/date/corpus.
- `audits/` and `reporting/`: dated findings and generated evidence.
- `CHANGELOG.md` and `changelog.d/`: release history.
- `_archive/` or `archive/`: explicitly retired material.

If a historical document is still reachable from current navigation, label it
as historical and link to the current replacement.

## Publication boundary

The public website publishes only the allowlisted pages in
[`docs/public-manifest.tsv`](../public-manifest.tsv). The manifest is a security
and audience boundary, not an inventory of the internal documentation tree.
`scripts/check_public_docs.sh` validates its paths and, in the same run, each
published page's content against the retired-term ratchet in
`docs/public-stale-terms.tsv` (#5134 — no flag).

## Keeping documentation mapped to code

- Derive package membership and targets from `cargo metadata`; do not maintain
  standalone numeric crate counts.
- Link CLI claims to the owning clap command or generated tool table.
- Put generated facts only inside `<!-- BEGIN GENERATED: ... -->` regions and
  validate them with the owning `generated_docs` test.
- Use SLD references only where a real behavior spec governs the code; never
  add decorative spec links to make coverage numbers look better.
- Update current docs with the code change. Preserve dated evidence, adding a
  status note or successor link when its old context could mislead a reader.

## Reference pages not linked elsewhere from `CLAUDE.md`

Most `docs/reference/*.md` pages are linked from the root `CLAUDE.md` rule
they serve. These are not:

- [tracker-phases-pattern.md](tracker-phases-pattern.md) — the tracker +
  phase-issue pattern the `tm-ticketing` epic defaults follow, committed
  verbatim as authored
- [ci-scripts.md](ci-scripts.md) — the `scripts/` checks that run only in a
  workflow, which of them block a merge, and which have a self-test
- [ci-gates.md](ci-gates.md) — required contexts, merge states, and the jobs
  that gate nothing
- [architect-poller-parity-runbook.md](architect-poller-parity-runbook.md) —
  the Architect poller's shadow parity run, its verdict and the cutover
  drill (#12301)
- [install-checkpoint.md](install-checkpoint.md) — installing a trusty-mpm build on a
  machine with live sessions: checkpoint, git-rev install, daemon restart,
  session relaunch, rollback
- [test-ladder-baseline.md](test-ladder-baseline.md) — the six rungs, their
  commands, and baseline-red triage
- [content-release.md](content-release.md) — cutting a `content-vX.Y.Z`
  release and what the content bundle holds
  ([ADR-0064](../adr/0064-instructional-content-tracked-separately-from-code.md))
- [DOC-38](../specs/spec-linked-documentation.md) — SLD policy, enforced by
  `scripts/check_sld.sh`
- [threat-model.md](threat-model.md) — per-daemon bind/guard/proxy inventory
  ([ADR-0018](../adr/0018-loopback-only-doctrine.md))
- [generated-doc-regions.md](generated-doc-regions.md) — the
  `<!-- BEGIN GENERATED: … -->` contract and
  `UPDATE_DOCS=1 cargo test -p <crate> --test generated_docs`; a crate with no
  markers is not checked
- [public-manifest.tsv](../public-manifest.tsv) — ALLOWLIST of publishable
  `docs/` pages, enforced by `scripts/check_public_docs.sh`; the internal
  mdBook is unaffected
- `scripts/check_doc_paths.sh` (#5147) — resolves backtick-quoted path
  citations in the root `CLAUDE.md`, the crate `CLAUDE.md`/`README.md` set,
  `docs/reference/` and `docs/architecture/`. Write a non-literal path in one
  of the shapes its header's EXCLUDED TOKENS list covers rather than widening
  the gate
