"""Records the il-archive goldens for tests/ilarchive_parity.rs (#12294 W3e-2).

Run: python3 -I gen.py <architect checkout> <freeze sha> > golden.json
Exports scripts/ at the freeze commit (freeze_source.py) and runs the frozen il-archive.py through a small
runner that pins `datetime.now` (il-archive, dashboard_store and dashboard_derive) to NOW, on synthetic worlds
under one temp dir written as <W>: a dashboard store (built with the frozen dashboard_store.Store), a per-PM
ledger (state.json, archive.jsonl), local/projects palace lines, an Architect config, and a stand-in for
`trusty-memory` (IL_ARCHIVE_MEMORY_CMD) that logs its argv to <W>/mem.log and fails while <W>/mem.fail exists.
Each case records the files it starts from, its environment, and per run the argv, stdout, stderr, exit code
and every file under <W> after the run. Every id, session, project, palace and title is made up.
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
sys.path.insert(0, SRC)
import dashboard_store as ds  # noqa: E402

NOW = "2026-10-17T06:00:00+00:00"
# Run in the runner's process, not this one: il-archive.py and what it imports.
RAN = ["il-archive.py", "datg.py", "dashboard_derive.py", "dashboard_store.py", "architect_config.py",
       "dashboard_jsonl.py", "dashboard_schema.py", "ids36.py", "il_remind.py", "task_tag.py"]
OLD_CLOCK = lambda: "2026-10-05T00:00:00Z"  # noqa: E731  the store's clock while the world is built

RUNNER = r'''
import importlib.util, sys
from datetime import datetime as _dt
src, now = sys.argv[1], sys.argv[2]
sys.path.insert(0, src)
class FixedDT(_dt):
    @classmethod
    def now(cls, tz=None):
        return cls.fromisoformat(now)
import dashboard_store, dashboard_derive
dashboard_store.datetime = FixedDT
dashboard_derive.datetime = FixedDT
spec = importlib.util.spec_from_file_location("il_archive", src + "/il-archive.py")
mod = importlib.util.module_from_spec(spec)
spec.loader.exec_module(mod)
mod.datetime = FixedDT
sys.argv = ["il-archive.py"] + sys.argv[3:]
sys.exit(mod.main(sys.argv[1:]))
'''

MEM = """if [ -f <W>/mem.fail ]; then echo "palace refused" >&2; exit 3; fi
printf '%s\\n' "ARGV" "$@" "END" >> <W>/mem.log
echo "drawer-7f"
"""

STATE = {"code": "px", "v": 3, "next": {"T": 4}, "goals": [], "items": [], "tasks": [], "session": {}}


def arch(kind, closed_at, item, cv=2):
    rec = {"kind": kind, "closed_at": closed_at, "cv": cv, "item": item}
    if kind is None:
        del rec["kind"]
    return json.dumps(rec, separators=(",", ":"))


ARCHIVE = "\n".join([
    arch("item", "2026-10-01T10:00Z", {"id": "px-D01", "title": "Pick a colour", "answer": "blue", "outcome": "done"}),
    arch("item", "2026-10-16T10:00Z", {"id": "px-D02", "title": "Too recent", "answer": "x"}),
    "not json at all",
    arch("task", "2026-10-02T08:30Z", {"id": "px-T03", "title": "Fix   the\n  widget\tloop", "outcome": "merged"}),
    arch("item", "2026-10-01T10:00Z", {"title": "no id here"}),
    arch("item", "2026-10-01T10:00Z", {"id": "px-D09", "title": "never landed"}, cv=9),
    arch("item", "2026-10-01", {"id": "px-D05", "title": "bad closed_at"}),
    arch(None, "2026-10-03T00:00Z", {"id": "px-D06", "title": "no kind", "answer": "café"}),
]) + "\n"

ITEMS = [
    ("A01", {"status": "done", "done_at": "2026-10-01T00:00:00Z", "session": "tm-architect", "title": "Ship the widget",
             "answer": "yes", "outcome": "shipped", "created": "2026-09-20T09:00:00Z"}),
    ("A02", {"status": "cancelled", "cancelled_at": "2026-10-02T00:00:00Z", "session": "tm-proj-01",
             "title": "Drop the  old\nflag", "created": "2026-09-21T09:00:00Z"}),
    ("A03", {"status": "done", "done_at": "2026-10-01T00:00:00Z", "depends_on": ["A05"], "title": "Waits on A05",
             "session": "tm-architect", "created": "2026-09-22T09:00:00Z"}),
    ("A04", {"status": "done", "done_at": "2026-10-16T00:00:00Z", "title": "Too recent", "created": "2026-10-15"}),
    ("A05", {"status": "open", "title": "Still open", "created": "2026-09-23T09:00:00Z"}),
    ("A06", {"status": "wont_do", "wont_do": {"at": "2026-10-03T00:00:00Z", "why": "n/a"}, "session": "tm-other-02",
             "title": "Not doing it", "created": "2026-09-24T09:00:00Z"}),
    ("A07", {"status": "done", "done_at": "2026-10-04T00:00:00Z", "depends_on": "A99", "title": "Gone dep",
             "created": "2026-09-25T09:00:00Z"}),
]


def walk(root):
    out = {}
    for d, _, files in os.walk(root):
        for f in files:
            p = os.path.join(d, f)
            with open(p, encoding="utf-8") as fh:
                out[os.path.relpath(p, root)] = fh.read()
    return out


def world(w, extra=None, store=True, config='{"memory_palace": "pal-home"}'):
    """Writes one world under <W> = w; returns nothing (the files are walked after)."""
    files = {
        "mem.sh": MEM,
        "projects/proj.md": "# proj\n\n- trusty-memory palace: pal-proj\n",
        "projects/none.md": "- trusty-memory palace: none\n",
        "proj/.trusty-mpm/datg/state.json": json.dumps(STATE, separators=(",", ":")) + "\n",
        "proj/.trusty-mpm/datg/archive.jsonl": ARCHIVE,
        "proj/.trusty-mpm/datg/log.jsonl": '{"t":"2026-10-01T09:00Z","id":"px-D01","ev":"open"}\n',
    }
    if config is not None:
        files["architect.json"] = config
    files.update(extra or {})
    for rel, text in files.items():
        if text is None:
            continue
        p = os.path.join(w, rel)
        os.makedirs(os.path.dirname(p), exist_ok=True)
        with open(p, "w", encoding="utf-8") as f:
            f.write(text.replace("<W>", w))
    if store:
        s = ds.Store(os.path.join(w, "oq"), clock=OLD_CLOCK)
        for i, data in ITEMS:
            s.set("items", i, data)


ENV = {"PATH": "/usr/bin:/bin", "HOME": "<W>", "DASHBOARD_ROOT": "<W>/oq",
       "ARCHITECT_CONFIG": "<W>/architect.json", "IL_ARCHIVE_MEMORY_CMD": "/bin/sh <W>/mem.sh"}
PD = ["--projects-dir", "<W>/projects"]
LEDGER = ["pm-ledger", "prune", "--project", "<W>/proj"]

CASES = [
    ("pm-ledger-archives-old-lines", {}, {}, [PD + LEDGER, PD + LEDGER]),
    ("pm-ledger-dry-run", {}, {}, [PD + LEDGER + ["--dry-run"]]),
    ("pm-ledger-days-30-picks-none", {}, {}, [PD + LEDGER + ["--days", "30"]]),
    ("pm-ledger-no-palace-keeps-all", {"projects/proj.md": "# proj\n"}, {}, [PD + LEDGER]),
    ("pm-ledger-palace-none-keeps-all", {"projects/proj.md": "- trusty-memory palace: none\n"}, {}, [PD + LEDGER]),
    ("pm-ledger-memory-fails", {"mem.fail": ""}, {}, [PD + LEDGER]),
    ("pm-ledger-state-missing", {"proj/.trusty-mpm/datg/state.json": None}, {}, [PD + LEDGER]),
    ("pm-ledger-state-malformed", {"proj/.trusty-mpm/datg/state.json": "{\"code\": 1}"}, {}, [PD + LEDGER]),
    ("pm-ledger-no-archive", {"proj/.trusty-mpm/datg/archive.jsonl": None}, {}, [PD + LEDGER]),
    ("pm-ledger-state-dir-env",
     {"proj/.trusty-mpm/datg/state.json": None, "proj/.trusty-mpm/datg/archive.jsonl": None,
      "proj/.trusty-mpm/datg/tm-p1/state.json": json.dumps(STATE, separators=(",", ":")) + "\n",
      "proj/.trusty-mpm/datg/tm-p1/archive.jsonl": ARCHIVE},
     {"DATG_STATE_DIR": "<W>/proj/.trusty-mpm/datg/tm-p1"}, [PD + LEDGER]),
    ("dashboard-prune", {}, {}, [PD + ["dashboard", "prune"], PD + ["dashboard", "prune"]]),
    ("dashboard-prune-dry-run", {}, {}, [PD + ["dashboard", "prune", "--dry-run"]]),
    ("dashboard-prune-days-20", {}, {}, [PD + ["dashboard", "prune", "--days", "20"]]),
    ("dashboard-prune-memory-fails", {"mem.fail": ""}, {}, [PD + ["dashboard", "prune"]]),
    ("dashboard-prune-env-palace", {}, {"ARCHITECT_MEMORY_PALACE": "pal-env", "ARCHITECT_SESSION": "tm-proj-01"},
     [PD + ["dashboard", "prune"]]),
    ("dashboard-prune-no-config-file", {}, {}, [PD + ["dashboard", "prune"]], None),
    ("dashboard-bad-config", {"architect.json": '{"memory_palace": 5}'}, {}, [PD + ["dashboard", "prune"]]),
    ("dashboard-retire", {}, {}, [PD + ["dashboard", "retire", "--prefix", "A", "--keep-free", "1156"]]),
    ("dashboard-retire-none-needed", {}, {}, [PD + ["dashboard", "retire", "--prefix", "A"]]),
    ("dashboard-retire-dry-run", {}, {},
     [PD + ["dashboard", "retire", "--prefix", "A", "--keep-free", "1156", "--dry-run"]]),
    ("dashboard-empty-store", {}, {}, [PD + ["dashboard", "prune"]], "nostore"),
]

CLI = [[], ["-h"], ["dashboard"], ["dashboard", "-h"], ["dashboard", "retire"], ["dashboard", "prune", "--days", "x"],
       ["pm-ledger", "prune"], ["pm-ledger", "prune", "-h"], ["bogus"], ["dashboard", "prune", "extra"],
       ["pm-ledger", "prune", "--project", "p", "--dry-run", "--zzz"], ["dashboard", "retire", "--prefix", "A",
                                                                         "--keep-free", "1.5"],
       ["dashboard", "prune", "-h"], ["dashboard", "retire", "-h"], ["pm-ledger"], ["pm-ledger", "-h"],
       ["--root"], ["dashboard", "bogus"], ["--zzz", "dashboard", "prune"]]


def run(w, env, argv):
    e = {k: v.replace("<W>", w) for k, v in env.items()}
    p = subprocess.run([sys.executable, "-I", "-c", RUNNER, SRC, NOW, *[a.replace("<W>", w) for a in argv]],
                       capture_output=True, text=True, env=e, cwd=w)
    scrub = lambda s: s.replace(w, "<W>")  # noqa: E731
    return {"args": argv, "stdout": scrub(p.stdout), "stderr": scrub(p.stderr), "code": p.returncode,
            "files": {k: scrub(v) for k, v in walk(w).items()}}


def main():
    cases = []
    for c in CASES:
        name, extra, env_extra, runs = c[:4]
        flag = c[4] if len(c) > 4 else "config"
        w = os.path.realpath(tempfile.mkdtemp())
        world(w, extra, store=(flag != "nostore"), config=(None if flag is None else '{"memory_palace": "pal-home"}'))
        if "architect.json" in extra:
            with open(os.path.join(w, "architect.json"), "w") as f:
                f.write(extra["architect.json"])
        env = dict(ENV, **env_extra)
        start = {k: v.replace(w, "<W>") for k, v in walk(w).items()}
        cases.append({"name": name, "env": env, "files": start, "runs": [run(w, env, a) for a in runs]})
        shutil.rmtree(w)
    w = os.path.realpath(tempfile.mkdtemp())
    cli = []
    for argv in CLI:
        r = run(w, ENV, argv)
        del r["files"]
        cli.append(r)
    shutil.rmtree(w)
    source = freeze_source.source(CHECKOUT, FREEZE, RAN, SRC)
    json.dump({"source": source, "now": NOW, "cases": cases, "cli": cli}, sys.stdout, indent=1, ensure_ascii=False)
    sys.stdout.write("\n")


main()
