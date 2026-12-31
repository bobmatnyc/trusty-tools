#!/usr/bin/env bash
#
# check_summarizer_clean_install.sh — a clean-HOME install of trusty-summarizer
# from a locally built release archive (#12262, #12470).
#
# Why: the trusty-mpm 2.0.0 release ships trusty-summarizer (crate 0.2.0, tag
#   `trusty-summarizer-v0.2.0`) as a prebuilt archive holding the CLI and
#   its converter worker `trusty-summarizer-convert`. After a fresh install
#   `trusty-summarizer --version` must run from PATH and a PDF and a .docx must
#   convert with no extra step. Before a tag exists, only a local archive can
#   prove the release layout, the asset name and the installer's
#   fetch-and-extract agree.
# What: builds both binaries through the worker workspace, as release.yml
#   does (workers/summarizer-convert pins its own toolchain), then runs the
#   ignored installer test `summarizer_archive_installs_into_a_clean_home`.
#   That test packages both binaries as release.yml's "Package" step does,
#   serves them on loopback as release `trusty-summarizer-v<version>`, installs
#   them with the installer's prebuilt path into an empty temp HOME (no
#   crates.io, no cargo fallback), and with a cleared environment runs
#   `trusty-summarizer --version`, `worker`, `size` and `read` on a PDF and a
#   .docx fixture.
# Usage: scripts/check_summarizer_clean_install.sh
#   The worker build writes to <CARGO_TARGET_DIR or ./target>/summarizer-convert,
#   apart from the workspace build, because it uses another toolchain. Runs two
#   cargo commands one after the other. On a remote builder, run the same two
#   commands from one clean worktree.
# Test: the test named above, in
#   crates/trusty-installer/src/download/summarizer_release_tests.rs.
if [ -z "${BASH_VERSION:-}" ]; then exec bash "$0" "$@"; fi
set -euo pipefail

bash "$(dirname "${BASH_SOURCE[0]}")/lib/require_full.sh" "$(dirname "${BASH_SOURCE[0]}")" || exit 2 # #14249
cd "$(dirname "${BASH_SOURCE[0]}")/.."
ROOT="$PWD"
WORKER_TARGET="${CARGO_TARGET_DIR:-$ROOT/target}/summarizer-convert"

# The worker directory's rust-toolchain.toml applies only with it as the cwd.
cd "$ROOT/workers/summarizer-convert"
# #13966: the release build's features, so the CLI keeps its default backends.
CARGO_TARGET_DIR="$WORKER_TARGET" cargo build \
  -p trusty-summarizer -p trusty-summarizer-convert \
  --features trusty-summarizer-convert/summarizer-backends
cd "$ROOT"

TRUSTY_SUMMARIZER_BIN="$WORKER_TARGET/debug/trusty-summarizer" \
TRUSTY_SUMMARIZER_CONVERT_BIN="$WORKER_TARGET/debug/trusty-summarizer-convert" \
  cargo test -p trusty-installer --lib \
  download::summarizer_release_tests::summarizer_archive_installs_into_a_clean_home \
  -- --ignored --exact
