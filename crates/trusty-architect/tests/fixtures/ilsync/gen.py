"""Records the il_dashboard_sync goldens for tests/ilsync_parity.rs (#12294 W3e-3).

Run: python3 -I gen.py <architect checkout> <freeze sha> > golden.json
Exports scripts/ at the freeze commit (freeze_source.py) and runs the frozen il_dashboard_sync.py through a small
runner on synthetic worlds under one temp dir written as <W>. The runner:
- pins `datetime.now` (il_dashboard_sync and task_steer) to NOW;
- points the script's checkout constants (ROOT, IL_PROJECT, NEEDS_PROPOSAL, MIRROR_LOG, IL_SCHEDULE) at <W>;
- swaps the two child scripts for shell stand-ins: `datg.py` -> <W>/datg.sh, `dashboard-db.py` -> <W>/db.sh. Each
  logs its argv (one line per argument) and DASHBOARD_ROOT to <W>/calls.log, then answers from the world's files
  (`show` cats the ledger file, `archive-show` greps archive.jsonl, `list items` cats <DASHBOARD_ROOT>/items.json,
  `create` numbers its items N1, N2, ...). A `<proj>/<verb>.fail` or `<W>/db-<verb>.fail` file fails that call;
  <W>/db.conflicts holds how many updates answer a version conflict (exit 3) first;
- passes the made-up ledger code PREFIX as the default of every `prefix` / `goal_prefix` parameter (PREFIXED), so
  `main` runs on it as the port runs with `Deps::prefix`; new_decision's literal default goal is written <DEFAULT_GOAL>;
- drops the task id from the --help description, the port's one intended departure (#12294); the recording also
  drops the id tag that ends the `--only` help (ID_TAG);
- replaces the identity values the port reads from config: the owner name in task_steer (the port's
  `owner_name`, here the made-up "Quinn") and PARKED_PROJECTS (the rig's `parked_projects`).
Each case records the files it starts from, its environment and per run the argv, stdout, stderr, exit code and
every file under <W> afterwards. The flock file the script creates under TMPDIR=<W>/tmp is named by a hash of
the store path; its name is written with <HASH> (<HASH:root> for a --root store). Every id, title, session, project and path is made up.
"""
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
import freeze_source  # noqa: E402

CHECKOUT, FREEZE = sys.argv[1], sys.argv[2]
SRC = freeze_source.extract(CHECKOUT, FREEZE)
# new_decision's literal default goal, which no `goal_prefix` changes; the goldens write it as <DEFAULT_GOAL>.
with open(os.path.join(SRC, "il_dashboard_sync.py"), encoding="utf-8") as _f:
    DEFAULT_GOAL = re.search(r'\(i\.get\("goal"\) or "([^"]+)"\)', _f.read()).group(1)
RAN = ["il_dashboard_sync.py", "datg.py", "il_remind.py", "task_steer.py", "task_reconcile.py", "pm_event.py",
       "owner_item_check.py"]

NOW = "2026-10-17T06:00:00+00:00"

# #12294: the worlds use a made-up ledger code; the runner passes it as every `prefix` / `goal_prefix` argument.
PREFIX = "zq-"
PREFIXED = ("plan_mirror", "plan", "plan_items", "plan_il_closes", "new_decision", "plan_reminders", "plan_progress",
            "plan_parking", "plan_priority", "new_item")

