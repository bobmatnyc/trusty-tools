#!/usr/bin/env bash
#
# check_docsrs_build.sh — build every published crate's docs the way docs.rs
# does (#11455).
#
# Why: docs.rs builds with nightly, `DOCS_RS=1` and `--cfg docsrs`, and most
#   crates here set `#![deny(rustdoc::broken_intra_doc_links)]`. Stable rustdoc
#   accepts links nightly rejects, so `scripts/check_rustdoc_links.sh` (stable,
#   a ratchet) passed while docs.rs failed several releases (#11451). docs.rs
#   builds a version once and never rebuilds it.
#
# What: reads `cargo metadata --no-deps`, keeps each package that publishes
#   (`publish` is not `[]`) and has a library target, and runs per crate
#     DOCS_RS=1 RUSTDOCFLAGS="--cfg docsrs -D rustdoc::broken_intra_doc_links" cargo +nightly doc --no-deps --lib -p <crate>
#   adding the `features` / `all-features` / `no-default-features` that the
#   crate's `[package.metadata.docs.rs]` names, as docs.rs does. One cargo run
#   per crate, so features do not unify across crates the way they never do on
#   docs.rs. A publishable crate with no library target is listed as SKIP-NOLIB.
#
#   Fail closed:
#     - any crate's doc build exits non-zero      -> FAIL <crate>, exit 1
#     - a docs.rs metadata key this script does not reproduce -> UNSUPPORTED, exit 1
#     - `cargo metadata` fails, or zero crates planned (vacuous) -> exit 3
#   A doc unit cargo serves from cache is not a false pass: its fingerprint
#   covers the toolchain, RUSTDOCFLAGS and tracked env, so a fresh unit already
#   passed under these exact inputs, and a failed build leaves no fingerprint.
#
#   The last line is always `VERDICT PASS|FAIL exit <n> ...`.
#
# Usage: scripts/check_docsrs_build.sh [--manifest-path <Cargo.toml>] [--toolchain <name>]
#   --toolchain defaults to $DOCSRS_TOOLCHAIN, else `nightly`.
#
# Test: scripts/check_docsrs_build_selftest.sh (a broken intra-doc link fails it;
#   `--cfg docsrs` and docs.rs features reach rustdoc; publish = false is not built).

set -uo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
bash "$(dirname "${BASH_SOURCE[0]}")/lib/require_full.sh" "$REPO_ROOT" || exit 2 # #14249
MANIFEST="${REPO_ROOT}/Cargo.toml"
TOOLCHAIN="${DOCSRS_TOOLCHAIN:-nightly}"

while [ $# -gt 0 ]; do
  case "$1" in
    --manifest-path) MANIFEST="${2:?--manifest-path needs a value}"; shift 2 ;;
    --toolchain) TOOLCHAIN="${2:?--toolchain needs a value}"; shift 2 ;;
    *) echo "usage: $0 [--manifest-path <Cargo.toml>] [--toolchain <name>]" >&2
       echo "VERDICT FAIL exit 2 usage"; exit 2 ;;
  esac
done

WORK="$(mktemp -d "${TMPDIR:-/tmp}/docsrs-build.XXXXXX")" || { echo "VERDICT FAIL exit 3 no-tempdir"; exit 3; }
trap 'rm -rf "$WORK"' EXIT

echo "toolchain: $(cargo "+${TOOLCHAIN}" --version 2>&1) / $(rustdoc "+${TOOLCHAIN}" --version 2>&1)"

if ! cargo "+${TOOLCHAIN}" metadata --no-deps --format-version 1 --manifest-path "$MANIFEST" \
    > "$WORK/metadata.json" 2> "$WORK/metadata.err"; then
  cat "$WORK/metadata.err" >&2
  echo "VERDICT FAIL exit 3 cargo-metadata-failed"
  exit 3
fi

