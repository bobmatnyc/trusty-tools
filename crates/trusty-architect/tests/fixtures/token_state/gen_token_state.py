"""Records the token ledger state migration golden for tests/token_state_migration.rs.

Run: python3 -I -B gen_token_state.py <architect checkout> <commit> > token_state.json
     python3 -I -B gen_token_state.py check <architect checkout> <commit> <export.json>
Exports scripts/ at <commit> (freeze_source.py) and imports that task_tokens.py. The first form builds one synthetic world in a temp
dir (transcripts with pinned write times and a legacy v1 state) and records what the Python ledger does with it:
  import_snapshot  the legacy state loaded and snapshotted with no refresh (text, the temp base written `B`): what an import then
                   export must give, byte for byte; an entry with no string `kind` and a key outside PERSIST are dropped;
  refresh          one refresh at `now`: `changed` and the snapshot (base `B`, every non-null inode 0); the missing entry with no
                   write time is seeded with the sweep's time, the replaced entry is reread with its counted turns skipped;
  restart          a forced save, a new ledger over the saved state, a refresh one discovery period later: `changed` (false);
  readback         a new ledger over that saved state: task_rows of every task and session_share(7 days, now).
The `check` form loads a Rust export with the Python ledger and exits 1 unless its readback equals the golden's.
"""
import json
import os
import shutil
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
import freeze_source  # noqa: E402

CHECK = sys.argv[1] == "check"
ARGS = sys.argv[2:] if CHECK else sys.argv[1:]
CHECKOUT, FREEZE = ARGS[0], ARGS[1]
SRC = freeze_source.extract(CHECKOUT, FREEZE)
sys.path.insert(0, SRC)
os.environ.pop("TRANSCRIPT_BASE", None)
os.environ.pop("SUPERVISOR_INBOX_DIR", None)
import task_tokens as tt  # noqa: E402

NOW = 1795219200.0   # 2026-11-21T00:00:00Z
MT = 1795219000      # the pinned write time of every transcript


def line(d):
    return json.dumps(d, separators=(",", ":"))


def asst(ts, mid, inp, out):
    return line({"type": "assistant", "timestamp": ts, "message": {"id": mid, "usage": {"input_tokens": inp, "output_tokens": out}}})


def user(ts, text):
    return line({"type": "user", "timestamp": ts, "message": {"role": "user", "content": text}})


T0, T1, T2, T3, T4 = ("2026-11-20T23:00:00Z", "2026-11-20T23:00:01.250Z", "2026-11-20T23:00:02.5Z", "2026-11-20T23:00:03.123456Z",
                      "2026-11-20T23:10:00.75Z")
S1_HEAD = [user(T0, "Task: demo-T0b@1120 go"), asst(T1, "m1", 10, 20), asst(T2, "m2", 3, 4)]
S1_TAIL = [asst(T3, "m3", 5, 6), asst(T4, "m4", 7, 8)]
FILES = [
    {"file": "proj/s1.jsonl", "lines": S1_HEAD + S1_TAIL},
    {"file": "proj/s2.jsonl", "lines": [asst("2026-11-20T22:00:00Z", "o1", 1, 1)]},
    {"file": "proj/s1/subagents/agent-x.jsonl", "lines": [user("2026-11-20T23:20:00Z", "Task: demo-T0c@1120 sub"),
                                                          asst("2026-11-20T23:21:00.5Z", "x1", 2, 3)]},
]
HEAD_LEN = sum(len(ln) + 1 for ln in S1_HEAD)

