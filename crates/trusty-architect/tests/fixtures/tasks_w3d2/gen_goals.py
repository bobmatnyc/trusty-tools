"""Goldens for the W3d2 goal reconcile port (#12293).

Usage: python3 -I -B gen_goals.py <architect>/scripts > goals.json
"""
import json
import os
import sys
import tempfile
from datetime import datetime, timezone

sys.path.insert(0, sys.argv[1])
import goal_reconcile as gr  # noqa: E402

NOW = datetime(2026, 11, 20, 12, 0, 0, tzinfo=timezone.utc)

GOALS = [
    {"id": "G01", "data": {"lifecycle": "active", "rank": 2, "kind": "directed", "finish_line": "  ", "sessions": ["tm-a", "tm-gone"]}},
    {"id": "G02", "data": {"lifecycle": "active", "rank": "1", "kind": "factory", "sessions": ["tm-b"]}},
    {"id": "G03", "data": {"lifecycle": "done", "rank": 0}},
    {"id": "G04", "data": {"lifecycle": "active", "rank": None, "kind": "directed", "finish_line": "ship it"}},
    {"id": "G05", "data": {"lifecycle": "active", "rank": " 1_0 ", "sessions": []}},
    {"id": "G00", "data": {"lifecycle": "active", "rank": 2.9, "kind": "open"}},
    {"id": "G06", "data": {"lifecycle": "active", "rank": "x", "sessions": ["tm-c"]}},
]
ITEMS = [
    {"id": "T01", "data": {"kind": "task", "goal": "G01", "status": "open", "updated": "2026-11-20T10:00:00Z"}},
    {"id": "T02", "data": {"kind": "task", "goal": "G01", "status": "done", "progress_at": "2026-11-19T13:00:00Z",
                           "updated": "2026-11-18T00:00Z"}},
    {"id": "T03", "data": {"kind": "task", "goal": "G01", "status": "done", "updated": "2026-11-10T00:00:00"}},
    {"id": "T04", "data": {"kind": "decision", "goal": "G01", "status": "open"}},
    {"id": "T05", "data": {"kind": "task", "goal": "G02", "status": "parked", "updated": "2026-11-19T00:00:00Z"}},
    {"id": "T06", "data": {"kind": "task", "goal": "G06", "status": "running", "session": "tm-c"}},
    {"id": "T07", "data": {"kind": "task", "goal": "G04", "status": "hold", "updated": "garbage"}},
    {"id": "T08", "data": {"kind": "task", "goal": "G05", "status": "done", "progress_at": "2026-11-20T11:59"}},
]
IL_STATE = {"code": "zyx", "v": 3, "next": {"T": "05"},
            "goals": [{"id": "zyx-G01", "maps": "G04"}, {"id": "zyx-G02", "maps": None}, {"id": "zyx-G03"}],
            "items": [],
            "tasks": [
                {"id": "zyx-T01", "status": "open", "maps": " G02 ", "progress_at": "2026-11-20T09:00:00Z"},
                {"id": "zyx-T02", "status": "running", "goal": "zyx-G01,zyx-G02", "progress_at": "2026-11-15T09:00:00Z"},
                {"id": "zyx-T03", "status": "open", "goal": "zyx-G02"},
                {"id": "zyx-T04", "status": "done", "maps": "G05"},
                {"id": "zyx-T05", "status": "parked", "goal": "zyx-G03"},
                {"id": "zyx-T06", "status": "open", "maps": "G06"},
            ]}
LIVE = {"tm-a", "tm-b", "tm-c"}


def il_from(state):
    with tempfile.TemporaryDirectory() as proj:
        d = os.path.join(proj, ".trusty-mpm", "datg")
        os.makedirs(d)
        with open(os.path.join(d, "state.json"), "w", encoding="utf-8") as f:
            json.dump(state, f)
        os.environ.pop("DATG_STATE_DIR", None)
        return gr.il_tasks(proj)


def imp_case(name, runs, ledger):
    with tempfile.TemporaryDirectory() as d:
        os.makedirs(os.path.join(d, "runs"))
        for r in runs:
            open(os.path.join(d, "runs", r), "w").close()
        if ledger is not None:
            with open(os.path.join(d, "ledger.jsonl"), "w", encoding="utf-8") as f:
                f.write(ledger)
        st = gr.improvement_status(d, NOW)
        wrote = gr.sync_due_marker(d, st, NOW)
        p = os.path.join(d, "consolidation-due.json")
        marker = open(p, encoding="utf-8").read() if os.path.exists(p) else None
        return {"name": name, "runs": runs, "ledger": ledger, "expected": {"status": st, "wrote": wrote, "marker": marker}}


LEDGER = "\n".join([
    json.dumps({"ts": "2026-11-18T10:00:00Z", "event": "filed"}),
    json.dumps({"ts": "2026-11-19T10:00:00Z", "event": "proposed"}),
    json.dumps({"ts": "2026-11-17T10:00:00Z", "event": "proposed"}),
    "not json",
    json.dumps(["list"]),
    json.dumps({"event": "proposed"}),
    json.dumps({"ts": "2026-11-20T08:00", "event": "proposed"}),
]) + "\n"

il = il_from(IL_STATE)
out = {
    "now": NOW.timestamp(),
    "goals": GOALS, "items": ITEMS, "il_state": IL_STATE, "live": sorted(LIVE),
    "il": [[g, t["id"]] for g, t in il],
    "expected": gr.reconcile(GOALS, ITEMS, il, LIVE, NOW),
    "lines": [json.dumps(r, separators=(",", ":")) for r in gr.reconcile(GOALS, ITEMS, il, LIVE, NOW)],
    "improvements": [
        imp_case("stale_with_new", ["2026-11-17-curator.md", "2026-11-16-curator.md", "notes.md"], LEDGER),
        imp_case("fresh", ["2026-11-20-curator.md"], LEDGER),
        imp_case("no_runs_no_ledger", [], None),
        imp_case("stale_nothing_new", ["2026-11-18-curator.md"], json.dumps({"ts": "2026-11-18T10:00:00Z", "event": "proposed"}) + "\n"),
        imp_case("bad_names", ["2026-1-17-curator.md", "x2026-11-17-curator.md", "2026-11-17-curator.mdx"], ""),
    ],
}
recs = out["expected"]


def notes_case(notes):
    written = []
    try:
        ids = gr.apply_notes("/nowhere", notes, recs, NOW, run=lambda root, *a: written.append(list(a)))
        return {"notes": notes, "order": list(notes), "ids": ids, "written": written, "error": None}
    except SystemExit as e:
        return {"notes": notes, "order": list(notes), "ids": None, "written": written, "error": str(e)}


out["notes"] = [
    notes_case({"G02": "on track", "G01": {"note": "stuck", "flags": ["x"]}, "G04": {"flags": "ab"}, "G05": {}}),
    notes_case({"G01": "ok", "G03": "closed goal"}),
]
print(json.dumps(out, indent=1, sort_keys=True))
