"""Records the Remote Control and Architect-name goldens for tests/architect_name_parity.rs (#12294 C4b).

Usage: python3 -I gen.py <architect checkout> <freeze sha> <out.json>
Exports `scripts/` at the freeze commit (git archive, read-only; freeze_source.extract), loads the frozen
fleet-poll.py by path and calls four of its functions; `log` is replaced by a list so its messages are kept.
- `rc_restore`: `run_rc_restore(session, rename_only)` with `subprocess.run` scripted (`proc`: {code, stdout},
  {"raise": "timeout"} or {"raise": "oserror", "msg"}); `expect` holds the argv (script by base name), the
  timeout passed and the (status, detail) result.
- `rc_step`, `architect_rc`, `architect_name`: a case is a list of steps on one `state`. A step's `info` is
  `parse_pane(capture)` updated by `set`; `runs` are the runner's answers in call order; for the Architect steps
  `owners` and `fresh` are the owner read's and re-check capture's answers in call order (a string, or
  {"raise": msg}, raised as TmuxError("<verb>: msg") the way `tmux()` words it). `owners` null is `owner=None`.
  `expect` per step holds the alerts, the runner calls, the tmux reads in order, `ran`, `fanout`, the log
  messages and the state afterwards.
Every value is synthetic; no tmux, script or pane is touched.
"""
import importlib.util
import json
import os
import subprocess
import sys

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
import freeze_source  # noqa: E402

CHECKOUT, FREEZE, OUT = sys.argv[1], sys.argv[2], sys.argv[3]
SRC = freeze_source.extract(CHECKOUT, FREEZE)
sys.path.insert(0, SRC)
spec = importlib.util.spec_from_file_location("fleet_poll", os.path.join(SRC, "fleet-poll.py"))
fp = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fp)

NOW = 1_797_325_200.0          # 2026-12-15T09:00:00Z
PANE = "%5"
SUP = "tm-architect"


def pane(label=SUP, box="", suggestion=False, busy=False, rc=None, account="work"):
    """A Claude Code screen: last turn, status, the input box (top rule labelled `label`), the status line."""
    rows = ["⏺ Done with the task.", "", "✻ Thinking… (12s · esc to interrupt)" if busy else "✻ Worked for 3m 2s", ""]
    text = f"\x1b[2m{box}\x1b[0m" if suggestion else box
    rows += ["─" * 40 + (f" {label} " + "─" * 4 if label else ""), f"❯ {text}", "─" * 44]
    status = " | ".join(["  Opus 4.6", f"✻{account}" if account else "x", "ctx 20%"]) + " |"
    status += {"failed": " /rc failed", "active": " · /rc", None: ""}[rc]
    return "\n".join(rows + [status]) + "\n"


DIALOG = "⏺ I will edit the file.\n\nDo you want to proceed?\n❯ 1. Yes\n  2. No\n\nEsc to cancel\n"
IDLE, UNNAMED, OTHER = pane(), pane(label=""), pane(label="other")
BUSY, TYPED = pane(label="", busy=True), pane(label="", box="hello")
RC_FAILED = pane(rc="failed")
OK, FAIL, SKIP = ["restored", "https://claude.ai/code/s1"], ["failed", "no url found"], ["skipped", "pane busy"]


def st(n, **kw):
    """One step at NOW + n seconds."""
    return dict({"now": NOW + n}, **kw)


RESTORE = [
    {"name": "restored-url", "session": SUP, "proc": {"code": 0, "stdout": f"{SUP} restored https://claude.ai/code/s1\n"}},
    {"name": "rename-only", "session": SUP, "rename_only": True, "proc": {"code": 0, "stdout": f"x\n{SUP} renamed {SUP}\n"}},
    {"name": "skipped-exit-2", "session": "tm-a", "proc": {"code": 2, "stdout": "tm-a skipped input typed\nnoise\n"}},
    {"name": "failed-with-detail", "session": "tm-a", "proc": {"code": 1, "stdout": "tm-a a first\ntm-a failed no url found\n"}},
    {"name": "failed-no-matching-line", "session": "tm-a", "proc": {"code": 3, "stdout": "tm-ab failed x y\n tm-a x y\n"}},
    {"name": "matching-line-one-space", "session": "tm-a", "proc": {"code": 0, "stdout": "tm-a a b c\ntm-a ok\n"}},
    {"name": "signal-exit", "session": "tm-a", "proc": {"code": -9, "stdout": ""}},
    {"name": "crlf-lines", "session": "tm-a", "proc": {"code": 0, "stdout": "tm-a restored  two  spaces\r\n"}},
    {"name": "timeout", "session": "tm-a", "proc": {"raise": "timeout"}},
    {"name": "oserror", "session": "tm-a", "proc": {"raise": "oserror", "msg": "Permission denied"}},
]

