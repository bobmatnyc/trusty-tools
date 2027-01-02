#!/usr/bin/env bash
#
# check_sld.sh — Spec-Linked Documentation (DOC-38) lint gate (issue #2854).
#
# Why: DOC-38 defines the SLD reference grammar and spec-document conventions;
#   without a gate, declared source↔spec links rot silently and specs drift from
#   the standard. This wrapper runs the `sld-lint` binary over the whole
#   checkout, mirroring `check_line_cap.sh`'s "bash script, exit 0 = clean"
#   ergonomics so CI (.github/workflows/sld-lint.yml) and the pre-commit hook
#   invoke it identically.
#
# What: builds+runs `trusty-sld-lint` against the repo root. In DEFAULT mode the
#   linter resolves every declared reference (inline blocks across crates/**,
#   `spec_refs:` frontmatter in docs/specs/**/*.md) and applies the full DOC-38
#   §4 spec-document checks only to opted-in (frontmatter-bearing) specs — so it
#   passes on the current tree while the retrofit (DOC-38 §10 F5/F6) lands.
#   Documented pre-existing exceptions are grandfathered in
#   .sld-lint-allowlist.tsv (a ratchet that can only shrink).
#
#   Prefers an already-installed `sld-lint` on PATH over `cargo run`, so this
#   gate never waits on the workspace build lock a concurrent agent build holds
#   (owner-verified: this wrapper's `cargo run` timed out at 180s behind one).
#   `cargo run` remains the fallback, scoped to its own CARGO_TARGET_DIR — see
#   scripts/lib/run_or_cargo.sh's header for the full mechanism and the CI
#   install-step alternative documented in docs/reference/ci-scripts.md.
#
# Usage:
#   bash scripts/check_sld.sh            # default (grandfathering) mode
#   bash scripts/check_sld.sh --strict   # full checks on EVERY spec (post-retrofit)
#   bash scripts/check_sld.sh --help     # full check inventory + strictness model
#
# Exit: 0 when clean; non-zero when any error-severity finding survives the
#   allowlist. Extra args are passed through to the binary.

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
bash "$(dirname "${BASH_SOURCE[0]}")/lib/require_full.sh" "$REPO_ROOT" || exit 2 # #14249
cd "$REPO_ROOT"

# shellcheck source=lib/run_or_cargo.sh
. "$REPO_ROOT/scripts/lib/run_or_cargo.sh"
run_or_cargo sld-lint trusty-sld-lint sld-lint -- --root "$REPO_ROOT" "$@"
