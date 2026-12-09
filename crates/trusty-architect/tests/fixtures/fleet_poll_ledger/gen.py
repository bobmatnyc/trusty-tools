"""Records the `fleet-poll-ledger.py` golden for tests/fleet_poll_ledger_parity.rs (#12301).

Run: python3 -I gen.py <Architect checkout> <freeze commit> > golden.json
Exports the Architect's scripts/ at the freeze commit once (freeze_source.extract) and builds a STUB
`fleet-poll.py` beside the frozen `fleet-poll-ledger.py`: it copies `HERE`, `ROOT`, `INBOX`, `STATE`,
`LOG`, `DETAIL_MAX`, `SECRET`, `LONG_TOKEN`, `clean`, `iso` and `log` verbatim from the frozen
`fleet-poll.py`, and gives the ten step functions, `list_panes` and `run_dashboard_updates` their frozen
signatures with SYNTHETIC bodies driven by the case's `spec.json` (alerts to return, lines to log,
state keys to set or drop, an exception to raise; `factory_tasks.check` rows or an exception). Each stub
call appends one JSON line to `{tmp}/calls.jsonl`. Per case the frozen shim runs once as a child
(`python3 -I -X utf8 -B`) with SUPERVISOR_INBOX_DIR={tmp}/inbox and STUB_SPEC={tmp}/spec.json.
Recorded per case: stdout, stderr (a crash as its last traceback line), the exit code, and every file
the run left under the temp dir: a `.log` file as its lines with the leading timestamp dropped,
`calls.jsonl` as parsed lines, any other file as text. The temp dir is written as `{tmp}`, and the
recording fails if it is left. Every name and text is made up.
"""
import ast
import json
import os
import shutil
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
import freeze_source  # noqa: E402

LEDGER = "fleet-poll-ledger.py"
FLEET = "fleet-poll.py"
COPIED = ("HERE", "ROOT", "INBOX", "STATE", "LOG", "DETAIL_MAX", "SECRET", "LONG_TOKEN", "clean", "iso", "log")

BODIES = {
    "il_cron_alerts": "_record('il_cron', now=now, dry_run=dry_run)\n    return _act('il_cron')",
    "share_request_alerts": "_record('share_request', now=now, dry_run=dry_run)\n    return _act('share_request')",
    "reminder_alerts": "_record('reminder', now=now, dry_run=dry_run)\n    return _act('reminder')",
    "ctx_watch_alerts": "_record('ctx_watch', now=now, dry_run=dry_run)\n    return _act('ctx_watch')",
    "run_dashboard_updates": "_record('run_dashboard_updates')\n    _act('run_dashboard_updates')",
    "stale_task_alerts": "_record('stale_tasks', now=now)\n    return _act('stale_tasks')",
    "factory_overdue_alerts": (
        "_record('factory_overdue', now=now, dry_run=dry_run)\n"
        "    if 'check' in _SPEC['steps'].get('factory_overdue', {}):\n"
        "        try:\n"
        "            factory_tasks.check(now, root, inbox, write=not dry_run)\n"
        "        except Exception as e:\n"
        "            log(f'factory tasks ERROR {type(e).__name__}: {e}')\n"
        "            return []\n"
        "    return _act('factory_overdue')"),
    "morning_brief_alerts": "_record('morning_brief', now=now, state=dict(state))\n    return _act('morning_brief', state)",
    "dream_alerts": "_record('dream', now=now, state=dict(state))\n    return _act('dream', state)",
    "list_panes": (
        "_record('list_panes')\n"
        "    p = _SPEC.get('panes', {})\n"
        "    if p.get('raise'):\n"
        "        raise _exc(p['raise'])\n"
        "    return p.get('rows', [])"),
    "exited_step": ("_record('exited_step', now=now, dry_run=dry_run, state=dict(state), panes=panes)\n"
                    "    return _act('exited_step', state)"),
}

