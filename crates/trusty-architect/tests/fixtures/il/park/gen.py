"""Records the park-verb goldens for tests/il_park_parity.rs (#12294, PR B "il park").

Run: python3 -I gen.py <architect checkout> <freeze sha> > golden.json
Exports scripts/ at the freeze commit (freeze_source.py). Per case it writes a synthetic ledger under <W>/p and
runs a sequence of `datg.py --project <W>/p <verb> ...` calls, each in a fresh interpreter (one process per call,
as the CLI runs). The runner pins the clock: `time.time()` reads EPOCH and `datg.now_iso()` formats it. A call
marked `crash` replaces that datg function with one that raises, the way a killed process stops there; the
golden records only the files it left. Every call records stdout, stderr and the exit code with <W> for the
world, and every file under <W> afterwards. The environment is empty but PATH, so no DATG_SESSION or TMUX_PANE
picks a per-PM directory. Every id, title and note is made up.
"""
import json
import os
import shutil
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(os.path.dirname(HERE)))
import freeze_source  # noqa: E402

CHECKOUT, FREEZE = sys.argv[1], sys.argv[2]
SRC = freeze_source.extract(CHECKOUT, FREEZE)
RAN = ["datg.py", "datg_store.py", "ids36.py", "il_remind.py", "msg_limits.py", "task_tag.py"]

EPOCH = 1_792_216_830   # 2026-10-17T06:00:30Z

RUNNER = r'''
import contextlib, io, json, sys, time
src, epoch, argv, crash = sys.argv[1], float(sys.argv[2]), json.loads(sys.argv[3]), sys.argv[4]
sys.path.insert(0, src)
time.time = lambda: epoch
import datg
from datetime import datetime, timezone
datg.now_iso = lambda: datetime.fromtimestamp(epoch, timezone.utc).strftime("%Y-%m-%dT%H:%MZ")
class Crash(BaseException):
    pass
if crash:
    def stop(*a, **k):
        raise Crash(crash)
    setattr(datg, crash, stop)
out, err = io.StringIO(), io.StringIO()
res = {}
with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
    try:
        res["code"] = datg.main(argv)
    except Crash:
        res["crash"] = crash
res["stdout"], res["stderr"] = out.getvalue(), err.getvalue()
sys.__stdout__.write(json.dumps(res, ensure_ascii=False))
'''

DATG = "p/.trusty-mpm/datg/"


def dump(o):
    return json.dumps(o, separators=(",", ":"), ensure_ascii=False) + "\n"


def rem(n, state):
    return {"n": n, "at": "2026-10-20T09:00Z", "every": None, "note": f"synthetic ping {n}", "state": state}


def task(n, status, **kw):
    t = {"id": f"zq-T{n}", "goal": "zq-G01", "title": f"Synthetic tâsk {n}", "status": status, "to": "",
         "outcome": "", "created": "2026-10-01T08:00Z", "done_when": "the widget renders"}
    t.update(kw)
    return t


T = {
    "01": task("01", "open"),
    "02": task("02", "parked", priority=3),
    "03": task("03", "parked", reminders=[rem(1, "pending")]),
    "04": task("04", "parked", reminders=[rem(1, "done")]),
    "05": task("05", "running", priority=2),
    "06": task("06", "parked", overflow=True),
    "08": task("08", "parked"),
}


def state(tasks, **kw):
    st = {"code": "zq", "v": 12, "config": {"block_after": "2026-10-12T13:30Z"},
          "goals": [{"id": "zq-G01", "rank": 1, "title": "Ship the widget", "finish": "", "status": "active", "maps": ""}],
          "items": [{"id": "zq-D01", "kind": "question", "status": "open", "goal": "zq-G01", "title": "Which colour?",
                     "opts": [], "answer": "", "outcome": "", "esc": None}],
          "tasks": [T[n] if isinstance(n, str) else n for n in tasks],
          "next": {"G": "02", "D": "02", "A": "01", "T": "07"}, "session": {"by": "pm"}}
    st.update(kw)
    return st


def parked(tasks):
    return dump({"v": 1, "tasks": [T[n] if isinstance(n, str) else n for n in tasks]})


LOG = dump({"t": "2026-10-16T08:00Z", "id": "zq-init", "ev": "open", "note": "init"})
BASE = ["01", "02", "03", "04", "05", "06"]


def world(tasks=BASE, side=None, **kw):
    files = {DATG + "state.json": dump(state(tasks, **kw)), DATG + "log.jsonl": LOG}
    if side is not None:
        files[DATG + "parked.json"] = side
    return files


ADD = ["add", "T", "--title", "Fresh synthetic task", "--goal", "zq-G01", "--done-when", "it ships"]
STALE_02 = dict(T["02"], title="An older copy")
OPEN_09 = task("09", "open")
NOT_A_TASK = {"id": "zq-G01", "title": "Not the goal", "status": "parked"}


def corrupt(name, text, decoder=False):
    return (name, world(side=text), [["park-archive"], ["park-restore", "zq-T08"], ADD], decoder)


