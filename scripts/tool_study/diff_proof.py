#!/usr/bin/env python3
"""diff_proof.py — prove a cell's two arms differ only in tool loading (#13697).

Why: a saving measured between Arm A and Arm B means something only when
  nothing but tool loading changed: same task text, model, launch flags,
  environment, permissions, limits, system settings and project.
What: `prove(run_root, pair)` loads `<pair>a` and `<pair>b` (e.g. `c2w2`),
  replaces each arm's cell directory and cell id with placeholders, then
  compares out/launch.json and every generated file field by field: a JSON or
  TOML file is flattened to dotted key paths (a list is one field); any other
  file is one field, its text. The allowed differences are an explicit list:
  the launch field `arm`, the fields in study_config.TOOL_LOADING_FIELDS for
  that runner, and the Arm B-only proxy inputs (study_config.ARM_B_ONLY_FILES).
  Every other differing field — permissions, model, limits, environment, task
  or system text — fails the proof and is named. A gap on either side fails.
  The CLI prints the list (and writes it to `--out`), exit 0 on a clean proof,
  1 on a failed one, 2 on unreadable input. Output names fields and shows
  config values; it never reads a capture or the environment.
Test: scripts/tool_study/tests/test_launcher.py (`DiffProofTests`).
"""

from __future__ import annotations

import argparse
import json
import sys
import tomllib
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import study_config as sc  # noqa: E402

SKIP_FIELDS = {"files"}  # the file list is compared through the files themselves


def _normalize(text: str, cell_dir: Path, cell_id: str) -> str:
    return text.replace(str(cell_dir), "<CELL>").replace(cell_id, "<CELL_ID>")


def flatten(obj: object, prefix: str = "") -> dict[str, object]:
    """Dotted key paths to leaf values; a list, scalar or nested empty object is one leaf."""
    if isinstance(obj, dict) and not obj:
        return {prefix: {}} if prefix else {}
    if isinstance(obj, dict):
        out: dict[str, object] = {}
        for k, v in obj.items():
            out.update(flatten(v, f"{prefix}.{k}" if prefix else str(k)))
        return out
    return {prefix: obj}


def _fields(rel: str, text: str) -> dict[str, object]:
    if rel.endswith(".json"):
        return flatten(json.loads(text))
    if rel.endswith(".toml"):
        return flatten(tomllib.loads(text))
    return {"<text>": text}


def _load(run_root: Path, cell_id: str) -> tuple[dict, dict[str, dict[str, object]]]:
    cell_dir = run_root / cell_id
    launch = json.loads((cell_dir / "out/launch.json").read_text(encoding="utf-8"))
    files = {
        rel: _fields(rel, _normalize((cell_dir / rel).read_text(encoding="utf-8"), cell_dir, cell_id))
        for rel in launch["files"]
    }
    norm = json.loads(_normalize(json.dumps(launch), cell_dir, cell_id))
    return norm, files


def _allowed(path: str, prefixes: tuple[str, ...]) -> bool:
    return any(path == p or path.startswith(p + ".") for p in prefixes)


def prove(run_root: Path, pair: str) -> tuple[bool, list[str]]:
    """Return (clean, lines). `pair` is `<runner><workflow>`, e.g. `tmw3`."""
    runner, _arm, _wf = sc.split_cell_id(pair + "a")
    la, fa = _load(run_root, pair + "a")
    lb, fb = _load(run_root, pair + "b")
    lines: list[str] = []
    clean = True
    for side, launch in (("a", la), ("b", lb)):
        if launch.get("gap"):
            clean = False
            lines.append(f"FAIL gap in arm {side}: {launch['gap']}")
    launch_a = flatten({k: v for k, v in la.items() if k not in SKIP_FIELDS})
    launch_b = flatten({k: v for k, v in lb.items() if k not in SKIP_FIELDS})
    compared = [("launch", launch_a, launch_b, ("arm",))]
    for rel in sorted(set(fa) | set(fb)):
        if rel not in fa or rel not in fb:
            ok = rel in sc.ARM_B_ONLY_FILES and rel in fb
            clean &= ok
            lines.append(
                f"{'allowed (proxy input)' if ok else 'FAIL'} file {rel}: only in arm {'b' if rel in fb else 'a'}"
            )
            continue
        compared.append((rel, fa[rel], fb[rel], sc.TOOL_LOADING_FIELDS[runner].get(rel, ())))
    for where, a, b, allowed in compared:
        for key in sorted(set(a) | set(b)):
            if a.get(key, "<absent>") == b.get(key, "<absent>"):
                continue
            ok = _allowed(key, allowed)
            clean &= ok
            tag = "allowed (tool loading)" if ok else "FAIL"
            lines.append(
                f"{tag} {where}:{key}: a={json.dumps(a.get(key, '<absent>'))} b={json.dumps(b.get(key, '<absent>'))}"
            )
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