HELPERS = '''
with open(os.environ["STUB_SPEC"], encoding="utf-8") as _f:
    _SPEC = json.load(_f)


def _exc(spec):
    return type(spec[0], (Exception,), {})(spec[1])


def _record(step, **kw):
    if "now" in kw and _SPEC.get("now_wall"):
        kw["now"] = "wall" if abs(kw["now"] - time.time()) < 600 else kw["now"]
    with open(_SPEC["calls"], "a", encoding="utf-8") as f:
        f.write(json.dumps({"step": step, **kw}, ensure_ascii=False) + "\\n")


def _act(name, state=None):
    s = _SPEC["steps"].get(name, {})
    for line in s.get("log", []):
        log(line)
    if state is not None:
        for k, v in s.get("set", {}).items():
            state[k] = v
        for k in s.get("drop", []):
            state.pop(k, None)
    if s.get("raise"):
        raise _exc(s["raise"])
    return [dict(a) for a in s.get("alerts", [])]


def _check(now, root=None, inbox=None, write=True):
    c = _SPEC["steps"]["factory_overdue"]["check"]
    _record("factory_tasks.check", now=now, write=write)
    if c.get("raise"):
        raise _exc(c["raise"])
    return [tuple(r) for r in c["rows"]]


factory_tasks = types.SimpleNamespace(check=_check)
'''


def stub(frozen):
    """The stub module text and the signatures it kept, from the frozen fleet-poll.py source."""
    tree = ast.parse(frozen)
    copied, signed = {}, {}
    for node in tree.body:
        if isinstance(node, ast.Assign) and len(node.targets) == 1 and isinstance(node.targets[0], ast.Name):
            if node.targets[0].id in COPIED:
                copied[node.targets[0].id] = ast.get_source_segment(frozen, node)
        elif isinstance(node, ast.FunctionDef):
            if node.name in COPIED:
                copied[node.name] = ast.get_source_segment(frozen, node)
            elif node.name in BODIES:
                signed[node.name] = ast.unparse(node.args)
    assert set(copied) == set(COPIED), set(COPIED) - set(copied)
    assert set(signed) == set(BODIES), set(BODIES) - set(signed)
    parts = ['"""STUB fleet-poll.py for the fleet-poll-ledger golden (#12301); written by gen.py."""',
             "import json\nimport os\nimport re\nimport sys\nimport time\nimport types\n"
             "from datetime import datetime, timezone\n"]
    parts += [copied[n] for n in COPIED]
    parts.append(HELPERS)
    parts += [f"def {n}({signed[n]}):\n    {BODIES[n]}\n" for n in BODIES]
    return "\n\n".join(parts) + "\n", signed


def alert(kind, fingerprint, detail, session="", **extra):
    return {"ts": "2026-12-07T12:00:00Z", "session": session, "pane": "", "kind": kind,
            "fingerprint": fingerprint, "detail": detail,
            "display": (f"[{session}]: " if session else "") + f"{kind}: {detail}", **extra}


def ok_steps():
    """Every step returns one alert; the three state steps advance their key."""
    return {
        "il_cron": {"alerts": [alert("il_cron", "a1", "xx-T01 cadence due")]},
        "share_request": {"alerts": [alert("share_request", "rq-1", "doc xx-B02 Café notes")]},
        "reminder": {"alerts": [alert("reminder", "b2", "xx-T03 #1: check in (due 2026-12-07T12:00Z)")]},
        "ctx_watch": {"alerts": [alert("ctxwatch", "c3", "S2 clear: 81% used", session="pm-alpha")]},
        "run_dashboard_updates": {"log": ["dashboard updates: 2 snippets"]},
        "stale_tasks": {"alerts": [alert("stale_tasks", "bucket-9", "2 tasks >24h; oldest xx-T04 30h")]},
        "factory_overdue": {"check": {"rows": [["xx-T05", "pm-beta", "2026-12-07T10:00Z"]]},
                            "alerts": [alert("factory_overdue", "d4", "1 factory task overdue")]},
        "morning_brief": {"set": {"morning_brief": "2026-12-07"}, "log": ["morning brief settings: tz unset"],
                          "alerts": [alert("morning_brief", "morning_brief|2026-12-07", "start=a end=b",
                                           window={"date": "2026-12-07", "span_h": 14.5, "tz": "Zürich"})]},
        "dream": {"set": {"dream": "2026-12-07"}, "alerts": [alert("dream", "dream|2026-12-07", "dream pass due")]},
        "exited_step": {"set": {"exited": {"pm-gone": "11:02Z", "pm-beta": "12:00Z"}},
                        "alerts": [alert("session_exited", "pm-beta@12:00Z", "exited", session="pm-beta")]},
    }


