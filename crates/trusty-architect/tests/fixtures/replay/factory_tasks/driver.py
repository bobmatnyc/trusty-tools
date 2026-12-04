"""Replay driver for factory_tasks.py (#12471 item e): the script's command line, on the working directory.

Why: the script's store and inbox default to its own checkout, its extra factory sessions, sender aliases and
per-session actions are constants, and `check` updates the live store. The port reads the extra sessions from
`local/rig.json` (`factory_sessions`), has no aliases or per-session actions yet (every session gets the common
actions), and appends each planned update to the trial log `local/cache/shadow/dashboard-writes.jsonl` (#12293).
This file is copied beside the frozen module at record time; it points the checkout at the working directory, takes
the rig's sessions, empties the aliases and actions, and logs each store update as one trial-log line; then main()
runs unchanged. A traceback, which the port reduces to its message, is printed as `factory_tasks: <message>` (exit 1).
examples/replay_port/tasks_w3d.rs mirrors it as `replay_port factory_tasks`.
Usage: driver.py <factory_tasks.py arguments>
"""
import json
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import dashboard_store as ds  # noqa: E402
import factory_tasks as ft  # noqa: E402

LOG = os.path.join("local", "cache", "shadow", "dashboard-writes.jsonl")


def _rig_sessions():
    try:
        with open(os.path.join("local", "rig.json"), encoding="utf-8") as f:
            return tuple(json.load(f).get("factory_sessions") or ())
    except FileNotFoundError:
        return ()


def _update(self, coll, doc_id, patch, if_version=None):
    os.makedirs(os.path.dirname(LOG), exist_ok=True)
    rec = {"op": "update", "coll": coll, "id": doc_id, "if_version": if_version, "data": patch}
    with open(LOG, "a", encoding="utf-8") as f:
        f.write(json.dumps(rec, separators=(",", ":")) + "\n")


ds.REPO = os.getcwd()
ds.DEFAULT_ROOT = os.path.join(ds.REPO, "local", "owner-queue")
ds.Store.update = _update
ft.FACTORY_EXTRA = _rig_sessions()
ft.SENDER_ALIASES = {}
ft.ACTIONS = {}
sys.argv[0] = "factory_tasks.py"
try:
    code = ft.main()
except Exception as e:  # noqa: BLE001 - the script's traceback, as its message
    print(f"factory_tasks: {e}", file=sys.stderr)
    code = 1
sys.exit(code)
