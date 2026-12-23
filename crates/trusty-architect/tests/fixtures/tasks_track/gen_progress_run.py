"""Records the task_progress run-path golden for tests/tasks_track_progress_run.rs (#12294 C1).

Run: python3 -I -B gen_progress_run.py <architect checkout> 2b2096bf06 > progress_run.json
Exports scripts/ at the freeze commit (freeze_source.py), imports the frozen task_progress.py and runs its `main`
over one synthetic world per case, with `run` wrapped to pass the world's paths and a fixed `now`, and
`start_sync` replaced by a recorder (nothing is spawned). Per run it records main's stdout, stderr and return
value, run's (results, skipped), the ledger tasks after it, and the state file bytes. The step_progress dir
mtime is pinned (MT) so the cursor is the same in the Rust replay. Every id, ref and note is made up.
"""
import contextlib
import io
import json
import os
import shutil
import sqlite3
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
import freeze_source  # noqa: E402

CHECKOUT, FREEZE = sys.argv[1], sys.argv[2]
SRC = freeze_source.extract(CHECKOUT, FREEZE)
sys.path.insert(0, SRC)
for k in ("DATG_SESSION", "DATG_STATE_DIR", "TMUX_PANE", "DASHBOARD_ROOT"):
    os.environ.pop(k, None)
import task_progress as tp  # noqa: E402

NOW = 1795180000.0
MT = 1795100000
iso = tp._iso


def task(tid, status, **kw):
    return {"id": tid, "status": status, "title": tid, "goal": "aq-G01", **kw}


TASKS = [
    task("aq-T0b", "open", pct=10, done_when="1. PR merged 2. code committed 3. docs written",
         progress_at=iso(1795160000)),
    task("aq-T1c", "running", done_when="tests pass; owner ruled"),
    task("aq-T2d", "done", pct=5, done_when="x; y"),
    task("aq-T3e", "open", pct=40),
    task("aq-T4f", "open", pct=50, done_when="a; b", progress_at=iso(1795165000)),
    task("aq-T5g", "open", pct=0, done_when="only ticks; second", progress_at=iso(1795179000)),
]
LEDGER = {"code": "aq", "v": 3, "next": {"T": "06"}, "goals": [], "items": [], "tasks": TASKS}

SCHEMA = ("CREATE TABLE events (eid INTEGER PRIMARY KEY, ts REAL NOT NULL, ingested REAL NOT NULL, kind TEXT NOT NULL, "
          "real INTEGER NOT NULL, task TEXT, msg_id TEXT NOT NULL DEFAULT '', ref TEXT NOT NULL DEFAULT '', src TEXT NOT NULL)")
ROWS = [
    (1, 1795170000.0, "pr", "aq-T0b", "MERGED", "#7"),
    (2, 1795170100.0, "commit", "aq-T0b@1120", "", "abc1234"),
    (3, 1795171000.0, "commit", "aq-T0b", "", "abc1234"),
    (4, 1795172000.0, "owner", "aq-T1c", "", "aq-D01"),
    (5, 1795173000.0, "commit", "aq-T1c", "", "bcd2345"),
    (6, 1795174000.0, "commit", "aq-T4f", "", "cde3456"),
    (7, 1795175000.0, "commit", "aq-T0bx", "", "def4567"),
]
SQL = [SCHEMA, "INSERT INTO events (eid, ts, ingested, kind, real, task, msg_id, ref, src) VALUES "
       + ", ".join(f"({e}, {ts!r}, {ts!r}, '{k}', 1, '{t}', '{m}', '{r}', 'test')" for e, ts, k, t, m, r in ROWS)]


def dumps(v):
    return json.dumps(v)


DASH = {
    "items/i0.json": dumps({"il": "aq-T0b", "status": "open", "steps": [{"id": "x1"}, {"id": "x2"}, {"id": "x3"}]}),
    "step_progress/i0.json": dumps({"steps": {"x3": {"done": True, "done_at": "2026-11-20T09:00:00Z", "note": "docs at #12"},
                                              "s2": {"done": False}}}),
    "items/i4.json": dumps({"il": "aq-T4f", "status": "open",
                            "progress": {"basis": "PM report", "pct": 60, "estimated_at": iso(1795176000)}}),
    "items/i5.json": dumps({"il": "aq-T5g", "status": "running"}),
    "step_progress/i5.json": dumps({"steps": {"1": {"done": True, "done_at": "2026-11-20T10:00:00", "note": "run 1234567"},
                                              "s2": {"done": True, "note": "no evidence"}}}),
    "items/i6.json": dumps({"il": "aq-T5g", "status": "open"}),
    "step_progress/i6.json": "{not json",
    "step_progress/orphan.json": dumps({"steps": {"2": {"done": True, "note": "#5"}}}),
    "step_progress/readme.txt": "not a doc",
    "items/i7.json": dumps({"il": "aq-T5g", "status": "done"}),
    "step_progress/i7.json": dumps({"steps": {"2": {"done": True, "note": "#6"}}}),
}

