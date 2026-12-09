"""Records the `relay_supersession.py` golden for tests/relay_parity.rs (#12298).

Run: python3 -I gen.py <Architect checkout> <freeze commit> > golden.json
Exports the Architect's scripts/ at the freeze commit (freeze_source.extract). Per case, copies them
to `<tmp>/checkout/scripts`, writes the case's SYNTHETIC files (a dashboard store document, ledger
state.json and archive.jsonl files, an il-schedule.json) under `<tmp>` with `{tmp}` in a file's text
replaced by the temp dir, creates the case's directories, and runs CHILD as `python3 -I -X utf8 -B`
with cwd `<tmp>/work` and an environment of PATH, LC_ALL, LANG and the case's variables. CHILD imports
the frozen `relay_provenance` (which loads `relay_supersession` at its end) and calls
`ledger_items()`, then `superseded(cite, quotes, items, now)`, then `touches(d, cite, quotes, chain,
located)` for each damaged record. Every text is made up.
The golden keeps, per case: the inputs; `items` as `json.dumps(items, ensure_ascii=False)`; each
damage record as {path, reason, raw: its bytes in hex, or null}; `superseded` as {refuse, message,
chain: sorted repr() of each chain id, located}, or {error: the exception's last traceback line};
`touches` as one bool per damage record (null when `superseded` raised). The temp dir is written as
`{tmp}` in every recorded text, and the recording fails if it is left anywhere.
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

CHILD = r'''
import json, sys
from datetime import datetime, timedelta, timezone
src, spec_path, out_path = sys.argv[1:4]
sys.path.insert(0, src)
import relay_provenance  # noqa: F401  (loads relay_supersession at its end)
import relay_supersession as rs
spec = json.load(open(spec_path, encoding="utf-8"))


def err(e):
    mod, name = type(e).__module__, type(e).__qualname__
    return (name if mod in ("builtins", "__main__") else f"{mod}.{name}") + f": {e}"


items, damage = rs.ledger_items()
out = {"items": json.dumps(items, ensure_ascii=False),
       "damage": [{"path": d["path"], "reason": d["reason"],
                   "raw": None if d["raw"] is None else d["raw"].hex()} for d in damage]}
now = datetime(1970, 1, 1, tzinfo=timezone.utc) + timedelta(microseconds=spec["now_us"])
try:
    refuse, message, chain, located = rs.superseded(spec["cite"], spec["quotes"], items, now)
except Exception as e:
    out["superseded"], out["touches"] = {"error": err(e)}, None
else:
    out["superseded"] = {"refuse": refuse, "message": message, "chain": sorted(repr(c) for c in chain),
                         "located": located}
    out["touches"] = [rs.touches(d, spec["cite"], spec["quotes"], chain, located) for d in damage]
with open(out_path, "w", encoding="utf-8") as f:
    json.dump(out, f, ensure_ascii=False)
'''

CHECKOUT, FREEZE = sys.argv[1:3]
SRC = freeze_source.extract(CHECKOUT, FREEZE)
NOW_US = 1_780_000_000_000_000   # 2026-05-28T20:26:40Z
BASE_ENV = {"DASHBOARD_ROOT": "{tmp}/store", "IL_SCHEDULE": "{tmp}/none/il-schedule.json",
            "ARCHITECT_IL": "{tmp}/arch"}
TURN = "please move the blue widget to the second shelf before noon"
QUOTE = "move the blue widget"
CITE = "dashboard D42"
STORE = {"store/items/D42.json": json.dumps({"answer": TURN, "cancel_note": "paint the frame green today"})}
STATE = "arch/.trusty-mpm/datg/state.json"
ARCHIVE = "arch/.trusty-mpm/datg/archive.jsonl"
FUTURE, PAST = "2999-01-01T00:00Z", "2001-01-01T00:00:00Z"


def ruling(rid, cite=CITE, quote=QUOTE, until=None, **extra):
    """One ledger owner ruling: `source` names the owner turn."""
    src = {"cite": cite, "quote": quote}
    if until is not None:
        src["until"] = until
    return {"id": rid, "kind": "D", "source": src, **extra}


def ledger(*items, path=STATE):
    return {path: json.dumps({"v": 1, "items": list(items)}, ensure_ascii=False)}


def files(*parts):
    out = dict(STORE)
    for p in parts:
        out.update(p)
    return out


R2 = ruling("R2", cite="dashboard D50", quote="put it on the top shelf")
R3 = ruling("R3", cite="dashboard D51", quote="leave it on the floor")
SCHED = {"none/il-schedule.json": json.dumps({"sessions": [{"name": "pm-b", "project": "{tmp}/proj-b",
                                                            "code": "B"}]})}

# name, files, dirs, env overrides (None unsets), cite, quotes
CASES = [
    ("no-ledger", STORE, [], {}, CITE, [QUOTE]),
    ("no-chain", files(ledger(ruling("R1"))), [], {}, CITE, [QUOTE]),
    ("one-hop", files(ledger(ruling("R1", superseded_by="R2"), R2)), [], {}, CITE, [QUOTE]),
    ("one-hop-bounded-flags", files(ledger(ruling("R1", superseded_by="R2"),
                                           ruling("R2", cite="dashboard D50", quote="x y z", until=FUTURE))),
     [], {}, CITE, [QUOTE]),
    ("one-hop-until-passed", files(ledger(ruling("R1", superseded_by="R2"),
                                          ruling("R2", cite="dashboard D50", quote="x y z", until=PAST))),
     [], {}, CITE, [QUOTE]),
    ("one-hop-until-unparsed", files(ledger(ruling("R1", superseded_by="R2"),
                                            ruling("R2", until="tomorrow"))), [], {}, CITE, [QUOTE]),
    ("two-hops", files(ledger(ruling("R1", superseded_by="R2"), {**R2, "superseded_by": "R3"}, R3)), [], {},
     CITE, [QUOTE]),
    ("two-hops-bounded-then-unbounded",
     files(ledger(ruling("R1", superseded_by="R2"), ruling("R2", until=FUTURE, superseded_by="R3"), R3)), [], {},
     CITE, [QUOTE]),
    ("two-hops-all-bounded", files(ledger(ruling("R1", superseded_by="R2"),
                                          ruling("R2", until=PAST, superseded_by="R3"),
                                          ruling("R3", until="2999-06-30T12:00:00Z"))), [], {}, CITE, [QUOTE]),
    ("broken-link", files(ledger(ruling("R1", superseded_by="R9"))), [], {}, CITE, [QUOTE]),
    ("broken-mid-chain", files(ledger(ruling("R1", superseded_by="R2"), {**R2, "superseded_by": "R9"})), [], {},
     CITE, [QUOTE]),
    ("cycle", files(ledger(ruling("R1", superseded_by="R2"), {**R2, "superseded_by": "R1"})), [], {}, CITE,
     [QUOTE]),
    ("self-loop", files(ledger(ruling("R1", superseded_by="R1"))), [], {}, CITE, [QUOTE]),
    ("superseded-by-null", files(ledger(ruling("R1", superseded_by=None))), [], {}, CITE, [QUOTE]),
    ("superseded-by-number", files(ledger(ruling("R1", superseded_by=7))), [], {}, CITE, [QUOTE]),
    ("superseded-by-list", files(ledger(ruling("R1", superseded_by=["R2"]), R2)), [], {}, CITE, [QUOTE]),
    ("successor-not-owner-ruling", files(ledger(ruling("R1", superseded_by="R2"),
                                                {"id": "R2", "kind": "A", "title": "architect step"})), [], {},
     CITE, [QUOTE]),
    ("successor-source-not-object", files(ledger(ruling("R1", superseded_by="R2"),
                                                 {"id": "R2", "source": "the owner said so"})), [], {}, CITE,
     [QUOTE]),
    ("refusal-wins", files(ledger(ruling("R1", superseded_by="R2"),
                                  ruling("R2", cite="dashboard D50", quote="x y z", until=FUTURE),
                                  ruling("R4", superseded_by="R5"), ruling("R5", cite="dashboard D52"))), [], {},
     CITE, [QUOTE]),
    ("last-id-wins", files(ledger(ruling("R1", superseded_by="R2"), ruling("R2", quote="first copy"),
                                  ruling("R2", quote="second copy"))), [], {}, CITE, [QUOTE]),
    ("unhashable-id", files(ledger(ruling(["R1"]))), [], {}, CITE, [QUOTE]),
    ("other-field-of-same-turn", files(ledger(ruling("R1", quote="paint the frame green today",
                                                     superseded_by="R2"), R2)), [], {}, CITE, [QUOTE]),
    ("quote-gone-falls-back-to-cite", files(ledger(ruling("R1", quote="words never said", superseded_by="R2"),
                                                   R2)), [], {}, CITE, [QUOTE]),
    ("turn-gone-cite-text", ledger(ruling("R1", cite="Dashboard   D42", superseded_by="R2"), R2), [], {},
     CITE, [QUOTE]),
    ("qualified-ledger-cite", files(ledger(ruling("R1", cite="dashboard S1a:D42", superseded_by="R2"), R2)),
     [], {}, CITE, [QUOTE]),
    ("non-dashboard-cite-text", files(ledger(ruling("R1", cite="Palace  p-1", superseded_by="R2"), R2)), [],
     {}, "palace p-1", ["anything"]),
    ("chat-cite-raises", files(ledger(ruling("R1"))), [], {}, "chat 2026-01-02T09:30Z", [QUOTE]),
    ("chat-ledger-cite-raises", files(ledger(ruling("R1", cite="chat 2026-01-02T09:30Z"))), [], {},
     "Chat 2026-01-02T09:30Z", [QUOTE]),
    ("unreadable-schedule", files(ledger(ruling("R1"))), ["sched"], {"IL_SCHEDULE": "{tmp}/sched"}, CITE,
     [QUOTE]),
    ("unreadable-schedule-unlocated", STORE, ["sched"], {"IL_SCHEDULE": "{tmp}/sched"}, CITE, [QUOTE]),
    ("corrupt-schedule", files(ledger(ruling("R1")), {"none/il-schedule.json": "{\"sessions\": ["}), [], {},
     CITE, [QUOTE]),
    ("schedule-session-ledgers", files(SCHED, ledger(ruling("R1", superseded_by="R2")),
                                       ledger(R2, path="proj-b/.trusty-mpm/datg/pm-c/state.json"),
                                       ledger(path="proj-b/.trusty-mpm/datg/state.json")), [], {}, CITE,
     [QUOTE]),
    ("corrupt-state-on-chain", files(SCHED, ledger(ruling("R1", superseded_by="R2")),
                                     {"proj-b/.trusty-mpm/datg/state.json": '{"items": [{"id": "R2", "kind'}),
     [], {}, CITE, [QUOTE]),
    ("state-not-object", files({STATE: "[1, 2]"}), [], {}, CITE, [QUOTE]),
    ("state-items-not-list", files({STATE: '{"items": {"id": "R1"}}'}), [], {}, CITE, [QUOTE]),
    ("state-is-a-directory", STORE, [STATE], {}, CITE, [QUOTE]),
    ("archive-lines", files(ledger(R2), {ARCHIVE: json.dumps({"item": ruling("R1", superseded_by="R2")}) +
                                         "\n\n{bad\r\n5\n" + json.dumps({"item": "text"}) + "\r" +
                                         '{"note": "dashboard S1a:D42 moved"\n'
                                         '{"item": {"id": "R7"}, "x": "dashboard D420"\n'}), [], {}, CITE,
     [QUOTE]),
    ("archive-only-no-state", {ARCHIVE: "\n".join([json.dumps({"item": ruling("R1")}), "nope"]) + "\n",
                               **STORE}, [], {}, CITE, [QUOTE]),
    ("default-paths", {**STORE, "checkout/local/il/.trusty-mpm/datg/state.json":
                       json.dumps({"items": [ruling("R1", superseded_by="R2"), R2]}),
                       "checkout/local/il-schedule.json": "not json"}, [],
     {"IL_SCHEDULE": None, "ARCHITECT_IL": None}, CITE, [QUOTE]),
]


def run_case(name, case_files, dirs, env_over, cite, quotes):
    tmp = tempfile.mkdtemp()
    shutil.copytree(SRC, os.path.join(tmp, "checkout", "scripts"))
    os.makedirs(os.path.join(tmp, "work"))
    for rel, text in case_files.items():
        path = os.path.join(tmp, rel)
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "wb") as f:
            f.write(text.replace("{tmp}", tmp).encode("utf-8"))
    for d in dirs:
        os.makedirs(os.path.join(tmp, d))
    env_spec = dict(BASE_ENV)
    for k, v in env_over.items():
        if v is None:
            env_spec.pop(k, None)
        else:
            env_spec[k] = v
    env = {"PATH": "/usr/bin:/bin", "LC_ALL": "en_US.UTF-8", "LANG": "en_US.UTF-8"}
    env.update({k: v.replace("{tmp}", tmp) for k, v in env_spec.items()})
    spec, saved = os.path.join(tmp, "spec.json"), os.path.join(tmp, "out.json")
    with open(spec, "w", encoding="utf-8") as f:
        json.dump({"cite": cite, "quotes": quotes, "now_us": NOW_US}, f)
    p = subprocess.run([sys.executable, "-I", "-X", "utf8", "-B", "-c", CHILD,
                        os.path.join(tmp, "checkout", "scripts"), spec, saved],
                       env=env, cwd=os.path.join(tmp, "work"), capture_output=True, timeout=60)
    assert p.returncode == 0 and p.stderr == b"", (name, p.stderr.decode("utf-8", "replace"))
    with open(saved, encoding="utf-8") as f:
        got = json.loads(f.read().replace(tmp, "{tmp}"))
    out = {"name": name, "files": case_files, "dirs": dirs, "env": env_spec, "cite": cite, "quotes": quotes,
           "now_us": NOW_US, **got}
    shutil.rmtree(tmp)
    assert tmp not in json.dumps(out, ensure_ascii=False), name
    return out


def main():
    names = [c[0] for c in CASES]
    assert len(names) == len(set(names))
    cases = [run_case(*c) for c in CASES]
    ran = ["relay_supersession.py", "relay_provenance.py", "pending_hook_dedupe.py", "dashboard_qual.py",
           "dashboard_store.py", "dashboard_il.py", "dashboard_jsonl.py", "dashboard_schema.py"]
    source = freeze_source.source(CHECKOUT, FREEZE, ran, SRC)
    json.dump({"source": source, "recorded_with": {"python": sys.version.split()[0]}, "cases": cases},
              sys.stdout, indent=1, ensure_ascii=False)
    sys.stdout.write("\n")
    shutil.rmtree(os.path.dirname(SRC))


main()
