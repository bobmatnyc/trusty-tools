"""Records the meta_il goldens for tests/metail_parity.rs (#12294 W3e-3).

Run: python3 -I gen.py <architect checkout> <freeze sha> > golden.json
Exports scripts/ at the freeze commit (freeze_source.py) and, per case, runs a sequence of meta_il calls
(ensure, update, tasks) in one fresh interpreter on a synthetic world written as <W>, the ledger project at
<W>/il. The runner pins the clock: `datg_store.now_iso()` and `meta_il.time.time()` read EPOCH. Each op records
its result, or the exception class and its first argument, and every file under <W> afterwards. The environment
is empty but PATH, so no DATG_SESSION or TMUX_PANE picks a per-PM directory. Every id and title is made up.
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
RAN = ["meta_il.py", "datg_store.py", "ids36.py", "meta_registry.py"]

EPOCH = 1_792_216_830.75   # 2026-10-17T06:00:30.75Z

RUNNER = r'''
import json, os, sys, time as _time
src, epoch, w, ops = sys.argv[1], float(sys.argv[2]), sys.argv[3], json.loads(sys.argv[4])
sys.path.insert(0, src)
import meta_il, datg_store
from datetime import datetime, timezone
datg_store.now_iso = lambda: datetime.fromtimestamp(epoch, timezone.utc).strftime("%Y-%m-%dT%H:%MZ")
class T:
    @staticmethod
    def time():
        return epoch
meta_il.time = T
project = os.path.join(w, "il")
def walk():
    out = {}
    for d, _, files in os.walk(w):
        for f in files:
            p = os.path.join(d, f)
            with open(p, encoding="utf-8") as fh:
                out[os.path.relpath(p, w)] = fh.read()
    return out
res = []
for op in ops:
    try:
        if op["op"] == "ensure":
            r = meta_il.ensure(project, op["entries"], op["now"])
        elif op["op"] == "update":
            r = meta_il.update(project, op["eid"], **dict(op["fields"]))
        else:
            r = [[k, v] for k, v in meta_il.tasks(project).items()]
        out = {"result": r}
    except Exception as e:  # noqa: BLE001 - the golden records the exception
        out = {"error": type(e).__name__, "message": str(e.args[0]) if e.args else ""}
    out["files"] = walk()
    res.append(out)
json.dump(res, sys.stdout, ensure_ascii=False)
'''


def job(jid, title=None, owner="architect", cron="0 6 * * *", every=None, max_age=30, kind="stamp"):
    sched = {"every": every} if every else {"cron": cron}
    return {"id": jid, "title": title or f"Job {jid}", "owner": owner, "schedule": sched, "enabled": True,
            "check": {"artifact": {"type": kind, "max_age_h": max_age}, "runner": "skill x"}}


NOW = "2026-10-17T06:00Z"
STATE = ".trusty-mpm/datg/state.json"
EXISTING = {"code": "sys", "v": 7, "config": {"block_after": "2026-10-12T13:30Z", "wip_cap": 999},
            "goals": [{"id": "sys-G01", "rank": 999, "title": "System maintenance", "system": True, "finish": "standing",
                       "status": "active", "maps": ""}],
            "items": [], "tasks": [{"id": "sys-T04", "goal": "sys-G01", "title": "M01 old title", "status": "open",
                                    "to": "pm:tm-old", "meta": "M01", "every": "cron 0 5 * * *", "misses": 2,
                                    "last_ok": "2026-10-16T05:00:00Z"},
                                   {"id": "sys-T03", "goal": "sys-G01", "title": "no meta", "status": "open"}],
            "next": {"G": "02", "D": "01", "A": "01", "T": "05"}, "session": {"by": "architect"}}
ARCHIVE = "".join(json.dumps(r) + "\n" for r in [{"id": "sys-T01", "cv": 6}, {"id": "sys-T02", "cv": 9},
                                                   {"id": "sys-T00"}])

CASES = [
    ("fresh", {}, [
        {"op": "tasks"},
        {"op": "ensure", "now": NOW, "entries": [job("M01"), job("M02", every="6h", owner="pm:tm-widget", max_age=7.5)]},
        {"op": "tasks"},
        {"op": "update", "eid": "M01", "fields": [["next_due", "2026-10-18T06:00:00Z"],
                                                  ["last_triggered", "2026-10-17T06:00:00Z"]]},
        {"op": "update", "eid": "M02", "fields": [["misses", 3], ["alerted", True], ["pending", {"since": NOW}]]},
        {"op": "tasks"},
    ]),
    ("refresh", {}, [
        {"op": "ensure", "now": NOW, "entries": [job("M01"), job("M02")]},
        {"op": "ensure", "now": "2026-10-18T06:00Z",
         "entries": [job("M01", title="Renamed job", owner="pm:tm-new", every="1d"), job("M03")]},
        {"op": "tasks"},
    ]),
    ("existing-ledger", {STATE: json.dumps(EXISTING)}, [
        {"op": "ensure", "now": NOW, "entries": [job("M01"), job("M04")]},
        {"op": "tasks"},
    ]),
    ("no-session-object", {STATE: json.dumps(dict(EXISTING, session=None) | {"v": 1})}, [
        {"op": "update", "eid": "M01", "fields": [["misses", 0]]},
    ]),
    ("duplicate-entry", {}, [
        {"op": "ensure", "now": NOW, "entries": [job("M01"), job("M01", title="Twin")]},
        {"op": "tasks"},
    ]),
    ("long-title", {}, [
        {"op": "ensure", "now": NOW, "entries": [job("M07", title="café " * 40)]},
    ]),
    ("bad-field", {}, [
        {"op": "ensure", "now": NOW, "entries": [job("M01")]},
        {"op": "update", "eid": "M01", "fields": [["colour", "blue"], ["misses", 1], ["alpha", 2]]},
        {"op": "update", "eid": "M99", "fields": [["next_due", "x"]]},
    ]),
    ("corrupt", {STATE: "{not json"}, [
        {"op": "ensure", "now": NOW, "entries": [job("M01")]},
        {"op": "tasks"},
        {"op": "update", "eid": "M01", "fields": [["misses", 1]]},
    ]),
    ("bad-shape", {STATE: json.dumps({"code": "sys", "v": "7"})}, [
        {"op": "ensure", "now": NOW, "entries": [job("M01")]},
    ]),
    ("missing-key", {}, [
        {"op": "ensure", "now": NOW, "entries": [{"id": "M05", "title": "no check", "owner": "architect",
                                                    "schedule": {"cron": "0 6 * * *"}}]},
        {"op": "ensure", "now": NOW, "entries": [{"id": "M06", "title": "no schedule", "owner": "architect",
                                                    "check": {"artifact": {"max_age_h": 1}}}]},
    ]),
    ("update-missing-ledger", {}, [
        {"op": "update", "eid": "M01", "fields": [["misses", 1]]},
    ]),
    ("archive-reconcile", {STATE: json.dumps(EXISTING), ".trusty-mpm/datg/archive.jsonl": ARCHIVE}, [
        {"op": "ensure", "now": NOW, "entries": [job("M01")]},
    ]),
    # #12294: the freeze's fifth artifact type; meta_il carries it like any other (no path, no type check).
    ("ids-headroom-artifact", {}, [
        {"op": "ensure", "now": NOW, "entries": [job("M09", kind="ids_headroom", max_age=24)]},
        {"op": "tasks"},
    ]),
]


def walk(w):
    out = {}
    for d, _, files in os.walk(w):
        for f in files:
            p = os.path.join(d, f)
            with open(p, encoding="utf-8") as fh:
                out[os.path.relpath(p, w)] = fh.read()
    return out


def main():
    cases = []
    for name, files, ops in CASES:
        w = os.path.realpath(tempfile.mkdtemp())
        for rel, text in files.items():
            p = os.path.join(w, "il", rel)
            os.makedirs(os.path.dirname(p), exist_ok=True)
            with open(p, "w", encoding="utf-8") as f:
                f.write(text)
        start = walk(w)
        p = subprocess.run([sys.executable, "-I", "-c", RUNNER, SRC, repr(EPOCH), w, json.dumps(ops)],
                           capture_output=True, text=True, env={"PATH": "/usr/bin:/bin"}, cwd=w)
        if p.returncode != 0:
            sys.exit(f"{name}: {p.stderr}")
        runs = json.loads(p.stdout)
        for r in runs:
            r["files"] = {k: v.replace(w, "<W>") for k, v in r["files"].items()}
        cases.append({"name": name, "files": start, "ops": ops, "runs": runs})
        shutil.rmtree(w)
    source = freeze_source.source(CHECKOUT, FREEZE, RAN, SRC)
    json.dump({"source": source, "epoch": EPOCH, "cases": cases}, sys.stdout, indent=1, ensure_ascii=False)
    sys.stdout.write("\n")


main()
