#!/usr/bin/env bash
#
# check_crate_embeds_in_crate.sh — no include_bytes!/include_str!/include! may
# reach outside its crate (#13390). Fails closed.
#
# Why: a path such as "../../../python/..." compiles in the workspace but is
#   absent from the packaged .crate, so `cargo install <crate> --features X`
#   fails from crates.io. #13390 hit it in trusty-console.
# What: for each .rs file under <crate>/src, finds every include!/include_str!/
#   include_bytes! call (line comments skipped), reads its argument across
#   lines, and resolves a plain or raw string literal ("..", r"..", r#".."#)
#   against the file's directory. Fails when the result leaves <crate>.
#   Fails closed: an argument that is not a string literal (concat!/env!, a
#   macro the reader cannot parse) is an error, and so is a crate with no .rs
#   file under src/. Prints how many embeds it checked.
#   Opt-out: a line comment `// embed-outside-crate: allow (<reason>)` on the
#   line holding the macro name skips that one call. trusty-console uses none.
# Test: scripts/check_crate_embeds_in_crate_selftest.sh
#
# Usage: check_crate_embeds_in_crate.sh [crate-dir ...]   (default: crates/trusty-console)
# Exit: 0 clean, 1 an embed leaves its crate or cannot be read, 2 usage / no sources.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
bash "$(dirname "${BASH_SOURCE[0]}")/lib/require_full.sh" "$ROOT" || exit 2 # #14249
[ "$#" -gt 0 ] || set -- crates/trusty-console
exec python3 -I - "$ROOT" "$@" <<'PY'
import os, re, sys
root = sys.argv[1]
call = re.compile(r'\binclude(?:_bytes|_str)?\s*!')
arg = re.compile(r'\s*[(\[{]\s*(?:r(#*)"(.*?)"\1|"((?:[^"\\]|\\.)*)")\s*[)\]}]', re.S)
OPT = "embed-outside-crate: allow"
bad = checked = 0
for crate in sys.argv[2:]:
    cdir = os.path.realpath(crate if os.path.isabs(crate) else os.path.join(root, crate))
    src = os.path.join(cdir, "src")
    if not os.path.isdir(src):
        print(f"FAIL: {crate} has no src/", file=sys.stderr); sys.exit(2)
    rs = [os.path.join(d, f) for d, _, fs in os.walk(src) for f in fs if f.endswith(".rs")]
    if not rs:
        print(f"FAIL: {crate}/src holds no .rs file; nothing was checked", file=sys.stderr); sys.exit(2)
    for p in sorted(rs):
        text = open(p, encoding="utf-8").read()
        lines = text.split("\n")
        name = f"{os.path.basename(cdir)}/{os.path.relpath(p, cdir)}"
        for m in call.finditer(text):
            line = text.count("\n", 0, m.start()) + 1
            src_line = lines[line - 1]
            if src_line.lstrip().startswith("//"):
                continue
            if OPT in src_line:
                continue
            a = arg.match(text, m.end())
            if not a:
                print(f"FAIL UNREADABLE_EMBED: {name}:{line} include argument is not a string literal; "
                      f"use a literal path inside the crate or mark the line `// {OPT} (<reason>)`")
                bad = 1
                continue
            checked += 1
            rel = a.group(2) if a.group(2) is not None else a.group(3)
            target = os.path.normpath(os.path.join(os.path.dirname(p), rel))
            if os.path.commonpath([cdir, target]) != cdir:
                print(f"FAIL OUTSIDE_CRATE: {name}:{line} embeds {rel}")
                bad = 1
if bad:
    print("check_crate_embeds_in_crate: FAILED (copy the file into the crate and pair it in the drift gate)", file=sys.stderr)
    sys.exit(1)
print(f"check_crate_embeds_in_crate: OK ({checked} embed(s) checked)")
PY