RC_STEP = [
    {"name": "no-marker-clears-the-session", "state": {"rc": {"tm-a": {"last": 5, "skips": 2}, "tm-b": {"last": 1, "skips": 0}}},
     "steps": [st(0, session="tm-a", capture=IDLE)]},
    {"name": "restore-then-debounce-then-fail", "state": {}, "steps": [
        st(0, session="tm-a", capture=RC_FAILED, runs=[OK]),
        st(100, session="tm-a", capture=RC_FAILED),
        st(600.25, session="tm-a", capture=RC_FAILED, runs=[["failed", ""]]),
        st(700, session="tm-a", capture=IDLE)]},
    {"name": "busy-skips-alert-from-three", "state": {}, "steps": [
        st(0, session="tm-a", capture=pane(rc="failed", busy=True)),
        st(30, session="tm-a", capture=pane(rc="failed", busy=True)),
        st(60, session="tm-a", capture=pane(rc="failed", busy=True)),
        st(90, session="tm-a", capture=pane(rc="failed", busy=True)),
        st(120, session="tm-a", capture=RC_FAILED, runs=[OK])]},
    {"name": "typed-and-runner-skips-count-together", "state": {}, "steps": [
        st(0, session="tm-a", capture=pane(rc="failed", box="hi")),
        st(30, session="tm-a", capture=RC_FAILED, runs=[SKIP]),
        st(60, session="tm-a", capture=pane(rc="failed", box="hi"))]},
    {"name": "suggestion-is-idle-for-a-pm", "state": {}, "steps": [
        st(0, session="tm-a", capture=pane(rc="failed", box="try", suggestion=True), runs=[OK])]},
    {"name": "suggestion-is-not-idle-for-empty-only", "state": {}, "steps": [
        st(0, session="tm-a", capture=pane(rc="failed", box="try", suggestion=True), idle_boxes=["empty"])]},
    {"name": "stored-last-debounces", "state": {"rc": {"tm-a": {"last": NOW - 599, "skips": 1}}}, "steps": [
        st(0, session="tm-a", capture=RC_FAILED),
        st(1, session="tm-a", capture=RC_FAILED, runs=[FAIL])]},
]

ARCH_RC = [
    {"name": "first-sight-records-the-account", "state": {}, "steps": [st(0, capture=IDLE, owners=[])]},
    {"name": "null-record-counts-as-none", "state": {"architect_account": None}, "steps": [
        st(0, capture=pane(account="home"), owners=[])]},
    {"name": "account-change-restores-and-fans-out", "state": {"architect_account": "work"}, "steps": [
        st(0, capture=pane(account="home"), owners=[SUP], fresh=[IDLE], runs=[OK])]},
    {"name": "account-change-with-rc-active-types-nothing", "state": {"architect_account": "work"}, "steps": [
        st(0, capture=pane(account="home", rc="active"), owners=[])]},
    {"name": "failed-restore-keeps-the-record-and-retries", "state": {"architect_account": "work"}, "steps": [
        st(0, capture=pane(account="home"), owners=[SUP], fresh=[IDLE], runs=[FAIL]),
        st(300, capture=pane(account="home"), owners=[]),
        st(600, capture=pane(account="home"), owners=[SUP], fresh=[IDLE], runs=[OK])]},
    {"name": "rc-failed-same-account-no-fanout", "state": {"architect_account": "work"}, "steps": [
        st(0, capture=RC_FAILED, owners=[SUP], fresh=[IDLE], runs=[OK])]},
    {"name": "rc-failed-and-rc-active-still-restores", "state": {"architect_account": "work"}, "steps": [
        st(0, capture=pane(account="home"), set={"rc_failed": True, "rc_active": True}, owners=[SUP], fresh=[IDLE],
           runs=[OK])]},
    {"name": "no-account-on-screen", "state": {"architect_account": "work"}, "steps": [
        st(0, capture=pane(account=None, rc="failed"), owners=[SUP], fresh=[IDLE], runs=[OK])]},
    {"name": "suggestion-box-skips-and-alerts-at-three", "state": {}, "steps": [
        st(0, capture=pane(rc="failed", box="try", suggestion=True), owners=[]),
        st(30, capture=pane(rc="failed", box="try", suggestion=True), owners=[]),
        st(60, capture=pane(rc="failed", box="try", suggestion=True), owners=[])]},
    {"name": "owner-mismatch-is-a-skip", "state": {}, "steps": [
        st(0, capture=RC_FAILED, owners=["tm-architect-questions"]),
        st(30, capture=RC_FAILED, owners=["tm-architect-questions"]),
        st(60, capture=RC_FAILED, owners=["tm-architect-questions"])]},
    {"name": "owner-read-error-is-a-skip", "state": {"rc": {SUP: {"last": 0, "skips": 2}}}, "steps": [
        st(0, capture=RC_FAILED, owners=[{"raise": "no server running on /tmp/tmux-501/default"}])]},
    {"name": "recheck-capture-error-is-a-skip", "state": {"rc": {SUP: {"last": 0, "skips": 2}}}, "steps": [
        st(0, capture=RC_FAILED, owners=[SUP], fresh=[{"raise": "can't find pane: %5"}])]},
    {"name": "recheck-busy-is-a-skip", "state": {"rc": {SUP: {"last": 0, "skips": 2}}}, "steps": [
        st(0, capture=RC_FAILED, owners=[SUP], fresh=[BUSY])]},
    {"name": "recheck-dialog-is-a-skip", "state": {}, "steps": [
        st(0, capture=RC_FAILED, owners=[SUP], fresh=[DIALOG])]},
    {"name": "recheck-typed-is-a-skip", "state": {}, "steps": [
        st(0, capture=RC_FAILED, owners=[SUP], fresh=[TYPED])]},
    {"name": "no-owner-check", "state": {}, "steps": [
        st(0, capture=RC_FAILED, owners=None, fresh=[IDLE], runs=[OK])]},
    {"name": "runner-skip-still-ran", "state": {}, "steps": [
        st(0, capture=RC_FAILED, owners=[SUP], fresh=[IDLE], runs=[SKIP])]},
]