RUNNER = r'''
import importlib.util, inspect, os, re, subprocess, sys
from datetime import datetime as _dt
src, now, w, prefix, prefixed = sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4], sys.argv[5].split(",")
sys.path.insert(0, src)
class FixedDT(_dt):
    @classmethod
    def now(cls, tz=None):
        return cls.fromisoformat(now)
spec = importlib.util.spec_from_file_location("il_dashboard_sync", src + "/il_dashboard_sync.py")
mod = importlib.util.module_from_spec(spec)
spec.loader.exec_module(mod)
import task_steer
mod.datetime = FixedDT
task_steer.datetime = FixedDT
patched = []
for name, f in vars(mod).items():
    if inspect.isfunction(f) and f.__module__ == mod.__name__ and f.__defaults__:
        names = f.__code__.co_varnames[:f.__code__.co_argcount][-len(f.__defaults__):]
        if "prefix" in names or "goal_prefix" in names:
            f.__defaults__ = tuple(prefix if n in ("prefix", "goal_prefix") else d for n, d in zip(names, f.__defaults__))
            patched.append(name)
assert sorted(patched) == sorted(prefixed), patched
head, sep, rest = mod.__doc__.partition("\n")
short = re.sub(r" \([a-z][a-z0-9]*-[GDAT][0-9a-z]+\)(?=\.$)", "", head)
assert short != head, head
mod.__doc__ = short + sep + rest  # the one departure: no task id in --help
mod.ROOT = w
mod.IL_PROJECT = os.path.join(w, "local", "il")
mod.NEEDS_PROPOSAL = os.path.join(w, "inbox", "sweep-needs-proposal.json")
if hasattr(mod, "IL_SCHEDULE"):  # 2b2096bf06: the PM sweep's session file, under the checkout
    mod.IL_SCHEDULE = os.path.join(w, "local", "il-schedule.json")
mod.MIRROR_LOG = os.environ.get("IL_SYNC_LOG") or os.path.join(w, "local", "cache", "il-sync-overwrites.jsonl")
mod.PARKED_PROJECTS = {"acme/parked"}
STUB = {mod.DATG: ["/bin/sh", w + "/datg.sh"], mod.DB: ["/bin/sh", w + "/db.sh"]}
def run(cmd, env=None, timeout=None):  # 052219389e: `run` takes a timeout (close_task's bound)
    return subprocess.run(STUB[cmd[0]] + cmd[1:], capture_output=True, text=True, env=env, timeout=timeout)
mod.run = run
def steer_db(args, env=None, stdin=None):  # 2b2096bf06: task_steer sends the patch on stdin
    return subprocess.run(["/bin/sh", w + "/db.sh", "--actor", "task-steer", *args], capture_output=True, text=True,
                          timeout=60, env=env, input=stdin)
task_steer._db = steer_db
_pa, _ap = task_steer.plan_answers, task_steer.append; _owner = _pa([{"id": "x", "version": 1, "data": {"kind": "action", "task": "t", "answer": "a"}}])[0][3].split(" answered ", 1)[0]  # _owner: task_steer's own literal, from its output
task_steer.plan_answers = lambda items: [(a, b, c, t.replace(_owner + " answered", "Quinn answered", 1)) for a, b, c, t in _pa(items)]
task_steer.append = lambda ref, text, by="tm-architect", env=None, items=None: _ap(ref, text, "Quinn" if by == _owner else by, env, items)
sys.argv = ["il_dashboard_sync.py"] + sys.argv[6:]
sys.exit(mod.main(sys.argv[1:]))
'''

DATG = r'''W=<W>
{ echo "datg DASHBOARD_ROOT=${DASHBOARD_ROOT-unset}"; printf '%s\n' "$@"; echo END; } >> $W/calls.log
proj=$2; shift 2
sess=
if [ "$1" = "--session" ]; then sess=$2; shift 2; fi
verb=$1
if [ -f "$proj/$verb.fail" ]; then echo "warning: ledger is large" >&2; echo "datg: $verb refused é" >&2; exit 1; fi
case "$verb" in
show)
  if [ -n "$sess" ]; then cat "$proj/.trusty-mpm/datg/$sess/state.json"
  elif [ -f "$proj/il.json" ]; then cat "$proj/il.json"
  else cat "$proj/.trusty-mpm/datg/state.json"; fi ;;
archive-show) grep -F "\"id\": \"$2\"" "$proj/archive.jsonl" ;;
*) echo "ok" ;;
esac
'''

