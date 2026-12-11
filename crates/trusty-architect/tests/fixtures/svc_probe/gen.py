"""Records the svc_probe.poll goldens for tests/svc_probe_parity.rs (#12294 C4a).

Usage: python3 -I gen.py <architect checkout> <freeze sha> <out.json>
Exports `scripts/` at the freeze commit (git archive, read-only; freeze_source.extract), loads the frozen
fleet-poll.py by path and calls its `svc_probe.poll(now, alert, dry_run, io, checks, state_file)` the way
`svc_probe_alerts` does, with the frozen `alert` as make_alert. `io` is scripted: `ps` answers the step's
command lines (or raises RuntimeError("ps failed") when `ps` is null), `http` answers from the step's table
({url: [status, body]}, else [0, "ConnectionRefusedError"]), `read` is the script's own `real_read` on files
under one temp HOME written `$TMP`. A case is a list of steps on one world: `checks` (with `$TMP`), the state
file's text before the first step (`state`, absent: no file), and per step `now`, `dry_run`, `ps`, `http`
and `append` ({file under $TMP: text}). `expect` per step holds the alerts, the exception the poll raised
("Class: message" or null) and the state file's exact text afterwards (null: no file).
Every value is synthetic; no real process, route, log or service is read.
"""
import importlib.util
import json
import os
import shutil
import sys
import tempfile

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
import freeze_source  # noqa: E402

CHECKOUT, FREEZE, OUT = sys.argv[1], sys.argv[2], sys.argv[3]
SRC = freeze_source.extract(CHECKOUT, FREEZE)
sys.path.insert(0, SRC)
for k in ("SVC_PROBE_CHECKS", "SVC_PROBE_STATE", "PYTEST_CURRENT_TEST"):
    os.environ.pop(k, None)
spec = importlib.util.spec_from_file_location("fleet_poll", os.path.join(SRC, "fleet-poll.py"))
fp = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fp)
sp = fp.svc_probe

NOW = 1_791_600_000.0
LIST = "http://127.0.0.1:9/api/assistants"
PAGE = "http://127.0.0.1:9/"


def svc(**kw):
    base = {"id": "ta", "owner": "tm-ta", "assistants_url": LIST, "fallback_assistants": ["fb1"],
            "process": {"binary": "ta", "subcommand": "ask-daemon"}, "routes": [], "logs": [],
            "alert_levels": ["ERROR", "FATAL", "PANIC"], "benign": ["not installed"], "confirm_cycles": 2, "quiet_s": 600}
    base.update(kw)
    return base


LISTED = {LIST: [200, json.dumps({"assistants": [{"id": "a1"}, {"id": "a2"}, "x", {"id": ""}]})]}
PS_BOTH = ["/usr/local/bin/ta ask-daemon a1", "/opt/ta/bin/ta ask-daemon a2 --port 9"]
PS_A1 = ["/usr/local/bin/ta ask-daemon a1", "ta ask-daemon", "grep -f ta-ask-daemon a2", "/bin/tab ask-daemon a2"]
PS_GREP = ["grep ta ask-daemon a2", "ta ask-daemon a1"]  # a grep line naming the triple counts as present
ERR = "2026-10-10T02:39:00.123Z ERROR worker 4521: job 0f3a9c2be1d4 failed after 3 tries\n"
ERR2 = "2026-10-10T02:39:30Z ERROR worker 77: job deadbeef0099 failed after 12 tries\n"
ANSI = "\x1b[31m12/Oct/2026 10:00:00 FATAL\x1b[0m panic in handler 9\n"
WARN = "2026-10-10 02:39:00 WARNING slow reply 1500ms\n"
BENIGN = "ERROR binary not installed on this machine\n"
INFO = "2026-10-10T02:39:00Z INFO all good 1\n"
LOWER = "error: not a level word, ERRORS neither, but xERROR no\n"
LATE = "x" * 90 + " ERROR past the 80th character\n"

