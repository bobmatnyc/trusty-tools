"""Replay driver for task_reconcile.py (#12471 item e): the script's command line, on the working directory.

Why: a recording is text, and `tasks.db` is SQLite; the push state and the ledger the script writes sit in the live
checkout, where the port writes the trial store instead (#12293). This file is copied beside the frozen module at
record time. It builds `local/cache/tasks.db` from the synthetic `local/cache/tasks.sql` (when present), runs main()
and removes the database again, so the recording holds the SQL text and no binary file. For `push` and `set-est` it
first does what the port does on every run: copies the live ledger `state.json` (when present) to the trial ledger
`local/cache/shadow/il`, points datg at that directory and the push state at
`local/cache/shadow/task-reconcile-push.json`; the copy runs where the port's does, after the arguments are
checked. A traceback, which the port reduces to one line, is printed as
`task_reconcile: <type>: <message>` (exit 1).
examples/replay_port/tasks_w3d.rs mirrors it as `replay_port task_reconcile`.
Usage: driver.py <task_reconcile.py arguments>
"""
import os
import shutil
import sqlite3
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import datg  # noqa: E402
import task_reconcile as tr  # noqa: E402

CACHE = os.path.join("local", "cache")
DB, SQL = os.path.join(CACHE, "tasks.db"), os.path.join(CACHE, "tasks.sql")
SHADOW = os.path.join(CACHE, "shadow")


def _seed(il):
    live = datg.paths(il)[1]
    if os.path.exists(live):
        os.makedirs(os.path.join(SHADOW, "il"), exist_ok=True)
        shutil.copyfile(live, os.path.join(SHADOW, "il", "state.json"))
    datg._STATE_DIR = os.path.join(SHADOW, "il")


def _seeded(fn):
    def run(il, *args, **kw):
        _seed(il)
        return fn(il, *args, **kw)
    return run


_push, _set_est = tr.push, tr.set_est
tr.push = _seeded(lambda il, conn, dry=False: _push(il, conn, dry, state_path=os.path.join(SHADOW, "task-reconcile-push.json")))
tr.set_est = _seeded(_set_est)
argv = sys.argv[1:]
sys.argv[0] = "task_reconcile.py"
if os.path.exists(SQL):
    with open(SQL, encoding="utf-8") as f:
        script = f.read()
    conn = sqlite3.connect(DB)
    conn.executescript(script)
    conn.close()
try:
    code = tr.main(argv)
except Exception as e:  # noqa: BLE001 - the script's traceback, as one line
    print(f"task_reconcile: {type(e).__name__}: {e}", file=sys.stderr)
    code = 1
finally:
    for p in (DB, DB + "-journal"):
        if os.path.exists(SQL) and os.path.exists(p):
            os.remove(p)
sys.exit(code)
