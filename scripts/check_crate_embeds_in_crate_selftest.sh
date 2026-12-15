#!/usr/bin/env bash
# Selftest for check_crate_embeds_in_crate.sh (#13390): each case builds a
# one-crate tree and asserts the gate's exit code.
set -euo pipefail
GATE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/check_crate_embeds_in_crate.sh"
W="$(mktemp -d "${TMPDIR:-/tmp}/embed-selftest.XXXXXX")"
trap 'rm -rf "$W"' EXIT
fail=0
# case <name> <expected-exit> <file under src> <content>
case_() {
  local name="$1" want="$2" file="$3" body="$4" c="$W/$1/crates/c" got
  mkdir -p "$c/src/assets" "$(dirname "$c/src/$file")" "$W/$name/outside"
  printf 'x' >"$c/src/assets/a.txt"
  printf '%s\n' "$body" >"$c/src/$file"
  set +e; bash "$GATE" "$c" </dev/null >"$W/$name.out" 2>&1; got=$?; set -e
  if [ "$got" -ne "$want" ]; then echo "FAIL $name: exit $got, want $want"; cat "$W/$name.out"; fail=1; fi
}
case_ plain-in 0 lib.rs 'const A: &[u8] = include_bytes!("assets/a.txt");'
case_ plain-out 1 lib.rs 'const A: &[u8] = include_bytes!("../../../outside/b.txt");'
case_ raw-out 1 lib.rs 'const A: &str = include_str!(r"../../../outside/b.txt");'
case_ raw-hash-out 1 lib.rs 'const A: &str = include_str!(r#"../../../outside/b.txt"#);'
case_ raw-in 0 lib.rs 'const A: &str = include_str!(r#"assets/a.txt"#);'
case_ concat-env 1 lib.rs 'const A: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../z"));'
case_ optout 0 lib.rs 'const A: &str = include_str!(concat!(env!("OUT_DIR"), "/g.rs")); // embed-outside-crate: allow (build.rs output)'
case_ multiline-out 1 lib.rs 'const A: &[u8] = include_bytes!(
    "../../../outside/b.txt"
);'
case_ multiline-in 0 lib.rs 'const A: &[u8] = include_bytes!(
    "assets/a.txt"
);'
case_ nested-in 0 a/b.rs 'const A: &[u8] = include_bytes!("../assets/a.txt");'
case_ nested-out 1 a/b.rs 'const A: &[u8] = include_bytes!("../../../outside/b.txt");'
case_ commented 0 lib.rs '// include_bytes!("../../../outside/b.txt") is a comment'
# Empty src: no .rs file must fail, not print OK.
mkdir -p "$W/empty/crates/c/src"
set +e; bash "$GATE" "$W/empty/crates/c" </dev/null >/dev/null 2>&1; got=$?; set -e
[ "$got" -ne 0 ] || { echo "FAIL empty-src: exit 0"; fail=1; }
[ "$fail" -eq 0 ] || exit 1
echo "check_crate_embeds_in_crate_selftest: OK (13 cases passed)"