def with_steps(**over):
    s = ok_steps()
    for k, v in over.items():
        s[k] = v
    return s


STATE = "poll-state.json"
STATE_TEXT = json.dumps({"band": "day", "morning_brief": "2026-12-06", "dream": "2026-12-06",
                         "exited": {"pm-gone": "11:02Z"}, "alerts_seen": [1, 2]})
NOW = "1765108800.0"
BASE = ["--state", "{tmp}/" + STATE, "--now", NOW]
PANES = {"rows": [{"session": "pm-beta", "pane": "%3", "cmd": "zsh", "active": "11", "path": "/w", "dead": ""}]}
INBOX = {"inbox"}
SHADOW = ["--shadow", "{tmp}/shadow"]
NON_ASCII_ROWS = [["xx-T05", "pm-beta", "2026-12-07T10:00Z"], ["xx-T06", "pm-é", "2026-12-07T09:00Z"]]

# (name, args, files, files_hex, dirs, spec)
CASES = [
    ("all-ok", BASE, {STATE: STATE_TEXT}, {}, INBOX, {"steps": ok_steps(), "panes": PANES}),
    ("one-raises", BASE, {STATE: STATE_TEXT}, {}, INBOX,
     {"steps": with_steps(stale_tasks={"log": ["stale scan started"], "raise": ["ValueError", "bad  age\tfield"],
                                       "alerts": [alert("stale_tasks", "x", "never returned")]}), "panes": PANES}),
    ("one-logs-error", BASE, {STATE: STATE_TEXT}, {}, INBOX,
     {"steps": with_steps(il_cron={"log": ["il-cron tick", "il-cron ERROR OSError: token=s3cr3t-value  gone",
                                           "il-cron ERROR second line"]}), "panes": PANES}),
    ("several-fail", BASE, {STATE: STATE_TEXT}, {}, INBOX,
     {"steps": with_steps(
         reminder={"raise": ["KeyError", "'task' " + "x" * 230]},
         ctx_watch={"log": ["ctx-watch ERROR RuntimeError: abcdef0123456789abcdef0123456789abcd stuck"]},
         morning_brief={"set": {"morning_brief": "2026-12-07"}, "log": ["morning brief ERROR TypeError: tz"],
                        "alerts": [alert("morning_brief", "morning_brief|2026-12-07", "start=a end=b")]},
         dream={"set": {"dream": "2026-12-07"}, "raise": ["ZeroDivisionError", "division by zero"]}),
      "panes": {"raise": ["TmuxError", "list-panes: no server running on /tmp/tmux-0/default"]}}),
    ("shadow", BASE + SHADOW, {STATE: STATE_TEXT}, {}, INBOX,
     {"steps": with_steps(factory_overdue={"check": {"rows": NON_ASCII_ROWS},
                                           "alerts": [alert("factory_overdue", "d4", "2 factory tasks overdue")]},
                          share_request={"raise": ["OSError", "queue unreadable"]}), "panes": PANES}),
    ("shadow-check-raises", BASE + SHADOW, {STATE: STATE_TEXT}, {}, INBOX,
     {"steps": with_steps(factory_overdue={"check": {"raise": ["FileNotFoundError", "store gone"]},
                                           "alerts": [alert("factory_overdue", "d4", "never returned")]}),
      "panes": PANES}),
    ("shadow-check-empty", BASE + SHADOW, {STATE: STATE_TEXT}, {}, INBOX,
     {"steps": with_steps(factory_overdue={"check": {"rows": []}}), "panes": PANES}),
    ("shadow-no-check", BASE + SHADOW, {STATE: STATE_TEXT}, {}, INBOX,
     {"steps": with_steps(factory_overdue={"alerts": [alert("factory_overdue", "d4", "no check ran")]}),
      "panes": PANES}),
    ("shadow-stamp-unwritable", BASE + SHADOW, {STATE: STATE_TEXT}, {}, INBOX | {"shadow/factory-check.json"},
     {"steps": ok_steps(), "panes": PANES}),
    ("shadow-dir-created", ["--state", "{tmp}/" + STATE, "--now", NOW, "--shadow", "{tmp}/new/shadow"],
     {STATE: STATE_TEXT}, {}, INBOX, {"steps": ok_steps(), "panes": PANES}),
    ("shadow-empty-is-live", BASE + ["--shadow", ""], {STATE: STATE_TEXT}, {}, INBOX,
     {"steps": ok_steps(), "panes": PANES}),
    ("state-missing", ["--state", "{tmp}/absent.json", "--now", NOW], {}, {}, INBOX,
     {"steps": ok_steps(), "panes": PANES}),
    ("state-not-object", BASE, {STATE: '["morning_brief", "dream"]'}, {}, INBOX,
     {"steps": ok_steps(), "panes": PANES}),
    ("state-bad-json", BASE, {STATE: '{"dream": "2026-12-06", '}, {}, INBOX,
     {"steps": ok_steps(), "panes": PANES}),
    ("state-not-utf8", BASE, {}, {STATE: "7b22647265616d223a2022ff227d"}, INBOX,
     {"steps": ok_steps(), "panes": PANES}),
    ("state-is-a-directory", BASE, {}, {}, INBOX | {STATE}, {"steps": ok_steps(), "panes": PANES}),
    ("state-python-only-values", BASE,
     {STATE: '{"band": NaN, "big": 123456789012345678901234567890, "dream": "a", "dream": "2026-12-06"}'}, {},
     INBOX, {"steps": ok_steps(), "panes": PANES}),
    ("state-default-path", ["--now", NOW], {"inbox/" + STATE: STATE_TEXT}, {}, INBOX,
     {"steps": ok_steps(), "panes": PANES}),
    ("state-unchanged-values", BASE,
     {STATE: json.dumps({"morning_brief": 1.0, "dream": {"a": 1, "b": [2]}, "exited": {"pm-gone": "11:02Z"}})},
     {}, INBOX,
     {"steps": with_steps(morning_brief={"set": {"morning_brief": 1}},
                          dream={"set": {"dream": {"b": [2.0], "a": True}}},
                          exited_step={"drop": ["exited"]}), "panes": PANES}),
    ("state-set-none-when-absent", ["--state", "{tmp}/absent.json", "--now", NOW], {}, {}, INBOX,
     {"steps": with_steps(dream={"set": {"dream": None}}, morning_brief={"set": {"morning_brief": None}}),
      "panes": PANES}),
    ("now-given", ["--state", "{tmp}/" + STATE, "--now", "1765108800.25"], {STATE: STATE_TEXT}, {}, INBOX,
     {"steps": with_steps(factory_overdue={"check": {"rows": NON_ASCII_ROWS}}), "panes": PANES}),
    ("now-given-shadow", ["--state", "{tmp}/" + STATE, "--now", " 1_765_108_800 "] + SHADOW, {STATE: STATE_TEXT},
     {}, INBOX, {"steps": ok_steps(), "panes": PANES}),
    ("now-default", ["--state", "{tmp}/" + STATE], {STATE: STATE_TEXT}, {}, INBOX,
     {"steps": ok_steps(), "panes": PANES, "now_wall": True}),
    ("log-unwritable", BASE, {STATE: STATE_TEXT}, {}, set(), {"steps": ok_steps(), "panes": PANES}),
    ("bad-now", ["--now", "soon"], {}, {}, INBOX, {"steps": {}}),
    ("unknown-arg", ["--verbose"], {}, {}, INBOX, {"steps": {}}),
    ("help", ["-h"], {}, {}, INBOX, {"steps": {}}),
]


