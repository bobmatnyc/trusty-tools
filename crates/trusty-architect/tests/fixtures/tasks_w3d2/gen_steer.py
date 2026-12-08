"""Goldens for the W3d2 task steering port (#12293).

The owner label the script hard-codes in "<label> answered" is replaced with `Owner`; `dashboard-db.py` is
replaced with an in-memory store that applies each update and bumps its version.
Usage: python3 -I -B gen_steer.py <architect>/scripts > steer.json
"""
import builtins
import copy
import json
import sys

sys.path.insert(0, sys.argv[1])
import task_steer as ts  # noqa: E402

NOW = "2026-11-20T12:00:00Z"
ts._now = lambda: NOW

ITEMS = [
    {"id": "T01", "version": 3, "data": {"kind": "task", "status": "open", "il": "zyx-T0b", "steer_requests": [
        {"text": "older", "at": "2026-11-19T00:00:00Z"}, {"text": "go left", "at": "2026-11-20T00:00:00Z"}, "junk",
        {"text": "no time"}]}},
    {"id": "T02", "version": 1, "data": {"kind": "task", "status": "running", "task": "zyx-T1c"}},
    {"id": "T03", "version": 1, "data": {"kind": "task", "status": "done", "il": "zyx-T2d"}},
    {"id": "T04", "version": 1, "data": {"kind": "decision", "status": "answered", "task": "zyx-T0b", "answer": "  ship it "}},
    {"id": "T05", "version": 2, "data": {"kind": "question", "status": "answered", "task": "T02", "answered_at": "2026-11-20T11:00:00Z"}},
    {"id": "T06", "version": 1, "data": {"kind": "action", "task": "zyx-T2d", "answer": "x"}},
    {"id": "T07", "version": 1, "data": {"kind": "blocker", "task": "zyx-T0b", "answer": "y", "steer_logged_at": "2026-11-19T00:00:00Z"}},
    {"id": "T08", "version": 1, "data": {"kind": "decision", "task": "zyx-T0b"}},
    {"id": "T09", "version": 1, "data": {"kind": "decision", "answer": "no task"}},
    {"id": "T10", "version": 4, "data": {"kind": "decision", "task": "zyx-T0b", "answer": "ship it"}},
]

APPENDS = [
    ["zyx-T0b", "go   left", "tm-architect"],
    ["zyx-T0b", "go\tright\n now", "relay"],
    ["T01", "   ", "x"],
    ["zyx-T1c", "a" * 400, "tm-architect"],
    ["zyx-T1c", "b" * 1400, "tm-architect"],
    ["T02", "first", "relay"],
    ["zyx-T2d", "closed", "x"],
    ["T99", "none", "x"],
    ["zyx-T1c", "café   wide", "x"],
]


def plan(p):
    return None if p is None else {"id": p[0], "version": p[1], "patch": p[2]}


def fake_store(items):
    store = {i["id"]: copy.deepcopy(i) for i in items}
    writes = []

    class R:
        def __init__(self, rc, out=""):
            self.returncode, self.stdout, self.stderr = rc, out, ""

    def db(args, env=None, stdin=None):  # #12294: at 2b2096bf06 the steering patch arrives on stdin (`--json -`)
        if args[:2] == ["list", "items"]:
            return R(0, json.dumps(list(store.values())))
        if args[0] == "update":
            iid, patch, ver = args[2], json.loads(stdin if args[4] == "-" else args[4]), int(args[6])
            writes.append({"id": iid, "if_version": ver, "patch": patch})
            doc = store[iid]
            if doc["version"] != ver:
                return R(1)
            doc["data"].update(patch)
            doc["version"] += 1
            return R(0)
        raise AssertionError(args)
    return db, writes


def sweep(items, dry):
    db, writes = fake_store(items)
    ts._db = db
    printed = []
    real = builtins.print
    builtins.print = lambda *a, **k: printed.append(" ".join(str(x) for x in a))
    try:
        n = ts.sweep_answers(copy.deepcopy(items), dry_run=dry)
    finally:
        builtins.print = real
    return {"n": n, "writes": writes, "printed": printed}


answers = [list(a) for a in ts.plan_answers(ITEMS)]
LABEL = answers[0][3].split(" ", 1)[0]   # the owner label the script hard-codes, read from its own output
for a in answers:
    a[3] = a[3].replace(LABEL + " answered", "Owner answered", 1)
sw, dry = sweep(ITEMS, False), sweep(ITEMS, True)
for s in (sw, dry):
    for w in s["writes"]:
        for e in w["patch"].get("steer_requests", []):
            if isinstance(e, dict) and isinstance(e.get("text"), str):
                e["text"] = e["text"].replace(LABEL + " answered", "Owner answered", 1)
                if e.get("by") == LABEL:
                    e["by"] = "Owner"
    s["printed"] = [p.replace(LABEL + " answered", "Owner answered") for p in s["printed"]]

print(json.dumps({
    "now": NOW, "items": ITEMS,
    "find": {r: (lambda it: it["id"] if it else None)(ts.find_task(ITEMS, r)) for r in ("zyx-T0b", "T02", "zyx-T1c", "zyx-T2d", "T04", "zz")},
    "appends": [{"args": a, "expected": plan(ts.plan_append(ITEMS, *a))} for a in APPENDS],
    "answers": answers, "sweep": sw, "dry": dry,
}, indent=1))
