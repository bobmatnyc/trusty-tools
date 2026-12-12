"""Records the `datg hook` golden for tests/hook_parity.rs (#12298 S3 slice 3).

Run: python3 -I gen.py <Architect checkout> <freeze commit> > golden.json
Exports the Architect's scripts/ at the freeze commit once (freeze_source.extract) and imports datg from it,
with `time.time`, `time.gmtime` and `datetime.now` fixed to NOW. Each case writes its SYNTHETIC files under a
fresh temp dir (a project at `{tmp}/proj`, a transcript at `{tmp}/t.jsonl`), sets the case's environment
(`{tmp}` filled in; every other DATG/CLAUDE/TMUX variable unset) and working directory, and records
`datg.run_hook(stdin)`: its return text, what it printed on stderr, every file left in the ledger directory,
and each `task_tag.log_miss(kind, reason, who)` call (stubbed: the real one stamps the wall clock and writes
the Architect inbox). `task_ref_mode` is the case's ambient task mode: the freeze reads it from
$TASK_TAG_MODE, which this sets; the Rust port reads `[pm] task_ref_mode` (#12897), which its test sets.
A case that names no mode records `warn`, the freeze's default: the port's default is `refuse` (#13308), so
every case states the mode it ran in; tests/hook_fail_open.rs covers the port's default.
The export's directory is written as `{checkout}` and the temp dir as `{tmp}`; the owner's name in the
reminders line is written as `<OWNER>` and read from the frozen script, never written here. Every id and
text is made up; `base-datg` copies tests/fixtures/il/base_datg.
"""
import contextlib
import datetime as _dt
import io
import json
import os
import re
import shutil
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
import freeze_source  # noqa: E402

CHECKOUT, FREEZE = sys.argv[1:3]
ENV_KEYS = ("CLAUDE_PROJECT_DIR", "DATG_STATE_DIR", "DATG_SESSION", "TMUX_PANE", "TASK_TAG_MODE")
for k in ENV_KEYS:
    os.environ.pop(k, None)

NOW = 1_796_256_000   # 2026-12-03T00:00Z, after the default block date
_gm = time.gmtime
time.time = lambda: float(NOW)
time.gmtime = lambda s=None: _gm(NOW if s is None else s)


class FixedDT(_dt.datetime):
    @classmethod
    def now(cls, tz=None):
        return cls.fromtimestamp(NOW, tz)


_dt.datetime = FixedDT
SRC = freeze_source.extract(CHECKOUT, FREEZE)
ROOT_SRC = os.path.dirname(SRC)
sys.path.insert(0, SRC)
import datg  # noqa: E402
import task_tag  # noqa: E402

with open(os.path.join(SRC, "datg.py"), encoding="utf-8") as f:
    OWNER = re.search(r"act on them this turn; (\S+) acks with", f.read()).group(1)
MISSES = []
task_tag.log_miss = lambda kind, reason, who="": MISSES.append([kind, reason, who])

DATG = "proj/.trusty-mpm/datg"
STATE = DATG + "/state.json"
LOG = DATG + "/log.jsonl"
STAMP = DATG + "/stamp.json"
T = "t.jsonl"
BASE = os.path.join(os.path.dirname(HERE), "il", "base_datg")


def goal(gid, rank=1, status="active", **extra):
    return {"id": gid, "title": f"goal {gid}", "status": status, "rank": rank, **extra}


def task(tid, status="open", created="2026-11-08T09:00Z", **extra):
    return {"id": tid, "goal": "zq-G01", "status": status, "title": "ship the widget", "created": created, **extra}


def item(iid, status="open"):
    return {"id": iid, "kind": "question", "status": status, "goal": "zq-G01", "title": f"item {iid}",
            "opts": [], "answer": "", "outcome": "", "esc": None}


def state(goals=None, items=None, tasks=None, config=None, **extra):
    st = {"code": "zq", "v": 3, "next": {},
          "goals": [goal("zq-G01", 1), goal("zq-G02", 2, status="done")] if goals is None else goals,
          "items": [item("zq-D01"), item("zq-A02", "answered")] if items is None else items,
          "tasks": [task("zq-T01")] if tasks is None else tasks}
    if config is not None:
        st["config"] = config
    st.update(extra)
    return json.dumps(st, ensure_ascii=False)


def jl(*recs):
    return "".join(json.dumps(r, ensure_ascii=False) + "\n" for r in recs)


