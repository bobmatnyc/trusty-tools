"""Replay driver for runtime_selftest.py (#12087): the frozen script's command line, with the checkout at the sandbox root.

Why: the script's checks read the checkout beside it, a live dashboard port, file times and exec bits, and a SQLite file;
a recording is text. This file is copied beside the frozen script at record time and changes none of its text.
What: points ROOT (and pm_intake.ROOT) at the working directory, then builds what `case.json` names:
  ages   {path: seconds}: the file's mtime, that many seconds before the frozen instant;
  exec   [path]: files made executable;
  http   {request path: raw reply}: a local server on a free port ("" closes with no reply); absent, a closed port.
`local/cache/tasks.db` is built from `local/cache/tasks.sql` and removed after the run. Every child runs through
`shim.sh`, which freezes its clock at the recorded instant. `ilio` and `ledger_spec_check.py` are the sandbox's own
`scripts/`: the port runs that same Python, so a stand-in on both sides keeps the recordings free of it. A traceback,
which the port reduces to its last line, is printed as `<type>: <message>` (exit 1). The help text's ledger task id reads
`<task-id>`, as in the ledger_spec golden, and ledger ids carry the made-up code of shim.py.
examples/replay_port/selftest.rs mirrors it as `replay_port runtime_selftest`.
Usage: driver.py <runtime_selftest.py arguments>
"""
import json
import os
import re
import socket
import sqlite3
import sys
import threading
import time

HERE = os.path.dirname(os.path.abspath(__file__))
CWD = os.getcwd()
sys.path.insert(0, HERE)
import pm_intake  # noqa: E402
import il_dashboard_sync  # noqa: E402
import runtime_selftest as rs  # noqa: E402
import shim  # noqa: E402

sys.path.insert(0, os.path.join(CWD, "scripts"))
pm_intake.ROOT = rs.ROOT = CWD
shim.made_up(il_dashboard_sync)
rs.__doc__ = re.sub(r"\(ar-T\w+\)", "(<task-id>)", rs.__doc__, count=1)
SHIM = os.path.join(HERE, "shim.sh")
os.environ.update(SELFTEST_PY=sys.executable, SELFTEST_AT=str(int(time.time())),
                  DATG_CMD=f"{SHIM} {HERE}/datg.py", DASHBOARD_DB_CMD=f"{SHIM} {HERE}/dashboard-db.py")
sys.executable = SHIM


def serve(replies):
    """A server that answers each request path with its raw reply; returns its port, or a closed port for None."""
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    port = s.getsockname()[1]
    if replies is None:
        s.close()
        return port
    s.listen(5)

    def loop():
        while True:
            conn, _ = s.accept()
            head = b""
            while b"\r\n\r\n" not in head:
                head += conn.recv(4096)
            conn.sendall(replies[head.split()[1].decode()].encode())
            conn.close()
    threading.Thread(target=loop, daemon=True).start()
    return port


def in_checkout(check):
    """`check` with the script's HERE at the sandbox's scripts/ (ledger_spec_check.py is run from there)."""
    def run(c):
        rs.HERE = os.path.join(CWD, "scripts")
        try:
            return check(c)
        finally:
            rs.HERE = HERE
    return run


with open("case.json", encoding="utf-8") as f:
    case = json.load(f)
for rel, age in case.get("ages", {}).items():
    os.utime(rel, (time.time() - age, time.time() - age))
for rel in case.get("exec", []):
    os.chmod(rel, 0o755)
DB, SQL = (os.path.join("local", "cache", "tasks." + x) for x in ("db", "sql"))
if os.path.exists(SQL):
    with open(SQL, encoding="utf-8") as f:
        script = f.read()
    conn = sqlite3.connect(DB)
    conn.executescript(script)
    conn.close()
default, base = rs.ctx_default, f"http://127.0.0.1:{serve(case.get('http'))}"
rs.ctx_default = lambda env=None: dict(default(env), base_url=base)
rs.CHECKS["ledger_spec"] = in_checkout(rs.check_ledger_spec)
sys.argv[0] = "runtime_selftest.py"
try:
    code = rs.main(sys.argv[1:])
except Exception as e:  # noqa: BLE001 - the script's traceback, as one line
    print(f"{type(e).__name__}: {e}", file=sys.stderr)
    code = 1
finally:
    if os.path.exists(SQL) and os.path.exists(DB):
        os.remove(DB)
sys.stdout.flush()
sys.exit(code)
