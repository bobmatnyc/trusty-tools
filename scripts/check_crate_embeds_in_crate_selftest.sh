#!/usr/bin/env bash
# Selftest for check_crate_embeds_in_crate.sh (#13390): an in-crate embed
# passes; an embed that climbs out of the crate fails.
set -euo pipefail
GATE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/check_crate_embeds_in_crate.sh"
W="$(mktemp -d "${TMPDIR:-/tmp}/embed-selftest.XXXXXX")"
trap 'rm -rf "$W"' EXIT
mkdir -p "$W/crates/c/src/assets" "$W/outside"
printf 'x' >"$W/crates/c/src/assets/a.txt"; printf 'y' >"$W/outside/b.txt"
printf 'const A: &[u8] = include_bytes!("assets/a.txt");\n' >"$W/crates/c/src/lib.rs"
"$GATE" "$W/crates/c" >/dev/null || { echo "FAIL: in-crate embed rejected" >&2; exit 1; }
printf 'const B: &[u8] = include_bytes!("../../../outside/b.txt");\n' >>"$W/crates/c/src/lib.rs"
if "$GATE" "$W/crates/c" >/dev/null 2>&1; then echo "FAIL: outside embed accepted" >&2; exit 1; fi
echo "check_crate_embeds_in_crate_selftest: OK"