def base_files():
    out = {}
    for n in sorted(os.listdir(BASE)):
        with open(os.path.join(BASE, n), encoding="utf-8") as f:
            # The shared base ledger names a person in one note; the golden carries a neutral label.
            out[f"{DATG}/{n}"] = re.sub(r"\bB[o]b\b", "Owner", f.read())
    return out


WARN = {"mode": "warn"}
REMIND = [task("zq-T01", reminders=[
    {"n": 1, "at": "2026-12-02T09:00Z", "every": None, "note": "ping the vendor about the widget", "state": "fired"},
    {"n": 2, "at": "2026-12-02T10:00Z", "every": None, "note": "still pending, past due", "state": "pending"},
    {"n": 3, "at": "2026-12-09T10:00Z", "every": None, "note": "not due yet", "state": "pending"}])]
OK = "Task: zq-T01@1108\nGoal: zq-G01\nDo the work."
PROJ = {"CLAUDE_PROJECT_DIR": "{tmp}/proj"}


def ev(name, **extra):
    return json.dumps({"hook_event_name": name, **extra}, ensure_ascii=False)


def pre(prompt, tool="Agent", **extra):
    return ev("PreToolUse", tool_name=tool, tool_input={"prompt": prompt}, **extra)


STOP = ev("Stop", transcript_path="{tmp}/t.jsonl")
EDIT = jl({"type": "user", "message": {"content": "go"}},
          {"type": "assistant", "message": {"content": [{"type": "tool_use", "name": "Edit", "input": {}}]}})
LS = jl({"type": "user", "message": {"content": "go"}},
        {"type": "assistant", "message": {"content": [
            {"type": "tool_use", "name": "Bash", "input": {"command": "ls -la"}}]}})


def case(name, files, stdin, env=None, task_ref_mode="warn", cwd=None):   # #13308: warn is the freeze's default
    return {"name": name, "files": files, "stdin": stdin, "env": PROJ if env is None else env,
            "task_ref_mode": task_ref_mode, "cwd": cwd}


