"""Records the ledger-step goldens for tests/ledger_steps_parity.rs (#12301 wire-3).

Run: python3 -I gen.py <Architect checkout> <freeze commit> > golden.json
Exports the Architect's scripts/ at the freeze commit (freeze_source.extract) and, per case, builds a
synthetic world under one temp dir (written as {tmp}), then runs ONE step of the frozen `fleet-poll.py`
in a child (`python3 -I -B -X utf8`) exactly as the frozen `fleet-poll-ledger.py` calls it:
il_cron_alerts(now, dry), share_request_alerts(now, dry), reminder_alerts(now, dry) (its project is
{tmp}/local/il, the `ROOT/local/il` of a checkout at {tmp}) and ctx_watch_alerts(now, dry). `log` is
replaced by a capture, as the shim's `capture` does. The child's environment is PATH plus the case's
variables. The IL ledger of the reminder cases is made by the frozen `datg.py` CLI before the run, and
its bytes are the case's input. Recorded per case: the input files, the alerts, the logged lines, and
each watched file after the run as text (null when absent). Every name and text is made up.
"""
import json
import os
import shutil
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
import freeze_source  # noqa: E402

CHECKOUT, FREEZE = sys.argv[1], sys.argv[2]
SRC = freeze_source.extract(CHECKOUT, FREEZE)
RAN = ["fleet-poll.py", "fleet-poll-ledger.py", "il-cron.py", "ctx-watch.py", "share_requests.py",
       "il_remind.py", "datg.py"]
SOURCE = freeze_source.source(CHECKOUT, FREEZE, RAN, SRC)

NOW = 1796126400.0          # 2026-12-01T12:00:00Z
PATH = "/usr/bin:/bin"

RUNNER = r'''
import importlib.util, json, sys
src, step, now, dry, project, out = sys.argv[1:7]
spec = importlib.util.spec_from_file_location("fleet_poll", src + "/fleet-poll.py")
fp = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fp)
lines = []
fp.log = lambda msg, dry_run=False: lines.append(msg)
now, dry = float(now), dry == "1"
calls = {
    "il_cron": lambda: fp.il_cron_alerts(now, dry),
    "share_request": lambda: fp.share_request_alerts(now, dry),
    "reminder": lambda: fp.reminder_alerts(now, dry, project=project),
    "ctx_watch": lambda: fp.ctx_watch_alerts(now, dry),
}
alerts = calls[step]()
with open(out, "w", encoding="utf-8") as f:
    json.dump({"alerts": alerts, "logged": lines}, f, ensure_ascii=False)
'''

IL = "local/il/.trusty-mpm/datg"
SCHED = "local/il-schedule.json"
CRON_STATE = "inbox/il-cron-state.json"
CRON_ENV = {"IL_SCHEDULE": "{tmp}/" + SCHED, "IL_CRON_STATE": "{tmp}/" + CRON_STATE,
            "SUPERVISOR_INBOX_DIR": "{tmp}/inbox"}
SHARE_ENV = {"SUPERVISOR_INBOX_DIR": "{tmp}/inbox"}
CTX_ENV = {"IL_SCHEDULE": "{tmp}/" + SCHED, "SESSIONS_DIR": "{tmp}/sessions", "TRANSCRIPT_BASE": "{tmp}/projects",
           "SUPERVISOR_INBOX_DIR": "{tmp}/inbox", "CTX_PROXY_LOG": "{tmp}/usage/ctx-proxy.jsonl",
           "CTX_CYCLE_JSONL": "{tmp}/usage/ctx-cycle.jsonl"}