DB = r'''W=<W>
{ echo "db DASHBOARD_ROOT=${DASHBOARD_ROOT-unset}"; printf '%s\n' "$@"; echo END; } >> $W/calls.log
verb=
for a in "$@"; do case "$a" in list|create|update) verb=$a; break ;; esac; done
if [ -f "$W/db-$verb.fail" ]; then echo "warning: item has no task" >&2; echo "dashboard-db: invalid_argument: refused é" >&2; exit 1; fi
case "$verb" in
list) cat "$DASHBOARD_ROOT/items.json" ;;
create) n=$(cat "$W/db.n" 2>/dev/null || echo 0); n=$((n + 1)); echo "$n" > "$W/db.n"; echo "{\"id\": \"N$n\", \"version\": 1}" ;;
update)
  if [ -f "$W/db.conflicts" ]; then c=$(cat "$W/db.conflicts"); if [ "$c" -gt 0 ]; then echo $((c - 1)) > "$W/db.conflicts"; echo "dashboard-db: conflict: if_version is stale" >&2; exit 3; fi; fi
  echo '{"ok": true}' ;;
esac
'''


def dumps(v):
    return json.dumps(v, indent=1, ensure_ascii=False) + "\n"


GOALS = [{"id": "zq-G01", "title": "Keep the lights on", "rank": 1, "maps": "G01", "status": "active"},
         {"id": "zq-G02", "title": "Handle ad-hoc tasks", "rank": 5, "maps": "G02", "status": "active"},
         {"id": "zq-G03", "title": "Later things", "rank": 7, "maps": "G07", "status": "active"}]

TASKS = [
    {"id": "zq-T01", "goal": "zq-G01", "title": "Open with item", "status": "open", "pct": 40, "progress_note": "half built",
     "progress_at": "2026-10-17T05:00:00Z", "remaining": "review", "est_in": 200, "est_out": 1000, "act_in": 105,
     "act_out": 500, "act_models": "model-a 1k", "done_when": "tests pass"},
    {"id": "zq-T02", "goal": "zq-G02", "title": "New open task", "status": "open", "done_when": "it ships.",
     "reminders": [{"at": "2026-10-18T09:00Z", "note": "check in", "state": "pending", "n": 1, "every": "1d"}]},
    {"id": "zq-T03", "goal": "zq-G03", "title": "Over the cap", "status": "parked", "overflow": True},
    {"id": "zq-T04", "goal": "zq-G01", "title": "Closed one", "status": "done", "outcome": "shipped abc123"},
    {"id": "zq-T05", "goal": "zq-G01", "title": "Running with a legacy parked item", "status": "running", "priority": 2},
    {"id": "zq-T06", "goal": "zq-G01", "title": "Sync parked, now open", "status": "open"},
    {"id": "zq-T07", "goal": "zq-G01", "title": "Owner parked on the page", "status": "open"},
    {"id": "zq-T08", "goal": "zq-G03", "title": "Parked with an open item", "status": "parked"},
    {"id": "zq-T09", "goal": "zq-G01", "title": "Owner priority", "status": "open", "priority": 4},
    {"id": "zq-T0a", "goal": "zq-G09", "title": "Unmapped goal café", "status": "open", "pct": 12},
    {"id": "zq-T0b", "goal": "zq-G01", "title": "Done with no outcome", "status": "done"},
    {"id": "px-T01", "goal": "zq-G01", "title": "Another ledger", "status": "open"},
]

ITEMS_IL = [
    {"id": "zq-D01", "kind": "question", "status": "open", "goal": "zq-G01", "title": "Pick a widget colour",
     "opts": [{"l": "red", "rec": False}, {"l": "blue*|green", "rec": False}]},
    {"id": "zq-D02", "kind": "question", "status": "open", "goal": "zq-G03", "title": "Hand-made twin"},
    {"id": "zq-D03", "kind": "question", "status": "open", "goal": "zq-G01", "title": "Linked one", "dash": "D50"},
    {"id": "zq-A01", "kind": "action", "status": "open", "goal": "zq-G02", "title": "Rotate the test key", "task": "zq-T01"},
    {"id": "zq-D04", "kind": "question", "status": "done", "goal": "zq-G01", "title": "Finished ask", "outcome": "went with blue"},
    {"id": "zq-D05", "kind": "question", "status": "open", "goal": "", "title": "Selftest canary probe", "opts": ["only"]},
    {"id": "zq-D06", "kind": "question", "status": "open", "goal": "zq-G09", "title": "Recently closed twin"},
    {"id": "zq-A02", "kind": "action", "status": "open", "goal": "zq-G01", "title": "Done on the page", "dash": "B51"},
    {"id": "zq-D07", "kind": "question", "status": "open", "goal": "zq-G02,zq-G01", "title": "A longer ask " + "x" * 130},
]

