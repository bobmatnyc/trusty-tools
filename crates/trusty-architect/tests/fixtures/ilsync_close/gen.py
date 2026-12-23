"""Records the il_dashboard_sync.close_task golden for tests/ilsync_close_parity.rs (#12294 C4b).

Run: python3 -I gen.py <architect checkout> <freeze sha> > golden.json
Exports scripts/ at the freeze commit (freeze_source.py), loads the frozen il_dashboard_sync.py in this process
with `datetime.now` pinned to NOW and its temp dir (the sync lock's home) set to a fresh dir, and swaps `run` for
a scripted dashboard-db: each call takes the case's next answer ({code, stdout, stderr}, or {timeout: true},
which raises subprocess.TimeoutExpired for ["dashboard-db", *args]; its text is recorded so the port can replay
it). Each case calls close_task(t, env, wait_s, timeout, deadline) once and records every call (args, timeout)
and the returned [(ok, line)]. `deadline` is "none", "far" (1000 s ahead) or "passed" (1 s ago); `hold_lock`
takes the sync lock first, so a wait of 0 finds it held. Every id, title and outcome is made up.
"""
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
from datetime import datetime, timezone

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
import freeze_source  # noqa: E402

CHECKOUT, FREEZE = sys.argv[1], sys.argv[2]
SRC = freeze_source.extract(CHECKOUT, FREEZE)
sys.path.insert(0, SRC)

NOW = "2026-12-15T07:00:00+00:00"


def item(i, v, **data):
    out = {"data": data}
    if i is not None:
        out["id"] = i
    if v is not None:
        out["version"] = v
    return out


TID = "zq-T07"
ITEMS = [
    item("I1", 3, kind="task", status="open", il=TID, title="linked by il"),
    item("I2", 1, kind="task", status="running", il="", task=TID, title="linked by task"),
    item("I3", 2, kind="task", status="done", il=TID),
    item("I4", 1, kind="decision", status="open", il=TID),
    item("I5", 1, kind="task", status="open", il="zq-T08"),
    item("I6", 1, kind="task", status="parked", il=TID),
]
LIST_OK = {"code": 0, "stdout": json.dumps(ITEMS), "stderr": ""}
OK = {"code": 0, "stdout": "{\"ok\": true}\n", "stderr": ""}
TRACE = ("warning: item has no goal\nTraceback (most recent call last):\n  File \"dashboard-db.py\", line 9, in <module>\n"
         "ValueError: version mismatch on I2 é " + "v" * 200 + "\n\n")

T = {"id": TID, "title": "Ship the widget", "status": "done", "outcome": "  shipped café abc123  "}

CASES = [
    ("no-open-link", dict(T, id="zq-T09"), 15, None, "none", False, [LIST_OK]),
    ("two-hits-one-fails", T, 15, None, "none", False, [LIST_OK, OK, {"code": 1, "stdout": "", "stderr": TRACE}]),
    ("no-outcome-exit-code-only", dict(T, outcome=None), 15, None, "none", False,
     [LIST_OK, {"code": 3, "stdout": "", "stderr": "warning: only a warning\n   \n"}, OK]),
    ("blank-outcome", dict(T, outcome="   "), 15, None, "none", False, [LIST_OK, OK, OK]),
    ("list-fails", T, 15, None, "none", False, [{"code": 1, "stdout": "", "stderr": "  store busy é " + "x" * 300 + "\n"}]),
    ("list-times-out", T, 0, 5, "far", False, [{"timeout": True}]),
    ("update-times-out", T, 0, 5, "far", False, [LIST_OK, {"timeout": True}, OK]),
    ("bounded-success", T, 0, 5, "far", False, [LIST_OK, OK, OK]),
    ("deadline-passed", T, 0, 5, "passed", False, []),
    ("lock-held", T, 0, 5, "far", True, []),
    ("missing-version", T, 15, None, "none", False,
     [{"code": 0, "stdout": json.dumps([ITEMS[0], item("I9", None, kind="task", status="open", il=TID)]),
       "stderr": ""}, OK]),
    ("missing-id", T, 15, None, "none", False,
     [{"code": 0, "stdout": json.dumps([item(None, 1, kind="task", status="open", il=TID)]), "stderr": ""}]),
    ("indented-warning-is-the-cause", T, 15, None, "none", False,
     [LIST_OK, OK, {"code": 1, "stdout": "", "stderr": "warning: dropped\n  warning: x\n"}]),
]


class FixedDT(datetime):
    @classmethod
    def now(cls, tz=None):
        return cls.fromisoformat(NOW)


def main():
    tmp = tempfile.mkdtemp()
    tempfile.tempdir = tmp   # the sync lock file lives here
    import il_dashboard_sync as mod
    mod.datetime = FixedDT
    calls, answers = [], []

    def run(cmd, env=None, timeout=None):
        assert cmd[0] == mod.DB, cmd
        calls.append({"args": cmd[1:], "timeout": timeout})
        a = answers.pop(0)
        if a.get("timeout"):
            e = subprocess.TimeoutExpired(["dashboard-db"] + cmd[1:], timeout)
            a["text"] = str(e)
            raise e
        return subprocess.CompletedProcess(cmd, a["code"], a["stdout"], a["stderr"])

    mod.run = run
    root = os.path.join(tmp, "oq")
    os.makedirs(root)
    env = {"DASHBOARD_ROOT": root}
    out = []
    for name, t, wait_s, timeout, deadline, hold, script in CASES:
        calls.clear()
        script = [dict(a) for a in script]
        answers[:] = script
        held = mod.acquire(root, 0) if hold else None
        dl = {"none": None, "far": time.monotonic() + 1000, "passed": time.monotonic() - 1}[deadline]
        res = mod.close_task(t, env, wait_s, timeout, dl)
        if held is not None:
            held.close()
        assert not answers, (name, answers)
        out.append({"name": name, "t": t, "wait_s": wait_s, "timeout": timeout, "deadline": deadline,
                    "hold_lock": hold, "answers": script, "calls": list(calls),
                    "result": [[ok, line] for ok, line in res]})
    shutil.rmtree(tmp)
    now_unix = datetime.fromisoformat(NOW).astimezone(timezone.utc).timestamp()
    source = freeze_source.source(CHECKOUT, FREEZE, ["il_dashboard_sync.py"], SRC)
    json.dump({"source": source, "now": NOW, "now_unix": now_unix, "cases": out}, sys.stdout, indent=1,
              ensure_ascii=False)
    sys.stdout.write("\n")


main()
