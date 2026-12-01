"""Records the il-cron goldens for tests/ilcron_parity.rs (#12294 W3e-2).

Run: python3 -I gen.py <architect checkout> <freeze sha> > golden.json
Exports scripts/ at the freeze commit (freeze_source.py) and runs the frozen il-cron.py (with its ctx-watch.py
and datg.py imports) as a subprocess on synthetic worlds under one temp dir written as <W>: a schedule, a cron
state, per-PM ledgers, and shell stand-ins for datg (DATG_CMD), il-archive (IL_ARCHIVE_CMD) and one custom job
that log each call (argv and DATG_STATE_DIR) to <W>/calls.log and fail while <W>/<name>.fail exists. Every run
passes --now. Each case records the files it starts from, its environment, and per run the argv, stdout,
stderr, exit code and every file under <W> after the run. Every session, project and id is made up.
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
RAN = ["il-cron.py", "ctx-watch.py", "datg.py", "self-ctx.py", "ctx_bar.py", "ids36.py", "il_remind.py",
       "task_tag.py"]

NOW = "2026-10-17T06:00:00Z"
LATER = "2026-10-17T08:00:00Z"


def stub(name, out):
    return (f"printf '{name}|%s|%s\\n' \"$DATG_STATE_DIR\" \"$*\" >> <W>/calls.log\n"
            f"if [ -f <W>/{name}.fail ]; then echo \"{name}: boom é\" >&2; exit 1; fi\n"
            f"echo \"{out}\"\n")


STATE = {"code": "pa", "v": 2, "next": {}, "goals": [], "items": [], "tasks": [], "session": {}}
BIG = dict(STATE, items=[{"id": f"pa-D{i:02d}", "status": "open", "title": "x" * 40} for i in range(1, 4)],
           tasks=[{"id": "pa-T01", "status": "done", "title": "y" * 30}])
LOG = "\n".join([
    json.dumps({"t": "2026-10-16T01:00Z", "id": "pa-D01", "ev": "escalated"}),
    json.dumps({"ts": "2026-10-16T02:00Z", "session": "tm-a", "kind": "drift"}),
    "not json",
    json.dumps({"t": "2026-10-16T03:00Z", "ev": "hook_warning"}),
    json.dumps({"t": "2026-10-16T03:30Z", "ev": "hook_warning"}),
    json.dumps({"t": "2026-10-16T04:00Z", "ev": "hook_block"}),
    json.dumps({"t": "2026-10-16T05:00Z", "ev": "stale_il"}),
    "",
]) + "\n"

SESSIONS = [{"name": "tm-a", "project": "<W>/pa"}, {"name": "tm-b", "project": "<W>/pb"},
            {"name": "tm-c", "project": "<W>/pc"}, {"name": "tm-n"}]
JOBS = [
    {"name": "prune", "due": "2026-10-16T00:00Z", "every": "1d"},
    {"name": "rotate", "due": "2026-10-16T00:00Z", "every": "7d", "command": "builtin:rotate"},
    {"name": "size-check", "due": "2026-10-16T00:00Z", "every": "1h"},
    {"name": "pilot-rescore", "due": "2026-10-16T00:00Z"},
    {"name": "nightly", "due": "2026-10-17T05:00:00Z", "every": "1d", "command": "/bin/sh <W>/job.sh a 'b c'"},
    {"name": "later", "due": "2026-10-20T00:00Z", "every": "1d", "command": "/bin/sh <W>/job.sh later"},
    {"name": "off", "due": "2026-10-16T00:00Z", "enabled": False, "command": "/bin/sh <W>/job.sh off"},
    {"due": "2026-10-16T00:00Z", "command": "/bin/sh <W>/job.sh nameless"},
]


def sched(jobs, sessions=None):
    return json.dumps({"sessions": SESSIONS if sessions is None else sessions, "jobs": jobs}, indent=1)


BASE = {
    "datg.sh": stub("datg", "datg $3 done"),
    "arch.sh": stub("arch", "arch $1 $2 done"),
    "job.sh": stub("job", "job ran $#"),
    "pa/.trusty-mpm/datg/state.json": json.dumps(STATE) + "\n",
    "pa/.trusty-mpm/datg/log.jsonl": LOG,
    "pc/.trusty-mpm/datg/tm-c/state.json": json.dumps(dict(STATE, code="pc")) + "\n",
    "pc/.trusty-mpm/datg/tm-c/log.jsonl": json.dumps({"t": "2026-10-16T01:00Z", "ev": "escalated"}) + "\n",
}

ENV = {"PATH": "/usr/bin:/bin", "HOME": "<W>", "IL_SCHEDULE": "<W>/sched.json",
       "IL_CRON_STATE": "<W>/inbox/il-cron-state.json", "DATG_CMD": "/bin/sh <W>/datg.sh",
       "IL_ARCHIVE_CMD": "/bin/sh <W>/arch.sh", "IL_BRIEFS_DIR": "<W>/briefs"}


def custom(**kw):
    j = {"name": "nightly", "due": "2026-10-16T00:00Z", "every": "1h", "command": "/bin/sh <W>/job.sh x"}
    j.update(kw)
    return j


def at(t):
    return ["--now", t]


CASES = [
    ("all-builtins-first-cycle", {"sched.json": sched(JOBS)},
     [at(NOW), at(NOW), at(LATER), ["--list"], ["--dry-run", "--force"] + at(LATER), ["--dry-run"] + at(NOW)]),
    ("size-over-bar", {"sched.json": sched([{"name": "size-check", "every": "1h"}],
                                            [{"name": "tm-a", "project": "<W>/pa", "size_bar": 100}]),
                       "pa/.trusty-mpm/datg/state.json": json.dumps(BIG) + "\n"}, [at(NOW)]),
    ("size-bar-text-number", {"sched.json": sched([{"name": "size-check"}],
                                                   [{"name": "tm-a", "project": "<W>/pa", "size_bar": " 90 "}])},
     [at(NOW)]),
    ("size-bar-bad-text", {"sched.json": sched([{"name": "size-check"}],
                                                [{"name": "tm-a", "project": "<W>/pa", "size_bar": "abc"}])},
     [at(NOW)]),
    ("job-fails-then-gives-up", {"sched.json": sched([custom()]), "job.fail": ""},
     [at(NOW), at(NOW), ["--force"] + at(NOW), ["--force"] + at(NOW), at("2026-10-17T07:10:00Z")]),
    ("datg-fails-prune", {"sched.json": sched([{"name": "prune"}]), "datg.fail": ""}, [at(NOW)]),
    ("archive-fails-prune", {"sched.json": sched([{"name": "prune"}]), "arch.fail": ""}, [at(NOW)]),
    ("unknown-builtin", {"sched.json": sched([custom(command="builtin:nope")])}, [at(NOW)]),
    ("missing-binary", {"sched.json": sched([custom(command="/nonexistent/il-cron-x arg")])}, [at(NOW)]),
    ("shlex-error", {"sched.json": sched([custom(command="/bin/sh 'unclosed")])}, [at(NOW)]),
    ("bad-now", {"sched.json": sched([custom()])}, [at("next tuesday")]),
    ("recurring-due", {"sched.json": sched([custom(name="a", every="1d"), custom(name="b", every="1d"),
                                            custom(name="c", every="1d"), custom(name="d")]),
                       "inbox/il-cron-state.json": json.dumps({"jobs": {
                           "a": {"fails": 0, "last_ok": 1792216800.0 - 2 * 86400},
                           "b": {"fails": 0, "last_ok": 1792216800.0 - 3600},
                           "c": {"fails": 0, "gave_up_at": 1792216800.0 - 86400 - 60},
                           "d": {"fails": 0, "last_ok": 1792216800.0 - 86400}}, "last_cycle": 1792200000.0})},
     [at(NOW)]),
    ("schedule-missing", {}, [at(NOW)]),
    ("no-sessions-pilot", {"sched.json": sched([{"name": "pilot-rescore"}], [])}, [at(NOW)]),
    # Departures: the port answers differently on purpose (see tests/ilcron_parity.rs).
    ("state-corrupt", {"sched.json": sched([custom()]), "inbox/il-cron-state.json": "{not json"}, [at(NOW)]),
    ("schedule-corrupt", {"sched.json": "{\"jobs\": [", "inbox/il-cron-state.json": "{}"}, [at(NOW)]),
    ("bad-due", {"sched.json": sched([custom(due="next tuesday")])}, [at(NOW)]),
    ("bad-every", {"sched.json": sched([custom(every="weekly")])}, [at(NOW)]),
]

CLI = [["-h"], ["--bogus"], ["--now"], ["extra"]]


W_LEN = 72  # every world path has this length, so a result cut at 200 characters cuts the same text


def padded(base):
    """<base>/<w...>: a world directory whose path is exactly W_LEN characters."""
    w = os.path.join(base, "w" * (W_LEN - len(base) - 1))
    os.makedirs(w)
    return w


def walk(root):
    out = {}
    for d, _, files in os.walk(root):
        for f in files:
            p = os.path.join(d, f)
            with open(p, encoding="utf-8") as fh:
                out[os.path.relpath(p, root)] = fh.read()
    return out


def run(w, argv):
    e = {k: v.replace("<W>", w) for k, v in ENV.items()}
    p = subprocess.run([sys.executable, "-I", os.path.join(SRC, "il-cron.py"), *argv], capture_output=True,
                       text=True, env=e, cwd=w)
    scrub = lambda s: s.replace(w, "<W>")  # noqa: E731
    return {"args": argv, "stdout": scrub(p.stdout), "stderr": scrub(p.stderr), "code": p.returncode,
            "files": {k: scrub(v) for k, v in walk(w).items()}}


def main():
    cases = []
    for name, extra, runs in CASES:
        w = padded(os.path.realpath(tempfile.mkdtemp()))
        files = dict(BASE, **extra)
        for rel, text in files.items():
            p = os.path.join(w, rel)
            os.makedirs(os.path.dirname(p), exist_ok=True)
            with open(p, "w", encoding="utf-8") as f:
                f.write(text.replace("<W>", w))
        os.makedirs(os.path.join(w, "pb"), exist_ok=True)
        start = {k: v.replace(w, "<W>") for k, v in walk(w).items()}
        cases.append({"name": name, "files": start, "dirs": ["pb"], "runs": [run(w, a) for a in runs]})
        shutil.rmtree(os.path.dirname(w))
    w = os.path.realpath(tempfile.mkdtemp())
    cli = []
    for argv in CLI:
        r = run(w, argv)
        del r["files"]
        cli.append(r)
    shutil.rmtree(w)
    source = freeze_source.source(CHECKOUT, FREEZE, RAN, SRC)
    json.dump({"source": source, "env": ENV, "now": NOW, "w_len": W_LEN, "cases": cases, "cli": cli}, sys.stdout, indent=1,
              ensure_ascii=False)
    sys.stdout.write("\n")


main()