# The legacy state: s1 read up to HEAD_LEN, saved with no inode (replaced or returned: reread, skipping up to `hi`); s2 with no
# mtime, hi or skip; gone.jsonl missing with no mtime (seeded by the prune); old.jsonl missing and aged out; one entry with no
# kind; one key outside PERSIST. Rows: a pre-effort, pre-thinking 3-part key; a non-ASCII task; one row past the horizon.
LEGACY = {"v": 1, "files": {
    "B/proj/s1.jsonl": {"kind": "main", "off": HEAD_LEN, "ino": None, "mtime": float(MT), "hi": tt.stamp(T2), "skip": 0,
                        "last": ["m2"], "cur": [tt.epoch(T0), "demo-T0b"], "tl": [[tt.epoch(T0), "demo-T0b"]], "path": "dropped"},
    "B/proj/s2.jsonl": {"kind": "main", "off": 0, "ino": None, "last": []},
    "B/proj/gone.jsonl": {"kind": "main", "off": 10, "ino": 7, "last": ["g1"]},
    "B/proj/old.jsonl": {"kind": "main", "off": 10, "ino": None, "mtime": 1.0, "last": []},
    "B/proj/nokind.jsonl": {"off": 1, "ino": None, "last": []}},
    "rows": {
    "2026-11-20T23|s1|demo-T0b|unknown": [13, 24, 0, 0, 0, 2, 0],
    "2026-11-20T22|s2|unattributed": [1, 1, 0, 0, 0, 1],
    "2026-11-20T21|s3|t\u00e9|unknown": [4, 0, 0, 0, 100, 1, 0],
    "2026-10-01T00|s1|demo-T0b|unknown": [9, 9, 0, 0, 0, 1, 0]}}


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


def readback(state_path):
    led = tt.TokenLedger(os.path.join(os.path.dirname(state_path), "no-tx"), state_path=state_path, clock=lambda: NOW)
    tasks = sorted({tt.split_key(k)[2] for k in led.rows})
    return {"task_rows": {t: [list(r) for r in led.task_rows(t)] for t in tasks},
            "session_share": {s: list(v) for s, v in sorted(led.session_share(7 * 86400, NOW).items())}}


def world():
    tmp = tempfile.mkdtemp()
    base = os.path.join(tmp, "tx")
    for f in FILES:
        p = os.path.join(base, f["file"])
        os.makedirs(os.path.dirname(p), exist_ok=True)
        with open(p, "w") as fh:
            fh.write("".join(ln + "\n" for ln in f["lines"]))
        os.utime(p, (MT, MT))
    src = os.path.join(tmp, "inbox", "task-tokens-state.json")
    os.makedirs(os.path.dirname(src))
    with open(src, "w", encoding="utf-8") as fh:
        json.dump(unnorm(LEGACY, base), fh, sort_keys=True)
    return tmp, base, src


def record():
    tmp, base, src = world()
    with open(src, "rb") as fh:
        before = fh.read()
    clock = [NOW]
    led = tt.TokenLedger(base, state_path=src, clock=lambda: clock[0])
    imported = led.snapshot().replace(base + "/", "B/")
    led.state_path = os.path.join(tmp, "rust", "state.json")   # the import's target: the source is never written
    changed = led.refresh()
    refresh = {"changed": changed, "snapshot": norm(led.snapshot(), base)}
    led.save(force=True)
    led = tt.TokenLedger(base, state_path=led.state_path, clock=lambda: clock[0])
    clock[0] += tt.DISCOVER_S + 1
    restart = {"changed": led.refresh(), "snapshot": norm(led.snapshot(), base)}
    back = readback(led.state_path)
    with open(src, "rb") as fh:
        assert fh.read() == before, "the Python ledger wrote the import source"
    shutil.rmtree(tmp)
    return {"now": NOW, "mtime": MT, "files": FILES, "legacy": LEGACY, "import_snapshot": imported, "refresh": refresh,
            "restart": restart, "readback": back}


def check(export):
    with open(os.path.join(HERE, "token_state.json"), encoding="utf-8") as fh:
        want = json.load(fh)["readback"]
    tmp = tempfile.mkdtemp()
    copy = os.path.join(tmp, "state.json")
    shutil.copyfile(export, copy)
    got = readback(copy)
    shutil.rmtree(tmp)
    if got != want:
        sys.stderr.write(f"readback differs:\n{json.dumps(got, sort_keys=True)}\n{json.dumps(want, sort_keys=True)}\n")
        return 1
    print("ok: the Python ledger reads the Rust export with equal rows")
    return 0


if CHECK:
    sys.exit(check(ARGS[2]))
golden = record()
golden["source"] = freeze_source.source(CHECKOUT, FREEZE, [], SRC)
json.dump(golden, sys.stdout, indent=1, sort_keys=True)
sys.stdout.write("\n")