CASES = [
    # SessionStart
    case("start-empty-ledger", {STATE: state(goals=[], items=[], tasks=[])}, ev("SessionStart")),
    case("start-ledger", {STATE: state()}, ev("SessionStart")),
    case("start-reminders-due", {STATE: state(tasks=REMIND)}, ev("SessionStart")),
    # #12298: a raise in the reminders block drops the REMINDERS line; a done task keeps the digest out of it.
    case("start-reminder-without-n", {STATE: state(tasks=[task("zq-T01", status="done", reminders=[
        {"at": "2026-12-02T09:00Z", "every": None, "note": "no number", "state": "fired"}])])}, ev("SessionStart")),
    case("start-reminder-bad-at", {STATE: state(tasks=[task("zq-T01", status="done", reminders=[
        {"n": 1, "at": "2026-12-02T09:00Z", "every": None, "note": "fired and fine", "state": "fired"},
        {"n": 2, "at": "tomorrow", "every": None, "note": "unparsed time", "state": "pending"}])])},
         ev("SessionStart")),
    case("start-task-without-id", {STATE: state(tasks=[{"goal": "zq-G01", "status": "done", "title": "x", "reminders": [
        {"n": 1, "at": "2026-12-02T09:00Z", "every": None, "note": "no task id", "state": "fired"}]}])},
         ev("SessionStart")),
    case("start-reminder-sort-raises", {STATE: state(tasks=[task("zq-T01", status="done", reminders=[
        {"n": 1, "at": 5, "every": None, "note": "int time", "state": "fired"},
        {"n": 2, "at": "2026-12-02T09:00Z", "every": None, "note": "str time", "state": "fired"}])])},
         ev("SessionStart")),
    # #12298: the digest raises (a live reminder without `note`); `dig = rl`, with no newline.
    case("start-digest-raises", {STATE: state(tasks=[task("zq-T01", reminders=[
        {"n": 1, "at": "2026-12-09T10:00Z", "every": None, "state": "pending"}])])}, ev("SessionStart")),
    case("start-digest-raises-after-reminders", {STATE: state(tasks=[task("zq-T01", reminders=[
        {"n": 1, "at": "2026-12-02T09:00Z", "every": None, "note": "due", "state": "fired"},
        {"n": 2, "at": "2026-12-09T10:00Z", "every": None, "state": "pending"}])])}, ev("SessionStart")),
    case("start-per-pm-session",{DATG + "/pm-a/state.json": state()}, ev("SessionStart"),
         env={**PROJ, "DATG_SESSION": "pm-a"}),
    case("start-env-session-without-directory", {STATE: state()}, ev("SessionStart"),
         env={**PROJ, "DATG_SESSION": "pm-b"}),
    case("start-state-dir", {"elsewhere/state.json": state()}, ev("SessionStart"),
         env={**PROJ, "DATG_STATE_DIR": "{tmp}/elsewhere"}),
    case("start-base-datg", base_files(), ev("SessionStart")),
    case("start-goal-without-status", {STATE: state(goals=[{"id": "zq-G01", "rank": 1}])}, ev("SessionStart")),
    case("start-item-without-status", {STATE: state(items=[{"id": "zq-D01"}])}, ev("SessionStart")),
    case("start-goal-ranks-mixed", {STATE: state(goals=[goal("zq-G01", 1), goal("zq-G02", "2")])},
         ev("SessionStart")),
    case("start-title-not-string", {STATE: state(goals=[goal("zq-G01", 1, title=7)])}, ev("SessionStart")),
    case("start-open-id-not-string", {STATE: state(items=[{"id": 5, "status": "open"}])}, ev("SessionStart")),
    case("start-state-missing", {"proj/keep": ""}, ev("SessionStart")),
    case("start-state-malformed", {STATE: '{"code": "zq",'}, ev("SessionStart")),
    case("start-state-bad-shape", {STATE: '{"code": "zq", "v": 1}'}, ev("SessionStart")),
    case("start-cwd-from-payload", {STATE: state()}, ev("SessionStart", cwd="{tmp}/proj"), env={}),
    case("start-cwd-not-string", {STATE: state()}, ev("SessionStart", cwd=5), env={}),
    case("start-working-directory", {STATE: state()}, ev("SessionStart"), env={}, cwd="proj"),
    case("start-nan-in-payload", {STATE: state()}, '{"hook_event_name": "SessionStart", "x": NaN}'),
    # PreToolUse on Agent / Task
    case("pre-allow", {STATE: state()}, pre(OK)),
    case("pre-block-no-goal-no-task", {STATE: state()}, pre("do it")),
    case("pre-block-task-tool", {STATE: state()}, pre("do it", tool="Task")),
    case("pre-warn-mode", {STATE: state(config=WARN)}, pre("do it"), env={**PROJ, "DATG_SESSION": "pm-x"}),
    case("pre-warn-unicode", {STATE: state(config=WARN)}, pre("Goal: zq-G02 Task: zq-T09 é")),
    case("pre-warn-log-is-directory", {STATE: state(config=WARN), LOG: {"dir": True}}, pre("do it")),
    case("pre-task-ambient-warn", {STATE: state()}, pre("Goal: zq-G01 do it")),
    case("pre-task-ambient-refuse", {STATE: state()}, pre("Goal: zq-G01 do it"), task_ref_mode="refuse"),
    case("pre-task-config-warn-over-refuse", {STATE: state(config={"task_mode": "warn"})},
         pre("Goal: zq-G01 do it"), task_ref_mode="refuse"),
    case("pre-task-wrong-stamp-refuse", {STATE: state()}, pre("Goal: zq-G01 Task: zq-T01@1109"),
         task_ref_mode="refuse"),
    case("pre-subagent", {STATE: state()}, pre("do it", agent_id="a1")),
    case("pre-other-tool", {STATE: state()}, pre("do it", tool="Bash")),
    case("pre-tool-input-string", {STATE: state()}, ev("PreToolUse", tool_name="Agent", tool_input="x")),
    case("pre-tool-input-missing", {STATE: state()}, ev("PreToolUse", tool_name="Agent")),
    case("pre-prompt-int", {STATE: state()}, ev("PreToolUse", tool_name="Agent", tool_input={"prompt": 5})),
    case("pre-goal-without-id", {STATE: state(goals=[{"status": "active", "rank": 1}])}, pre("do it")),
    case("pre-no-active-goal", {STATE: state(goals=[goal("zq-G01", status="done")])}, pre("do it")),
    case("pre-task-without-status", {STATE: state(tasks=[{"id": "zq-T01"}])}, pre("Goal: zq-G01")),
    case("pre-state-missing", {"proj/keep": ""}, pre("do it")),
    # Stop
    case("stop-edit-turn", {STATE: state(), T: EDIT}, STOP, env={**PROJ, "DATG_SESSION": "pm-x"}),
    case("stop-read-only-turn", {STATE: state(), T: LS, STAMP: '{"v": 3, "stale_turns": 2}'}, STOP),
    case("stop-log-is-directory", {STATE: state(), T: EDIT, LOG: {"dir": True}}, STOP),
    case("stop-stamp-is-directory", {STATE: state(), T: EDIT, STAMP: {"dir": True}}, STOP),
    case("stop-no-transcript", {STATE: state()}, ev("Stop")),
    case("stop-bad-transcript-shape", {STATE: state(), T: jl(
        {"type": "user", "message": {"content": "go"}},
        {"type": "assistant", "message": {"content": [{"type": "tool_use", "name": ["Edit"]}]}})}, STOP),
    case("stop-state-missing", {"proj/keep": "", T: EDIT}, STOP),
    case("stop-subagent", {STATE: state(), T: EDIT}, ev("Stop", transcript_path="{tmp}/t.jsonl", agent_id="a")),
    # payload
    case("payload-empty", {STATE: state()}, ""),
    case("payload-malformed", {STATE: state()}, '{"hook_event_name": '),
    case("payload-list", {STATE: state()}, '["SessionStart"]'),
    case("payload-unknown-event", {STATE: state()}, ev("Notification")),
    case("payload-event-not-string", {STATE: state()}, '{"hook_event_name": ["SessionStart"]}'),
]


