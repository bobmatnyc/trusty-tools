"""Records golden_13005_stop.json: ilio-stop.py's first reject is `ilio.check`, which is `check_all[0]` (#13005).

Run: python3 -I gen_13005_stop.py <architect checkout> [freeze] > golden_13005_stop.json   (freeze defaults to 2b2096bf06)
Why: at the Architect freeze the Stop hook blocks on `ilio.check`, the first line of `check_all`, which includes the
planning problems and the dry run of the apply path, not only the grammar pass.
What: the gen_w3c2.py world (one synthetic ledger, a fixed clock, `ilio.apply_block` faked) at the freeze, for blocks
whose first reject comes from planning or the dry run, plus a grammar-first and a valid block as guards. Same case
shape as golden_w3c2.json's `stop` list.
Test: `ilio_stop_first_reject_is_check_all_at_the_freeze` (tests/hooks_w3c2_parity.rs).
"""
import contextlib
import importlib.util
import io
import json
import os
import shutil
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
import freeze_source  # noqa: E402

CHECKOUT = sys.argv[1]
SHA = sys.argv[2] if len(sys.argv) > 2 else "2b2096bf06"
SRC = freeze_source.extract(CHECKOUT, SHA)
sys.path.insert(0, SRC)
NOW = 1790000000.5
_gmtime = time.gmtime
time.time = lambda: NOW
time.gmtime = lambda s=None: _gmtime(NOW if s is None else s)
for k in ("ILIO_PROJECT", "ILIO_DIR", "ILIO_MODE", "ILIO_MAX_REJECTS", "ILIO_SESSION", "DATG_STATE_DIR",
          "DATG_SESSION", "TMUX_PANE", "CLAUDE_CODE_SESSION_ATTENDED", "DASHBOARD_ROOT"):
    os.environ.pop(k, None)

_spec = importlib.util.spec_from_file_location("ilio_stop", os.path.join(SRC, "ilio-stop.py"))
STOP = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(STOP)
import ilio  # noqa: E402

W = tempfile.mkdtemp()
# The gen_w3c2.py ledger: aq-T01 is running at 10%, nothing stored in `remaining`.
STATE = {"code": "aq", "v": 3, "next": {"G": 2, "D": 1, "A": 1, "T": 3}, "config": {},
         "goals": [{"id": "aq-G01", "rank": 1, "title": "Port the hooks", "finish": "", "status": "active",
                    "maps": ""}],
         "items": [],
         "tasks": [{"id": "aq-T01", "goal": "aq-G01", "title": "Port the stop hook", "status": "running",
                    "pct": 10, "est": "", "remaining": "", "progress_note": "", "created": "2026-11-30T10:00Z"},
                   {"id": "aq-T02", "goal": "aq-G01", "title": "Port the dedupe", "status": "open",
                    "pct": 0, "est": "", "remaining": "", "progress_note": "", "created": "2026-11-30T10:00Z"}],
         "session": {}}


def asst(text):
    return json.dumps({"type": "assistant", "message": {"role": "assistant",
                                                        "content": [{"type": "text", "text": text}]}})


def user(text):
    return json.dumps({"type": "user", "message": {"role": "user", "content": text}})


def block(body):
    return "Ported.\n```il\n" + body + "\n```"


def stop_case(name, lines, ledger="ok"):
    w = os.path.join(W, "stop-" + name)
    d = os.path.join(w, "il", ".trusty-mpm", "datg")
    os.makedirs(d)
    with open(os.path.join(d, "state.json"), "w", encoding="utf-8") as f:
        f.write(json.dumps(STATE) if ledger == "ok" else ledger)
    idir = os.path.join(w, "ilio")
    os.makedirs(idir)
    with open(os.path.join(w, "t.jsonl"), "w", encoding="utf-8") as f:
        f.write("\n".join(lines) + "\n")
    stdin = json.dumps({"transcript_path": os.path.join(w, "t.jsonl"), "session_id": "s1"})
    env = {"ILIO_PROJECT": os.path.join(w, "il"), "ILIO_DIR": idir, "DASHBOARD_ROOT": os.path.join(w, "dash")}
    os.environ.update(env)
    calls = []

    def fake_apply(text, proj=None):
        calls.append(text)
        return "wrote 1 op(s)"

    ilio.apply_block = fake_apply
    out, err = io.StringIO(), io.StringIO()
    old_in = sys.stdin
    sys.stdin = io.StringIO(stdin)
    try:
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            code = STOP.main()
    finally:
        sys.stdin = old_in
        for k in env:
            os.environ.pop(k, None)
    files = {}
    for n in sorted(os.listdir(idir)):
        with open(os.path.join(idir, n), encoding="utf-8") as f:
            files[n] = f.read()
    rel = lambda s: s.replace(w, "<W>")
    return {"name": name, "stdin": rel(stdin), "transcript": lines, "env": {}, "apply": "ok", "rejects": None,
            "ledger": ledger, "ilio_dir": True, "lib": None, "stdout": rel(out.getvalue()), "stderr": rel(err.getvalue()),
            "exit": code, "applied": len(calls), "files": {k: rel(v) for k, v in files.items()}}


def main():
    U = user("hi")
    cases = [
        # Planning: a `new: T` with no done_when.
        stop_case("plan-new-t-no-done-when", [U, asst(block("task: aq-T01\ndone: ported the reader\npct: 20\n"
                                                             "new: T \"Port the rest\"\nnext: port the counter"))]),
        # Planning: pct unchanged while done: claims progress and nothing is stored in `remaining`.
        stop_case("plan-pct-stale", [U, asst(block("task: aq-T01\ndone: ported more\npct: 10\nnext: port the counter"))]),
        # The dry run: `remaining` over datg's 80-character cap.
        stop_case("dry-run-remaining-long", [U, asst(block("task: aq-T01\ndone: ported the reader\npct: 20\nremaining: "
                                                            + "r" * 86 + "\nnext: port the counter"))]),
        # #13005 fix round: a session record of about 3 KB is under the freeze's 8192 B cap (D9v); the hook accepts it.
        stop_case("session-record-3k", [U, asst(block("task: aq-T01\ndone: ported the reader\npct: 20\nnext: port the counter"))],
                  ledger=json.dumps(dict(STATE, session={"refs": [{"key": "p%02d" % i, "value": "v" * 200}
                                                                    for i in range(12)]}))),
        # Guards: a grammar reject still comes first; a valid block still passes and applies.
        stop_case("grammar-first", [U, asst(block("task: aq-T01\ndone: ported\npct: 101\nnew: T \"Port the rest\"\nnext: more"))]),
        stop_case("valid", [U, asst(block("task: aq-T01\ndone: ported the reader\npct: 20\nnext: port the counter"))]),
    ]
    src = freeze_source.source(CHECKOUT, SHA, ["ilio-stop.py"], SRC)
    rel = lambda o: json.loads(json.dumps(o, ensure_ascii=False).replace(W, "<W>"))
    json.dump({"source": src, "now": NOW, "state": STATE, "stop": rel(cases)}, sys.stdout, indent=1, ensure_ascii=False)
    sys.stdout.write("\n")
    shutil.rmtree(W, ignore_errors=True)


main()
