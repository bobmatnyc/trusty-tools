"""Goldens for the W3d2 task_pulse port (#12293): the rules and `run` over a fake store and fake ledgers.

Source: the bundled copy (python/trusty-architect/scripts). The dashboard store is an in-memory fake that records each
update; the IL ledgers are in-memory states whose `pulse` ops are recorded.
Usage: python3 -I -B gen_pulse.py <trusty-tools>/python/trusty-architect/scripts > pulse.json
"""
import copy
import json
import os
import sys
import tempfile

sys.path.insert(0, sys.argv[1])
import dashboard_store as ds  # noqa: E402
import datg  # noqa: E402
import task_pulse as tp  # noqa: E402
import task_tag  # noqa: E402

NOW = 1795176000.0   # 2026-11-20T12:00:00Z


class FakeStore:
    def __init__(self, docs):
        self.docs = {d["id"]: copy.deepcopy(d) for d in docs}
        self.writes = []

    def list_docs(self, coll):
        return [copy.deepcopy(d) for d in self.docs.values()]

    def get(self, coll, i):
        if i not in self.docs:
            raise ds.NotFound(i)
        return copy.deepcopy(self.docs[i])

    def update(self, coll, i, patch, if_version=None):
        self.writes.append({"op": "update", "coll": coll, "id": i, "if_version": if_version, "data": copy.deepcopy(patch)})
        d = self.docs[i]
        d["data"].update(copy.deepcopy(patch))
        d["version"] += 1


ITEMS = [
    {"id": "T93", "version": 3, "data": {"kind": "task", "status": "open", "il": "zyx-T0b", "created": "2026-11-20T08:00:00Z"}},
    {"id": "T94", "version": 1, "data": {"kind": "task", "status": "open", "created": "2026-11-19T00:00:00Z",
                                         "reported": {"pct": 10, "at": "2026-11-19T01:00:00Z", "by": "tm-a"}}},
    {"id": "T95", "version": 1, "data": {"kind": "task", "status": "open", "parked": True}},
    {"id": "T96", "version": 2, "data": {"kind": "task", "status": "open", "last_signal_at": "2026-11-20T09:00:00Z",
                                         "reported": {"pct": 50, "at": "2026-11-18T00:00:00Z", "band_since": "2026-11-17T00:00:00Z"}}},
    {"id": "T97", "version": 1, "data": {"kind": "task", "status": "open", "last_msg_at": "2026-11-20T11:00:00Z"}},
    {"id": "T98", "version": 1, "data": {"kind": "task", "status": "open", "created": "2026-11-20T11:30:00Z"}},
    {"id": "T99", "version": 1, "data": {"kind": "task", "status": "open", "il": "zyx-T0d",
                                         "reported": {"pct": 85, "at": "2026-11-18T00:00:00Z", "band_since": "2026-11-18T00:00:00Z",
                                                      "flags": [], "by": "tm-a", "label": "reported by tm-a, unverified"}}},
    {"id": "Tab", "version": 1, "data": {"kind": "decision", "status": "open"}},
]
LEDGERS = {
    "zyx": {"tasks": [{"id": "zyx-T0b", "status": "open", "created": "2026-11-20T08:00:00Z"},
                      {"id": "zyx-T0c", "status": "done", "created": "2026-11-20T08:00:00Z"},
                      {"id": "zyx-T0d", "status": "running"},
                      {"id": "zyx-T0e", "status": "open", "created": "2026-11-18", "pulse": "tm-c; 20%"}]},
    "wvu": {"tasks": [{"id": "wvu-T01", "status": "open"}]},
}
il_ops = []


def ledger_state(d):
    if d == "bad":
        raise datg.DatgError("state.json: corrupt")
    return copy.deepcopy(LEDGERS[d])


def ledger_write(d, ops):
    il_ops.append({"ledger": d, "ops": copy.deepcopy(ops)})
    for op in ops:
        for t in LEDGERS[d]["tasks"]:
            if t["id"] == op["id"]:
                t["pulse"] = op["note"]
                t["last_msg_at"] = op["last_msg_at"]


tp.ledger_dir = lambda cfg, code: code if code in LEDGERS or code == "bad" else None
tp.ledger_state = ledger_state
tp.ledger_write = ledger_write


def msg(ts, who, text, kind="progress", key="session"):
    return json.dumps({"ts": ts, "kind": kind, key: who, "text": text})


