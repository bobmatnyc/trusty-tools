"""Records the runtime_selftest replay fixtures from the frozen script (#12087).

Why: the recordings are the parity target, so every input is synthetic and every run is made the same way.
What: `gen_runtime_selftest.py SCRIPTS_DIR RECORDER [CASE...]` copies runtime_selftest/{driver.py,shim.py,shim.sh} and the
replay tool's clock.py beside the frozen scripts in SCRIPTS_DIR (an extracted copy, never a live checkout), then runs
`trusty-architect-replay record` once per case and writes runtime_selftest/<case>.json. The one fake is `ps`; the
http cases talk to a local server in the driver. See runtime_selftest/driver.py for what case.json means.
Test: `runtime_selftest_recordings_replay_clean_against_the_port`.
"""
import json
import os
import shutil
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
OUT = os.path.join(HERE, "runtime_selftest")
CLOCK = 1795784400  # 2026-11-27T13:00:00Z
OK = "HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n"
DATG = "local/il/.trusty-mpm/datg/"
POLLER = "COMMAND\n/usr/bin/python3 /opt/example/scripts/fleet-poll.py --interval 60\n"
BOTH = {"/": OK, "/api/chat/threads": OK}
HOOKS = [".git/hooks/commit-msg", ".git/hooks/post-commit"]

# The sandbox's stand-in for the checkout's ilio.py, which the port runs in python3 as the live Stop hook does. It makes
# the same two kinds of write (ledger, dashboard) through the commands each side names, on the made-up ledger's own goal.
ILIO = '''"""Stand-in for ilio.py in the runtime_selftest recordings (#12087): `new: D` and `close:` only."""
import json, os, re, shlex, subprocess, sys


class BlockError(ValueError):
    pass


def _run(var, args, text=""):
    r = subprocess.run(shlex.split(os.environ[var]) + args, input=text, capture_output=True, text=True)
    if r.returncode:
        raise BlockError(f"{var} failed: {r.stderr.strip()}")
    return r.stdout


def apply_block(text, project):
    new = re.search(r'^new: D "(.+?)" goal (\\S+) detail="(.+?)"', text, re.M)
    if new:
        title, _, detail = new.groups()
        doc = {"title": title, "goal": "G01", "detail": detail, "kind": "decision", "status": "open", "selftest": True,
               "summary": title, "options": [{"label": "Accept", "desc": "Nothing to do.", "recommended": True},
                                             {"label": "Ignore", "desc": "Nothing to do either.", "recommended": False}]}
        did = json.loads(_run("DASHBOARD_DB_CMD", ["create", "items", "D", "--json", json.dumps(doc)]))["id"]
        ops = [{"op": "add", "kind": "D", "title": title, "goal": "zq-G01", "dash": did,
                "opts": [{"l": "Accept", "rec": True}, {"l": "Ignore", "rec": False}]}]
        print(f"ilio stand-in: linked {did}", file=sys.stderr)
    else:
        did = None
        ops = [{"op": "update", "id": re.search(r"^close: (\\S+)", text, re.M).group(1), "status": "done", "outcome": "selftest"}]
    _run("DATG_CMD", ["--project", project, "batch"], json.dumps(ops))
    if did:
        il = json.loads(_run("DATG_CMD", ["--project", project, "show"]))
        ilid = next(i["id"] for i in il["items"] if i.get("dash") == did)
        _run("DASHBOARD_DB_CMD", ["update", "items", did, "--json", json.dumps({"il": ilid})])
'''
UNLINKED = ILIO.replace("    if did:\n", "    if False:\n")
RAISES = 'def apply_block(text, project):\n    raise ValueError("goal zq-G01: unknown")\n'
NOTHING = 'def apply_block(text, project):\n    print("ilio stand-in: nothing applied")\n'


def state(items=()):
    return json.dumps({"code": "zq", "v": 2, "config": {}, "goals": [
        {"id": "zq-G01", "rank": 1, "title": "sample goal", "finish": "", "status": "active", "maps": "G01"}],
        "items": list(items), "tasks": [], "next": {"G": "02", "D": "05", "A": "01", "T": "01"},
        "session": {"written_at": "2026-11-27T12:30Z", "written_epoch": CLOCK - 1800}}, separators=(",", ":"))


