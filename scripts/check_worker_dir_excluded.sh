#!/usr/bin/env bash
#
# check_worker_dir_excluded.sh — guard for the excluded xberg worker dirs.
#
# Why: each worker links xberg in its own workspace, with its own lock and
#   toolchain pin; the root workspace is pinned at 1.94 (ADR-0029). The OKF
#   extraction worker needs Rust 1.99 (xberg 1.5.5 declares it, #11154), so
#   in the workspace it would break the 1.94 build (SPEC-OKF-01 §3 (n), §6.1
#   item 15; #10745). The trusty-summarizer converter worker is a separate
#   workspace pinned to 1.98.1, MSRV 1.94, published (#13966): it keeps
#   xberg 1.3.10's graph out of the root lock.
# What: for each worker directory, asserts (1) the root Cargo.toml
#   `[workspace] exclude` lists it, (2) `cargo metadata` lists no workspace
#   member under it, and (3) when the directory has a Cargo.toml, cargo
#   resolves it as its own root rather than as part of this workspace.
# Usage: scripts/check_worker_dir_excluded.sh [repo-root]
# Exit: 0 when excluded; 1 on any violation.
set -euo pipefail

ROOT="${1:-$(cd "$(dirname "$0")/.." && pwd)}"
bash "$(dirname "${BASH_SOURCE[0]}")/lib/require_full.sh" "$ROOT" || exit 2 # #14249
WORKER_DIRS=("workers/okf-extract" "workers/summarizer-convert")

python3 -I - "$ROOT" "${WORKER_DIRS[@]}" <<'PY'
import json, subprocess, sys, tomllib
from pathlib import Path

root, workers = Path(sys.argv[1]).resolve(), sys.argv[2:]
ws = tomllib.loads((root / "Cargo.toml").read_text())["workspace"]
for worker in workers:
    if worker not in ws.get("exclude", []):
        sys.exit(f"FAIL: root Cargo.toml [workspace] exclude does not list {worker}")
    print(f"ok: [workspace] exclude lists {worker}")

def metadata(*extra):
    out = subprocess.run(
        ["cargo", "metadata", "--format-version", "1", "--no-deps", "--offline", *extra],
        cwd=root, check=True, capture_output=True, text=True).stdout
    return json.loads(out)

members = metadata()["packages"]
for worker in workers:
    bad = [p["name"] for p in members if Path(p["manifest_path"]).is_relative_to(root / worker)]
    if bad:
        sys.exit(f"FAIL: cargo metadata lists workspace member(s) under {worker}: {bad}")
    print(f"ok: cargo metadata lists {len(members)} members, none under {worker}")

    manifest = root / worker / "Cargo.toml"
    if manifest.exists():
        m = metadata("--manifest-path", str(manifest))
        if Path(m["workspace_root"]).resolve() == root:
            sys.exit(f"FAIL: {worker}/Cargo.toml resolves into the root workspace")
        print(f"ok: {worker}/Cargo.toml is its own workspace root")
    else:
        print(f"note: {worker}/Cargo.toml absent; manifest check skipped")
PY
