"""Records the `datg_ready.op_ready` golden for tests/ready_parity.rs (#12298).

Run: python3 -I gen.py <trusty-tools checkout> <bundled commit> > golden.json
Exports python/trusty-architect/scripts at the bundled commit (freeze_source.extract_bundled), imports
datg_ready from that copy and calls op_ready(project, since, max_age) once per case on a fresh synthetic
project. A case names the files under the project (text, or {"hex": ...} for bytes that are not UTF-8) and
the directories it creates; the golden keeps them with the exit code, the reasons and the info record. The
project path in a reason is written as <P>. The clock is the real one, so every max_age case sits decades
from its boundary. Every task, goal and hold text is made up.
"""
import calendar
import json
import os
import shutil
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
import freeze_source  # noqa: E402

TOOLS, COMMIT = sys.argv[1:3]
for k in ("DATG_STATE_DIR", "DATG_SESSION", "TMUX_PANE"):
    os.environ.pop(k, None)   # resolve the legacy single directory, never a session or a forced dir
SRC = freeze_source.extract_bundled(TOOLS, COMMIT)
sys.path.insert(0, SRC)
import datg_ready  # noqa: E402

D = ".trusty-mpm/datg/"
W_AT = "2026-01-05T10:00Z"
W_EP = calendar.timegm((2026, 1, 5, 10, 0, 0))
FUTURE_AT, FUTURE_EP = "2100-01-01T00:00Z", calendar.timegm((2100, 1, 1, 0, 0, 0))
GOAL = {"id": "zq-G01", "title": "Ship the sample widget", "status": "active", "rank": 1}
FULL = {"task": "ship the sample widget", "next": "run the widget check", "owed": [], "crons": [],
        "written_at": W_AT, "written_epoch": W_EP}


def state(session=None, goals=(GOAL,), tasks=(), drop=(), **over):
    """A state.json text: FULL with `over` applied and `drop` removed; session=False omits the key."""
    st = {"code": "ar", "v": 3, "next": {"G": 2, "T": 1}, "goals": list(goals), "items": [], "tasks": list(tasks)}
    if session is not False:
        ses = dict(FULL if session is None else session)
        ses.update(over)
        for k in drop:
            ses.pop(k, None)
        st["session"] = ses
    return json.dumps(st)


def S(text, stamp=None):
    """Files holding `text` as state.json, and `stamp` as stamp.json when given."""
    files = {D + "state.json": text}
    if stamp is not None:
        files[D + "stamp.json"] = json.dumps(stamp)
    return files