# name, (dry, only, override_pm) per run, state file text (None: absent), db broken
CASES = [
    ("missing-state", [(False, None, False)], None, False),
    ("pm-held-override", [(False, None, True)], None, False),
    ("cursor-unchanged-skips", [(False, None, False), (False, None, False)], None, False),
    ("dry-run", [(True, None, False)], None, False),
    ("malformed-state", [(False, None, False)], "{not json", False),
    ("state-not-object", [(False, None, False)], "[1]", False),
    ("only-task", [(False, "aq-T0b", False)], None, False),
    ("unreadable-db", [(False, None, False), (False, None, False)], None, True),
]

# Cases where the port deviates on purpose: the replay skips their runs and asserts the Rust behaviour instead.
DEVIATIONS = {
    "unreadable-db": "#12294 stated deviation: the port fails closed on an unreadable tasks.db (no figure, no cursor);"
                     " the runs below are the script's recorded behaviour, kept as documentation and not replayed",
}


def ledger_tasks(project):
    with open(os.path.join(project, ".trusty-mpm", "datg", "state.json"), encoding="utf-8") as f:
        st = json.load(f)
    return [[t["id"], t.get("pct"), t.get("progress_at")] for t in st["tasks"]]


def one(name, runs, state_text, broken):
    w = tempfile.mkdtemp()
    project, root = os.path.join(w, "il"), os.path.join(w, "dash")
    state_path, db = os.path.join(w, "state", "task-progress.json"), os.path.join(w, "tasks.db")
    os.makedirs(os.path.join(project, ".trusty-mpm", "datg"))
    with open(os.path.join(project, ".trusty-mpm", "datg", "state.json"), "w", encoding="utf-8") as f:
        f.write(dumps(LEDGER))
    for rel, text in DASH.items():
        p = os.path.join(root, rel)
        os.makedirs(os.path.dirname(p), exist_ok=True)
        with open(p, "w", encoding="utf-8") as f:
            f.write(text)
    os.utime(os.path.join(root, "step_progress"), (MT, MT))
    if broken:
        with open(db, "w", encoding="utf-8") as f:
            f.write("not a database at all, padded past the header size......")
    else:
        conn = sqlite3.connect(db)
        for q in SQL:
            conn.execute(q)
        conn.commit()
        conn.close()
    if state_text is not None:
        os.makedirs(os.path.dirname(state_path))
        with open(state_path, "w", encoding="utf-8") as f:
            f.write(state_text)
    out = []
    orig = tp.run
    for dry, only, override in runs:
        got, syncs = [], []

        def wrapped(d=False, only=None, override_pm=False):
            r = orig(d, project=project, state_path=state_path, db=db, root=root, now=NOW, only=only, override_pm=override_pm)
            got.append(r)
            return r

        tp.run, tp.start_sync = wrapped, syncs.append
        argv = (["--dry-run"] if dry else []) + (["--task", only] if only else []) + (["--override-pm"] if override else [])
        so, se = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(so), contextlib.redirect_stderr(se):
            rc = tp.main(argv)
        tp.run = orig
        res = None
        if got:
            r, skipped = got[0]
            res = {"skipped": skipped, "results": {k: [o, n, i["met"], i["n"], i["moving"], i["met_points"], i["last_activity"]]
                                                   for k, (o, n, i) in sorted(r.items())}}
        state = None
        if os.path.exists(state_path):
            with open(state_path, encoding="utf-8") as f:
                state = f.read()
        out.append({"dry": dry, "only": only, "override_pm": override, "rc": rc, "stdout": so.getvalue(),
                    "stderr": se.getvalue().replace(w, "<W>"), "run": res, "syncs": syncs,
                    "ledger": ledger_tasks(project), "state": state})
    shutil.rmtree(w)
    case = {"name": name, "state_file": state_text, "broken_db": broken}
    if name in DEVIATIONS:
        case["deviation"] = DEVIATIONS[name]
    case["runs"] = out
    return case


cases = [one(*c) for c in CASES]
print(json.dumps({
    "source": freeze_source.source(CHECKOUT, FREEZE, ["task_progress.py"], SRC),
    "now": NOW, "mt": MT, "ledger": dumps(LEDGER), "dash": DASH, "sql": SQL, "cases": cases,
}, indent=1, ensure_ascii=False))