ARCH_NAME = [
    {"name": "named-does-nothing", "state": {}, "steps": [st(0, capture=IDLE, owners=[])]},
    {"name": "no-box-does-nothing", "state": {}, "steps": [st(0, capture=DIALOG, owners=[])]},
    {"name": "unnamed-renames-then-debounces", "state": {}, "steps": [
        st(0, capture=UNNAMED, owners=[SUP], fresh=[UNNAMED], runs=[["restored", SUP]]),
        st(100, capture=UNNAMED, owners=[]),
        st(600, capture=OTHER, owners=[SUP], fresh=[OTHER], runs=[["restored", ""]]),
        st(700, capture=IDLE, owners=[])]},
    {"name": "busy-or-typed-types-nothing", "state": {}, "steps": [
        st(0, capture=BUSY, owners=[]),
        st(1, capture=TYPED, owners=[]),
        st(2, capture=pane(label="", box="try", suggestion=True), owners=[])]},
    {"name": "recheck-named-busy-or-dialog-types-nothing", "state": {}, "steps": [
        st(0, capture=UNNAMED, owners=[SUP], fresh=[IDLE]),
        st(1, capture=UNNAMED, owners=[SUP], fresh=[BUSY]),
        st(2, capture=UNNAMED, owners=[SUP], fresh=[DIALOG])]},
    {"name": "skip-waits-sixty-seconds", "state": {}, "steps": [
        st(0, capture=UNNAMED, owners=[SUP], fresh=[UNNAMED], runs=[SKIP]),
        st(30, capture=UNNAMED, owners=[]),
        st(60, capture=UNNAMED, owners=[SUP], fresh=[UNNAMED], runs=[["restored", SUP]])]},
    {"name": "two-failures-back-off-an-hour", "state": {}, "steps": [
        st(0, capture=UNNAMED, owners=[SUP], fresh=[UNNAMED], runs=[FAIL]),
        st(600, capture=UNNAMED, owners=[SUP], fresh=[UNNAMED], runs=[["failed", ""]]),
        st(1200, capture=UNNAMED, owners=[]),
        st(4200.5, capture=UNNAMED, owners=[SUP], fresh=[UNNAMED], runs=[FAIL]),
        st(4300, capture=IDLE, owners=[])]},
    {"name": "reconnect-without-rc-runs-the-full-restore", "reconnect": True, "state": {}, "steps": [
        st(0, capture=UNNAMED, owners=[SUP], fresh=[UNNAMED], runs=[OK])]},
    {"name": "reconnect-with-rc-active-renames-only", "reconnect": True, "state": {}, "steps": [
        st(0, capture=pane(label="", rc="active"), owners=[SUP], fresh=[UNNAMED], runs=[["restored", SUP]])]},
    {"name": "owner-mismatch-types-nothing", "state": {}, "steps": [
        st(0, capture=UNNAMED, owners=["tm-architect-questions"])]},
    {"name": "owner-read-error-is-logged", "state": {}, "steps": [
        st(0, capture=UNNAMED, owners=[{"raise": "no server running on /tmp/tmux-501/default"}])]},
    {"name": "recheck-capture-error-is-logged", "state": {}, "steps": [
        st(0, capture=OTHER, owners=[SUP], fresh=[{"raise": "can't find pane: %5"}])]},
    {"name": "no-owner-check", "state": {}, "steps": [
        st(0, capture=OTHER, owners=None, fresh=[OTHER], runs=[["restored", SUP]])]},
    {"name": "stored-skip-and-fails-gate-the-run", "state": {"architect_name": {"last": NOW - 100, "fails": 2, "skip": NOW - 30}},
     "steps": [st(0, capture=UNNAMED, owners=[]), st(31, capture=UNNAMED, owners=[]),
               st(3600, capture=UNNAMED, owners=[SUP], fresh=[UNNAMED], runs=[OK])]},
]