IL = {"code": "zq", "v": 9, "next": {}, "goals": GOALS, "items": ITEMS_IL, "tasks": TASKS, "session": {}}

ARCHIVE = "".join(json.dumps(r) + "\n" for r in [
    {"kind": "task", "cv": 3, "item": {"id": "zq-T0c", "status": "done", "outcome": "archived done"}},
    {"kind": "item", "cv": 4, "item": {"id": "zq-D08", "status": "done", "outcome": "archived answer"}},
    {"kind": "item", "cv": 4, "item": {"id": "zq-T0e", "status": "done", "outcome": "wrong kind"}},
])


def it(i, v=1, **data):
    return {"id": i, "version": v, "data": data}


SPARK = {"until": None, "choice": "indefinite", "reason": "", "at": "2026-10-10T00:00:00Z", "by": "il-sync"}
OPARK = {"until": "2026-11-01", "choice": "until", "reason": "later", "at": "2026-10-10T00:00:00Z", "by": "Quinn"}

DASH = [
    it("T10", 3, kind="task", il="zq-T01", status="open", progress={"pct": 5}, progress_at="2026-10-17T04:00:00Z",
       priority=2, tokens={"est_in": 1}, remaining="old note", title="Open with item"),
    it("T11", kind="task", il="zq-T04", status="open", title="Closed one"),
    it("T12", kind="task", task="zq-T0c", status="running", title="Archived"),
    it("T13", kind="task", il="zq-T0d", status="open", title="Unknown task " + "y" * 80),
    it("T14", kind="task", status="open", title="No link at all"),
    it("T15", 2, kind="task", il="zq-T05", status="parked", priority=5),
    it("T16", kind="task", il="zq-T06", status="open", parked=SPARK, priority=2,
       reminder={"at": "2026-10-10T00:00Z", "note": "stale", "state": "pending", "n": 1}),
    it("T17", kind="task", il="zq-T07", status="open", parked=OPARK, priority=2),
    it("T18", kind="task", il="zq-T08", status="open", priority=5),
    it("T19", kind="task", il="zq-T09", status="open", priority=1, priority_by="owner"),
    it("T20", kind="task", il="zq-T0b", status="open"),
    it("T21", kind="task", il="zq-T0a", status="done"),
    it("T22", kind="task", il="zq-T0e", status="open"),
    it("D40", kind="decision", status="open", title="Hand-made twin"),
    it("D41", kind="decision", il="zq-D04", status="open", title="Finished ask"),
    it("D42", kind="decision", status="done", title="Recently closed twin", done_at="2026-10-16T20:00:00Z"),
    it("D43", kind="decision", il="zq-D08", status="open", title="Archived ask"),
    it("D44", 4, kind="decision", status="answered", task="zq-T01", answer=" Use the blue one ", title="Colour"),
    it("D45", kind="decision", status="answered", task="zq-T01", answer="old", steer_logged_at="2026-10-01T00:00:00Z"),
    it("D46", kind="question", status="answered", task="zq-T77", answered_at="2026-10-16T00:00:00Z"),
    it("D50", kind="decision", il="zq-D03", status="answered", answer="go blue", title="Linked one"),
    it("B51", kind="action", status="done", outcome="did it", title="Done on the page"),
]


def pm_state(code, items):
    return {"code": code, "v": 1, "next": {}, "goals": [], "items": items, "tasks": [], "session": {}}


def q(i, title, **kw):
    return dict({"id": i, "kind": "question", "status": "open", "title": title}, **kw)


