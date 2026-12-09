"""Records the `datg check-dispatch` golden for tests/dispatch_parity.rs (#12298 S3 slice 1).

Run: python3 -I gen.py <Architect checkout> <freeze commit> > golden.json
Exports the Architect's scripts/ at the freeze commit once (freeze_source.extract) and imports datg from it.
Per case it sets $TASK_TAG_MODE and `local/task-mode` (under the export) as the case says, then records
`task_tag.mode()` (the ambient mode the port takes as a parameter) and, on the case's SYNTHETIC state and
prompt at the fixed clock `now_us`: `dispatch_mode`, `task_mode`, `task_problem`, `check_dispatch` and the
verb's stdout line and exit code, each as {ok: value} or {error: the exception's last traceback line}.
Every id, title and prompt is made up.
"""
import json
import os
import shutil
import sys
from datetime import datetime, timedelta, timezone

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
import freeze_source  # noqa: E402

CHECKOUT, FREEZE = sys.argv[1:3]
for k in ("TASK_TAG_MODE", "DATG_STATE_DIR", "DATG_SESSION", "TMUX_PANE"):
    os.environ.pop(k, None)
SRC = freeze_source.extract(CHECKOUT, FREEZE)
sys.path.insert(0, SRC)
import datg  # noqa: E402
import task_tag  # noqa: E402

MODE_FILE = os.path.join(os.path.dirname(SRC), "local", "task-mode")
NOW_US = 1_796_256_000_000_000   # 2026-12-03T00:00Z, after the default block date
DEFAULT_US = 1_791_811_800_000_000   # 2026-10-12T13:30Z


def goal(gid, rank=1, status="active", **extra):
    return {"id": gid, "title": f"goal {gid}", "status": status, "rank": rank, **extra}


def task(tid, status="open", created="2026-11-08T09:00Z", **extra):
    t = {"id": tid, "goal": "zq-G01", "status": status, "title": "ship the widget"}
    if created is not None:
        t["created"] = created
    t.update(extra)
    return t


GOALS = [goal("zq-G01", 2), goal("zq-G02", 1), goal("zq-G03", 0, status="done")]
TASKS = [task("zq-T01"), task("zq-T02", status="running", created=None), task("zq-T03", status="done")]


def state(goals=None, tasks=None, config=None, **extra):
    st = {"code": "zq", "v": 1, "next": {}, "goals": GOALS if goals is None else goals, "items": [],
          "tasks": TASKS if tasks is None else tasks}
    if config is not None:
        st["config"] = config
    st.update(extra)
    return st