CASES = [
    ("archive-all", world(), [["park-archive", "--dry-run"], ["park-archive"], ["park-archive"],
                              ["park-restore", "zq-T02"], ["park-archive", "--id", "zq-T02"]], False),
    ("archive-ids", world(), [["park-archive", "--id", "zq-T04", "--id", "zq-T02", "--id", "zq-T04", "--dry-run"],
                              ["park-archive", "--id", "zq-T04", "--id", "zq-T02", "--id", "zq-T04"],
                              ["park-archive", "--id", "zq-T06"]], False),
    ("archive-refused", world(), [["park-archive", "--id", "zq-T99"], ["park-archive", "--id", "zq-T02", "--id", "zq-T01"],
                                  ["park-archive", "--id", "zq-T03"], ["park-archive", "--id", "bogus"],
                                  ["park-archive", "--id", "zq-D01"]], False),
    ("archive-empty", world(["01", "05"]), [["park-archive"], ["park-archive", "--dry-run"],
                                            ["park-restore", "zq-T02"]], False),
    ("archive-only-reminded", world(["01", "03"]), [["park-archive"], ["park-archive", "--dry-run"]], False),
    ("archive-merge", world(side=parked([STALE_02, "08"])), [["park-archive", "--id", "zq-T02"], ["park-archive"]], False),
    ("restore", world(["01", "03", "04", "05", "06"], side=parked(["02", "08"])),
     [["park-restore", "zq-T08"], ["park-restore", "zq-T08"], ["park-restore", "zq-T77"], ["park-restore", "zq-T02"]],
     False),
    ("restore-collision", world(["01", task("08", "open")], side=parked(["08", NOT_A_TASK])),
     [["park-restore", "zq-T08"], ["park-restore", "zq-G01"]], False),
    ("restore-wip-cap", world(["01"], side=parked(["06", OPEN_09]),
                              config={"block_after": "2026-10-12T13:30Z", "wip_cap": 1}),
     [["park-restore", "zq-T06"], ["park-restore", "zq-T09"]], False),
    ("reserved-ids", world(side=parked([task("07", "parked"), "08", {"id": "zq-G02", "title": "x", "status": "parked"}])),
     [ADD, ADD[:-2] + ["--done-when", "x", "--id", "zq-T08"], ["add", "G", "--title", "Second synthetic goal"],
      ["add", "T", "--title", "Goal-less synthetic task", "--done-when", "x"]], False),
    corrupt("corrupt-decoder", "{not json", decoder=True),
    corrupt("corrupt-no-tasks", dump({"v": 1})),
    corrupt("corrupt-list", dump([{"id": "zq-T07"}])),
    corrupt("corrupt-null", "null\n"),
    corrupt("corrupt-str", "\"zq-T07\"\n"),
    corrupt("corrupt-tasks-not-list", dump({"v": 1, "tasks": {"zq-T07": {}}})),
    corrupt("corrupt-entry-no-id", dump({"v": 1, "tasks": [{"title": "x"}, task("07", "parked")]})),
    corrupt("corrupt-empty-id", dump({"v": 1, "tasks": [task("07", "parked", id="")]})),
    ("crash-archive", world(), [["park-archive", "crash:commit"], ["park-archive"], ["park-archive"]], False),
    ("crash-archive-restore", world(), [["park-archive", "crash:commit"], ["park-restore", "zq-T02"],
                                        ["park-restore", "zq-T04"]], False),
    ("crash-restore", world(["01", "03", "05"], side=parked(["02", "04"])),
     [["park-restore", "zq-T02", "crash:_write_parked"], ["park-restore", "zq-T02"], ["park-restore", "zq-T02"]], False),
    ("crash-restore-archive", world(["01", "03", "05"], side=parked(["02", "04"])),
     [["park-restore", "zq-T02", "crash:_write_parked"], ["park-archive"]], False),
    ("crash-archive-diverged", world(), [["park-archive", "--id", "zq-T02", "crash:commit"],
                                         ["update", "zq-T02", "--status", "open"], ["park-archive"],
                                         ["park-restore", "zq-T02"]], False),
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
    for name, files, calls, decoder in CASES:
        w = os.path.realpath(tempfile.mkdtemp())
        for rel, text in files.items():
            p = os.path.join(w, rel)
            os.makedirs(os.path.dirname(p), exist_ok=True)
            with open(p, "w", encoding="utf-8") as f:
                f.write(text)
        start = walk(w)
        runs = []
        for call in calls:
            crash = next((c[len("crash:"):] for c in call if c.startswith("crash:")), "")
            argv = ["--project", os.path.join(w, "p")] + [c for c in call if not c.startswith("crash:")]
            p = subprocess.run([sys.executable, "-I", "-c", RUNNER, SRC, repr(EPOCH), json.dumps(argv), crash],
                               capture_output=True, text=True, env={"PATH": "/usr/bin:/bin"}, cwd=w)
            if p.returncode != 0:
                sys.exit(f"{name} {call}: {p.stderr}")
            r = json.loads(p.stdout)
            if crash:
                r = {"crash": r["crash"]}
            else:
                r = {k: (v.replace(w, "<W>") if isinstance(v, str) else v) for k, v in r.items()}
            r["files"] = {k: v.replace(w, "<W>") for k, v in walk(w).items()}
            runs.append(r)
        cases.append({"name": name, "decoder": decoder, "files": start,
                      "calls": [[c for c in call if not c.startswith("crash:")] for call in calls], "runs": runs})
        shutil.rmtree(w)
    source = freeze_source.source(CHECKOUT, FREEZE, RAN, SRC)
    json.dump({"source": source, "epoch": EPOCH, "cases": cases}, sys.stdout, indent=1, ensure_ascii=False)
    sys.stdout.write("\n")


main()
