"""Replay driver for dashboard_add.py and dashboard_remind.py (#12029 P2i): POST /api/add and /api/remind, case by case.

Why: neither module has a command line; the dashboard server calls them after its request guard. This file is copied
beside the frozen dashboard_add.py, dashboard_remind.py, il_dashboard_sync.py, datg.py, il_remind.py, dashboard-db.py
and the modules they import, as dar_driver.py. It runs each case the way the server's handler does after the guard
and the body read, with three seams replaced by the case's scripted answers: dashboard_add._run for the ledger
script, datg.load_state and datg.write_ops_ev. Each scripted answer is {argv, rc, stdout | state, stderr, raise};
the driver prints every ledger call as `datg <argv as JSON>` (and `stdin <ops as JSON>` for a batch), so the port
must make the same calls in the same order. dashboard_add._run for dashboard-db.py runs that script's main() in
this process (its checkout pointed at the working directory), so it reads the frozen clock.
CASES.json is a list of {"op": ...} objects. For each the driver prints `case <i> <op>` then the answer, indented:
`<status> <json>` or `<status> <code>: <message>` for a reply, `uncaught <Class>: <message>` for an exception the
handler does not catch. examples/replay_port.rs mirrors it as `replay_port dashboard_add`.
Usage: driver.py CASES.json
"""
import contextlib
import importlib.util
import io
import json
import os
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
CWD = os.getcwd()
import architect_config  # noqa: E402

architect_config._SCRIPTS = os.path.join(CWD, "scripts")
import dashboard_schema as dsch  # noqa: E402

dsch.SCHEMA_DIR = os.path.join(CWD, "schemas", "dashboard")
import dashboard_store as ds  # noqa: E402

ds.DEFAULT_ROOT = os.path.join(CWD, "local", "owner-queue")
import il_remind  # noqa: E402

il_remind.__file__ = os.path.join(CWD, "scripts", "il_remind.py")
import datg  # noqa: E402
import dashboard_add as da  # noqa: E402
import dashboard_remind as dr  # noqa: E402
import il_dashboard_sync as sync  # noqa: E402

spec = importlib.util.spec_from_file_location("dashboard_db", os.path.join(HERE, "dashboard-db.py"))
DB = importlib.util.module_from_spec(spec)
spec.loader.exec_module(DB)
DB.HERE_DB = os.path.join(CWD, "scripts", "dashboard-db.py")

STORES = {}
ANSWERS = []
LINES = []
REAL_RUN = da._run


def dumps(v):
    return json.dumps(v, sort_keys=True, ensure_ascii=False)


def scripted(argv, stdin=None):
    """The next scripted answer for one ledger call; the call is printed first."""
    LINES.append("datg " + json.dumps(argv, ensure_ascii=False))
    if stdin is not None:
        LINES.append("stdin " + stdin)
    if not ANSWERS:
        raise RuntimeError("no scripted datg answer")
    a = ANSWERS.pop(0)
    if "argv" in a and a["argv"] != argv:
        LINES.append("argv mismatch")
    if a.get("raise") == "timeout":
        raise subprocess.TimeoutExpired(["datg"] + argv, 60)
    if a.get("raise") == "oserror":
        raise FileNotFoundError(2, "No such file or directory", "datg")
    out = json.dumps(a["state"], indent=1, ensure_ascii=False) + "\n" if "state" in a else a.get("stdout", "")
    return a.get("rc", 0), out, a.get("stderr", "")


def err_text(stderr):
    """_run's message: the non-blank stderr lines not starting `warning:`, joined, at most 300 characters."""
    return " ".join(l for l in stderr.splitlines() if l.strip() and not l.startswith("warning:"))[:300]


def ledger_error(stderr):
    return err_text(stderr).replace("datg: ", "", 1) or "the ledger refused the write"


def run_db(args, env):
    saved = dict(os.environ)
    out, err = io.StringIO(), io.StringIO()
    os.environ.clear()
    os.environ.update(env or {})
    try:
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            try:
                rc = DB.main(args) or 0
            except SystemExit as e:
                rc = e.code if isinstance(e.code, int) else (0 if e.code is None else 1)
    finally:
        os.environ.clear()
        os.environ.update(saved)
    return rc, out.getvalue().strip(), err_text(err.getvalue())


def fake_run(script, args, env=None):
    if script == da.DATG:
        rc, out, err = scripted(args)
        return rc, out.strip(), err_text(err)
    if script == da.DB:
        return run_db(args, env)
    return REAL_RUN(script, args, env)


def fake_load(project):
    rc, out, err = scripted(["--project", project, "show"])
    if rc != 0:
        raise datg.DatgError(ledger_error(err))
    try:
        return json.loads(out)
    except ValueError as e:
        raise datg.DatgError(f"datg show printed no state ({e})")


