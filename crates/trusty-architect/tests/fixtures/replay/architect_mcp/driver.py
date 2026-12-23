"""Replay driver for architect-mcp.py (#12300 W4c): the frozen script's own command line, at the sandbox root.

Why: architect-mcp.py takes the checkout from its own location (pm_intake.ROOT, the status commands' cwd and
their script paths), which is outside the sandbox the recorder allows, and stamps each queued message with a
random uuid4 nonce, which no replay can reproduce. This file is copied beside the frozen architect-mcp.py,
pm_intake.py, pm_cursor.py and task_tag.py at record time as am_driver.py.
What: points pm_intake.ROOT and the script's HERE at the working directory (the sandbox root, which stands for
the checkout), replaces uuid.uuid4 with a counter (nonce n is f"{n:08x}", n from 1), sets the status commands
to the stand-ins `datg --project local/il digest` and `dashboard-db summary` (fakes first on PATH), and runs
the script's main() on the given argv. It changes none of the script's text.
examples/replay_port.rs mirrors it as `replay_port architect_mcp`.
Usage: am_driver.py [architect-mcp.py ARGS...]
"""
import importlib.util
import os
import sys
import uuid

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
CWD = os.getcwd()
import pm_intake  # noqa: E402

pm_intake.ROOT = CWD
_n = [0]


def _uuid4():
    _n[0] += 1
    return uuid.UUID(int=_n[0] << 96)


uuid.uuid4 = _uuid4
spec = importlib.util.spec_from_file_location("architect_mcp", os.path.join(HERE, "architect-mcp.py"))
mcp = importlib.util.module_from_spec(spec)
spec.loader.exec_module(mcp)
mcp.HERE = os.path.join(CWD, "scripts")
mcp.STATUS_CMDS = [
    ("IL digest", ["datg", "--project", "local/il", "digest"]),
    ("Dashboard summary", ["dashboard-db", "summary"]),
]
mcp.main(sys.argv[1:])
