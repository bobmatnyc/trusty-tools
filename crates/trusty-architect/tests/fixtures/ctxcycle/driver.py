"""Runs the frozen ctx-cycle.py's main() once per run of one golden case (#12289 W3a-3).

Run by gen.py: python3 -I driver.py <scripts dir> <case.json> <result.json> <prog>
The case's world is already written under <W>. The script's own test seams are
replaced: `clock` and `sleep` by a fake clock starting at T0 (sleep advances it),
`tmux` by a fake pane that records every call's argv and reacts to submitted
lines as the case says (the frozen scripts/test_ctx_cycle.py's Pane and World).
DATG_CMD is a stub datg.py run as a subprocess: it reads DATG_STATE_DIR, so the
script's datg_env is exercised. Nothing reaches tmux, a real session or the
network. Every name is synthetic.
"""
import contextlib
import importlib.util
import io
import json
import os
import sys
import traceback

SRC, CASE, OUT = sys.argv[1], sys.argv[2], sys.argv[3]
sys.argv[0] = sys.argv[4]  # argparse's prog: the port's program name
with open(CASE) as f:
    case = json.load(f)
W = case["w"]
T0 = case["t0"]
R = "─" * 40

spec = importlib.util.spec_from_file_location("ctx_cycle", os.path.join(SRC, "ctx-cycle.py"))
cc = importlib.util.module_from_spec(spec)
spec.loader.exec_module(cc)
cw = cc.ctx_watch


class Pane:
    """One fake tmux session: renders the screen, records every call."""

    def __init__(self, p):
        self.name, self.box, self.agents = p["name"], p.get("box", ""), p.get("agents", 0)
        self.dialog, self.spinning = p.get("dialog", False), p.get("spinning", False)
        self.dim, self.cleared, self.echo = p.get("dim", False), False, p.get("echo")
        self.calls = []

    def render(self):
        out = [] if self.cleared else ["⏺ old work", ""]
        if self.spinning:
            out.append("✻ Working… (esc to interrupt)")
        shown = f"\x1b[2m{self.box}\x1b[0m" if self.dim and self.box else self.box
        out += [R, f"❯ {shown}", R, "  ⏵⏵ bypass permissions on (shift+tab to cycle)"]
        if self.dialog:
            out += ["Do you want to proceed?", "❯ 1. Yes", "  2. No"]
        out += ["  ◯ code-critic  Reading bundle   45s · ↓ 1.0k tokens"] * self.agents
        return "\n".join(out) + "\n"

    def __call__(self, *args):
        self.calls.append(list(args))
        if args[0] == "display-message":
            return self.name + "\n"
        if args[0] == "capture-pane":
            return self.render()
        assert args[0] == "send-keys"
        if "-l" in args:
            text = args[-1]
            self.box = self.echo if self.echo is not None else text
            self.dim = False
        else:
            text, self.box = self.box, ""
            react(text)
        return ""


t = [T0]
pane = None


def path(rel):
    return os.path.join(W, rel)


def write(rel, text, mode="w"):
    os.makedirs(os.path.dirname(path(rel)), exist_ok=True)
    with open(path(rel), mode) as f:
        f.write(text)


def il_path():
    return path(case["il_file"])


def il_update(**kv):
    with open(il_path()) as f:
        st = json.load(f)
    st["session"].update(kv)
    write(case["il_file"], json.dumps(st))


def react(text):
    """What Claude Code and the PM do after a submitted line (the case's `react`)."""
    r = case["react"]
    if text == "/clear" and r.get("clear"):
        pane.cleared = True
        write("sessions/1.json", json.dumps({"pid": 1, "sessionId": "sid2", "tmux": f"{pane.name}:@1.%1",
                                             "updatedAt": 1}))
    elif "Context cleared by the IL cycle" in text and r.get("resume"):
        turns = [(5, 90_000, None)] + [tuple(x) for x in r.get("turns", [])]
        for dt, ctx, tool in turns:
            msg = {"usage": {"input_tokens": ctx}}
            if tool:
                msg = {"id": f"m{dt}", "usage": {"input_tokens": ctx},
                       "content": [{"type": "tool_use", "name": tool, "input": {}}]}
            write("projects/-p/sid2.jsonl", json.dumps({"type": "assistant", "timestamp": cw.iso(t[0] + dt),
                                                        "message": msg}) + "\n", "a")
        il_update(written_at=cw.iso(t[0] + 5))
        if r.get("carry") is not None:
            write("projects/-p/sid2.jsonl", json.dumps({"type": "attachment", "attachment": {
                "type": "session_cron_carry", "tasks": [], "otherArmed": [{"id": i} for i in r["carry"]]}}) + "\n",
                "a")


def sleep(n):
    t[0] += n


cc.clock = lambda: t[0]
cc.sleep = sleep
results = []
for run in case["runs"]:
    if "pane" in run or pane is None:
        pane = Pane(dict(case["pane"], **run.get("pane", {})))
    cc.tmux = pane
    for rel, text in run.get("files", {}).items():
        if text is None:
            os.remove(path(rel))
        else:
            write(rel, text)
    if run.get("il"):
        il_update(**{k: (cw.iso(T0 + v) if isinstance(v, int) else v) for k, v in run["il"].items()})
    for rel, age in run.get("mtimes", {}).items():
        os.utime(path(rel), (T0 - age, T0 - age))
    t0 = t[0]
    out, err = io.StringIO(), io.StringIO()
    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
        try:
            code = cc.main(run["argv"])
        except SystemExit as e:
            code = e.code if isinstance(e.code, int) else 1
        except Exception:  # noqa: BLE001 — recorded as the script's crash
            traceback.print_exc()
            code = 1
    results.append({"argv": run["argv"], "stdout": out.getvalue(), "stderr": err.getvalue(), "code": code,
                    "calls": pane.calls, "start": t0, "end": t[0]})
    pane.calls = []
with open(OUT, "w") as f:
    json.dump(results, f)
