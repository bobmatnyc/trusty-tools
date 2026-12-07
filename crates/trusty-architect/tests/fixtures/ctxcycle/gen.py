"""Records the ctx-cycle goldens for tests/ctxcycle_parity.rs (#12289 W3a-3).

Run: python3 -I gen.py <architect checkout> <freeze sha> > golden.json
Exports scripts/ at the freeze commit (freeze_source.py) and, per case, runs driver.py as a subprocess:
the frozen ctx-cycle.py's main() with its clock and sleep replaced by a fake clock at T0, its tmux by a
fake pane (the frozen scripts/test_ctx_cycle.py's Pane, recording every call's argv and reacting to
submitted lines as the case says), and DATG_CMD set to STUB_DATG below. The world (registry, transcripts,
IL state, schedule, snapshots) lives under one temp dir written as <W>; the export as <SRC>. Each run
records argv, stdout, stderr, exit code, every tmux call, the fake clock before and after, and every file
the script writes (ctx-cycle.jsonl, ctx-cycle.log, the checkpoints, the alerts). Registry pids are 1 (alive:
kill(1, 0) answers EPERM); nothing is signalled. Every session, project, owner and id is made up.
The program name is PROG, the port's (argparse wraps its usage by the name's length).
A traceback is recorded as TRACEBACK plus its last line.
Scrubbed: "until <owner> rules Q5" is recorded as "until the owner rules Q5" (the port's wording; no
owner name is written to this repo).
"""
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
import freeze_source  # noqa: E402

CHECKOUT, FREEZE = sys.argv[1], sys.argv[2]
SRC = freeze_source.extract(CHECKOUT, FREEZE)
EXPORT = os.path.dirname(SRC)
RAN = ["ctx-cycle.py", "ctx-watch.py", "input-state.py", "fleet-poll.py"]
PROG = "trusty-architect-session ctx-cycle"
OWNER_WORDING = re.compile(r"until \w+ rules Q5")  # the script names its owner here

T0 = 1792216800  # 2026-10-17T06:00:00Z
NAME = "tm-x"
OWNER = "Avery"
IL_FILE = "proj/.trusty-mpm/datg/state.json"

# The stub datg: `fresh` exits with proj/fresh_rc (default 0); `digest` prints the IL fields, or a
# digest of nothing when proj/digest_bad exists. It reads the state dir ctx-cycle hands it.
STUB_DATG = """import os, sys, json
a = sys.argv[1:]
proj, verb = a[1], a[2]
d = os.environ.get("DATG_STATE_DIR") or os.path.join(proj, ".trusty-mpm", "datg")
if verb == "fresh":
    p = os.path.join(proj, "fresh_rc")
    sys.exit(int(open(p).read()) if os.path.exists(p) else 0)
if verb == "digest":
    s = json.load(open(os.path.join(d, "state.json")))["session"]
    if os.path.exists(os.path.join(proj, "digest_bad")):
        print("digest of nothing"); sys.exit(0)
    print("written_at=%s task=%s crons=%d" % (s.get("written_at"), s.get("task"), len(s.get("crons") or [])))
"""


