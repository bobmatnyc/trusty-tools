"""Records the token ledger reread, skip and prune golden for tests/tasks_track_part2.rs.

Run: python3 -I -B gen_token_reread.py <architect checkout> <commit> > token_reread.json
Exports scripts/ at <commit> (freeze_source.py), imports that task_tokens.py and runs a TokenLedger over synthetic
transcripts in a temp dir, one world per case. Each case is a list of steps; the Rust test replays the same steps.
Ops: write (open "w": truncates in place, same inode), append, replace (a new file renamed over: new inode), remove,
state (write a v1 state file, then a new ledger loads it), restart (forced save, then a new ledger loads it),
advance (move the clock), utime (pin a file or directory mtime), sweep (move the clock one discovery period, refresh, record the snapshot).
A recorded snapshot names the temp base `B` and every inode 0 (null stays null). Every mtime is pinned.
`roundtrip` is a v1 state loaded and saved with no refresh: the snapshot text is byte-exact.
Covers Architect df1e618b8c (a returned file with no inode, shorter than its offset) and 9222f6e13b (`hi`, `skip`).
"""
import json
import os
import shutil
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
import freeze_source  # noqa: E402

CHECKOUT, FREEZE = sys.argv[1], sys.argv[2]
SRC = freeze_source.extract(CHECKOUT, FREEZE)
sys.path.insert(0, SRC)
os.environ.pop("TRANSCRIPT_BASE", None)
os.environ.pop("SUPERVISOR_INBOX_DIR", None)
import task_tokens as tt  # noqa: E402

NOW = 1795219200.0   # 2026-11-21T00:00:00Z
MT = 1795219000      # the pinned write time of every transcript


def asst(ts, mid, inp=1, out=2):
    return json.dumps({"type": "assistant", "timestamp": ts, "message": {"id": mid, "usage": {"input_tokens": inp, "output_tokens": out}}},
                      separators=(",", ":"))


def user(ts, text):
    return json.dumps({"type": "user", "timestamp": ts, "message": {"role": "user", "content": text}}, separators=(",", ":"))


T1 = "2026-11-20T23:00:01.250Z"
T2 = "2026-11-20T23:00:02.5Z"
T3 = "2026-11-20T23:00:03.123456Z"
T4 = "2026-11-20T23:10:00.75Z"
M = [user("2026-11-20T23:00:00Z", "Task: demo-T0b@1120 go"), asst(T1, "m1", 10, 20), asst(T1, "m1", 10, 20), asst(T2, "m2", 3, 4),
     asst(T3, "m3", 5, 6)]
M4 = asst(T4, "m4", 7, 8)
OTHER = [asst("2026-11-20T22:00:00Z", "o1", 1, 1)]

S1, S2 = "proj/s1.jsonl", "proj/s2.jsonl"


def w(f, lines, mt=MT, op="write"):
    return {"op": op, "file": f, "lines": lines, "mtime": mt}


def sweep():
    return {"op": "sweep"}   # a new dict per step: each records its own snapshot

CASES = [
    {"name": "cut", "steps": [w(S1, M), w(S2, OTHER), sweep(), w(S1, M[:4]), sweep(), w(S1, [M4], op="append"), sweep()]},
    {"name": "replaced", "steps": [w(S1, M[:4]), sweep(), w(S1, M + [M4], op="replace"), sweep(), {"op": "restart"},
                                   w(S1, M[:3], op="replace"), sweep()]},
    {"name": "returned", "steps": [w(S1, M), w(S2, OTHER), sweep(), {"op": "remove", "file": S1}, sweep(), w(S1, M + [M4]), sweep()]},
    {"name": "returned_shorter", "steps": [w(S1, M), w(S2, OTHER), sweep(), {"op": "remove", "file": S1}, sweep(), {"op": "restart"},
                                           w(S1, M[:3]), sweep(), w(S1, [M4], op="append"), sweep()]},
    # df1e618b8c: a saved entry with no inode, longer than the file; one without hi/skip, one without mtime too.
    {"name": "no_inode_state", "steps": [w(S1, M[:3]), w(S2, OTHER), {"op": "state", "state": {"v": 1, "rows": {}, "files": {
        "B/" + S1: {"kind": "main", "off": 5000, "ino": None, "mtime": 1795219202.0, "last": ["m2"]},
        "B/" + S2: {"kind": "main", "off": 9000, "ino": None, "last": []}}}},
        sweep(), w(S1, [M4], op="append"), sweep()]},
]

# A resumed subagent appends to its file and leaves its subagents/ directory's mtime alone; its parent transcript moves.
# After a restart (no session on the loaded entries) only discovery reads it again. agent-b1's parent is old: not read.
SUB_A, SUB_B = "proj/s1/subagents/agent-a1.jsonl", "proj/s2/subagents/agent-b1.jsonl"
OLD = MT - 20 * 86400
RESUMED = [
    {"name": "resumed_subagent", "steps": [
        w(S1, M[:3]), w(SUB_A, [user("2026-11-20T23:00:05Z", "Task: demo-T0c@1120 sub"), asst("2026-11-20T23:00:06Z", "x1", 2, 3)]),
        w(S2, OTHER), w(SUB_B, [user("2026-11-20T23:00:05Z", "Task: demo-T0d@1120 sub"), asst("2026-11-20T23:00:06Z", "y1", 2, 3)]),
        {"op": "utime", "file": "proj/s1/subagents", "mtime": MT}, {"op": "utime", "file": "proj/s2/subagents", "mtime": MT},
        sweep(), {"op": "restart"},
        w(SUB_A, [asst("2026-11-20T23:20:00Z", "x2", 4, 5)], op="append"), w(S1, [asst("2026-11-20T23:20:01Z", "m9", 1, 1)], op="append"),
        w(SUB_B, [asst("2026-11-20T23:20:00Z", "y2", 4, 5)], op="append"), {"op": "utime", "file": S2, "mtime": OLD},
        {"op": "utime", "file": "proj/s1/subagents", "mtime": OLD}, {"op": "utime", "file": "proj/s2/subagents", "mtime": OLD},
        sweep(), w(SUB_A, [asst("2026-11-20T23:30:00Z", "x3", 6, 7)], op="append"), sweep()]},
]

