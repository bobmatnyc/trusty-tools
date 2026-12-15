#!/usr/bin/env bash
#
# check_crate_embeds_in_crate.sh — no include_bytes!/include_str! may reach
# outside its crate (#13390).
#
# Why: a path such as "../../../python/..." compiles in the workspace but is
#   absent from the packaged .crate, so `cargo install <crate> --features X`
#   fails from crates.io. #13390 hit it in trusty-console.
# What: for each .rs file under <crate>/src, resolves every literal-string
#   include_bytes!/include_str!/include! path against the file's directory and
#   fails when the result leaves <crate>. Non-literal paths (concat!/env!) are
#   not resolved and are skipped.
# Test: scripts/check_crate_embeds_in_crate_selftest.sh
#
# Usage: check_crate_embeds_in_crate.sh [crate-dir ...]   (default: crates/trusty-console)
# Exit: 0 clean, 1 an embed leaves its crate, 2 usage.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
[ "$#" -gt 0 ] || set -- crates/trusty-console
exec python3 -I - "$ROOT" "$@" <<'PY'
import os, re, sys
root = sys.argv[1]
pat = re.compile(r'\binclude(?:_bytes|_str)?!\s*\(\s*"([^"]+)"\s*\)')
bad = 0
for crate in sys.argv[2:]:
    cdir = os.path.realpath(crate if os.path.isabs(crate) else os.path.join(root, crate))
    if not os.path.isdir(os.path.join(cdir, "src")):
        print(f"FAIL: {crate} has no src/", file=sys.stderr); sys.exit(2)
    for d, _, files in os.walk(os.path.join(cdir, "src")):
        for f in files:
            if not f.endswith(".rs"):
                continue
            p = os.path.join(d, f)
            text = open(p, encoding="utf-8").read()
            for m in pat.finditer(text):
                target = os.path.normpath(os.path.join(d, m.group(1)))
                if os.path.commonpath([cdir, target]) != cdir:
                    line = text.count("\n", 0, m.start()) + 1
                    print(f"FAIL OUTSIDE_CRATE: {os.path.basename(cdir)}/{os.path.relpath(p, cdir)}:{line} embeds {m.group(1)}")
                    bad = 1
if bad:
    print("check_crate_embeds_in_crate: FAILED (copy the file into the crate and pair it in the drift gate)", file=sys.stderr)
    sys.exit(1)
print("check_crate_embeds_in_crate: OK")
PY