def question(n, title, **kw):
    return dict({"id": f"zq-D{n:02}", "kind": "question", "status": "open", "goal": "zq-G01", "title": title,
                 "opts": [{"l": "Yes", "rec": True}, {"l": "No"}], "answer": "", "outcome": "", "esc": None}, **kw)


def tasks_sql(msg_age=60, event_age=3600, events=True):
    msgs = "" if msg_age is None else f"INSERT INTO msgs VALUES ({CLOCK - msg_age}.5);\n"
    ev = ("CREATE TABLE events (eid INTEGER PRIMARY KEY, ts REAL, real INTEGER, src TEXT, task TEXT);\n"
          f"INSERT INTO events (ts, real, src, task) VALUES ({CLOCK - event_age}, 1, 'stamp', 'zq-T01');\n") if events else ""
    return "CREATE TABLE msgs (ts REAL);\n" + msgs + ev


def guards(out, code, err=""):
    return f"import sys\nsys.stdout.write({out!r})\nsys.stderr.write({err!r})\nsys.exit({code})\n"


def mcp(ts, text):
    return json.dumps({"ts": ts, "source": "mcp", "session": "mcp:example", "kind": "note", "text": text}) + "\n"


def healthy(**over):
    """A checkout on which every check passes, with `over` on its files; a None value drops the file."""
    f = {"local/cache/tasks.sql": tasks_sql(), DATG + "state.json": state(), "scripts/ilio.py": ILIO,
         "scripts/ledger_spec_check.py": guards("L-1 ok\nL-2 ok\n", 0), "inbox/poll-state.json": "{}\n",
         "inbox/factory-check.json": '{"overdue": []}\n', HOOKS[0]: "#!/bin/sh\n", HOOKS[1]: "#!/bin/sh\n"}
    f.update(over.pop("files", {}))
    c = {"http": BOTH, "exec": HOOKS, "ages": {"inbox/poll-state.json": 30, "inbox/factory-check.json": 30}}
    c.update(over.pop("case", {}))
    c["ages"] = {k: v for k, v in c["ages"].items() if f.get(k) is not None}
    return dict({"files": {k: v for k, v in f.items() if v is not None}, "case": c, "argv": [], "ps": POLLER}, **over)


def only(names, **over):
    return healthy(argv=["--only", names], **over)