OPTS = [{"l": "keep", "rec": False}, {"l": "drop*|defer", "rec": False}]
ALPHA = pm_state("al", [
    q("al-D01", "Escalated ask", esc="architect", task="al-T01", opts=OPTS, text="the long proposal é"),
    q("al-D02", "Old ask", esc=None, opts=["one", "two"], why="  because  "),
    q("al-D03", "Young ask", esc=None, opts=["one"]),
    dict(q("al-A01", "Rotate a key", esc=None), kind="action"),
    q("al-D04", "No options yet", esc="architect"),
    q("al-D05", "Answered already", esc="architect", answer="yes", opts=["a"]),
    q("al-D06", "Linked already", esc="architect", opts=["a"]),
    q("al-D07", "Cited already", esc="architect", opts=["a"]),
    q("al-D08", "Mirrored and answered", esc="architect", opts=["a"]),
    q("al-D09", "Closed", status="done", esc="architect", opts=["a"]),
])
ALPHA_LOG = "".join(json.dumps(r) + "\n" for r in [
    {"t": "2026-10-16T00:00:00Z", "id": "al-D02", "ev": "open"},
    {"t": "2026-10-17T05:00Z", "id": "al-D03", "ev": "open"},
    {"t": "2026-10-15T06:00:00Z", "id": "al-A01", "ev": "open"},
    {"t": "not a time", "id": "al-D04", "ev": "open"},
]) + "not json \"open\"\n"
PM_DASH = [
    it("D60", kind="decision", il="al-D06", projects=["acme/alpha"], status="open", title="mirror"),
    it("D61", kind="decision", status="open", title="see al-D07 first", summary=""),
    it("D62", kind="decision", il="al-D08", projects=["acme/alpha"], status="answered", answer="take it", title="m"),
    it("D63", kind="decision", status="open", title="al-D010 is not al-D01x"),
]
SESSIONS = {"sessions": {"a": {"workspace_path": "<W>/pms/acme/alpha", "tmux_name": "tm-alpha-01",
                               "last_activity_at": "2026-10-16"},
                         "b": {"cwd": "<W>/pms/acme/alpha", "tmux_name": "tm-alpha-00", "last_activity_at": "2026-10-01"},
                         "c": "not a record"}}

BASE = {
    "datg.sh": DATG,
    "db.sh": DB,
    "tmp/keep": "",
    "architect.json": json.dumps({"owner_name": "Quinn", "projects_root": "<W>/trusty-mpm-projects",
                                  "claude_config_dir": "<W>/claude"}),
    "rig.json": json.dumps({"parked_projects": ["acme/parked"]}),
    "il/il.json": dumps(IL),
    "il/archive.jsonl": ARCHIVE,
    "oq/items.json": dumps(DASH),
}

PM_FILES = {
    "il/il.json": dumps(dict(IL, items=[], tasks=[])),
    "oq/items.json": dumps(PM_DASH),
    "tm/session-manager/sessions.json": json.dumps(SESSIONS),
    "pms/acme/alpha/.trusty-mpm/datg/state.json": dumps(ALPHA),
    "pms/acme/alpha/.trusty-mpm/datg/log.jsonl": ALPHA_LOG,
    "pms/acme/parked/.trusty-mpm/datg/state.json": dumps(pm_state("pk", [q("pk-D01", "Parked ask", esc="architect", opts=["a"])])),
    "pms/solo/.trusty-mpm/datg/tm-solo-1/state.json": dumps(pm_state("so", [
        q("so-D01", "Solo ask", esc="architect", opts=[{"l": "only", "rec": True}]),
        dict(q("so-A01", "Solo action", esc="architect"), kind="action", task="so-T03")])),
    "pms/architect/.trusty-mpm/datg/state.json": dumps(pm_state("zq", [q("zq-D01", "Own ask", esc="architect", opts=["a"])])),
    "pms/beta/.trusty-mpm/datg/state.json": dumps(pm_state("al", [q("al-D06", "Same id other repo", esc="architect", opts=["a"])])),
    "pms/gamma/.trusty-mpm/datg/state.json": "{}",
    "pms/gamma/show.fail": "",
    "pms/.hidden/.trusty-mpm/datg/state.json": dumps(pm_state("hd", [q("hd-D01", "Hidden", esc="architect", opts=["a"])])),
}

ENV = {"PATH": "/usr/bin:/bin", "HOME": "<W>", "TMPDIR": "<W>/tmp", "DASHBOARD_ROOT": "<W>/oq",
       "IL_SYNC_LOG": "<W>/cache/ow.jsonl", "TRUSTY_MPM_ROOT": "<W>/tm", "ARCHITECT_CONFIG": "<W>/architect.json",
       "ARCHITECT_RIG_CONFIG": "<W>/rig.json", "DATG_CMD": "/bin/sh <W>/datg.sh", "DASHBOARD_DB_CMD": "/bin/sh <W>/db.sh"}

