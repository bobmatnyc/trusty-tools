#!/usr/bin/env bash
#
# check_docsrs_build_selftest.sh — fixture workspaces for
# scripts/check_docsrs_build.sh (#11455).
#
# Why: a gate seen only passing cannot be told apart from one that exits 0
#   unconditionally. #11455's closure needs a deliberately broken intra-doc link
#   to fail the job; this proves it without putting a broken crate in the repo.
#
# What: builds three throwaway workspaces under a temp dir (never a workspace
#   member, never published) and runs the gate against each with the real
#   nightly rustdoc:
#     clean   good (links an item that exists only under `--cfg docsrs`),
#             feat (links an item behind a feature its docs.rs metadata names),
#             private (publish = false, broken link: must not be built),
#             binonly (no lib: SKIP-NOLIB)           -> exit 0, VERDICT PASS
#     broken  good + bad (`#![deny]` + a link to a missing item)
#             + nodeny (same, no `#![deny]`: the gate itself denies)
#                                                    -> exit 1, FAIL bad, nodeny
#     empty   private only                           -> exit 3, vacuous
#   `good` and `feat` would fail if `--cfg docsrs` or the metadata features did
#   not reach rustdoc, so the clean case proves the docs.rs flags are applied.
#
# Usage: scripts/check_docsrs_build_selftest.sh [--toolchain <name>]
# Test: this IS the test.

set -uo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
GATE="${SCRIPT_DIR}/check_docsrs_build.sh"
TOOLCHAIN="${DOCSRS_TOOLCHAIN:-nightly}"
[ "${1:-}" = "--toolchain" ] && TOOLCHAIN="${2:?--toolchain needs a value}"
# #11455: CI's dtolnay/rust-toolchain sets CARGO_TERM_COLOR=always; assert the reason lines under it on every host.
export CARGO_TERM_COLOR=always

WORK="$(mktemp -d "${TMPDIR:-/tmp}/docsrs-selftest.XXXXXX")" || exit 3
trap 'rm -rf "$WORK"' EXIT
fails=0

# crate <ws> <name> <cargo.toml extra> <lib.rs body | -> (bin only)
crate() {
  local dir="$WORK/$1/$2"
  mkdir -p "$dir/src"
  printf '[package]\nname = "%s"\nversion = "0.1.0"\nedition = "2021"\n%b\n' "$2" "$3" > "$dir/Cargo.toml"
  if [ "$4" = "-" ]; then
    printf 'fn main() {}\n' > "$dir/src/main.rs"
  else
    printf '%b\n' "$4" > "$dir/src/lib.rs"
  fi
}

workspace() { # <ws> <member...>
  local ws="$1"; shift
  local members=""
  for m in "$@"; do members="$members\"$m\", "; done
  printf '[workspace]\nmembers = [%s]\nresolver = "2"\n' "$members" > "$WORK/$ws/Cargo.toml"
  cargo "+${TOOLCHAIN}" generate-lockfile --offline --manifest-path "$WORK/$ws/Cargo.toml" > /dev/null 2>&1
}

DENY='#![deny(rustdoc::broken_intra_doc_links)]\n'
GOOD="${DENY}//! See [\`DocsOnly\`].\n#[cfg(docsrs)]\npub struct DocsOnly;\n"
FEAT="${DENY}//! See [\`Extra\`].\n#[cfg(feature = \"extra\")]\npub struct Extra;\n"
BAD="${DENY}//! See [\`Missing\`].\npub struct Present;\n"
PRIVATE="${DENY}//! See [\`AlsoMissing\`].\n"
NODENY="//! See [\`Gone\`].\npub struct Here;\n" # #11455: no #![deny]; the gate must deny

crate clean docsrs_selftest_good "" "$GOOD"
crate clean docsrs_selftest_feat '[features]\nextra = []\n\n[package.metadata.docs.rs]\nfeatures = ["extra"]' "$FEAT"
crate clean docsrs_selftest_private 'publish = false' "$PRIVATE"
crate clean docsrs_selftest_binonly "" "-"
workspace clean docsrs_selftest_good docsrs_selftest_feat docsrs_selftest_private docsrs_selftest_binonly

crate broken docsrs_selftest_good "" "$GOOD"
crate broken docsrs_selftest_bad "" "$BAD"
crate broken docsrs_selftest_nodeny "" "$NODENY"
workspace broken docsrs_selftest_good docsrs_selftest_bad docsrs_selftest_nodeny

crate empty docsrs_selftest_private 'publish = false' "$PRIVATE"
workspace empty docsrs_selftest_private

# run <ws> <exit>: run the gate once; the last line must name the real exit.
run() {
  local out="$WORK/$1.out" rc last
  bash "$GATE" --toolchain "$TOOLCHAIN" --manifest-path "$WORK/$1/Cargo.toml" > "$out" 2>&1
  rc=$?
  last="$(tail -n 1 "$out")"
  if [ "$rc" -ne "$2" ] || ! printf '%s' "$last" | grep -q "^VERDICT .* exit $rc "; then
    echo "FAIL case $1: exit $rc (want $2); last line: $last"
    sed 's/^/    /' "$out"
    fails=$((fails + 1))
  else
    echo "ok   case $1: $last"
  fi
}

# has <ws> <pattern> / lacks <ws> <pattern>: assertions on that run's output.
has() { grep -qE "$2" "$WORK/$1.out" || { echo "FAIL case $1: missing /$2/"; fails=$((fails + 1)); }; }
lacks() { ! grep -qE "$2" "$WORK/$1.out" || { echo "FAIL case $1: unexpected /$2/"; fails=$((fails + 1)); }; }

run clean 0
has clean '^PASS docsrs_selftest_good'
has clean '^PASS docsrs_selftest_feat \(--features=extra\)'
has clean '^SKIP-NOLIB docsrs_selftest_binonly'
lacks clean 'docsrs_selftest_private'

run broken 1
has broken '^FAIL docsrs_selftest_bad exit'
# shellcheck disable=SC2016 # literal backticks in rustdoc's message
has broken 'unresolved link to `Missing`'
has broken '^FAIL docsrs_selftest_nodeny exit'
# shellcheck disable=SC2016 # literal backticks in rustdoc's message
has broken 'unresolved link to `Gone`'
has broken '^PASS docsrs_selftest_good'

run empty 3
has empty 'vacuous'

if [ "$fails" -gt 0 ]; then
  echo "selftest: $fails case(s) failed"
  exit 1
fi
echo "selftest: all cases passed"