OK = "Task: zq-T01@1108\nGoal: zq-G01\nDo the work."
# (name, state, prompt, now_us, env TASK_TAG_MODE, local/task-mode word)
CASES = [
    # dispatch_mode
    ("mode-default-after-block-date", state(), "", NOW_US, None, None),
    ("mode-default-before-block-date", state(), "", DEFAULT_US - 1, None, None),
    ("mode-default-at-block-date", state(), "", DEFAULT_US, None, None),
    ("mode-config-warn", state(config={"mode": "warn"}), "", NOW_US, None, None),
    ("mode-config-block", state(config={"mode": "block", "block_after": "2999-01-01T00:00Z"}), "", 0, None, None),
    ("mode-config-unknown", state(config={"mode": "refuse", "block_after": "2999-01-01T00:00Z"}), "",
     NOW_US, None, None),
    ("mode-config-mode-list", state(config={"mode": ["warn"]}), "", NOW_US, None, None),
    ("mode-block-after-future", state(config={"block_after": "2999-01-01T00:00Z"}), "", NOW_US, None, None),
    ("mode-block-after-past", state(config={"block_after": "2001-01-01T00:00Z"}), "", 0, None, None),
    ("mode-block-after-lowercase", state(config={"block_after": "2999-01-01t00:00z"}), "", NOW_US, None, None),
    ("mode-block-after-one-digit", state(config={"block_after": "2999-1-1T0:0Z"}), "", NOW_US, None, None),
    ("mode-block-after-seconds", state(config={"block_after": "2999-01-01T00:00:00Z"}), "", NOW_US, None, None),
    ("mode-block-after-bad", state(config={"block_after": "soon"}), "", NOW_US, None, None),
    ("mode-block-after-bad-day", state(config={"block_after": "2999-02-30T00:00Z"}), "", NOW_US, None, None),
    ("mode-block-after-empty", state(config={"block_after": ""}), "", DEFAULT_US - 1, None, None),
    ("mode-block-after-int", state(config={"block_after": 5}), "", NOW_US, None, None),
    ("mode-config-null", state() | {"config": None}, "", NOW_US, None, None),
    ("mode-config-empty-list", state(config=[]), "", NOW_US, None, None),
    ("mode-config-list", state(config=["warn"]), "", NOW_US, None, None),
    ("mode-config-string", state(config="block"), "", NOW_US, None, None),
    # task_mode
    ("task-mode-config-refuse", state(config={"task_mode": "refuse"}), "Goal: zq-G01", NOW_US, None, None),
    ("task-mode-config-refuse-before-block",
     state(config={"task_mode": "refuse", "block_after": "2999-01-01T00:00Z"}), "Goal: zq-G01", NOW_US, None, None),
    ("task-mode-env-refuse", state(), "Goal: zq-G01", NOW_US, "refuse", None),
    ("task-mode-env-bogus-file-refuse", state(), "Goal: zq-G01", NOW_US, "bogus", "refuse"),
    ("task-mode-config-warn-over-env", state(config={"task_mode": "warn"}), "Goal: zq-G01", NOW_US, "refuse", None),
    ("task-mode-config-bogus", state(config={"task_mode": "off"}), "Goal: zq-G01", NOW_US, None, "refuse"),
    # check_dispatch / task_problem
    ("allow-no-active-goal", state(goals=[goal("zq-G01", status="done")]), "", NOW_US, None, None),
    ("allow-no-goals", state(goals=[]), "hello", NOW_US, None, None),
    ("allow-goal-and-task", state(), OK, NOW_US, None, None),
    ("allow-task-only", state(), "Task: zq-T01@1108 do it", NOW_US, None, None),
    ("allow-task-unstamped", state(), "Task: zq-T01", NOW_US, None, None),
    ("allow-task-no-created", state(), "Task: zq-T02@1234", NOW_US, None, None),
    ("allow-foreign-task", state(), "Task: xx-T01@0101", NOW_US, None, None),
    ("allow-dashboard-task", state(), "Task: T93", NOW_US, None, None),
    ("empty-prompt", state(), "", NOW_US, None, None),
    ("empty-prompt-warn-date", state(config={"block_after": "2999-01-01T00:00Z"}), "", NOW_US, None, None),
    ("goal-only", state(), "Goal: zq-G01 do it", NOW_US, None, None),
    ("goal-non-active", state(), "Goal: zq-G03\nTask: zq-T01", NOW_US, None, None),
    ("goal-unknown", state(), "Goal: zq-G99 Task: zq-T01", NOW_US, None, None),
    ("goal-whitespace-run", state(), "Goal:\n\t  zq-G03 Task: zq-T01", NOW_US, None, None),
    ("goal-no-space", state(), "Goal:zq-G03 Task: zq-T01", NOW_US, None, None),
    ("goal-run-on", state(), "Goal: zq-G03x Task: zq-T01", NOW_US, None, None),
    ("goal-letter-l", state(), "Goal: zq-G0l", NOW_US, None, None),
    ("goal-other-code", state(), "Goal: xx-G01", NOW_US, None, None),
    ("goal-second-occurrence", state(), "Goal: none\nGoal: zq-G03\nTask: zq-T01", NOW_US, None, None),
    ("goal-unicode-space", state(), "Goal:　zq-G03 Task: zq-T01", NOW_US, None, None),
    ("goal-followed-by-unicode-letter", state(), "Goal: zq-G03é Task: zq-T01", NOW_US, None, None),
    ("task-wrong-stamp", state(), "Task: zq-T01@1109", NOW_US, None, None),
    ("task-unknown", state(), "Task: zq-T99", NOW_US, None, None),
    ("task-closed", state(), "Task: zq-T03@1108", NOW_US, None, None),
    ("task-second-unknown", state(), "Task: zq-T01 and Task: zq-T98", NOW_US, None, None),
    ("task-foreign-then-unknown", state(), "Task: xx-T01 Task: zq-T97", NOW_US, None, None),
    ("task-run-on-token", state(), "Task: zq-T01x", NOW_US, None, None),
    ("task-unicode-stamp", state(tasks=[task("zq-T01", created="２０２６-１１-０８")]),
     "Task: zq-T01@1108", NOW_US, None, None),
    ("task-created-int", state(tasks=[task("zq-T01", created=20261108)]), "Task: zq-T01@1108", NOW_US, None, None),
    ("task-created-short", state(tasks=[task("zq-T01", created="2026-11")]), "Task: zq-T01@1108", NOW_US, None, None),
    ("no-task-example-stamped", state(), "Goal: zq-G01", NOW_US, None, None),
    ("no-task-example-unstamped", state(tasks=[task("zq-T05", status="running", created=None)]), "Goal: zq-G01",
     NOW_US, None, None),
    ("no-task-no-open-task", state(tasks=[task("zq-T03", status="done")]), "Goal: zq-G01", NOW_US, None, None),
    ("no-task-no-tasks", state(tasks=[]), "", NOW_US, None, None),
    ("top-goal-rank-tie", state(goals=[goal("zq-G05", 1), goal("zq-G06", 1)]), "", NOW_US, None, None),
    ("top-goal-rank-float", state(goals=[goal("zq-G05", 1.5), goal("zq-G06", 1), goal("zq-G07", True)]), "",
     NOW_US, None, None),
    ("top-goal-rank-str", state(goals=[goal("zq-G05", "b"), goal("zq-G06", "a")]), "", NOW_US, None, None),
    ("top-goal-one-rank-null", state(goals=[goal("zq-G05", None)]), "", NOW_US, None, None),
    # shape faults: the hook fails open on each
    ("fault-goal-no-status", state(goals=[{"id": "zq-G01", "rank": 1}]), "", NOW_US, None, None),
    ("fault-goal-no-id", state(goals=[{"status": "active", "rank": 1}]), "", NOW_US, None, None),
    ("fault-goal-list-id", state(goals=[goal(["zq-G01"])]), "", NOW_US, None, None),
    ("fault-goal-not-object", state(goals=["zq-G01"]), "", NOW_US, None, None),
    ("fault-goal-no-rank", state(goals=[{"id": "zq-G01", "status": "active"}]), "", NOW_US, None, None),
    ("fault-goal-no-rank-unread", state(goals=[{"id": "zq-G01", "status": "active"}]), OK, NOW_US, None, None),
    ("fault-goal-ranks-mixed", state(goals=[goal("zq-G05", 1), goal("zq-G06", "1")]), "", NOW_US, None, None),
    ("fault-goal-ranks-null", state(goals=[goal("zq-G05", None), goal("zq-G06", None)]), "", NOW_US, None, None),
    ("fault-task-no-status", state(tasks=[{"id": "zq-T01"}]), "Goal: zq-G01", NOW_US, None, None),
    ("fault-task-no-status-after-open", state(tasks=[task("zq-T01"), {"id": "zq-T02"}]), "Goal: zq-G01",
     NOW_US, None, None),
    ("fault-task-no-id", state(tasks=[{"status": "open"}]), "Task: zq-T01", NOW_US, None, None),
    ("fault-task-open-no-id", state(tasks=[{"status": "open"}]), "Goal: zq-G01", NOW_US, None, None),
    ("fault-task-not-object", state(tasks=[7]), "Goal: zq-G01", NOW_US, None, None),
    ("fault-config-not-object-task-path", state(config=["x"]), "Goal: zq-G01", NOW_US, None, None),
]