def cases():
    bare = {"files": {}, "case": {}, "ps": POLLER}
    return {
        "all-ok": healthy(),
        "all-ok-no-state": healthy(argv=["--no-state"]),
        # Python prints a traceback for a sync with no ledger; the port one line, so that text has its own test.
        "empty-checkout": dict(bare, ps="", argv=["--only", "canary,http,poller,tasks_db,hooks,inbox,factory,events,ledger_spec"],
                               files={"scripts/ilio.py": NOTHING, "scripts/ledger_spec_check.py": guards("", 1)}),
        "help": dict(bare, argv=["-h"]),
        "bad-arg": dict(bare, argv=["--nope"]),
        "only-missing-value": dict(bare, argv=["--only"]),
        "only-unknown-name": dict(bare, argv=["--only", "nope"]),
        "only-empty-writes-state": healthy(argv=["--only="], files={
            "inbox/factory-check.json": '{"overdue": ["zq-T01", "zq-T02"]}\n'}),
        "state-dir-is-a-file": healthy(files={"inbox/poll-state.json": None, "inbox/factory-check.json": None, "inbox": "x\n"}),
        "canary-apply-raises": only("canary", files={"scripts/ilio.py": RAISES}),
        "canary-nothing-applied": only("canary", files={"scripts/ilio.py": NOTHING}),
        "canary-no-ledger": only("canary", files={"scripts/ilio.py": NOTHING, DATG + "state.json": None}),
        "canary-item-stays-open": only("canary", files={"scripts/ilio.py": UNLINKED}),
        "http-refused": only("http", case={"http": None}),
        "http-bad-replies": only("http", case={"http": {
            "/": "HTTP/1.1 503 Unavailable\r\nContent-Length: 0\r\n\r\n", "/api/chat/threads": "hello\r\n\r\n"}}),
        "http-204-and-no-reply": only("http", case={"http": {"/": "HTTP/1.1 204 No Content\r\n\r\n", "/api/chat/threads": ""}}),
        "poller-none": only("poller", ps="COMMAND\ngrep fleet-poll.py\npython3 scripts/fleet-poll.py --once\n"),
        "poller-stale-shadow-marker": only("poller", case={"ages": {"inbox/poll-state.json": 121}}, files={
            "local/meta/cutover.json": '{"mode": "shadow", "at": "2026-11-27T12:00:00Z"}\n'}),
        "poller-no-state-file": only("poller", files={"inbox/poll-state.json": None}),
        "old-data": only("tasks_db,factory,events", files={"local/cache/tasks.sql": tasks_sql(1000, 90000)},
                         case={"ages": {"inbox/factory-check.json": 1300}}),
        "empty-tables": only("tasks_db,events", files={"local/cache/tasks.sql": tasks_sql(None, events=False)}),
        "factory-crashes-on-a-list": only("factory,hooks", files={"inbox/factory-check.json": "[]\n"}, case={"exec": HOOKS[:1]}),
        "inbox-old-mcp-and-no-twin": only("sync,inbox", files={
            "inbox/pm-messages.jsonl": mcp("2026-11-27T12:00:00Z", "still waiting") + mcp("2026-11-27T12:55:00Z", "fresh")
            + mcp("2026-11-27T11:00:00Z", "acked"),
            DATG + "state.json": state([question(1, "Ship the sample release?"), question(2, "Keep the old host?")])}),
        "ledger-spec-failures": only("ledger_spec", files={"scripts/ledger_spec_check.py": guards(
            "L-1 ok\nL-2 FAIL: AssertionError: 1 != 2\nL-3 NO TEST\nSTALE test_old: names no invariant in the spec\n", 1)}),
        "ledger-spec-crash": only("ledger_spec", files={"scripts/ledger_spec_check.py": guards("", 1, "boom: no spec\n")}),
    }


def record(recorder, prog, name, c, tmp):
    seed = os.path.join(tmp, name)
    for rel, text in dict(c["files"], **{"case.json": json.dumps(c["case"]) + "\n"}).items():
        p = os.path.join(seed, rel)
        os.makedirs(os.path.dirname(p), exist_ok=True)
        with open(p, "w", encoding="utf-8") as f:
            f.write(text)
    fakes = os.path.join(tmp, name + "-fakes.json")
    with open(fakes, "w", encoding="utf-8") as f:
        json.dump({"ps": [{"argv": ["-axo", "command"], "stdout": c["ps"]}]}, f)
    cmd = [recorder, "record", "--clock", str(CLOCK), "--out", os.path.join(OUT, name + ".json"), "--fakes", fakes,
           "--env", "QUESTIONS_RC_KICK=off"]
    for top in sorted(os.listdir(seed)):
        cmd += ["--seed", f"{os.path.join(seed, top)}={top}"]
    r = subprocess.run(cmd + ["--", prog] + c["argv"], capture_output=True, text=True)
    if r.returncode:
        sys.exit(f"{name}: {r.stderr.strip()}")


def main(scripts, recorder, *names):
    for f in ("driver.py", "shim.py", "shim.sh"):
        shutil.copy(os.path.join(OUT, f), os.path.join(scripts, f))
    shutil.copy(os.path.join(HERE, "..", "..", "..", "src", "replay", "clock.py"), os.path.join(scripts, "clock.py"))
    os.chmod(os.path.join(scripts, "shim.sh"), 0o755)
    with tempfile.TemporaryDirectory() as tmp:
        for name, c in cases().items():
            if not names or name in names:
                record(recorder, os.path.join(scripts, "driver.py"), name, c, tmp)
                print(name)


if __name__ == "__main__":
    main(*sys.argv[1:])