def iso(t):
    import datetime
    return datetime.datetime.fromtimestamp(t, datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def jl(rows):
    return "".join(json.dumps(r) + "\n" for r in rows)


def cron_sched(command="/bin/sh -c 'echo boom; exit 3'"):
    return json.dumps({"jobs": [{"name": "echo-fail", "command": command, "due": "2026-11-30T00:00Z",
                                 "every": "1d"}], "sessions": []})


def share_rows():
    return jl([
        {"id": "sr-1", "ts": "2026-12-01T11:00:00Z", "target": "slack", "project": "p", "path": "briefs/a.md",
         "mb_id": "MB0001", "title": "First brief", "status": "queued"},
        {"id": "sr-2", "ts": "2026-12-01T11:01:00Z", "target": "notion", "project": "p", "path": "briefs/b.md",
         "mb_id": None, "title": "Second brief", "status": "queued"},
        {"id": "sr-3", "ts": "2026-12-01T11:02:00Z", "target": "slack", "project": "p", "path": "briefs/c.md",
         "mb_id": "MB0003", "title": "Sent already", "status": "done"},
    ]) + "not json\n"


def ledger(tmp):
    """An IL ledger at {tmp}/local/il with one task and two reminders past due at NOW, made by the frozen CLI."""
    proj = os.path.join(tmp, "local", "il")
    os.makedirs(proj, exist_ok=True)
    cli = [sys.executable, "-I", "-B", os.path.join(SRC, "datg.py"), "--project", proj]
    for args in (["init", "--code", "ab"], ["add", "T", "--title", "Ship the thing", "--done-when", "it ships"],
                 ["remind", "ab-T01", "--at", "2026-12-01T09:00Z", "--note", "check the rollout"],
                 ["remind", "ab-T01", "--at", "2026-12-01T10:00Z", "--every", "1d", "--note", "second one"]):
        subprocess.run(cli + args, check=True, capture_output=True, env={"PATH": PATH}, cwd=tmp, timeout=60)
    d = os.path.join(proj, ".trusty-mpm", "datg")
    out = {}
    for name in ("state.json", "log.jsonl"):
        with open(os.path.join(d, name), encoding="utf-8") as f:
            out[f"{IL}/{name}"] = f.read()
    shutil.rmtree(os.path.join(tmp, "local"))
    return out


def ctx_world(ctx, age, il, signals):
    """One session as tests/fixtures/ctxwatch/gen.py builds it (registry pid 1 is alive)."""
    lines = [{"type": "assistant", "timestamp": iso(NOW - age - 3000), "message": {"usage": {"input_tokens": 83_000}}},
             {"type": "assistant", "timestamp": iso(NOW - age),
              "message": {"usage": {"input_tokens": ctx - 20_000, "cache_read_input_tokens": 15_000,
                                    "cache_creation_input_tokens": 5_000}}}]
    reg = {"pid": 1, "sessionId": "sid1", "tmux": "tm-x:@1.%1", "updatedAt": 1}
    return {
        "sessions/1.json": json.dumps(reg),
        "projects/-p/sid1.jsonl": jl(lines),
        "proj/.trusty-mpm/datg/state.json": json.dumps({"session": il}),
        SCHED: json.dumps({"sessions": [{"name": "tm-x", "project": "{tmp}/proj", "signals": signals}]}),
    }


def case(name, step, files, watch, env, dry=False, now=NOW):
    return {"name": name, "step": step, "dry": dry, "now": now, "env": env, "files": files, "watch": watch}


CASES = [
    case("il-cron-gated", "il_cron", {SCHED: cron_sched(), CRON_STATE: json.dumps({"last_cycle": NOW - 10})},
         [CRON_STATE], CRON_ENV),
    case("il-cron-job-gives-up", "il_cron",
         {SCHED: cron_sched(), CRON_STATE: json.dumps({"last_cycle": 0, "jobs": {"echo-fail": {"fails": 2}}})},
         [CRON_STATE], CRON_ENV),
    case("il-cron-dry-run-writes-nothing", "il_cron",
         {SCHED: cron_sched(), CRON_STATE: json.dumps({"last_cycle": 0, "jobs": {"echo-fail": {"fails": 2}}})},
         [CRON_STATE], CRON_ENV, dry=True),
    case("il-cron-state-not-an-object", "il_cron", {SCHED: cron_sched(), CRON_STATE: "[1]"}, [CRON_STATE], CRON_ENV),
    case("share-queued", "share_request", {"inbox/share-requests.jsonl": share_rows()},
         ["inbox/share-requests.jsonl"], SHARE_ENV),
    case("share-no-queue", "share_request", {}, ["inbox/share-requests.jsonl"], SHARE_ENV),
    case("share-row-missing-title", "share_request",
         {"inbox/share-requests.jsonl": jl([{"id": "sr-9", "target": "slack", "status": "queued"}])},
         ["inbox/share-requests.jsonl"], SHARE_ENV),
    case("reminder-fires", "reminder", "LEDGER", [f"{IL}/state.json", f"{IL}/log.jsonl"], {}),
    case("reminder-dry-run-writes-nothing", "reminder", "LEDGER", [f"{IL}/state.json", f"{IL}/log.jsonl"], {},
         dry=True),
    case("reminder-none-due", "reminder", "LEDGER", [f"{IL}/state.json", f"{IL}/log.jsonl"], {},
         now=1796112000.0),   # 2026-12-01T08:00:00Z, before both reminders
    case("reminder-state-missing", "reminder", {}, [f"{IL}/state.json"], {}),
    case("reminder-state-bad-shape", "reminder", {f"{IL}/state.json": json.dumps({"code": "ab"})},
         [f"{IL}/state.json", f"{IL}/log.jsonl"], {}),
    case("ctx-watch-no-sessions", "ctx_watch", {SCHED: json.dumps({"sessions": []})},
         ["inbox/ctx-watch-state.json", "usage/ctx-proxy.jsonl"], CTX_ENV),
    case("ctx-watch-s3-idle-report", "ctx_watch",
         ctx_world(160_000, 600, {"boundary_at": iso(NOW - 620)}, ["S3"]),
         ["inbox/ctx-watch-state.json", "usage/ctx-proxy.jsonl"], CTX_ENV),
    case("ctx-watch-dry-run-writes-nothing", "ctx_watch",
         ctx_world(160_000, 600, {"boundary_at": iso(NOW - 620)}, ["S3"]),
         ["inbox/ctx-watch-state.json", "usage/ctx-proxy.jsonl"], CTX_ENV, dry=True),
]


def sub(v, tmp):
    return v.replace("{tmp}", tmp)


def unsub(v, tmp):
    return v.replace(tmp, "{tmp}") if isinstance(v, str) else v


def run(c, runner):
    tmp = tempfile.mkdtemp()
    try:
        files = ledger(tmp) if c["files"] == "LEDGER" else c["files"]
        for rel, text in files.items():
            p = os.path.join(tmp, rel)
            os.makedirs(os.path.dirname(p), exist_ok=True)
            with open(p, "w", encoding="utf-8") as f:
                f.write(sub(text, tmp))
        os.makedirs(os.path.join(tmp, "inbox"), exist_ok=True)
        out = os.path.join(tmp, "result.json")
        env = {"PATH": PATH, **{k: sub(v, tmp) for k, v in c["env"].items()}}
        p = subprocess.run([sys.executable, "-I", "-B", "-X", "utf8", runner, SRC, c["step"], repr(c["now"]),
                            "1" if c["dry"] else "0", os.path.join(tmp, "local", "il"), out],
                           capture_output=True, text=True, env=env, cwd=tmp, timeout=120)
        if p.returncode != 0:
            raise SystemExit(f"{c['name']}: runner failed: {p.stderr}")
        with open(out, encoding="utf-8") as f:
            got = json.load(f)
        after = {}
        for rel in c["watch"]:
            path = os.path.join(tmp, rel)
            after[rel] = unsub(open(path, encoding="utf-8").read(), tmp) if os.path.exists(path) else None
        rec = dict(c, files=files)
        rec["alerts"] = json.loads(unsub(json.dumps(got["alerts"], ensure_ascii=False), tmp))
        rec["logged"] = [unsub(line, tmp) for line in got["logged"]]
        rec["after"] = after
        if tmp in json.dumps(rec, ensure_ascii=False):
            raise SystemExit(f"{c['name']}: the temp dir leaked into the record")
        return rec
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


def main():
    work = tempfile.mkdtemp()
    try:
        runner = os.path.join(work, "runner.py")
        with open(runner, "w", encoding="utf-8") as f:
            f.write(RUNNER)
        cases = [run(c, runner) for c in CASES]
    finally:
        shutil.rmtree(work, ignore_errors=True)
    print(json.dumps({"source": SOURCE, "path": PATH, "cases": cases}, indent=1, ensure_ascii=False))


main()