LINES1 = [
    msg("2026-11-20T10:00:00Z", "mcp:tm-a", "worked\nTask: zyx-T0b@1120 | done: parser | est: 1h | pct: 40"),
    msg("2026-11-20T10:01:00Z", "tm-a", "again\nTask: zyx-T0b@1120 | done: parser | est: 1h | pct: 40"),
    msg("2026-11-20T10:02:00Z", "tm-b", "Task: T94 | done: half | pct: 50", key="sender"),
    msg("2026-11-20T10:03:00Z", "tm-b", "Task: T94 done half"),
    msg("2026-11-20T10:04:00Z", "tm-b", "Task: zyx-T0b@1121 | pct: 5"),
    msg("2026-11-20T10:05:00Z", "tm-b", "Task: qrs-T01@1120 | pct: 5"),
    msg("2026-11-20T10:06:00Z", "tm-b", "Task: bad-T01@1120 | pct: 5"),
    msg("2026-11-20T10:07:00Z", "tm-b", "Task: zyx-T0c@1120 | pct: 5"),
    "not json at all",
    "[1, 2]",
    msg("2026-11-20T10:08:00Z", "tm-b", "Task: T95 | pct: 5"),
    msg("2026-11-20T10:09:00Z", "tm-b", "Task: T98 | pct: 5"),
    msg("2026-11-20T10:10:00Z", "tm-b", "Task: T94 | done: more | pct: 60"),
    msg("2026-11-20T10:11:00Z", "tm-c", "Task: T96 | pct: 85"),
    msg("2026-11-20T10:12:00Z", "tm-c", "Task: T97 | pct: 5"),
    msg("2026-11-20T10:13:00Z", "tm-c", "no tag at all"),
    msg("2026-11-20T10:14:00Z", "tm-c", "Task: zyx-T0d@1120 | pct: 90"),
    msg("2026-11-20T10:15:00Z", "tm-c", "Task: zyx-T0e@1118 | pct: 20"),
    msg("2026-11-20T10:16:00Z", "tm-c", "Task: wvu-T01@1120 | pct: 20"),
    msg("2026-11-20T10:17:00Z", "tm-c", "Task: T93 | done: " + "z" * 190 + " | est: 2h | remaining: tests | pct: 70"),
    msg("bad-ts", "", "Task: Tab | pct: 1"),
    json.dumps({"ts": "2026-11-20T10:18:00Z", "kind": "done", "text": "Task: T99 | pct: 88"}),
]
LINES2 = [
    msg("2026-11-20T11:30:00Z", "tm-a", "Task: zyx-T0b@1120 | done: parser | est: 1h | pct: 40"),
    msg("2026-11-20T11:31:00Z", "tm-d", "Task: T96 | pct: 95"),
]

FLAGS = [
    [{}, 50, None, NOW], [{}, 0, None, NOW], [{"pct": 40, "at": "2026-11-20T08:00:00Z"}, 50, "2026-11-20T09:00:00Z", NOW],
    [{"pct": 40, "at": "2026-11-20T10:00:00Z"}, 50, "2026-11-20T09:00:00Z", NOW], [{"pct": 40}, 75, None, NOW],
    [{"pct": 90, "band_since": "2026-11-19T00:00:00Z"}, 92, None, NOW], [{"pct": 70, "band_since": "2026-11-19T00:00:00Z"}, 85, None, NOW],
    [{"flags": ["jump30"], "band_since": "x"}, None, None, NOW], [{"pct": 60}, 60, "2026-11-20T09:00:00Z", NOW],
    [{"pct": 90, "band_since": "2026-11-20T11:00:00Z"}, 80, None, NOW],
]
EPOCHS = ["2026-11-20", "2026-11-20T12:00", "2026-11-20T12:00:30Z", "2026-11-20 12:00:30.250Z", "2026-11-20T12:00:00+05:00",
          "2026-11-20T25:00", "bad", "None", "2026-11-20T12", "2026-02-30"]

with tempfile.TemporaryDirectory() as inbox:
    store = FakeStore(ITEMS)
    tp.store_of = lambda cfg: store
    cfg = tp.make_cfg(inbox=inbox, ledgers="all", now=NOW)
    pm = os.path.join(inbox, "pm-messages.jsonl")
    with open(pm, "w", encoding="utf-8") as f:
        f.write("\n".join(LINES1) + "\n" + '{"ts": "2026-11-20T10:30:00Z", "session": "tm-z", "text": "Task: T94')
    out = {"now": NOW, "items": ITEMS, "ledgers": copy.deepcopy(LEDGERS), "lines1": LINES1, "lines2": LINES2}
    out["run1"] = [dict(r) for r in tp.cmd_run(cfg)]
    out["state1"] = open(os.path.join(inbox, "pulse-state.json"), encoding="utf-8").read()
    with open(pm, "a", encoding="utf-8") as f:
        f.write(" | pct: 3\n" + "\n".join(LINES2) + "\n")
    cfg2 = tp.make_cfg(inbox=inbox, ledgers="own", arch_code="zyx", now=NOW + 3 * 3600)
    out["run2"] = [dict(r) for r in tp.cmd_run(cfg2)]
    out["state2"] = open(os.path.join(inbox, "pulse-state.json"), encoding="utf-8").read()
    out["writes"] = store.writes
    out["il_ops"] = il_ops
    out["rejects"] = open(os.path.join(inbox, "task-pulse-rejects.jsonl"), encoding="utf-8").read()
    out["orphans"] = open(os.path.join(inbox, "task-pulse-orphans.jsonl"), encoding="utf-8").read()
    cfg3 = tp.make_cfg(inbox=inbox, ledgers="all", now=NOW + 4 * 3600, dry=True)
    out["dry_text"] = [dict(r) for r in tp.cmd_run(cfg3, "Task: T94 | pct: 99", "tm-e")]
    out["flags"] = [[c, list(tp.flags_for(*c))] for c in FLAGS]
    tag = {"done": "d" * 120, "remaining": "r" * 90, "est": "1h", "pct": 5}
    out["notes"] = [["tm-a", tag, tp.note_of("tm-a", tag)], ["tm-a", {"pct": 0}, tp.note_of("tm-a", {"pct": 0})],
                    ["tm-a", {"done": "", "pct": None}, tp.note_of("tm-a", {"done": "", "pct": None})]]
    out["epochs"] = [[s, tp.epoch(s)] for s in EPOCHS]
print(json.dumps(out, indent=1))