# One row per publishable package: `PLAN<TAB>name<TAB>cargo args`,
# `NOLIB<TAB>name`, or `UNSUPPORTED<TAB>name<TAB>keys`.
python3 - "$WORK/metadata.json" > "$WORK/plan.tsv" <<'PY' || { echo "VERDICT FAIL exit 3 plan-failed"; exit 3; }
import json, sys
LIB_KINDS = {"lib", "rlib", "dylib", "cdylib", "staticlib", "proc-macro"}
# docs.rs keys reproduced below, or that change nothing for an x86_64 Linux build.
HANDLED = {"features", "all-features", "no-default-features", "targets", "default-target"}
meta = json.load(open(sys.argv[1]))
for pkg in sorted(meta["packages"], key=lambda p: p["name"]):
    if pkg.get("publish") == []:
        continue
    name = pkg["name"]
    if not any(set(t["kind"]) & LIB_KINDS for t in pkg["targets"]):
        print(f"NOLIB\t{name}")
        continue
    rs = ((pkg.get("metadata") or {}).get("docs") or {}).get("rs") or {}
    extra = sorted(set(rs) - HANDLED)
    if extra:
        print(f"UNSUPPORTED\t{name}\t{','.join(extra)}")
        continue
    args = []
    if rs.get("all-features"):
        args.append("--all-features")
    if rs.get("no-default-features"):
        args.append("--no-default-features")
    if rs.get("features"):
        args.append("--features=" + ",".join(rs["features"]))
    print(f"PLAN\t{name}\t{' '.join(args)}")
PY

planned=0 passed=0 failed=0 skipped=0 unsupported=0
failures=""
while IFS=$'\t' read -r kind name args; do
  case "$kind" in
    NOLIB) skipped=$((skipped + 1)); echo "SKIP-NOLIB $name (no library target; docs.rs documents libraries)"; continue ;;
    UNSUPPORTED) unsupported=$((unsupported + 1)); failures="$failures $name"
      echo "UNSUPPORTED $name [package.metadata.docs.rs] keys not reproduced here: $args"; continue ;;
    PLAN) ;;
    *) echo "VERDICT FAIL exit 3 bad-plan-row"; exit 3 ;;
  esac
  planned=$((planned + 1))
  log="$WORK/$name.log"
  # shellcheck disable=SC2086 # $args is a space-separated list of cargo flags
  # #11455: deny broken links here, not per crate; 6 crates lack #![deny], so a broken link only warned.
  # #11455: --color never; CI's CARGO_TERM_COLOR=always put an escape before `error`, so the reason grep below matched nothing.
  DOCS_RS=1 RUSTDOCFLAGS="--cfg docsrs -D rustdoc::broken_intra_doc_links" \
    cargo "+${TOOLCHAIN}" doc --color never --no-deps --lib --locked -p "$name" $args \
    --manifest-path "$MANIFEST" > "$log" 2>&1
  rc=$?
  if [ "$rc" -eq 0 ]; then
    passed=$((passed + 1)); echo "PASS $name ${args:+($args)}"
  else
    failed=$((failed + 1)); failures="$failures $name"
    echo "FAIL $name exit $rc ${args:+($args)}"
    grep -E -A8 '^(error|warning: unresolved)' "$log" | head -n 60 | sed 's/^/    /'
  fi
done < "$WORK/plan.tsv"

summary="crates=$planned passed=$passed failed=$failed unsupported=$unsupported skipped-nolib=$skipped"
if [ "$planned" -eq 0 ] && [ "$unsupported" -eq 0 ]; then
  echo "VERDICT FAIL exit 3 vacuous: no publishable library crate planned; $summary"
  exit 3
fi
if [ "$failed" -gt 0 ] || [ "$unsupported" -gt 0 ]; then
  echo "VERDICT FAIL exit 1 $summary failing:$failures"
  exit 1
fi
echo "VERDICT PASS exit 0 $summary"
exit 0