def collect(tmp, inputs):
    """Every file the run left under tmp that was not an input."""
    out = {}
    for d, _subdirs, names in os.walk(tmp):
        for n in names:
            p = os.path.join(d, n)
            rel = os.path.relpath(p, tmp)
            if rel in inputs:
                continue
            with open(p, encoding="utf-8") as f:
                text = f.read()
            if rel.endswith(".log"):
                out[rel] = [line.split(" ", 1)[1] for line in text.splitlines()]
            elif rel == "calls.jsonl":
                out[rel] = [json.loads(line) for line in text.splitlines()]
            else:
                out[rel] = text
    return out


def main():
    checkout, freeze = sys.argv[1], sys.argv[2]
    src = freeze_source.extract(checkout, freeze)
    with open(os.path.join(src, FLEET), encoding="utf-8") as f:
        frozen = f.read()
    stub_text, signed = stub(frozen)
    stub_dir = tempfile.mkdtemp(dir="/tmp")
    shutil.copy(os.path.join(src, LEDGER), os.path.join(stub_dir, LEDGER))
    with open(os.path.join(stub_dir, FLEET), "w", encoding="utf-8") as f:
        f.write(stub_text)
    cases = []
    for name, args, files, files_hex, dirs, spec in CASES:
        tmp = tempfile.mkdtemp(dir="/tmp")
        sub = lambda t: t.replace("{tmp}", tmp)  # noqa: E731
        for d in sorted(dirs):
            os.makedirs(os.path.join(tmp, d), exist_ok=True)
        spec = {**spec, "calls": "{tmp}/calls.jsonl"}
        written = {"spec.json": json.dumps(spec, ensure_ascii=False)}
        for rel, body in {**files, **written}.items():
            os.makedirs(os.path.dirname(os.path.join(tmp, rel)), exist_ok=True)
            with open(os.path.join(tmp, rel), "w", encoding="utf-8") as f:
                f.write(sub(body))
        for rel, hexed in files_hex.items():
            with open(os.path.join(tmp, rel), "wb") as f:
                f.write(bytes.fromhex(hexed))
        env = {"PATH": "/usr/bin:/bin", "LC_ALL": "en_US.UTF-8", "LANG": "en_US.UTF-8",
               "SUPERVISOR_INBOX_DIR": tmp + "/inbox", "STUB_SPEC": tmp + "/spec.json"}
        p = subprocess.run([sys.executable, "-I", "-X", "utf8", "-B", os.path.join(stub_dir, LEDGER),
                            *[sub(a) for a in args]], env=env, cwd=tmp, capture_output=True, timeout=60)
        stdout, stderr = p.stdout.decode("utf-8"), p.stderr.decode("utf-8")
        if stderr.startswith("Traceback"):
            stderr = stderr.splitlines()[-1] + "\n"
        inputs = set(files) | set(files_hex) | set(written)
        rec = {"name": name, "args": args, "files": files, "files_hex": files_hex, "dirs": sorted(dirs),
               "spec": spec, "stdout": stdout, "stderr": stderr, "exit": p.returncode,
               "outputs": collect(tmp, inputs)}
        text = json.dumps(rec, ensure_ascii=False)
        for t in (os.path.realpath(tmp), tmp):
            text = text.replace(t, "{tmp}")
        assert "/tmp/tmp" not in text and stub_dir not in text, name
        cases.append(json.loads(text))
        shutil.rmtree(tmp)
    source = freeze_source.source(checkout, freeze, [LEDGER, FLEET], src)
    json.dump({"source": source, "recorded_with": {"python": sys.version.split()[0]},
               "stub": {"copied": list(COPIED), "signatures": signed}, "cases": cases},
              sys.stdout, indent=1, ensure_ascii=False)
    sys.stdout.write("\n")
    shutil.rmtree(stub_dir)
    shutil.rmtree(os.path.dirname(src))


main()