def iso(t):
    import datetime
    return datetime.datetime.fromtimestamp(t, datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def il(crons=True, drop=(), **kv):
    d = {"task": "df-T04 ship", "next": "merge", "agents": [], "boundary_at": iso(T0 - 400),
         "ctx_use": {"at": iso(T0 - 390), "active": 20, "stale": 80, "ctx": 200000, "keep": "x"},
         "owed": [{"check": "main sha after merge", "expect": "abc1234", "ref": "https://example.com/pr/1"}],
         "crons": [{"id": "c1", "schedule": "*/10 * * * *", "prompt": "poll"}] if crons else [],
         "written_at": iso(T0 - 120)}
    d.update(kv)
    for k in drop:
        d.pop(k)
    return d


def world(name=NAME, il_doc=None, entry=None, sched=None, files=None, q5=True):
    e = {"name": name, "project": "<W>/proj", "enabled": True}
    e.update(entry or {})
    s = {"sessions": [e], "rulings": {"q5_fresh_il": q5}, "owner_name": OWNER}
    s.update(sched or {})
    out = {
        "sessions/1.json": json.dumps({"pid": 1, "sessionId": "sid1", "tmux": f"{name}:@1.%1", "updatedAt": 1}),
        "projects/-p/sid1.jsonl": json.dumps({"type": "assistant", "timestamp": iso(T0 - 300),
                                              "message": {"usage": {"input_tokens": 200000}}}) + "\n",
        IL_FILE: json.dumps({"session": il_doc if il_doc is not None else il()}),
        "sched.json": json.dumps(s),
    }
    out.update(files or {})
    return {k: v for k, v in out.items() if v is not None}


HAPPY = {"clear": True, "resume": True}


def case(name, files, runs, react=None, pane=None, il_file=IL_FILE, dirs=None):
    runs = [r if isinstance(r, dict) else {"argv": r} for r in runs]
    return {"name": name, "files": files, "dirs": dirs or [], "runs": runs,
            "react": HAPPY if react is None else react,
            "pane": dict({"name": NAME}, **(pane or {})), "il_file": il_file}


ENV = {"IL_SCHEDULE": "<W>/sched.json", "SESSIONS_DIR": "<W>/sessions", "TRANSCRIPT_BASE": "<W>/projects",
       "CTX_CYCLE_JSONL": "<W>/cycle.jsonl", "CTX_CYCLE_LOG": "<W>/cycle.log",
       "CTX_CHECKPOINT_DIR": "<W>/ckpt", "SUPERVISOR_INBOX_DIR": "<W>/inbox"}
DRY = [NAME, "--signal", "S1"]
LIVE = DRY + ["--live"]


def gate_case(name, files=None, pane=None, il_doc=None, entry=None, sched=None):
    return case(name, world(il_doc=il_doc, entry=entry, sched=sched, files=files), [LIVE], pane=pane)


TWO_PMS = world(files={IL_FILE: json.dumps({"session": il(task="df-T01 the OTHER pm's task",
                                                           written_at=iso(T0 - 60))}),
                       "proj/.trusty-mpm/datg/tm-x/state.json": json.dumps({"session": il()})})
CASES = [
    case("dry-run-default", world(), [DRY]),
    case("dry-run-flag", world(), [DRY + ["--dry-run"]]),
    case("dry-run-suggestion-box", world(), [DRY], pane={"box": "try this", "dim": True}),
    gate_case("gate-datg-fresh-rc", files={"proj/fresh_rc": "1"}),
    gate_case("gate-il-old", il_doc=il(written_at=iso(T0 - 1000))),
    gate_case("gate-owed-vague", il_doc=il(owed=[{"check": "main", "expect": "latest", "ref": "r"}])),
    gate_case("gate-owed-missing", il_doc=il(drop=["owed"])),
    gate_case("gate-crons-missing", il_doc=il(drop=["crons"])),
    gate_case("gate-il-agents", il_doc=il(agents=[{"id": "a", "goal": "g", "what": "w"}])),
    gate_case("gate-pane-agents", pane={"agents": 1}),
    gate_case("gate-spinning", pane={"spinning": True}),
    gate_case("gate-box-typed", pane={"box": "half typed draft"}),
    gate_case("gate-dialog", pane={"dialog": True}),
    gate_case("gate-disabled", entry={"enabled": False}),
    gate_case("gate-paused", sched={"paused_sessions": [NAME]}),
    gate_case("gate-do-not-clear-project", sched={"do_not_clear": ["<W>/proj"]}),
    case("owed-none", world(il_doc=il(drop=["owed"], owed_none=True)), [DRY]),
    case("architect-refused-without-self", world(name="tm-architect"),
         [["tm-architect", "--signal", "S2", "--live"], ["tm-architect", "--signal", "S2", "--self"]],
         pane={"name": "tm-architect"}),
    case("live-happy", world(), [LIVE]),
    case("carry-carried", world(), [LIVE], react=dict(HAPPY, carry=["c1"])),
    case("carry-missing", world(), [LIVE], react=dict(HAPPY, carry=[])),
    case("carry-no-record", world(), [LIVE]),
    case("no-crons-none-expected", world(il_doc=il(crons=False)), [LIVE]),
    case("resume-cost-and-work", world(), [LIVE, [NAME, "--resume-cost"], ["tm-other", "--resume-cost"]],
         react=dict(HAPPY, turns=[[6, 95000, None], [9, 99000, "Edit"]])),
    case("two-pms-own-state-file", TWO_PMS, [DRY], il_file="proj/.trusty-mpm/datg/tm-x/state.json"),
    case("entry-state-path-wins", world(entry={"state_path": "<W>/proj/.trusty-mpm/datg/state.json"}),
         [DRY], dirs=["proj/.trusty-mpm/datg/tm-x"]),
    case("il-fresh-state-missing", world(files={IL_FILE: None}), [DRY]),
    case("il-fresh-written-missing", world(il_doc=il(drop=["written_at"])), [DRY]),
    case("il-fresh-written-unparseable", world(il_doc=il(written_at="yesterday")), [DRY]),
    case("il-fresh-written-epoch", world(il_doc=il(written_epoch=T0 - 30, written_at="yesterday")), [DRY]),
    case("rate-limit-second-clear", world(), [LIVE, {"argv": LIVE, "pane": {}, "il": {"written_at": 600}}]),
    case("clear-not-verified", world(), [LIVE], react={}),
    case("resume-unverified", world(), [LIVE], react={"clear": True}),
    case("echo-mismatch", world(), [LIVE], pane={"echo": "something else typed by a human"}),
    case("wrong-pane-name", world(), [LIVE], pane={"name": "tm-other"}),
    case("bad-digest", world(files={"proj/digest_bad": "1"}), [LIVE]),
    case("pilot-snapshots", world(files={"snap-other.md": "snapshot of tm-other", "snap-empty.md": "",
                                         "snap-old.md": "tm-x", "snap-good.md": "pause of tm-x"}),
         [LIVE + ["--pilot"],
          {"argv": LIVE + ["--pilot", "--pause-snapshot", "<W>/snap-other.md"], "mtimes": {"snap-other.md": 60}},
          {"argv": LIVE + ["--pilot", "--pause-snapshot", "<W>/snap-empty.md"], "mtimes": {"snap-empty.md": 60}},
          {"argv": LIVE + ["--pilot", "--pause-snapshot", "<W>/snap-old.md"], "mtimes": {"snap-old.md": 7200}},
          {"argv": LIVE + ["--pilot", "--pause-snapshot", "<W>/snap-missing.md"]},
          {"argv": LIVE + ["--pilot", "--pause-snapshot", "<W>/snap-good.md"], "mtimes": {"snap-good.md": 60}}]),
    case("no-q5-live-needs-snapshot", world(q5=False), [LIVE, DRY]),
    case("not-scheduled", world(sched={"sessions": []}), [DRY, DRY + ["--project", "<W>/proj"]]),
    case("project-override-drops-state-path",
         world(entry={"state_path": "<W>/nowhere/state.json"}), [DRY + ["--project", "<W>/proj"]]),
    case("entry-without-project", world(sched={"sessions": [{"name": NAME, "enabled": True}]}), [DRY]),
    case("no-registry-entry", world(files={"sessions/1.json": None}), [DRY]),
]
CLI = [["-h"], [], [NAME], [NAME, "--signal", "S9"], [NAME, "--signal", "S1", "--live", "--dry-run"],
       [NAME, "--signal", "S1", "--bogus"]]


def sub(v, w):
    if isinstance(v, str):
        return v.replace("<W>", w)
    if isinstance(v, list):
        return [sub(x, w) for x in v]
    if isinstance(v, dict):
        return {k: sub(x, w) for k, x in v.items()}
    return v


def read(p):
    try:
        with open(p, encoding="utf-8") as f:
            return f.read()
    except FileNotFoundError:
        return None


def scrubber(w):
    def scrub(v):
        if isinstance(v, str):
            v = v.replace(w, "<W>").replace(SRC, "<SRC>")
            return OWNER_WORDING.sub("until the owner rules Q5", v)
        if isinstance(v, list):
            return [scrub(x) for x in v]
        if isinstance(v, dict):
            return {k: scrub(x) for k, x in v.items()}
        return v
    return scrub


def driver(c, w, runs, stub_dir):
    spec = os.path.join(stub_dir, "case.json")
    out = os.path.join(stub_dir, "result.json")
    with open(spec, "w") as f:
        json.dump(dict(c, runs=runs, w=w, t0=T0), f)
    env = {"PATH": "/usr/bin:/bin", "HOME": w, "DATG_CMD": f"{sys.executable} -I {stub_dir}/datg.py",
           **sub(ENV, w)}
    subprocess.run([sys.executable, "-I", os.path.join(HERE, "driver.py"), SRC, spec, out, PROG], env=env, cwd=w,
                   check=True, timeout=120)
    with open(out) as f:
        return json.load(f)


def written(w):
    files = {}
    for rel in ("cycle.jsonl", "cycle.log", "inbox/ctx-cycle-alerts.jsonl"):
        files[rel] = read(os.path.join(w, rel))
    ck = os.path.join(w, "ckpt")
    for n in sorted(os.listdir(ck)) if os.path.isdir(ck) else []:
        files["ckpt/" + n] = read(os.path.join(ck, n))
    return files


def run(c):
    w = os.path.realpath(tempfile.mkdtemp())
    stub_dir = os.path.realpath(tempfile.mkdtemp())
    try:
        with open(os.path.join(stub_dir, "datg.py"), "w") as f:
            f.write(STUB_DATG)
        for d in c["dirs"]:
            os.makedirs(os.path.join(w, d))
        for rel, text in c["files"].items():
            p = os.path.join(w, rel)
            os.makedirs(os.path.dirname(p), exist_ok=True)
            with open(p, "w", encoding="utf-8") as f:
                f.write(sub(text, w))
        scrub = scrubber(w)
        results = driver(c, w, sub(c["runs"], w), stub_dir)
        for r in results:
            if "Traceback" in r["stderr"]:   # the last line only: frames name local paths and line numbers
                r["stderr"] = "TRACEBACK " + r["stderr"].strip().splitlines()[-1] + "\n"
        # The written files after the whole case: every write appends or adds a new checkpoint.
        return {**c, "runs": [dict(r, **scrub(res)) for r, res in zip(c["runs"], results)],
                "written": scrub(written(w))}
    finally:
        shutil.rmtree(w)
        shutil.rmtree(stub_dir)


def run_cli(args):
    w = os.path.realpath(tempfile.mkdtemp())
    stub_dir = os.path.realpath(tempfile.mkdtemp())
    try:
        c = case("cli", {}, [args])
        res = driver(c, w, [{"argv": args}], stub_dir)[0]
        return {"args": args, "stdout": res["stdout"], "stderr": res["stderr"], "code": res["code"]}
    finally:
        shutil.rmtree(w)
        shutil.rmtree(stub_dir)


SOURCE = freeze_source.source(CHECKOUT, FREEZE, RAN, SRC)
rows = [run(c) for c in CASES]
cli = [run_cli(a) for a in CLI]
print(json.dumps({"source": SOURCE, "t0": T0, "env": ENV, "cases": rows, "cli": cli}, indent=1,
                 ensure_ascii=False))
shutil.rmtree(EXPORT)