CASES = [
    {"name": "missing-process-confirms-then-clears", "checks": {"services": [svc()]}, "steps": [
        {"ps": PS_A1, "http": LISTED},
        {"now": NOW + 60, "ps": PS_A1, "http": LISTED},
        {"now": NOW + 120, "ps": PS_A1, "http": LISTED},
        {"now": NOW + 180, "ps": PS_BOTH, "http": LISTED},
        {"now": NOW + 240, "ps": PS_A1, "http": LISTED},
        {"now": NOW + 300, "ps": PS_A1, "http": LISTED},
        {"now": NOW + 360, "ps": PS_GREP, "http": LISTED}]},
    {"name": "fallback-assistants", "checks": {"services": [svc(confirm_cycles=1)]}, "steps": [
        {"ps": [], "http": {LIST: [500, ""]}},
        {"now": NOW + 60, "ps": [], "http": {LIST: [200, "not json"]}},
        {"now": NOW + 120, "ps": [], "http": {LIST: [200, json.dumps({"assistants": []})]}},
        {"now": NOW + 180, "ps": [], "http": {LIST: [200, json.dumps([1])]}}]},
    {"name": "routes", "checks": {"services": [svc(confirm_cycles=1, fallback_assistants=[], routes=[
        {"id": "page", "url": PAGE}, {"id": "api", "url": LIST, "expect": "204"}, {"id": "gone", "url": "http://127.0.0.1:9/x", "expect": 404}])]},
     "steps": [{"ps": [], "http": {LIST: [204, ""], "http://127.0.0.1:9/x": [404, ""]}},
               {"now": NOW + 60, "ps": [], "http": {PAGE: [200, "ok"], LIST: [500, ""], "http://127.0.0.1:9/x": [404, ""]}}]},
    {"name": "log-classes", "checks": {"services": [svc(fallback_assistants=[], logs=["~/logs/svc.log", "$TMP/abs.log", "~/logs/d-{id}.log"])]},
     "files": {"logs/svc.log": "", "abs.log": ""}, "steps": [
        {"ps": [], "append": {"logs/svc.log": ERR + ERR2 + WARN + BENIGN + INFO + LOWER + LATE, "abs.log": ANSI + ANSI}},
        {"now": NOW + 60, "ps": [], "append": {"logs/svc.log": ERR}},
        {"now": NOW + 120, "ps": []},
        {"now": NOW + 700, "ps": []},
        {"now": NOW + 760, "ps": [], "append": {"logs/svc.log": ERR + "partial ERROR line"}},
        {"now": NOW + 820, "ps": [], "append": {"logs/svc.log": "\n"}}]},
    {"name": "id-log-and-truncation", "checks": {"services": [svc(logs=["~/logs/d-{id}.log"], benign=[])]},
     "state": json.dumps({"logs": {"$TMP/logs/d-a1.log": {"offset": 99999}}}),
     "files": {"logs/d-a1.log": ERR}, "steps": [{"ps": PS_BOTH, "http": LISTED}]},
    {"name": "first-read-takes-the-last-256k", "checks": {"services": [svc(fallback_assistants=[], logs=["~/big.log"])]},
     "files": {"big.log": {"repeat": "2026-10-10T00:00:00Z ERROR old line {i}\n", "count": 8000, "tail": ERR}}, "steps": [{"ps": []}]},
    {"name": "dry-run-writes-nothing", "checks": {"services": [svc(confirm_cycles=1)]}, "steps": [
        {"dry_run": True, "ps": [], "http": {}}]},
    {"name": "scope-of-a-removed-service-and-two-services", "checks": {"services": [
        svc(id="one", confirm_cycles=1, fallback_assistants=["z"]), svc(id="two", owner=None, confirm_cycles=1, fallback_assistants=["z"])]},
     "state": json.dumps({"open": {"gone:process:z": {"first": 1, "last": 1, "count": 3, "detail": "d"},
                                   "one:log:x.log:1": {"first": 1, "last": NOW - 10, "detail": "d"},
                                   "two:log:x.log:2": {"first": 1, "last": NOW - 9999, "detail": "d"}},
                          "pending": {"one:route:r": 1}, "last_run": 5}),
     "steps": [{"ps": []}]},
    {"name": "state-not-json", "checks": {"services": [svc(confirm_cycles=1, fallback_assistants=["é"])]}, "state": "{oops",
     "steps": [{"ps": []}]},
    {"name": "ps-raises", "checks": {"services": [svc()]}, "steps": [{"ps": None, "http": LISTED}]},
    {"name": "service-without-id-raises", "checks": {"services": [{"assistants_url": LIST}]}, "steps": [{"ps": []}]},
    {"name": "no-services", "checks": {}, "steps": [{"ps": []}]},
]


def text_of(path, tmp):
    if not os.path.exists(path):
        return None
    with open(path, encoding="utf-8") as f:
        return f.read().replace(tmp, "$TMP")


def sub(v, tmp):
    return json.loads(json.dumps(v).replace("$TMP", tmp))


def run_case(case):
    tmp = os.path.realpath(tempfile.mkdtemp())
    home = os.environ.get("HOME")
    os.environ["HOME"] = tmp
    try:
        state = os.path.join(tmp, "state", "svc-probe-state.json")
        if "state" in case:
            os.makedirs(os.path.dirname(state))
            with open(state, "w", encoding="utf-8") as f:
                f.write(case["state"].replace("$TMP", tmp))
        for rel, text in case.get("files", {}).items():
            if isinstance(text, dict):  # {"repeat": line with {i}, "count": n, "tail": text}
                text = "".join(text["repeat"].replace("{i}", str(i)) for i in range(text["count"])) + text["tail"]
            p = os.path.join(tmp, rel)
            os.makedirs(os.path.dirname(p), exist_ok=True)
            with open(p, "w", encoding="utf-8") as f:
                f.write(text)
        checks = sub(case["checks"], tmp)
        out = []
        for step in case["steps"]:
            for rel, text in step.get("append", {}).items():
                with open(os.path.join(tmp, rel), "a", encoding="utf-8") as f:
                    f.write(text)

            def ps(step=step):
                if step.get("ps") is None:
                    raise RuntimeError("ps failed")
                return list(step["ps"])

            def http(url, timeout=5, step=step):
                s, b = step.get("http", {}).get(url, [0, "ConnectionRefusedError"])
                return s, b

            io = {"ps": ps, "http": http, "read": sp.real_read}
            raised = None
            try:
                alerts = sp.poll(step["now"], fp.alert, dry_run=step.get("dry_run", False), io=io, checks=checks, state_file=state)
            except Exception as e:  # fleet-poll's svc_probe_alerts logs it and raises nothing
                alerts, raised = [], f"{type(e).__name__}: {e}"
            out.append({"alerts": json.loads(json.dumps(alerts).replace(tmp, "$TMP")), "raised": raised, "state": text_of(state, tmp)})
        return out
    finally:
        os.environ["HOME"] = home
        shutil.rmtree(tmp)


cases = []
for c in CASES:
    c = dict(c, steps=[dict(s, now=s.get("now", NOW)) for s in c["steps"]])
    cases.append(dict(c, expect=run_case(c)))
golden = {"source": freeze_source.source(CHECKOUT, FREEZE, ["fleet-poll.py"], SRC), "now": NOW, "cases": cases}
with open(OUT, "w", encoding="utf-8") as f:
    json.dump(golden, f, indent=1, ensure_ascii=False)
    f.write("\n")