IL_ARGS = ["--il-project", "<W>/il", "--tasks-db", "<W>/none.db"]
PM = ["--pm-root", "<W>/pms"]

ONE_MIRROR = dumps([DASH[0]])

# #12294: an open T item filed under an IL task by its `task` link only: no mirror, and its stale reminder clears.
TASK_LINKED = dumps([it("T30", 2, kind="task", task="zq-T01", status="open", progress={"pct": 5}, title="Filed under",
                        reminder={"at": "2026-10-10T00:00Z", "note": "stale", "state": "pending", "n": 1})])
# #12294: a PM-event figure newer than the IL estimate (05:00) holds; T31's is older but above the IL pct (40).
PM_HELD = dumps([
    it("T10", 3, kind="task", il="zq-T01", status="open", remaining="old note", progress_at="2026-10-17T05:30:00Z",
       progress={"pct": 30, "basis": "PM report", "estimated_at": "2026-10-17T05:30:00Z"}),
    it("T31", 2, kind="task", il="zq-T01", status="open", progress_at="2026-10-17T04:00:00Z",
       progress={"pct": 90, "basis": "PM nearly done", "estimated_at": "2026-10-17T04:00:00Z"}),
])
# #12294: the first PM_HELD mirror alone, its priority already the IL's P2, so the one db.conflicts answer
# lands on the mirror write (mirror_write_with_pm's re-plan), not on a priority update.
PM_HELD_ONE = dumps([dict(json.loads(PM_HELD)[0], data=dict(json.loads(PM_HELD)[0]["data"], priority=2))])
# #12294: the schedule file names the session that owns a PM ledger; bad records are skipped.
SCHEDULE = {"sessions": [{"name": "tm-sched-alpha", "state_path": "<W>/pms/acme/alpha/.trusty-mpm/datg/state.json"},
                         {"name": "", "state_path": "<W>/pms/solo/.trusty-mpm/datg/state.json"}, "not a record"]}

# #12294 (freeze 2b2096bf06): a PM title cut at an ellipsis, and fields holding a command outside a copy block.
CUT_ALPHA = pm_state("al", [q("al-D01", "Pick the parser for the new widget fea…", esc="architect", opts=OPTS)])
CMD_ALPHA = pm_state("al", [
    q("al-D01", "Rotate the signing key", esc="architect", opts=OPTS, text="then run cargo --version and report"),
    dict(q("al-A01", "Rotate: run tm --help first", esc="architect"), kind="action"),
])

# 7f06bcbfe9: the pruned archive beside the store (<W>/oq): an answered card blocks its question (zq-D01), an
# unanswered one lends its detail, summary and options (zq-A01), a canary blocks nothing (zq-D05); junk is skipped.
PRUNED = "".join(json.dumps(r) + "\n" for r in [
    {"id": "D30", "collection": "items", "data": {"il": "zq-D01", "kind": "decision", "status": "answered",
                                                  "answer": "blue", "title": "Pick the widget colour",
                                                  "created": "2026-10-01T00:00:00Z"}},
    {"id": "B31", "collection": "items", "data": {
        "il": "zq-A01", "kind": "action", "status": "done", "title": "Rotate the test key now",
        "summary": " Rotate the staging key before the audit ", "created": "2026-10-02T00:00:00Z",
        "detail": "The test key leaked into a build log on Monday. " * 3,
        "options": [{"label": "Rotate today (Recommended)", "desc": "One restart.", "recommended": True,
                     "markers": ["fast"], "extra": 1}, "not an option"]}},
    {"id": "D32", "collection": "items", "data": {"il": "zq-D05", "kind": "decision", "status": "answered",
                                                  "answer": "only", "selftest": True,
                                                  "title": "Selftest canary probe"}},
    {"id": "T33", "collection": "items", "data": {"il": "zq-D01", "kind": "task", "answer": "x",
                                                  "title": "Pick a widget colour"}},
]) + "not json zq-D01\n"

