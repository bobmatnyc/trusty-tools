#!/usr/bin/env bash
#
# okf_extract_advisory_waiver.sh — run the workers/okf-extract cargo-audit or
# cargo-deny step with a time-boxed waiver for ONE advisory.
#
# Why: owner ruling D40 (2026-12-05) waives RUSTSEC-2026-0628 (calamine 0.38
#   DoS on crafted .xls/.xlsb/.ods) for workers/okf-extract only, until
#   2026-12-19. The affected readers are unreachable there: okf-extract routes
#   only pdf/docx/xlsx/pptx (workers/okf-extract/src/extract.rs:39-52), and
#   xberg 1.4.0 calls only calamine::Xlsx. calamine 0.39 needs xberg 1.5.5,
#   which changes the worker's xberg_version contract; that move is #12778.
#   Neither tool can expire an ignore by itself (cargo-deny 0.20.2 rejects an
#   `expires` key; `cargo audit --ignore` has no date), so the date lives here.
#
# What: before EXPIRES (UTC date) the waiver applies — `audit` adds
#   `--ignore <id>` to `cargo audit --file workers/okf-extract/Cargo.lock`, and
#   `deny` runs `cargo deny check` on the worker with a temporary copy of the
#   root deny.toml that carries one extra ignore row. On or after EXPIRES the
#   step runs with no waiver, so it fails again while the advisory remains.
#   The root deny.toml, .cargo/audit.toml and every other lockfile are untouched.
#   WAIVER_TODAY=YYYY-MM-DD overrides today's date, for checking the expiry.
#
# Test: run with WAIVER_TODAY=2026-12-18 (waived, exit 0) and
#   WAIVER_TODAY=2026-12-19 (expired, exit non-zero while calamine is 0.38).

set -euo pipefail

ID="RUSTSEC-2026-0628"
EXPIRES="2026-12-19"
REASON="EXPIRES ${EXPIRES}. Owner ruling D40 (2026-12-05), workers/okf-extract only. calamine 0.38 xls/xlsb/ods DoS; okf-extract routes only pdf/docx/xlsx/pptx and xberg 1.4.0 calls only calamine::Xlsx. Removal tracked in #12778."

mode="${1:-}"
case "$mode" in
  audit|deny) ;;
  *) echo "usage: scripts/okf_extract_advisory_waiver.sh audit|deny" >&2; exit 2 ;;
esac

REPO_ROOT="$(git -C "$(dirname "${BASH_SOURCE[0]}")" rev-parse --show-toplevel)"
cd "$REPO_ROOT"

today="${WAIVER_TODAY:-$(date -u +%F)}"
if ! [[ "$today" =~ ^[0-9]{4}-[0-9]{2}-[0-9]{2}$ ]]; then
  echo "okf-extract waiver: bad date '${today}'" >&2
  exit 2
fi

if [[ "$today" < "$EXPIRES" ]]; then
  waived=1
  echo "okf-extract waiver: ${ID} WAIVED until ${EXPIRES} (today ${today}; D40, #12778)" >&2
else
  waived=0
  echo "okf-extract waiver: ${ID} waiver EXPIRED on ${EXPIRES} (today ${today}); running without it" >&2
fi

if [ "$mode" = "audit" ]; then
  args=(audit --file workers/okf-extract/Cargo.lock)
  [ "$waived" -eq 1 ] && args+=(--ignore "$ID")
  exec cargo "${args[@]}"
fi

# deny: the root policy, plus one ignore row while the waiver holds.
args=(deny --manifest-path workers/okf-extract/Cargo.toml)
if [ "$waived" -eq 1 ]; then
  cfg="$(mktemp "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/okf-extract-deny.XXXXXX")"
  trap 'rm -f "$cfg"' EXIT
  [ "$(grep -c '^ignore = \[$' deny.toml)" -eq 1 ] || {
    echo "okf-extract waiver: deny.toml must hold exactly one 'ignore = [' line" >&2
    exit 3
  }
  awk -v row="  { id = \"${ID}\", reason = \"${REASON}\" }," \
    '{ print } /^ignore = \[$/ { print row }' deny.toml > "$cfg"
  args+=(--config "$cfg")
fi
cargo "${args[@]}" check licenses sources advisories bans
