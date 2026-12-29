#!/usr/bin/env bash
#
# run_or_cargo_selftest.sh — checks scripts/lib/run_or_cargo.sh's choice
# between an installed binary on PATH and `cargo run` of the source (#12219).
#
# Why: run_or_cargo exec'd any `publish-guard` on PATH. A stale install
#   (0.1.0 against 0.1.1 source) reported a false [FAIL] that the source
#   version had already fixed (#12092).
# What: drives the real scripts/check-version-parity.sh in a fixture tree
#   whose crates/trusty-publish-guard/Cargo.toml says 0.1.1, with stub
#   `publish-guard` and `cargo` binaries on PATH:
#   (1) a stale PATH binary (0.1.0) is not run; `cargo run` of the source is;
#   (2) a matching PATH binary (0.1.1) is exec'd and cargo is never called,
#       so no build lock is taken;
#   (3) a PATH binary whose `--version` fails is treated as stale;
#   (4) a `<name> X.Y.Z (<sha>)` line (tm, #13522) reads as X.Y.Z, so a
#       matching one is exec'd and a stale one is not.
#   RUN_OR_CARGO_SRC points the fixture at another checkout's scripts/, for a
#   before-the-fix run.
# Usage: scripts/run_or_cargo_selftest.sh
# Portability: bash 3.2 (macOS) and bash 5 (Linux).

# Check bodies and stub sources are single-quoted strings, expanded later.
# shellcheck disable=SC2016,SC2034
if [ -z "${BASH_VERSION:-}" ]; then exec bash "$0" "$@"; fi
set -euo pipefail

SRC="${RUN_OR_CARGO_SRC:-$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)}"
WORK="$(cd "$(mktemp -d /tmp/roc.XXXXXX)" && pwd -P)"
trap 'rm -rf "$WORK"' EXIT
FAILS=0

check() {
  if eval "$2"; then echo "ok   - $1"; else echo "FAIL - $1"; FAILS=$((FAILS + 1)); fi
}

REPO="$WORK/repo"
mkdir -p "$REPO/scripts/lib" "$REPO/crates/trusty-publish-guard" "$WORK/bin"
cp "$SRC/check-version-parity.sh" "$REPO/scripts/"
cp "$SRC/lib/run_or_cargo.sh" "$SRC/lib/install_paths.py" "$SRC/lib/require_full.sh" "$REPO/scripts/lib/"
printf '[package]\nname = "trusty-publish-guard"\nversion = "0.1.1"\n\n[dependencies]\nserde = { version = "1" }\n' \
  > "$REPO/crates/trusty-publish-guard/Cargo.toml"

# Stub cargo: logs every call; `cargo run` stands in for the source build.
printf '#!/bin/sh\necho "$*" >> "%s/cargo.log"\ncase "$1" in run) echo SOURCE-RAN ;; esac\nexit 0\n' \
  "$WORK" > "$WORK/bin/cargo"

# stub_guard MODE: install a PATH publish-guard. MODE is a version string, or
# `broken` for a binary whose --version exits non-zero. An optional second
# argument is a suffix after the version, e.g. "(14fdea1dc0d7)".
stub_guard() {
  if [ "$1" = broken ]; then
    printf '#!/bin/sh\n[ "$1" = --version ] && exit 3\necho PATH-RAN "$*"\n' > "$WORK/bin/publish-guard"
  else
    printf '#!/bin/sh\n[ "$1" = --version ] && { echo "publish-guard %s%s"; exit 0; }\necho PATH-RAN "$*"\n' \
      "$1" "${2:+ $2}" > "$WORK/bin/publish-guard"
  fi
  chmod +x "$WORK/bin/publish-guard" "$WORK/bin/cargo"
  rm -f "$WORK/cargo.log"
}

run_gate() {
  PATH="$WORK/bin:/usr/bin:/bin" TRUSTY_SCRIPTS_TARGET_DIR="$WORK/target" \
    bash "$REPO/scripts/check-version-parity.sh" > "$WORK/out.txt" 2> "$WORK/err.txt" && RC=0 || RC=$?
}

# (1) AC1: a stale PATH binary yields to the source version.
stub_guard 0.1.0
run_gate
check "stale PATH publish-guard: the source version runs" \
  'grep -q "^SOURCE-RAN$" "$WORK/out.txt" && grep -q "^run .*-p trusty-publish-guard --bin publish-guard" "$WORK/cargo.log"'
check "stale PATH publish-guard: the PATH binary is not run" '! grep -q PATH-RAN "$WORK/out.txt"'
check "stale PATH publish-guard: exit 0" '[ "$RC" -eq 0 ]'

# (2) AC2: a matching PATH binary is exec'd without touching cargo.
stub_guard 0.1.1
run_gate
check "matching PATH publish-guard: exec'd with the gate's arguments" \
  'grep -q "^PATH-RAN --root $REPO$" "$WORK/out.txt"'
check "matching PATH publish-guard: cargo never called (no build lock)" '[ ! -e "$WORK/cargo.log" ]'

# (3) Error arm: an unreadable --version is a mismatch, not a pass.
stub_guard broken
run_gate
check "PATH publish-guard with a failing --version: the source version runs" \
  'grep -q "^SOURCE-RAN$" "$WORK/out.txt" && ! grep -q PATH-RAN "$WORK/out.txt"'

# (4) #13522: a commit suffix after the version must not hide the version.
stub_guard 0.1.1 "(14fdea1dc0d7)"
run_gate
check "matching PATH publish-guard with a (sha) suffix: exec'd, cargo never called" \
  'grep -q "^PATH-RAN --root $REPO$" "$WORK/out.txt" && [ ! -e "$WORK/cargo.log" ]'
stub_guard 0.1.0 "(14fdea1dc0d7)"
run_gate
check "stale PATH publish-guard with a (sha) suffix: the source version runs" \
  'grep -q "^SOURCE-RAN$" "$WORK/out.txt" && ! grep -q PATH-RAN "$WORK/out.txt"'

if [ "$FAILS" -ne 0 ]; then
  echo "run_or_cargo_selftest: $FAILS check(s) failed"
  exit 1
fi
echo "run_or_cargo_selftest: all checks passed"