PRUNE = [
    {"name": "prune", "steps": [w(S1, M), w(S2, OTHER), w("proj/s3.jsonl", OTHER), sweep(),
                                {"op": "remove", "file": S1}, w("proj/s3.jsonl", OTHER, mt=MT - 20 * 86400), sweep(),
                                {"op": "advance", "s": 13 * 86400}, sweep(),
                                {"op": "advance", "s": 2 * 86400}, sweep()]},
    {"name": "prune_no_mtime", "steps": [w(S2, OTHER), {"op": "state", "state": {"v": 1, "rows": {}, "files": {
        "B/proj/gone.jsonl": {"kind": "main", "off": 10, "ino": 7, "last": []},
        "B/proj/old.jsonl": {"kind": "main", "off": 10, "ino": None, "mtime": 1.0, "last": []}}}},
        sweep(), {"op": "advance", "s": 15 * 86400}, sweep()]},
]

ROUNDTRIP = {"v": 1, "rows": {"2026-11-20T23|s1|demo-T0b|unknown": [10, 20, 0, 0, 0, 1, 0]}, "files": {
    "B/proj/a.jsonl": {"kind": "main", "off": 12, "ino": 5, "mtime": 1795219000.5, "hi": 1795219001.25, "skip": 0,
                       "last": ["m1"], "cur": [1795219000, "demo-T0b"], "tl": [[1795219000, "demo-T0b"]], "path": "dropped"},
    "B/proj/b.jsonl": {"kind": "main", "off": 0, "ino": None, "last": []},
    "B/proj/c.jsonl": {"kind": "main", "off": 3, "ino": 9, "mtime": 1795219000.0, "last": [], "skip": 1795219003.123456},
    "B/proj/c/subagents/agent-x.jsonl": {"kind": "sub", "off": 4, "ino": 2, "hi": 1795219004.0, "last": ["x"], "bind": "demo-T0b",
                                         "bound": True},
    "B/proj/nokind.jsonl": {"off": 1, "ino": None, "last": []}}}


def norm(text, base):
    d = json.loads(text)
    files = {}
    for k, v in d["files"].items():
        if v.get("ino") is not None:
            v["ino"] = 0
        files[("B/" + k[len(base) + 1:]) if k.startswith(base + "/") else k] = v
    d["files"] = files
    return d


def unnorm(state, base):
    return {**state, "files": {(base + k[1:] if k.startswith("B/") else k): v for k, v in state["files"].items()}}


def run(case):
    tmp = tempfile.mkdtemp()
    base, state_path, clock = os.path.join(tmp, "tx"), os.path.join(tmp, "state.json"), [NOW]
    new = lambda: tt.TokenLedger(base, state_path=state_path, clock=lambda: clock[0])   # noqa: E731
    led = new()
    for s in case["steps"]:
        op, path = s["op"], os.path.join(base, s.get("file", ""))
        if op in ("write", "append", "replace"):
            os.makedirs(os.path.dirname(path), exist_ok=True)
            target = path + ".new" if op == "replace" else path
            with open(target, "a" if op == "append" else "w") as f:
                f.write("".join(ln + "\n" for ln in s["lines"]))
            if op == "replace":
                os.replace(target, path)
            os.utime(path, (s["mtime"], s["mtime"]))
        elif op == "utime":
            os.utime(path, (s["mtime"], s["mtime"]))
        elif op == "remove":
            os.remove(path)
        elif op == "state":
            with open(state_path, "w", encoding="utf-8") as f:
                json.dump(unnorm(s["state"], base), f)
            led = new()
        elif op == "restart":
            led.save(force=True)
            led = new()
        elif op == "advance":
            clock[0] += s["s"]
        elif op == "sweep":
            clock[0] += tt.DISCOVER_S + 1
            s["changed"] = led.refresh()
            s["expect"] = norm(led.snapshot(), base)
        else:
            raise SystemExit(f"unknown op {op}")
    shutil.rmtree(tmp)
    return case


def roundtrip():
    tmp = tempfile.mkdtemp()
    p = os.path.join(tmp, "state.json")
    with open(p, "w", encoding="utf-8") as f:
        json.dump(ROUNDTRIP, f)
    out = tt.TokenLedger(os.path.join(tmp, "tx"), state_path=p, clock=lambda: NOW).snapshot()
    shutil.rmtree(tmp)
    return {"state": ROUNDTRIP, "snapshot": out}


golden = {"now": NOW, "cases": [run(c) for c in CASES], "prune": [run(c) for c in PRUNE], "roundtrip": roundtrip(),
          "resumed": [run(c) for c in RESUMED]}
golden["source"] = freeze_source.source(CHECKOUT, FREEZE, [], SRC)
json.dump(golden, sys.stdout, indent=1, sort_keys=True)
sys.stdout.write("\n")