def err(e):
    mod, name = type(e).__module__, type(e).__qualname__
    return (name if mod in ("builtins", "__main__") else f"{mod}.{name}") + f": {e}"


def call(f):
    try:
        return {"ok": f()}
    except Exception as e:
        return {"error": err(e)}


def verb(st, prompt, now):
    dec, msg = datg.check_dispatch(st, prompt, now)
    return [dec + (": " + msg if msg else ""), 2 if dec == "block" else 0]


def main():
    cases = []
    for name, st, prompt, now_us, env_mode, file_mode in CASES:
        os.environ.pop("TASK_TAG_MODE", None)
        if env_mode is not None:
            os.environ["TASK_TAG_MODE"] = env_mode
        if file_mode is not None:
            os.makedirs(os.path.dirname(MODE_FILE), exist_ok=True)
            with open(MODE_FILE, "w", encoding="utf-8") as f:
                f.write(file_mode + "\n")
        elif os.path.exists(MODE_FILE):
            os.remove(MODE_FILE)
        now = datetime(1970, 1, 1, tzinfo=timezone.utc) + timedelta(microseconds=now_us)
        text = json.dumps(st, ensure_ascii=False)
        st = json.loads(text)
        cases.append({
            "name": name, "state": text, "prompt": prompt, "now_us": now_us,
            "ambient": task_tag.mode(),
            "dispatch_mode": call(lambda: datg.dispatch_mode(st, now)),
            "task_mode": call(lambda: datg.task_mode(st)),
            "task_problem": call(lambda: datg.task_problem(st, prompt)),
            "check_dispatch": call(lambda: list(datg.check_dispatch(st, prompt, now))),
            "verb": call(lambda: verb(st, prompt, now)),
        })
    src = freeze_source.source(CHECKOUT, FREEZE, ["datg.py"], SRC)
    json.dump({"source": src, "cases": cases}, sys.stdout, indent=1, ensure_ascii=False)
    sys.stdout.write("\n")
    shutil.rmtree(os.path.dirname(SRC))


main()
