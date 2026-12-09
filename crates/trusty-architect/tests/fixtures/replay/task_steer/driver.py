"""Replay driver for task_steer.py (#12471 item e): the script's command line, on the working directory.

Why: the script lists and updates the dashboard store through `dashboard-db.py`, which writes the live store; the
port reads the store and appends each planned update to the trial log `local/cache/shadow/dashboard-writes.jsonl`
(#12293). This file is copied beside the frozen module at record time; its `_db` lists the store under
$DASHBOARD_ROOT (else `local/owner-queue`) in process and writes each update as one trial-log line, then runs main()
unchanged. Since #12294 (freeze 2b2096bf06) the patch arrives on stdin (`--json -`), and a trial-log write
that fails is refused as dashboard-db refuses (exit 2, one stderr line). A traceback, which the port reduces to one line, is printed as `task_steer: <type>: <message>` (exit 1).
examples/replay_port/tasks_w3d.rs mirrors it as `replay_port task_steer`.
Usage: driver.py <task_steer.py arguments>
"""
import json
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import dashboard_store as ds  # noqa: E402
import task_steer as ts  # noqa: E402

LOG = os.path.join("local", "cache", "shadow", "dashboard-writes.jsonl")


class _Done:
    def __init__(self, rc, out="", err=""):
        self.returncode, self.stdout, self.stderr = rc, out, err


def _db(args, env=None, stdin=None):  # #12294: at 2b2096bf06 task_steer sends the patch on stdin as `--json -`
    root = os.environ.get("DASHBOARD_ROOT") or os.path.join("local", "owner-queue")
    if args[:2] == ["list", "items"]:
        return _Done(0, json.dumps(ds.Store(root=root, actor="task-steer").list_docs("items")))
    if args[0] == "update":
        patch = stdin if args[4] == "-" else args[4]
        rec = {"coll": args[1], "id": args[2], "if_version": int(args[6]), "data": json.loads(patch)}
        try:
            os.makedirs(os.path.dirname(LOG), exist_ok=True)
            with open(LOG, "a", encoding="utf-8") as f:
                f.write(json.dumps(rec, separators=(",", ":")) + "\n")
        except OSError as e:  # refused as dashboard-db refuses (exit 2, one line); the text is the port's
            return _Done(2, err="%s: %s (os error %d)\n" % (os.path.abspath(LOG), os.strerror(e.errno), e.errno))
        return _Done(0)
    return _Done(2, "driver: unexpected " + " ".join(args[:2]))


ts._db = _db
sys.argv[0] = "task_steer.py"
try:
    code = ts.main()
except Exception as e:  # noqa: BLE001 - the script's traceback, as one line
    print(f"task_steer: {type(e).__name__}: {e}", file=sys.stderr)
    code = 1
sys.exit(code)
