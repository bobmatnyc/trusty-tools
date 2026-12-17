#!/usr/bin/env python3
"""diff_proof.py — prove a cell's two arms differ only in tool loading (#13697).

Why: a saving measured between Arm A and Arm B means something only when
  nothing but tool loading changed: same task text, model, launch flags,
  environment names, system settings and project.
What: `prove(run_root, pair)` loads `<pair>a` and `<pair>b` (e.g. `c2w2`),
  replaces each arm's cell directory and cell id with placeholders, then
  compares out/launch.json field by field and every generated file by its
  normalized text. Each difference is listed. A difference in a tool-loading
  file of that runner (study_config.TOOL_LOADING_FILES) or in the `arm` field
  is allowed; any other difference, or a gap on either side, fails the proof.
  The CLI prints the list (and writes it to `--out`), exit 0 on a clean proof,
  1 on a failed one, 2 on unreadable input. Output names fields and paths and
  shows config lines; it never reads a capture or the environment.
Test: scripts/tool_study/tests/test_launcher.py (`DiffProofTests`).
"""

from __future__ import annotations

import argparse
import difflib
import json
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import study_config as sc  # noqa: E402

SKIP_FIELDS = {"files", "cell"}  # compared through the files themselves; cell id is the run id


def _normalize(text: str, cell_dir: Path, cell_id: str) -> str:
    return text.replace(str(cell_dir), "<CELL>").replace(cell_id, "<CELL_ID>")


def _load(run_root: Path, cell_id: str) -> tuple[dict, dict[str, str]]:
    cell_dir = run_root / cell_id
    launch = json.loads((cell_dir / "out/launch.json").read_text(encoding="utf-8"))
    files = {
        rel: _normalize((cell_dir / rel).read_text(encoding="utf-8"), cell_dir, cell_id) for rel in launch["files"]
    }
    norm = json.loads(_normalize(json.dumps(launch), cell_dir, cell_id))
    return norm, files


def prove(run_root: Path, pair: str) -> tuple[bool, list[str]]:
    """Return (clean, lines). `pair` is `<runner><workflow>`, e.g. `tmw3`."""
    runner, _arm, _wf = sc.split_cell_id(pair + "a")
    la, fa = _load(run_root, pair + "a")
    lb, fb = _load(run_root, pair + "b")
    allowed_files = sc.TOOL_LOADING_FILES[runner]
    lines: list[str] = []
    clean = True
    for side, launch in (("a", la), ("b", lb)):
        if launch.get("gap"):
            clean = False
            lines.append(f"FAIL gap in arm {side}: {launch['gap']}")
    for key in sorted(set(la) | set(lb)):
        if key in SKIP_FIELDS or key == "gap" or la.get(key) == lb.get(key):
            continue
        ok = key == "arm"
        clean &= ok
        lines.append(
            f"{'allowed' if ok else 'FAIL'} launch.{key}: a={json.dumps(la.get(key))} b={json.dumps(lb.get(key))}"
        )
    for rel in sorted(set(fa) | set(fb)):
        if fa.get(rel) == fb.get(rel):
            continue
        ok = rel in allowed_files
        clean &= ok
        tag = "allowed (tool loading)" if ok else "FAIL"
        if rel not in fa or rel not in fb:
            lines.append(f"{tag} file {rel}: only in arm {'b' if rel not in fa else 'a'}")
            continue
        lines.append(f"{tag} file {rel}:")
        diff = difflib.unified_diff(fa[rel].splitlines(), fb[rel].splitlines(), "arm a", "arm b", lineterm="", n=0)
        lines += [f"    {d}" for d in diff]
    lines.append(f"RESULT {pair}: {'PASS only tool loading differs' if clean else 'FAIL'}")
    return clean, lines


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(prog="diff_proof.py")
    ap.add_argument("--run-root", required=True)
    ap.add_argument("pair", help="<runner><workflow>, e.g. c2w2")
    ap.add_argument("--out", help="also write the proof here (e.g. <run-root>/<pair>a/out/diff-proof.txt)")
    args = ap.parse_args(argv)
    try:
        clean, lines = prove(Path(args.run_root), args.pair)
    except (OSError, ValueError, KeyError) as exc:
        print(f"diff_proof: cannot compare {args.pair}: {type(exc).__name__}: {exc}", file=sys.stderr)
        return 2
    text = "\n".join(lines) + "\n"
    sys.stdout.write(text)
    if args.out:
        Path(args.out).write_text(text, encoding="utf-8")
    if not clean:
        print(f"diff_proof: {args.pair} arms differ beyond tool loading", file=sys.stderr)
    return 0 if clean else 1


if __name__ == "__main__":
    sys.exit(main())