class Reads:
    """Scripted owner / capture answers; records ["owner"|"capture", pane] in call order."""

    def __init__(self, owners, fresh):
        self.owners, self.fresh, self.calls = list(owners or []), list(fresh), []

    def _answer(self, queue, kind, verb, p):
        self.calls.append([kind, p])
        a = queue.pop(0)
        if isinstance(a, dict):
            raise fp.TmuxError(f"{verb}: {a['raise']}")
        return a

    def owner(self, p):
        return self._answer(self.owners, "owner", "display-message", p)

    def capture(self, p):
        return self._answer(self.fresh, "capture", "capture-pane", p)


class Runner:
    def __init__(self, runs):
        self.runs, self.calls = list(runs), []

    def __call__(self, session, rename_only=False):
        self.calls.append([session, rename_only])
        return tuple(self.runs.pop(0))


def info_of(step):
    return dict(fp.parse_pane(step["capture"]), **step.get("set", {}))


def run_restore(case):
    seen = {}

    def fake_run(argv, **kw):
        seen["argv"], seen["timeout"] = [os.path.basename(argv[0]), *argv[1:]], kw.get("timeout")
        p = case["proc"]
        if p.get("raise") == "timeout":
            raise subprocess.TimeoutExpired(argv, kw.get("timeout"))
        if p.get("raise") == "oserror":
            raise OSError(p["msg"])
        return subprocess.CompletedProcess(argv, p["code"], stdout=p["stdout"], stderr="")

    real, fp.subprocess.run = fp.subprocess.run, fake_run
    try:
        result = fp.run_rc_restore(case["session"], rename_only=case.get("rename_only", False))
    finally:
        fp.subprocess.run = real
    return dict(seen, result=list(result))


def run_steps(case, fn):
    state, out = json.loads(json.dumps(case["state"])), []
    for step in case["steps"]:
        logs, runner = [], Runner(step.get("runs", []))
        fp.log = lambda msg, dry_run=False: logs.append(msg)
        reads = Reads(step.get("owners"), step.get("fresh", []))
        owner = None if step.get("owners") is None else reads.owner
        info, rec = info_of(step), {}
        if fn == "rc_step":
            boxes = tuple(step.get("idle_boxes", ("empty", "suggestion")))
            rec["alerts"] = fp.rc_step(state, step["session"], PANE, info, step["now"], runner, idle_boxes=boxes)
        elif fn == "architect_rc":
            rec["alerts"], rec["ran"], rec["fanout"] = fp.architect_rc_step(
                state, PANE, info, step["now"], runner=runner, capturer=reads.capture, owner=owner)
        else:
            rec["alerts"], rec["ran"] = fp.architect_name_step(
                state, PANE, info, step["now"], runner=runner, capturer=reads.capture, owner=owner,
                reconnect=case.get("reconnect", False))
        assert not runner.runs and not reads.owners and not reads.fresh, (case["name"], "unused answers")
        rec.update(calls=runner.calls, reads=reads.calls, log=logs, state=json.loads(json.dumps(state)))
        out.append(rec)
    return out


cases = [dict(c, fn="rc_restore", expect=run_restore(c)) for c in RESTORE]
for fn, group in (("rc_step", RC_STEP), ("architect_rc", ARCH_RC), ("architect_name", ARCH_NAME)):
    cases += [dict(c, fn=fn, expect=run_steps(c, fn)) for c in group]
golden = {"source": freeze_source.source(CHECKOUT, FREEZE, ["fleet-poll.py"], SRC), "now": NOW, "pane": PANE,
          "cases": cases}
with open(OUT, "w", encoding="utf-8") as f:
    json.dump(golden, f, indent=1, ensure_ascii=False)
    f.write("\n")