def write_files(tmp, files):
    for rel, body in files.items():
        path = os.path.join(tmp, rel)
        os.makedirs(os.path.dirname(path), exist_ok=True)
        if isinstance(body, dict) and body.get("dir"):
            os.makedirs(path, exist_ok=True)
            continue
        with open(path, "w", encoding="utf-8") as f:
            f.write(body)


def listing(tmp):
    d = os.path.join(tmp, DATG)
    out = {}
    if os.path.isdir(d):
        for n in sorted(os.listdir(d)):
            p = os.path.join(d, n)
            if os.path.isdir(p):
                out[n] = {"dir": sorted(os.listdir(p))}
            else:
                with open(p, "rb") as f:
                    out[n] = f.read().decode("utf-8", "replace")
    return out


def untmp(value, tmp):
    text = json.dumps(value, ensure_ascii=False)
    for t, label in ((os.path.realpath(ROOT_SRC), "{checkout}"), (ROOT_SRC, "{checkout}"),
                     (os.path.realpath(tmp), "{tmp}"), (tmp, "{tmp}")):
        text = text.replace(t, label)
    text = text.replace(f"; {OWNER} acks", "; <OWNER> acks")
    assert tmp not in text and os.path.realpath(tmp) not in text and ROOT_SRC not in text
    return json.loads(text)


def run_case(root, n, c):
    tmp = os.path.join(root, f"c{n:03d}")
    os.makedirs(tmp)
    write_files(tmp, c["files"])
    for k in ENV_KEYS:
        os.environ.pop(k, None)
    for k, v in c["env"].items():
        os.environ[k] = v.replace("{tmp}", tmp)
    if c["task_ref_mode"] is not None:
        os.environ["TASK_TAG_MODE"] = c["task_ref_mode"]
    old = os.getcwd()
    os.chdir(os.path.join(tmp, c["cwd"]) if c["cwd"] else root)
    MISSES.clear()
    err_buf = io.StringIO()
    with contextlib.redirect_stderr(err_buf):
        out = datg.run_hook(c["stdin"].replace("{tmp}", tmp))
    os.chdir(old)
    for k in ENV_KEYS:
        os.environ.pop(k, None)
    return untmp({"stdout": out, "stderr": err_buf.getvalue(), "after": listing(tmp),
                  "misses": list(MISSES)}, tmp)


def main():
    root = tempfile.mkdtemp()
    cases = [{**c, **run_case(root, i + 1, c)} for i, c in enumerate(CASES)]
    src = freeze_source.source(CHECKOUT, FREEZE, ["datg.py"], SRC)
    out = {"source": src, "recorded_with": {"python": sys.version.split()[0]}, "now": NOW, "cases": cases}
    assert root not in json.dumps(out, ensure_ascii=False)
    json.dump(out, sys.stdout, indent=1, ensure_ascii=False)
    sys.stdout.write("\n")
    shutil.rmtree(root)
    shutil.rmtree(ROOT_SRC)


main()
