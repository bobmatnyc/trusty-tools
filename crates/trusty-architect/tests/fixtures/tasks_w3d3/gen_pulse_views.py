"""Goldens for the W3d3 task_pulse read verbs (#12471 item c): ref_times, signals, stale, wip, compliance, status.

Runs the bundled task_pulse.py on synthetic inputs at a fixed clock: `time.time` is pinned to NOW, the dashboard
store is a temp directory store, the ledgers are temp datg states named by a temp il-schedule.json, and the gh/git
runner is a table. Each verb's stdout comes from `task_pulse.main`.
Usage: python3 -I -B gen_pulse_views.py <trusty-tools>/python/trusty-architect/scripts > pulse_views.json
"""
import contextlib
import io
import json
import os
import sys
import tempfile
import time

NOW = 1795176000.0   # 2026-11-20T12:00:00Z
time.time = lambda: NOW

sys.path.insert(0, sys.argv[1])
import task_pulse as tp  # noqa: E402

RUNNER = {
    "gh pr view 12 -R own/repo --json updatedAt,statusCheckRollup":
        json.dumps({"updatedAt": "2026-11-20T10:00:00Z",
                    "statusCheckRollup": [{"completedAt": "2026-11-20T11:00:00Z"}, {"completedAt": None}, "junk"]}),
    "gh pr view 13 -R own/repo --json updatedAt,statusCheckRollup": "not json",
    "gh pr view 14 -R own/repo --json updatedAt,statusCheckRollup": json.dumps({"updatedAt": "1999-01-01T00:00:00Z"}),
    "git -C /work/zyx log -1 --format=%cI main": "2026-11-19T09:30:00+00:00\n",
    "git -C /work/zyx log -1 --format=%cI a:b": "2026-11-18T09:30:00Z\n",
    "gh run list -R own/repo -b main -L 1 --json createdAt,updatedAt":
        json.dumps([{"createdAt": "2026-11-20T07:00:00Z", "updatedAt": "2026-11-20T07:30:00Z"}, "junk"]),
    "gh run list -R own/repo -b dev -L 1 --json createdAt,updatedAt": json.dumps({"createdAt": "2026-11-20T07:00:00Z"}),
}
CALLS = []


def runner(cmd):
    CALLS.append(cmd)
    return RUNNER.get(" ".join(cmd))


REFS = ["own/repo#12", "own/repo#13", "own/repo#14", "own/repo#99", "own/repo#12\n", "own/re/po#12", "own/repo#1a",
        "git:/work/zyx:main", "git:/work/zyx:a:b", "git:/work/zyx", "ci:own/repo:main", "ci:own/repo:dev", "ci:own/repo",
        "other", "x.y-z/r_1#12"]

ITEMS = [
    {"id": "T93", "version": 3, "data": {"kind": "task", "status": "open", "il": "zyx-T0b", "title": "port the block",
                                         "created": "2026-11-18T08:00:00Z", "refs": ["own/repo#12", "ci:own/repo:main"],
                                         "session": "tm-z", "last_msg_at": "2026-11-20T09:00:00Z"}},
    {"id": "T94", "version": 1, "data": {"kind": "task", "status": "open", "created": "2026-11-19T00:00:00Z",
                                         "last_signal_at": "2026-11-20T11:00:00Z", "refs": ["own/repo#12"]}},
    {"id": "T95", "version": 1, "data": {"kind": "task", "status": "open", "parked": True, "created": "2026-11-01"}},
    {"id": "T96", "version": 2, "data": {"kind": "task", "status": "open", "last_signal_at": "2026-11-19T06:00:00Z",
                                         "refs": ["own/repo#13"], "title": "quiet one"}},
    {"id": "T97", "version": 1, "data": {"kind": "task", "status": "open"}},
    {"id": "T98", "version": 1, "data": {"kind": "task", "status": "done", "created": "2026-11-01", "refs": ["own/repo#12"]}},
    {"id": "T99", "version": 1, "data": {"kind": "task", "status": "open", "created": "2026-11-20T11:30:00Z",
                                         "refs": ["git:/work/zyx:main"], "il": None, "session": None}},
    {"id": "Tab", "version": 1, "data": {"kind": "decision", "status": "open", "created": "2026-11-01"}},
]


def state(code, tasks, cap=None):
    st = {"code": code, "v": 1, "next": {}, "goals": [], "items": [], "tasks": tasks}
    if cap is not None:
        st["config"] = {"wip_cap": cap}
    return st


