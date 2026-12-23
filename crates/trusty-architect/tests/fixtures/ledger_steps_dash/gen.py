"""Records the dashboard ledger-step goldens for tests/ledger_dash_parity.rs (#12301 wire-3b).

Run: python3 -I gen.py <Architect checkout> <freeze commit> > golden.json
Exports the Architect's scripts/ at the freeze commit (freeze_source.extract) and, per case, builds a
synthetic checkout under one temp dir (written as {tmp}) whose scripts/ is a symlink to the export, so
the frozen modules' ROOT is {tmp}: the store's DEFAULT_ROOT is {tmp}/local/owner-queue and
dashboard_updates' inbox is {tmp}/inbox, as in a real checkout. A child (`python3 -I -B -X utf8`) runs
ONE step of the frozen `fleet-poll.py` exactly as the frozen `fleet-poll-ledger.py` calls it:
run_dashboard_updates() (skipped in a dry run, as the script skips it) and stale_task_alerts(now).
`log` is replaced by a capture, as the shim's `capture` does. dashboard_updates.ingest reads its wall
clock; the child pins that `now` to the case time, as the Rust step reads its clock seam. The child's
environment is PATH plus the case's variables. Recorded per case: the input files, the alerts, the
logged lines, and each watched file after the run as text (null when absent). Every name and text is
made up.
"""
import json
import os
import shutil
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
import freeze_source  # noqa: E402

CHECKOUT, FREEZE = sys.argv[1], sys.argv[2]
SRC = freeze_source.extract(CHECKOUT, FREEZE)
RAN = ["fleet-poll.py", "fleet-poll-ledger.py", "dashboard_updates.py", "dashboard_store.py",
       "dashboard_derive.py", "dashboard_jsonl.py", "dashboard_schema.py"]
SOURCE = freeze_source.source(CHECKOUT, FREEZE, RAN, SRC)

NOW = 1796126400.0          # 2026-12-01T12:00:00Z
PATH = "/usr/bin:/bin"

RUNNER = r'''
import datetime, functools, importlib.util, json, sys
src, step, now, dry, out = sys.argv[1:6]
spec = importlib.util.spec_from_file_location("fleet_poll", src + "/fleet-poll.py")
fp = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fp)
lines = []
fp.log = lambda msg, dry_run=False: lines.append(msg)
now, dry = float(now), dry == "1"
when = datetime.datetime.fromtimestamp(now, datetime.timezone.utc)
fp.dashboard_updates.ingest = functools.partial(fp.dashboard_updates.ingest, now=when)
alerts = []
if step == "run_dashboard_updates":
    if not dry:   # fleet-poll-ledger.py: ingest writes the store and has no dry-run form
        fp.run_dashboard_updates()
elif step == "stale_tasks":
    alerts = fp.stale_task_alerts(now)
with open(out, "w", encoding="utf-8") as f:
    json.dump({"alerts": alerts, "logged": lines}, f, ensure_ascii=False)
'''

STORE = "local/owner-queue"


def doc(data, version=1):
    return json.dumps(dict(data, version=version), indent=1, sort_keys=True)


def jl(rows):
    return "".join(json.dumps(r) + "\n" for r in rows)


TASK = {"kind": "task", "task": "ar-T24", "status": "open", "title": "Ship the thing", "session": "tm-a",
        "created": "2026-11-20T10:00:00Z", "goal": "G1"}
NOTES = jl([
    {"ts": "2026-12-01T11:00:00Z", "task": "ar-T24", "by": "architect", "text": "Cut the release branch.\n\nMore."},
    {"ts": "2026-11-20T00:00:00Z", "task": "ar-T24", "by": "architect", "text": "Too old for the window."},
    {"ts": "2026-12-01T11:05:00Z", "task": "ar-T99", "by": "architect", "text": "No item names this task."},
]) + "not json\n"
RELAYS = jl([
    {"ts": "2026-12-01T11:30:00Z", "session": "tm-a", "kind": "relay", "text": "Finish the notes. Task: ar-T24@1201"},
    {"ts": "2026-12-01T11:31:00Z", "session": "tm-a", "kind": "relay", "text": "Untagged relay."},
])
ITEMS = {
    f"{STORE}/items/T01.json": doc(TASK, 3),
    f"{STORE}/items/T02.json": doc({"kind": "task", "status": "open", "title": "Never touched", "session": ""}),
    f"{STORE}/items/T03.json": doc({"kind": "task", "status": "open", "title": "Moving", "session": "tm-b",
                                    "created": "2026-11-01T00:00:00Z", "progress_at": "2026-12-01T10:00:00Z"}),
    f"{STORE}/items/T04.json": doc({"kind": "task", "status": "done", "title": "Done long ago",
                                    "created": "2026-10-01T00:00:00Z"}),
    f"{STORE}/goals/G1.json": doc({"kind": "goal", "title": "Goal one", "rank": 2}),
}
T01 = f"{STORE}/items/T01.json"


