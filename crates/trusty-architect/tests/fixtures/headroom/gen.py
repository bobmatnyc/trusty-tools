"""Records the id_headroom.verdict goldens for tests/sched_headroom.rs (#12294 C2).

Usage: python3 -I gen.py <architect checkout> <freeze sha> <out.json>
Exports `scripts/` at the freeze commit (git archive, read-only; freeze_source.extract), imports the frozen
id_headroom.py and runs verdict(root, now) on one fresh temp store per case.

A case is `fill` (runs of items: [prefix, first, last, kind], kind `open` (never retirable) or `done` (finished
30 days before NOW, so the seven-day rule retires it)), `files` (extra files under the store root: text, or
`{"dir": true}` / `{"mode": 0}` for a directory made unreadable), and `root` (`store`, the default; `missing`,
a root that does not exist; `file`, a root that is a regular file). `expect` is [ok, detail] with the temp root
written `$ROOT`. Every value is synthetic; no real store is read.
#12294 C4a: `poll` per case is fleet-poll.py's `id_headroom.poll(now, alert)` on the same store (the frozen
fleet-poll.py loaded by path, its `alert` as make_alert, `check`'s clock pinned to NOW): the alerts, or the
exception the poll raised as "Class: message" (fleet-poll's `id_headroom_alerts` logs it).
"""
import importlib.util
import json
import os
import shutil
import sys
import tempfile
from datetime import datetime, timezone

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
import freeze_source  # noqa: E402

CHECKOUT, FREEZE, OUT = sys.argv[1], sys.argv[2], sys.argv[3]
SRC = freeze_source.extract(CHECKOUT, FREEZE)
sys.path.insert(0, SRC)
os.environ.pop("DASHBOARD_FORMAT", None)
os.environ.pop("DASHBOARD_SCHEMA", None)
import id_headroom as ih  # noqa: E402
import ids36  # noqa: E402

os.environ.pop("PYTEST_CURRENT_TEST", None)
_spec = importlib.util.spec_from_file_location("fleet_poll", os.path.join(SRC, "fleet-poll.py"))
fp = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(fp)

NOW = 1_791_600_000.0   # 2026-10-10T00:00:00Z
_check = fp.id_headroom.check
fp.id_headroom.check = lambda root=None, now=None: _check(root, now or datetime.fromtimestamp(NOW, timezone.utc))


def poll(root):
    try:
        return {"alerts": [{k: v.replace(root, "$ROOT") for k, v in a.items()} for a in fp.id_headroom.poll(NOW, fp.alert, root=root)],
                "raised": None}
    except Exception as e:  # fleet-poll's id_headroom_alerts logs it and raises nothing
        return {"alerts": [], "raised": f"{type(e).__name__}: {e}".replace(root, "$ROOT")}
OLD = "2026-09-10T00:00:00Z"
NEW = "2026-10-01T00:00:00Z"


def doc(kind):
    if kind == "done":
        return {"status": "done", "done_at": OLD, "created": OLD, "updated": OLD, "version": 1}
    return {"status": "open", "created": NEW, "updated": NEW, "version": 1}


CASES = [
    {"name": "empty-store"},
    {"name": "missing-root", "root": "missing"},
    {"name": "margin-boundary-100-free", "fill": [["D", 1, 1055, "open"]]},
    {"name": "margin-99-free", "fill": [["D", 1, 1056, "open"]]},
    {"name": "floor-boundary-289-free", "fill": [["A", 1, 866, "open"]]},
    {"name": "floor-288-free", "fill": [["A", 1, 867, "open"]]},
    {"name": "retire-lifts-the-floor-not-the-margin", "fill": [["T", 1, 900, "done"], ["T", 901, 1100, "open"]]},
    {"name": "retire-clears-the-floor", "fill": [["G", 1, 300, "done"], ["G", 301, 1000, "open"]]},
    {"name": "two-prefixes-fail", "fill": [["D", 1, 1155, "open"], ["Q", 1, 1000, "open"]]},
    {"name": "unknown-prefix-ignored", "fill": [["Z", 1, 1155, "open"]]},
    {"name": "unreadable-collection", "files": {"items": {"mode": 0}}},
    {"name": "doc-not-json", "files": {"items/D01.json": "{not json"}},
    {"name": "root-is-a-file", "root": "file"},
]


def build(case):
    base = tempfile.mkdtemp(prefix="headroom-")
    root = os.path.join(os.path.realpath(base), "oq")
    kind = case.get("root", "store")
    if kind == "file":
        with open(root, "w", encoding="utf-8") as f:
            f.write("x")
        return base, root
    if kind == "missing":
        return base, root
    os.makedirs(root)
    for prefix, first, last, k in case.get("fill", []):
        os.makedirs(os.path.join(root, "items"), exist_ok=True)
        for n in range(first, last + 1):
            with open(os.path.join(root, "items", f"{prefix}{ids36.enc(n)}.json"), "w", encoding="utf-8") as f:
                json.dump(doc(k), f)
    for rel, spec in case.get("files", {}).items():
        p = os.path.join(root, rel)
        if isinstance(spec, dict):
            os.makedirs(p, exist_ok=True)
            os.chmod(p, spec.get("mode", 0o755))
        else:
            os.makedirs(os.path.dirname(p), exist_ok=True)
            with open(p, "w", encoding="utf-8") as f:
                f.write(spec)
    return base, root


out = []
for case in CASES:
    base, root = build(case)
    try:
        ok, detail = ih.verdict(root, datetime.fromtimestamp(NOW, timezone.utc))
        polled = poll(root)
    finally:
        for dirpath, dirs, _ in os.walk(base):
            for d in dirs:
                os.chmod(os.path.join(dirpath, d), 0o755)
        shutil.rmtree(base)
    out.append(dict(case, expect=[ok, detail.replace(root, "$ROOT")], poll=polled))

golden = {"source": freeze_source.source(CHECKOUT, FREEZE, ["id_headroom.py", "fleet-poll.py"], SRC), "now": NOW, "cases": out}
with open(OUT, "w", encoding="utf-8") as f:
    json.dump(golden, f, indent=1, ensure_ascii=False)
    f.write("\n")