# (name, files, dirs, since, max_age)
CASES = [
    ("ready", S(state()), [], None, None),
    ("ready-with-hold", S(state(hold="HOLD until the sample reset")), [], None, None),
    ("ready-open-task", S(state(goals=(), tasks=({"id": "zq-T01", "status": "open"},))), [], None, None),
    ("ready-running-task", S(state(goals=(), tasks=({"id": "zq-T01", "status": "running"},))), [], None, None),
    ("ready-owed-none", S(state(drop=("owed",), owed_none=True)), [], None, None),
    ("ready-max-age-future-write", S(state(written_at=FUTURE_AT, written_epoch=FUTURE_EP)), [], None, 30.0),
    ("ready-since-before-write", S(state()), [], str(W_EP - 1), None),
    ("ready-stamp-dropped-after-newer-write", S(state(), {"v": 2, "changed_epoch": W_EP + 600}), [], None, None),
    ("ready-minute-precision-same-minute", S(state(drop=("written_epoch",)), {"v": 3, "changed_epoch": W_EP + 30}),
     [], None, None),
    ("task-missing", S(state(drop=("task",))), [], None, None),
    ("task-vague", S(state(task=" TBD ")), [], None, None),
    ("task-short", S(state(task="ab")), [], None, None),
    ("task-needs-owner-input", S(state(task="Needs owner input: what is the task?")), [], None, None),
    ("task-not-a-string", S(state(task=12)), [], None, None),
    ("next-missing", S(state(drop=("next",))), [], None, None),
    ("next-placeholder", S(state(next="x")), [], None, None),
    ("next-vague", S(state(next="main")), [], None, None),
    ("no-open-work", S(state(goals=({"id": "zq-G01", "status": "done"},),
                             tasks=({"id": "zq-T01", "status": "closed"},))), [], None, None),
    ("owed-missing", S(state(drop=("owed",))), [], None, None),
    ("owed-none-false", S(state(drop=("owed",), owed_none=False)), [], None, None),
    # #12298: `not ses.get("owed_none")` is truthiness: every falsy value leaves owed unrecorded.
    ("owed-none-null", S(state(drop=("owed",), owed_none=None)), [], None, None),
    ("owed-none-zero", S(state(drop=("owed",), owed_none=0)), [], None, None),
    ("owed-none-zero-float", S(state(drop=("owed",), owed_none=0.0)), [], None, None),
    ("owed-none-empty-string", S(state(drop=("owed",), owed_none="")), [], None, None),
    ("owed-none-empty-list", S(state(drop=("owed",), owed_none=[])), [], None, None),
    ("owed-none-empty-object", S(state(drop=("owed",), owed_none={})), [], None, None),
    ("ready-owed-none-one", S(state(drop=("owed",), owed_none=1)), [], None, None),
    ("ready-owed-none-text", S(state(drop=("owed",), owed_none="none")), [], None, None),
    ("ready-owed-none-list", S(state(drop=("owed",), owed_none=[0])), [], None, None),
    ("ready-owed-none-overflow", S(state(drop=("owed",), owed_none="@INF@").replace('"@INF@"', "1e400")),
     [], None, None),
    ("crons-missing", S(state(drop=("crons",))), [], None, None),
    ("stale-stamp", S(state(), {"v": 3, "changed_epoch": W_EP + 600}), [], None, None),
    ("stale-minute-precision", S(state(drop=("written_epoch",)), {"v": 3, "changed_epoch": W_EP + 90}),
     [], None, None),
    ("stale-since-iso", S(state()), [], "2999-01-01T00:00Z", None),
    ("stale-since-epoch-equal", S(state()), [], str(W_EP), None),
    ("stale-max-age", S(state()), [], None, 30.0),
    ("stale-no-write", S(state(drop=("written_at", "written_epoch"))), [], None, None),
    ("hold-only", S(state(session={"hold": "HOLD since 01:49Z"}, goals=())), [], None, None),
    ("several-reasons", S(state(session={"written_at": W_AT, "written_epoch": W_EP}, goals=()),
                          {"v": 3, "changed_epoch": W_EP + 600}), [], None, None),
    ("no-session-key", S(state(session=False, goals=())), [], None, None),
    ("missing-state-dir", {}, [], None, None),
    ("missing-state-file", {}, [D], None, None),
    ("state-is-a-directory", {}, [D + "state.json"], None, None),
    ("state-empty", S(""), [], None, None),
    ("state-not-json", S("{oops"), [], None, None),
    ("state-extra-data", S('{"code": "ar"} x'), [], None, None),
    ("state-not-utf8", {D + "state.json": {"hex": "ff7b7d"}}, [], None, None),
    ("state-bad-shape", S('{"code": "ar", "v": 1}'), [], None, None),
    ("state-session-not-object", S(json.dumps({"code": "ar", "v": 3, "next": {}, "goals": [], "items": [],
                                               "tasks": [], "session": None})), [], None, None),
    ("since-unreadable", S(state()), [], "later", None),
]


def build(project, files, dirs):
    for d in dirs:
        os.makedirs(os.path.join(project, d), exist_ok=True)
    for rel, body in files.items():
        p = os.path.join(project, rel)
        os.makedirs(os.path.dirname(p), exist_ok=True)
        data = bytes.fromhex(body["hex"]) if isinstance(body, dict) else body.encode("utf-8")
        with open(p, "wb") as f:
            f.write(data)


def main():
    cases = []
    for name, files, dirs, since, max_age in CASES:
        project = tempfile.mkdtemp()
        try:
            build(project, files, dirs)
            code, reasons, info = datg_ready.op_ready(project, since, max_age)
        finally:
            shutil.rmtree(project)
        reasons = [r.replace(project, "<P>") for r in reasons]
        assert project not in json.dumps(info), name
        cases.append({"name": name, "files": files, "dirs": dirs, "since": since, "max_age": max_age,
                      "code": code, "reasons": reasons, "info": info})
    ran = ["datg_ready.py", "datg_read.py", "datg_store.py"]
    bundled = freeze_source.bundled_source(TOOLS, COMMIT, ran)
    json.dump({"bundled_source": bundled, "cases": cases}, sys.stdout, indent=1, ensure_ascii=False)
    sys.stdout.write("\n")
    shutil.rmtree(os.path.dirname(os.path.dirname(os.path.dirname(SRC))))


main()