def case(name, step, files, watch, env=None, dry=False, now=NOW):
    return {"name": name, "step": step, "dry": dry, "now": now, "env": env or {}, "files": files, "watch": watch}


CASES = [
    case("updates-adds-entries", "run_dashboard_updates",
         {T01: doc(TASK, 3), "inbox/task-notes.jsonl": NOTES, "inbox/relays.jsonl": RELAYS}, [T01]),
    case("updates-nothing-new", "run_dashboard_updates", {T01: doc(TASK, 3)}, [T01]),
    case("updates-store-unreadable", "run_dashboard_updates",
         {T01: "not json", "inbox/task-notes.jsonl": NOTES}, [T01]),
    case("updates-dashboard-root-env", "run_dashboard_updates",
         {"other-store/items/T01.json": doc(TASK, 3), "inbox/task-notes.jsonl": NOTES},
         ["other-store/items/T01.json", T01], {"DASHBOARD_ROOT": "{tmp}/other-store"}),
    # The store will not open: the step fails and the note is not written.
    case("updates-unknown-format", "run_dashboard_updates",
         {T01: doc(TASK, 3), "inbox/task-notes.jsonl": NOTES}, [T01], {"DASHBOARD_FORMAT": "bogus"}),
    case("updates-dry-run-writes-nothing", "run_dashboard_updates",
         {T01: doc(TASK, 3), "inbox/task-notes.jsonl": NOTES, "inbox/relays.jsonl": RELAYS}, [T01], dry=True),
    case("stale-no-store", "stale_tasks", {}, [T01]),
    case("stale-batched-alert", "stale_tasks", ITEMS, [T01]),
    case("stale-shadow-reads-only", "stale_tasks", ITEMS, [T01], dry=True),
    case("stale-dashboard-root-env", "stale_tasks",
         {"other-store/items/T02.json": ITEMS[f"{STORE}/items/T02.json"]}, [], {"DASHBOARD_ROOT": "{tmp}/other-store"}),
    # A list `goal` is left out: its TypeError text differs between Python releases.
    case("stale-unreadable-doc", "stale_tasks", {T01: "not json"}, [T01]),
]


def sub(v, tmp):
    return v.replace("{tmp}", tmp)


def unsub(v, tmp):
    return v.replace(tmp, "{tmp}") if isinstance(v, str) else v


def run(c, runner):
    tmp = tempfile.mkdtemp()
    try:
        os.symlink(SRC, os.path.join(tmp, "scripts"))
        for rel, text in c["files"].items():
            p = os.path.join(tmp, rel)
            os.makedirs(os.path.dirname(p), exist_ok=True)
            with open(p, "w", encoding="utf-8") as f:
                f.write(sub(text, tmp))
        os.makedirs(os.path.join(tmp, "inbox"), exist_ok=True)
        out = os.path.join(tmp, "result.json")
        env = {"PATH": PATH, **{k: sub(v, tmp) for k, v in c["env"].items()}}
        p = subprocess.run([sys.executable, "-I", "-B", "-X", "utf8", runner, os.path.join(tmp, "scripts"), c["step"],
                            repr(c["now"]), "1" if c["dry"] else "0", out],
                           capture_output=True, text=True, env=env, cwd=tmp, timeout=120)
        if p.returncode != 0:
            raise SystemExit(f"{c['name']}: runner failed: {p.stderr}")
        with open(out, encoding="utf-8") as f:
            got = json.load(f)
        after = {}
        for rel in c["watch"]:
            path = os.path.join(tmp, rel)
            after[rel] = unsub(open(path, encoding="utf-8").read(), tmp) if os.path.exists(path) else None
        rec = dict(c)
        rec["alerts"] = json.loads(unsub(json.dumps(got["alerts"], ensure_ascii=False), tmp))
        rec["logged"] = [unsub(line, tmp) for line in got["logged"]]
        rec["after"] = after
        if tmp in json.dumps(rec, ensure_ascii=False) or SRC in json.dumps(rec, ensure_ascii=False):
            raise SystemExit(f"{c['name']}: a temp dir leaked into the record")
        return rec
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


def main():
    work = tempfile.mkdtemp()
    try:
        runner = os.path.join(work, "runner.py")
        with open(runner, "w", encoding="utf-8") as f:
            f.write(RUNNER)
        cases = [run(c, runner) for c in CASES]
    finally:
        shutil.rmtree(work, ignore_errors=True)
    print(json.dumps({"source": SOURCE, "path": PATH, "cases": cases}, indent=1, ensure_ascii=False))


main()
