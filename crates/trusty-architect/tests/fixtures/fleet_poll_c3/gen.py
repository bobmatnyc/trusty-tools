"""Records the fleet-poll tailscale and account_change goldens for tests/fleet_poll_c3.rs (#12294 C3).

Usage: python3 -I gen.py <architect checkout> <freeze sha> <out.json>
Exports `scripts/` at the freeze commit (git archive, read-only; freeze_source.extract), loads the frozen
fleet-poll.py by path and calls:
- tailscale_alerts(state, NOW, dry_run, run, sleep, off_file, cli="/ts") with a scripted `run`: each call takes
  the next response, {"out": text} or {"raise": class} (FileNotFoundError or TimeoutExpired). `off` makes the
  off file exist. `expect` holds the alerts, the state after, every call as [argv, timeout] and every sleep.
- account_change_alerts(state, NOW, detect) with `detect` returning `acct`. `expect` holds the alerts and the
  state after.
No tailscale, tmux, claude.json or network is touched; every value is synthetic.
"""
import importlib.util
import json
import os
import subprocess
import sys
import tempfile

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
import freeze_source  # noqa: E402

CHECKOUT, FREEZE, OUT = sys.argv[1], sys.argv[2], sys.argv[3]
SRC = freeze_source.extract(CHECKOUT, FREEZE)
sys.path.insert(0, SRC)
spec = importlib.util.spec_from_file_location("fleet_poll", os.path.join(SRC, "fleet-poll.py"))
fp = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fp)

NOW = 1_791_600_000.0


def js(state):
    return json.dumps({"BackendState": state})


STOPPED, RUNNING = js("Stopped"), js("Running")
ASKING = "failed to connect to local tailscaled; Is Tailscale running?"
TS = [
    {"name": "running-clears-state", "state": {"tailscale": {"attempts": 2, "fp": "repair-failed-2"}}, "seq": [{"out": RUNNING}]},
    {"name": "starting", "state": {}, "seq": [{"out": js("Starting")}]},
    {"name": "cli-missing", "state": {}, "seq": [{"raise": "FileNotFoundError"}]},
    {"name": "cli-timeout", "state": {}, "seq": [{"raise": "TimeoutExpired"}]},
    {"name": "unreadable", "state": {}, "seq": [{"out": "garbage"}]},
    {"name": "json-list-unreadable", "state": {}, "seq": [{"out": "[1, 2]"}]},
    {"name": "needs-login", "state": {}, "seq": [{"out": js("NeedsLogin")}]},
    {"name": "needs-machine-auth", "state": {}, "seq": [{"out": js("NeedsMachineAuth")}]},
    {"name": "off-file", "state": {}, "off": True, "seq": [{"out": "Tailscale is stopped."}]},
    {"name": "dry-run", "state": {}, "dry_run": True, "seq": [{"out": STOPPED}]},
    {"name": "repair-ok", "state": {}, "seq": [{"out": STOPPED}, {"out": ""}, {"out": STOPPED}, {"out": ""}, {"out": RUNNING}]},
    {"name": "repair-waits-then-fails", "state": {}, "seq": [{"out": js(5)}, {"out": ""}, {"out": ASKING}, {"out": ASKING},
                                                           {"out": STOPPED}, {"out": ""}, {"out": STOPPED}]},
    {"name": "repair-wait-timeout", "state": {}, "seq": [{"out": STOPPED}, {"out": ""}] + [{"out": ASKING}] * 11},
    {"name": "repair-up-timeout", "state": {}, "seq": [{"out": STOPPED}, {"out": ""}, {"out": RUNNING}, {"raise": "TimeoutExpired"}]},
    {"name": "repair-open-missing", "state": {}, "seq": [{"out": STOPPED}, {"raise": "FileNotFoundError"}]},
    {"name": "retry-held", "state": {"tailscale": {"last_repair": NOW - 100, "attempts": 1, "fp": "repair-failed-1", "detail": "held detail"}},
     "seq": [{"out": STOPPED}]},
    {"name": "retry-due", "state": {"tailscale": {"last_repair": NOW - 400, "attempts": 1, "fp": "repair-failed-1", "detail": "old"}},
     "seq": [{"out": STOPPED}, {"out": ""}, {"out": "{}"}, {"out": js("NoState")}, {"out": ""}, {"out": STOPPED}]},
    {"name": "no-state", "state": None, "seq": [{"out": STOPPED}, {"out": ""}, {"out": RUNNING}, {"out": ""}, {"out": RUNNING}]},
]

ACCT = [
    {"name": "first-sight", "state": {}, "acct": "a@x"},
    {"name": "same", "state": {"account_seen": "a@x"}, "acct": "a@x"},
    {"name": "changed", "state": {"account_seen": "a@x"}, "acct": "b@y"},
    {"name": "none-found", "state": {"account_seen": "a@x"}, "acct": None},
    {"name": "empty-found", "state": {"account_seen": "a@x"}, "acct": ""},
    {"name": "stored-null", "state": {"account_seen": None}, "acct": "b@y"},
    {"name": "stored-number", "state": {"account_seen": 5}, "acct": "b@y"},
]


def run_ts(case, tmp):
    calls, sleeps, seq = [], [], list(case["seq"])

    def run(cmd, timeout):
        calls.append([list(cmd), timeout])
        r = seq.pop(0)
        if "raise" in r:
            raise FileNotFoundError(2, "No such file") if r["raise"] == "FileNotFoundError" else subprocess.TimeoutExpired(cmd, timeout)
        return 0, r["out"]

    off = os.path.join(tmp, "tailscale-repair.off")
    if case.get("off"):
        open(off, "w").close()
    elif os.path.exists(off):
        os.remove(off)
    state = json.loads(json.dumps(case["state"]))
    alerts = fp.tailscale_alerts(state, NOW, case.get("dry_run", False), run=run, sleep=sleeps.append, off_file=off, cli="/ts")
    alerts = [dict(a, detail=a["detail"].replace(tmp, "$TMP"), display=a["display"].replace(tmp, "$TMP")) for a in alerts]
    return {"alerts": alerts, "state": state, "calls": calls, "sleeps": sleeps}


def run_acct(case):
    state = json.loads(json.dumps(case["state"]))
    alerts = fp.account_change_alerts(state, NOW, detect=lambda: case["acct"])
    return {"alerts": alerts, "state": state}


with tempfile.TemporaryDirectory() as tmp:
    tmp = os.path.realpath(tmp)
    ts = [dict(c, expect=run_ts(c, tmp)) for c in TS]
acct = [dict(c, expect=run_acct(c)) for c in ACCT]
golden = {"source": freeze_source.source(CHECKOUT, FREEZE, ["fleet-poll.py"], SRC), "now": NOW, "tailscale": ts, "account_change": acct}
with open(OUT, "w", encoding="utf-8") as f:
    json.dump(golden, f, indent=1, ensure_ascii=False)
    f.write("\n")