CASES = [
    ("full-sync", {}, {}, [IL_ARGS]),
    ("full-sync-dry-run", {}, {}, [IL_ARGS + ["--dry-run"]]),
    ("root-option", {"q2/items.json": dumps(DASH[:3])}, {}, [IL_ARGS + ["--root", "<W>/q2"]]),
    ("no-tasks-db", {}, {}, [["--il-project", "<W>/il", "--tasks-db", ""]]),
    ("default-paths", {"local/il/il.json": dumps(dict(IL, items=[])), "oq/items.json": dumps(DASH[:2])},
     {"IL_SYNC_LOG": None}, [[]]),
    ("write-failures", {"db-create.fail": "", "db-update.fail": "", "il/close.fail": "", "il/update.fail": ""}, {},
     [IL_ARGS]),
    ("datg-update-fails-only", {"il/update.fail": ""}, {}, [IL_ARGS]),
    ("mirror-conflict-retried", {"oq/items.json": ONE_MIRROR, "db.conflicts": "1"}, {}, [IL_ARGS]),
    ("mirror-conflict-gives-up", {"oq/items.json": ONE_MIRROR, "db.conflicts": "9"}, {}, [IL_ARGS]),
    ("mirror-log-unset-default", {"oq/items.json": ONE_MIRROR}, {"IL_SYNC_LOG": None}, [IL_ARGS]),
    ("il-show-fails", {"il/show.fail": ""}, {}, [IL_ARGS]),
    ("dash-list-fails", {"db-list.fail": ""}, {}, [IL_ARGS]),
    ("pm-sweep", PM_FILES, {}, [IL_ARGS + PM]),
    ("pm-sweep-dry-run", PM_FILES, {}, [IL_ARGS + PM + ["--dry-run"]]),
    ("pm-sweep-default-root", dict(PM_FILES, **{
        "trusty-mpm-projects/acme/alpha/.trusty-mpm/datg/state.json": dumps(ALPHA)}), {}, [IL_ARGS + ["--pm-sweep"]]),
    ("pm-sweep-create-fails", dict(PM_FILES, **{"db-create.fail": ""}), {}, [IL_ARGS + PM]),
    ("pm-sweep-no-sessions-file", dict(PM_FILES, **{"tm/session-manager/sessions.json": "not json"}), {},
     [IL_ARGS + PM + ["--dry-run"]]),
    # #12294 (freeze 2b2096bf06): one case per il_dashboard_sync change.
    ("task-link-is-not-identity", {"oq/items.json": TASK_LINKED}, {}, [IL_ARGS]),
    ("pm-figure-holds", {"oq/items.json": PM_HELD}, {}, [IL_ARGS, IL_ARGS + ["--override-pm"]]),
    # #12294: one version conflict on a PM-held mirror; the re-plan must keep (or drop) override_pm as the first try did.
    ("pm-figure-conflict", {"oq/items.json": PM_HELD_ONE, "db.conflicts": "1"}, {}, [IL_ARGS]),
    ("pm-figure-conflict-override", {"oq/items.json": PM_HELD_ONE, "db.conflicts": "1"}, {},
     [IL_ARGS + ["--override-pm"]]),
    ("only-one-task", {}, {}, [IL_ARGS + ["--only", "zq-T01"], IL_ARGS + ["--only", "zq-T01", "--dry-run"]]),
    ("only-write-fails", {"db-update.fail": ""}, {}, [IL_ARGS + ["--only", "zq-T01"]]),
    ("pm-sweep-schedule", dict(PM_FILES, **{"local/il-schedule.json": json.dumps(SCHEDULE)}), {},
     [IL_ARGS + PM + ["--dry-run"]]),
    ("pm-sweep-cut-title", dict(PM_FILES, **{"pms/acme/alpha/.trusty-mpm/datg/state.json": dumps(CUT_ALPHA)}), {},
     [IL_ARGS + PM]),
    ("pm-sweep-inline-command", dict(PM_FILES, **{"pms/acme/alpha/.trusty-mpm/datg/state.json": dumps(CMD_ALPHA)}), {},
     [IL_ARGS + PM]),
    ("prior-card", {"owner-queue-archive/pruned.jsonl": PRUNED}, {}, [IL_ARGS, IL_ARGS + ["--dry-run"]]),
]

