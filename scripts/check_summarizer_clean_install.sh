#!/usr/bin/env bash
#
# check_summarizer_clean_install.sh — a clean-HOME install of trusty-summarizer
# from a locally built release archive (#12262).
#
# Why: 2.0.0 ships trusty-summarizer as a prebuilt archive, and after a fresh
#   install `trusty-summarizer --version` must run from PATH. Before a tag
#   exists, only a local archive can prove the release layout, the asset name
#   and the installer's fetch-and-extract agree.
# What: builds trusty-summarizer, then runs the ignored installer test
#   `summarizer_archive_installs_into_a_clean_home`. That test packages the
#   binary as release.yml's "Package" step does, serves it on loopback as
#   release `trusty-summarizer-v<version>`, installs it with the installer's
#   prebuilt path into an empty temp HOME (no crates.io, no cargo fallback),
#   and runs `trusty-summarizer --version` with a cleared environment.
# Usage: scripts/check_summarizer_clean_install.sh
#   Uses the caller's CARGO_TARGET_DIR (the repo .envrc exports it). Runs two
#   cargo commands one after the other. On a remote builder, run the same two
#   commands from one clean worktree.
# Test: the test named above, in
#   crates/trusty-installer/src/download/summarizer_release_tests.rs.
if [ -z "${BASH_VERSION:-}" ]; then exec bash "$0" "$@"; fi
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."

cargo build -p trusty-summarizer --bin trusty-summarizer
cargo test -p trusty-installer --lib \
  download::summarizer_release_tests::summarizer_archive_installs_into_a_clean_home \
  -- --ignored --exact