LEDGERS = {
    "zyx": state("zyx", [
        {"id": "zyx-T0b", "status": "open", "created": "2026-11-18T08:00:00Z", "title": "a"},
        {"id": "zyx-T0c", "status": "running", "last_msg_at": "2026-11-20T10:00:00Z", "title": "b"},
        {"id": "zyx-T0d", "status": "open"},
        {"id": "zyx-T0e", "status": "open", "last_signal_at": "2026-11-19T10:00:00Z", "created": "2026-11-01"},
        {"id": "zyx-T0f", "status": "parked"}, {"id": "zyx-T10", "status": "done"}], cap=3),
    "wvu": state("wvu", [{"id": "wvu-T01", "status": "running", "created": "2026-11-20"}], cap=True),
}
MSGS = [
    {"ts": "2026-11-20T09:00:00Z", "sender": "mcp:pm-a", "kind": "progress", "text": "did it\nTask: zyx-T0b@1118"},
    {"ts": "2026-11-20T09:05:00Z", "sender": "pm-a", "kind": "done", "text": "no tag"},
    {"ts": "2026-11-19T09:00:00Z", "session": "pm-b", "kind": "head", "text": "Task: T93"},
    {"ts": "2026-11-01T09:00:00Z", "sender": "pm-b", "kind": "head", "text": "too old"},
    {"ts": "2026-11-21T09:00:00Z", "sender": "pm-b", "kind": "head", "text": "future"},
    {"ts": "2026-11-20T09:00:00Z", "sender": "pm-c", "kind": "chat", "text": "Task: T93"},
    {"ts": "2026-11-20T09:00:00Z", "kind": "blocker", "text": "Task: T94"},
    {"sender": "pm-d", "kind": "progress", "text": "no ts"},
]
MISSES = [{"ts": "2026-11-20T08:00:00Z", "kind": "relay"}, {"ts": "2026-10-01T08:00:00Z", "kind": "relay"}, {"kind": "x"}]


def write_store(root):
    for d in ITEMS:
        os.makedirs(os.path.join(root, "items"), exist_ok=True)
        with open(os.path.join(root, "items", d["id"] + ".json"), "w") as f:
            json.dump(dict(d["data"], version=d["version"]), f)


def run(argv):
    out, err = io.StringIO(), io.StringIO()
    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
        code = tp.main(argv)
    return {"argv": argv, "stdout": out.getvalue(), "code": code}


tmp = tempfile.mkdtemp()
root, inbox = os.path.join(tmp, "store"), os.path.join(tmp, "inbox")
write_store(root)
os.makedirs(inbox)
with open(os.path.join(inbox, "pm-messages.jsonl"), "w") as f:
    f.write("".join(json.dumps(m) + "\n" for m in MSGS) + "not json\n[1]\n")
for name in ("task-compliance.jsonl", "task-pulse-rejects.jsonl", "task-pulse-orphans.jsonl"):
    with open(os.path.join(inbox, name), "w") as f:
        f.write("".join(json.dumps(m) + "\n" for m in MISSES[: 3 if name == "task-compliance.jsonl" else 1]))
sessions = []
for i, (code, st) in enumerate(LEDGERS.items()):
    d = os.path.join(tmp, "proj%d" % i, ".trusty-mpm", "datg")
    os.makedirs(d)
    with open(os.path.join(d, "state.json"), "w") as f:
        json.dump(st, f)
    sessions.append({"name": "tm-" + code, "project": os.path.join(tmp, "proj%d" % i), "code": code})
sessions.append({"name": "tm-dup", "project": os.path.join(tmp, "proj0"), "code": "zyx"})
sessions.append({"name": "tm-none", "project": os.path.join(tmp, "nowhere"), "code": "qqq"})
schedule = os.path.join(tmp, "il-schedule.json")
with open(schedule, "w") as f:
    json.dump({"sessions": sessions}, f)
g = ["--inbox", inbox, "--dash-root", root, "--schedule", schedule]
tp.default_runner = runner

cases = {
    "now": NOW, "items": ITEMS, "ledgers": [["tm-zyx", LEDGERS["zyx"]], ["tm-wvu", LEDGERS["wvu"]]],
    "msgs": MSGS, "misses": MISSES, "runner": RUNNER,
    "ref_times": [[r, tp.ref_times(r, runner)] for r in REFS],
    "verbs": [run(g + v) for v in (["stale"], ["stale", "--json"], ["stale", "--hours", "1000"], ["stale", "--hours", "30.5"],
                                     ["wip"], ["wip", "--json"], ["compliance"], ["compliance", "--json"],
                                     ["compliance", "--days", "1"], ["status"], ["signals", "--dry-run"])],
}
signals = run(g + ["signals"])
signals["after"] = {d["id"]: d["data"].get("last_signal_at") for d in tp.store_of(tp.make_cfg(dash_root=root)).list_docs("items")}
cases["signals"] = signals
print(json.dumps(cases, indent=1, ensure_ascii=True).replace(tmp, "<TMP>"))
