"""Replay driver for task_pulse.py (#12471 item e): the script's command line, on the working directory.

Why: the script's inbox, store and schedule default to its own checkout, outside a recording sandbox, and it keeps
its cursor, rejects, orphans and the compliance misses in the inbox; the port reads the inbox and keeps those files in
the trial store `local/cache/shadow` (#12293). This file is copied beside the frozen module at record time; it points
the checkout at the working directory and each state file at the trial store, and logs each store update (`signals`)
as one line of the trial log `dashboard-writes.jsonl`, as the port does; then main() runs unchanged.
examples/replay_port/tasks_w3d.rs mirrors it as `replay_port task_pulse`.
Usage: driver.py <task_pulse.py arguments>
"""
import json
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import dashboard_store as ds  # noqa: E402
import task_pulse as tp  # noqa: E402
import task_tag  # noqa: E402

SHADOW = os.path.join("local", "cache", "shadow")


def _update(self, coll, doc_id, patch, if_version=None):
    rec = {"op": "update", "coll": coll, "id": doc_id, "if_version": if_version, "data": patch}
    with open(os.path.join(SHADOW, "dashboard-writes.jsonl"), "a", encoding="utf-8") as f:
        f.write(json.dumps(rec, separators=(",", ":")) + "\n")


ds.Store.update = _update
task_tag.ROOT = tp.ROOT = os.getcwd()
ds.DEFAULT_ROOT = os.path.join(tp.ROOT, "local", "owner-queue")
tp.jpath = lambda cfg, name: os.path.join(SHADOW, name)
os.makedirs(SHADOW, exist_ok=True)
sys.argv[0] = "task_pulse.py"
sys.exit(tp.main())
