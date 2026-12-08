"""Records the task_progress command-line golden for tests/tasks_track_progress_cli.rs (#12294 C1b).

Run: python3 -I -B gen_progress_cli.py <architect checkout> 2b2096bf06 > progress_cli.json
Exports scripts/ at the freeze commit (freeze_source.py), imports the frozen task_progress.py and calls its `main`
with each case's argv, as the poller and ilio would. The world (ledger, dashboard docs, events rows, pinned
step_progress mtime, `now`) is the one progress_run.json recorded; a case may replace the ledger text, the state
file or break tasks.db. `run` is wrapped to pass the world's paths and `now`; `start_sync` is replaced by a
recorder (nothing is spawned). Per run it records main's stdout, stderr (the world dir as <W>), exit code (an
argparse SystemExit included) and the start_sync argument lists. COLUMNS=80 and prog task_progress.py fix the
usage text. The recording drops the internal task id tag that ends the --help description (ID_TAG), the port's
one departure in that text (#12294). Every id, ref and note is made up.
"""
import contextlib
import io
import json
import os
import re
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
os.environ["COLUMNS"] = "80"
sys.argv = ["task_progress.py"]
import task_progress as tp  # noqa: E402

with open(os.path.join(HERE, "progress_run.json"), encoding="utf-8") as f:
    G = json.load(f)
NOW, MT = G["now"], G["mt"]
QUIET = json.dumps({"code": "aq", "v": 3, "next": {"T": "06"}, "goals": [], "items": [], "tasks": [
    {"id": "aq-T2d", "status": "done", "title": "aq-T2d", "goal": "aq-G01", "pct": 5, "done_when": "x; y"},
    {"id": "aq-T3e", "status": "open", "title": "aq-T3e", "goal": "aq-G01", "pct": 40}]})
# #12294: the description's closing `(<id>, rewritten <id>@MMDD)` tag; the recording keeps `points.`
ID_TAG = re.compile(r" \([a-z][a-z0-9]*-T[0-9A-Za-z]+, rewritten [a-z][a-z0-9]*-T[0-9A-Za-z]+@[0-9]{4}\)")

# name, argv per run, state file text (None: absent), db broken, ledger text (None: the recorded world's)
CASES = [
    ("plain", [[]], None, False, None),
    ("task", [["--task", "aq-T0b"]], None, False, None),
    ("task-equals", [["--task=aq-T1c"]], None, False, None),
    ("override-pm", [["--override-pm"]], None, False, None),
    ("override-pm-prefix", [["--overr"]], None, False, None),
    ("dry-run", [["--dry-run"]], None, False, None),
    ("dry-run-task", [["--dry-run", "--task", "aq-T0b"]], None, False, None),
    ("no-sync", [["--no-sync"]], None, False, None),
    ("task-no-sync", [["--task", "aq-T0b", "--no-sync"]], None, False, None),
    ("cursor-unchanged-skips", [[], []], None, False, None),
    ("nothing-moved", [[]], None, False, QUIET),
    ("nothing-moved-task", [["--task", "aq-T3e"]], None, False, None),
    ("since-refused", [["--since", "2026-11-20T11:00:00"]], None, False, None),
    ("unknown-flag", [["--bogus"]], None, False, None),
    ("task-no-value", [["--task"]], None, False, None),
    ("help", [["-h"]], None, False, None),
    ("error-full", [[]], "[1]", False, None),
    ("error-ledger-full", [[]], None, False, "{not json"),
    ("error-ledger-task", [["--task", "aq-T0b"]], None, False, "{not json"),
    ("error-ledger-task-no-sync", [["--task", "aq-T0b", "--no-sync"]], None, False, "{not json"),
]


def one(name, runs, state_text, broken, ledger):
    w = tempfile.mkdtemp()
    project, root = os.path.join(w, "il"), os.path.join(w, "dash")
    state_path, db = os.path.join(w, "state", "task-progress.json"), os.path.join(w, "tasks.db")
    os.makedirs(os.path.join(project, ".trusty-mpm", "datg"))
    with open(os.path.join(project, ".trusty-mpm", "datg", "state.json"), "w", encoding="utf-8") as f:
        f.write(G["ledger"] if ledger is None else ledger)
    for rel, text in G["dash"].items():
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
        for q in G["sql"]:
            conn.execute(q)
        conn.commit()
        conn.close()
    if state_text is not None:
        os.makedirs(os.path.dirname(state_path))
        with open(state_path, "w", encoding="utf-8") as f:
            f.write(state_text)
    out = []
    orig = tp.run
    for argv in runs:
        syncs = []

        def wrapped(d=False, only=None, override_pm=False):
            return orig(d, project=project, state_path=state_path, db=db, root=root, now=NOW, only=only,
                        override_pm=override_pm)

        tp.run, tp.start_sync = wrapped, syncs.append
        so, se = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(so), contextlib.redirect_stderr(se):
            try:
                rc = tp.main(argv)
            except SystemExit as e:
                rc = e.code
        tp.run = orig
        out.append({"argv": argv, "rc": rc, "stdout": ID_TAG.sub("", so.getvalue()),
                    "stderr": ID_TAG.sub("", se.getvalue().replace(w, "<W>")),
                    "syncs": syncs})
    shutil.rmtree(w)
    return {"name": name, "state_file": state_text, "broken_db": broken, "ledger": ledger, "runs": out}


cases = [one(*c) for c in CASES]
print(json.dumps({
    "source": freeze_source.source(CHECKOUT, FREEZE, ["task_progress.py"], SRC),
    "world": "progress_run.json", "cases": cases,
}, indent=1, ensure_ascii=False))