CLI = [["-h"], ["--bogus"], ["--root"], ["extra"], ["--dry", "--il-project"], ["--only"]]

# ", <id>@MMDD" before the closing bracket of the `--only` help: a comma, a space, an id, `@`, four digits.
ID_TAG = re.compile(r", [a-z][a-z0-9]*-[A-Za-z][A-Za-z0-9]*@[0-9]{4}\)")

W_LEN = 72  # every world path has this length, so text cut at 80/110/160 characters cuts the same way


def padded(base):
    w = os.path.join(base, "w" * (W_LEN - len(base) - 1))
    os.makedirs(w)
    return w


def walk(root):
    """Every file under root, in sorted path order (#12294 C4a: os.walk's directory order is not stable)."""
    out = {}
    for d, dirs, files in os.walk(root):
        dirs.sort()
        for f in sorted(files):
            p = os.path.join(d, f)
            with open(p, encoding="utf-8") as fh:
                out[os.path.relpath(p, root)] = fh.read()
    return out


def lock_hash(store):
    return hashlib.sha1(os.path.realpath(store).encode()).hexdigest()[:10]


def scrubbed_walk(w, env, argv):
    """The lock of DASHBOARD_ROOT is named <HASH>; the lock of a --root value is named <HASH:root>."""
    names = []
    if "--root" in argv[:-1]:
        names.append((lock_hash(argv[argv.index("--root") + 1]), "<HASH:root>"))
    if env.get("DASHBOARD_ROOT"):
        names.append((lock_hash(env["DASHBOARD_ROOT"]), "<HASH>"))
    out = {}
    for k, v in walk(w).items():
        for h, label in names:
            k = k.replace(h, label)
        out[k] = v.replace(w, "<W>").replace(DEFAULT_GOAL, "<DEFAULT_GOAL>")
    return out


def run(w, env, argv):
    e = {k: v.replace("<W>", w) for k, v in env.items() if v is not None}
    p = subprocess.run([sys.executable, "-I", "-c", RUNNER, SRC, NOW, w, PREFIX, ",".join(PREFIXED), *[a.replace("<W>", w) for a in argv]],
                       capture_output=True, text=True, env=e, cwd=w)
    # #12294: the `--only` help ends with an internal task id tag; the recording drops it, the port's second departure.
    scrub = lambda s: ID_TAG.sub(")", s.replace(w, "<W>").replace(SRC, "<SRC>").replace(DEFAULT_GOAL, "<DEFAULT_GOAL>"))  # noqa: E731
    return {"args": argv, "stdout": scrub(p.stdout), "stderr": scrub(p.stderr), "code": p.returncode,
            "files": scrubbed_walk(w, e, [a.replace("<W>", w) for a in argv])}


def main():
    cases = []
    for name, extra, env_extra, runs in CASES:
        w = padded(os.path.realpath(tempfile.mkdtemp()))
        files = dict(BASE, **extra)
        for rel, text in files.items():
            p = os.path.join(w, rel)
            os.makedirs(os.path.dirname(p), exist_ok=True)
            with open(p, "w", encoding="utf-8") as f:
                f.write(text.replace("<W>", w))
        env = dict(ENV, **env_extra)
        start = {k: v.replace(w, "<W>") for k, v in walk(w).items()}
        cases.append({"name": name, "env": env, "files": start, "runs": [run(w, env, a) for a in runs]})
        shutil.rmtree(os.path.dirname(w))
    w = os.path.realpath(tempfile.mkdtemp())
    cli = []
    for argv in CLI:
        r = run(w, {"PATH": "/usr/bin:/bin", "HOME": w}, argv)
        del r["files"]
        cli.append(r)
    shutil.rmtree(w)
    source = freeze_source.source(CHECKOUT, FREEZE, RAN, SRC)
    json.dump({"source": source, "now": NOW, "w_len": W_LEN, "cases": cases, "cli": cli}, sys.stdout, indent=1,
              ensure_ascii=False)
    sys.stdout.write("\n")


main()
