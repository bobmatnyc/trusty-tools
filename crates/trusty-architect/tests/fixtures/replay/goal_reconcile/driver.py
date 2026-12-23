"""Replay driver for goal_reconcile.py (#12471 item e): the script's command line, on the working directory.

Why: the script lists and updates the dashboard store through `dashboard-db.py` and writes the consolidation marker
into the improvements directory; the port reads the store and writes the goal notes to the trial log
`local/cache/shadow/dashboard-writes.jsonl` and the marker to `local/cache/shadow/consolidation-due.json` (#12293).
This file is copied beside the frozen module at record time; its `_db` lists the store in process and writes each
update as one trial-log line, and the marker goes to the trial store; then main() runs unchanged. `tmux ls` is the
recording's fake.
examples/replay_port/tasks_w3d.rs mirrors it as `replay_port goal_reconcile`.
Usage: driver.py <goal_reconcile.py arguments>
"""
import json
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import dashboard_store as ds  # noqa: E402
import goal_reconcile as gr  # noqa: E402

SHADOW = os.path.join("local", "cache", "shadow")


def _db(root, *args):
    if args[0] == "list":
        return ds.Store(root=root).list_docs(args[1])
    os.makedirs(SHADOW, exist_ok=True)
    rec = {"coll": args[1], "id": args[2], "data": json.loads(args[4])}
    with open(os.path.join(SHADOW, "dashboard-writes.jsonl"), "a", encoding="utf-8") as f:
        f.write(json.dumps(rec, separators=(",", ":")) + "\n")
    return None


def _marker(imp_dir, st, now):
    os.makedirs(SHADOW, exist_ok=True)
    return _sync(SHADOW, st, now)


gr._db = _db
_sync, gr.sync_due_marker = gr.sync_due_marker, _marker
gr.apply_notes.__defaults__ = (_db,)
sys.argv[0] = "goal_reconcile.py"
sys.exit(gr.main())