def fake_write(project, ops):
    rc, _, err = scripted(["--project", project, "batch"], json.dumps(ops))
    if rc != 0:
        raise datg.DatgError(ledger_error(err))
    return [], {}


da._run = fake_run
datg.load_state = fake_load
datg.write_ops_ev = fake_write


def post_add(c):
    store, body = STORES[c.get("store", "s")], c["body"]
    by = da._text({"by": body.get("by")}, "by", False, 80)
    try:
        out = da.apply(store, c["il"], body, by)
    except da.AddError as e:
        return f"{e.status} {'bad_request' if e.status == 400 else 'write_failed'}: {e}"
    except (datg.DatgError, OSError, subprocess.SubprocessError) as e:
        return "502 write_failed: nothing was added: " + str(e)[:200]
    return "201 " + dumps(out)


def post_remind(c):
    body = c["body"]
    tid, action = str(body.get("id") or ""), str(body.get("action") or "")
    n, minutes = body.get("n"), body.get("minutes", dr.DEFAULT_MIN)
    if (not dr.ID_RE.match(tid) or action not in dr.ACTIONS or isinstance(n, bool) or not isinstance(n, int) or not 1 <= n <= 999
            or isinstance(minutes, bool) or not isinstance(minutes, int) or not dr.MIN_MIN <= minutes <= dr.MAX_MIN):
        return "400 bad_request: id (<prefix>-T..), n (integer), action (done|snooze) and minutes (5..1440) are required"
    try:
        out = dr.apply(c["il"], tid, n, action, minutes)
    except KeyError as e:
        return f"404 not_found: {e.args[0]}"
    except ValueError as e:
        return f"409 conflict: {e}"
    except (datg.DatgError, OSError) as e:
        return "502 write_failed: the reminder was not changed: " + str(e)[:200]
    return "200 " + dumps(out)


def answer(c):
    op = c["op"]
    if op == "write":
        os.makedirs(os.path.dirname(c["path"]) or ".", exist_ok=True)
        with open(c["path"], "w", encoding="utf-8") as f:
            f.write(c["text"])
        return ["ok"]
    if op == "mkdir":
        os.makedirs(c["path"], exist_ok=True)
        return ["ok"]
    if op == "rm":
        os.remove(c["path"])
        return ["ok"]
    if op == "cat":
        try:
            with open(c["path"], "rb") as f:
                return [repr(f.read().decode("utf-8"))]
        except FileNotFoundError:
            return ["absent"]
    if op == "new":
        STORES[c.get("name", "s")] = ds.Store(c["root"], fmt=c.get("fmt"))
        return ["ok"]
    if op == "derived_instruction":
        return [dumps(sync.derived_instruction(c.get("title"), c.get("done_when")))]
    if op == "park_body":
        return [dumps(sync.park_body(c.get("note"), c.get("now")))]
    if op == "new_item":
        return [dumps(sync.new_item(c["task"], c.get("goal_prefix", "ar-"), c.get("il")))]
    if op == "text":
        return [dumps(da._text(c["body"], c["key"], c["required"], c["limit"]))]
    if op == "int":
        return [dumps(da._int(c["body"], c["key"], c["lo"], c["hi"]))]
    ANSWERS[:] = list(c.get("datg", []))
    if op == "remind":
        return [post_remind(c)]
    s = STORES[c.get("store", "s")]
    if op == "set":
        s.set(c["coll"], c["id"], c.get("data"))
        return ["ok"]
    if op == "docs":
        return [f"{d['id']} {d['version']} {dumps(d['data'])}" for d in s.list_docs(c["coll"])]
    if op == "steers":
        docs = s.list_docs("il_steers")
        for d in docs:
            os.remove(os.path.join(s.root, "il_steers", d["id"] + ".json"))
        return sorted(dumps(d["data"]) for d in docs)
    if op == "add":
        return [post_add(c)]
    raise KeyError(op)


def main(argv):
    if len(argv) != 1:
        sys.stderr.write("usage: driver.py CASES.json\n")
        return 2
    with open(argv[0], encoding="utf-8") as f:
        cases = json.load(f)
    for i, case in enumerate(cases):
        print(f"case {i} {case['op']}", flush=True)
        LINES.clear()
        try:
            lines = answer(case)
        except Exception as e:  # noqa: BLE001
            lines = [f"uncaught {type(e).__name__}: {e}"]
        for line in LINES + lines:
            print(f"  {line}", flush=True)
        if ANSWERS:
            print(f"  unused {len(ANSWERS)}", flush=True)
    return 0


sys.exit(main(sys.argv[1:]))
