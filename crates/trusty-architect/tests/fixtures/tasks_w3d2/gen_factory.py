"""Goldens for the W3d2 factory task port (#12293).

Rig values the script hard-codes (extra factory sessions, sender aliases, per-session actions, the owner label in
the cue) are replaced with synthetic ones; the dashboard store is an in-memory fake that records each write.
#12301: every fake send succeeds, because the port treats an unconfirmed send differently (never sent again), and
`rollback` is the script reading a send state the port wrote: `unknown` and `sending` records are used up (`sends` 2, `alerted`).
Usage: python3 -I -B gen_factory.py <architect>/scripts > factory.json
"""
import copy
import json
import os
import re
import sys
import tempfile

sys.path.insert(0, sys.argv[1])
import factory_tasks as ft  # noqa: E402

ft.FACTORY_EXTRA = ("tm-extra", "tm-a")
ft.SENDER_ALIASES = {"tm-a": ["tm-a-old"]}
ft.ACTIONS = {"tm-mon": ("Watch the repo", "Send one `done` line")}
NOW = 1795176000.0


class FakeStore:
    def __init__(self, docs):
        self.docs = copy.deepcopy(docs)
        self.root = "/nowhere"
        self.writes = []

    def list_docs(self, coll):
        return [copy.deepcopy(d) for d in self.docs.get(coll, [])]

    def update(self, coll, i, patch, if_version=None):
        self.writes.append({"op": "update", "coll": coll, "id": i, "if_version": if_version, "data": copy.deepcopy(patch)})

    def set(self, coll, i, data, version):
        self.writes.append({"op": "set", "coll": coll, "id": i, "version": version, "data": copy.deepcopy(data)})


def item(i, f, **kw):
    d = {"kind": "task", "status": "open", "title": kw.pop("title", "x"), "factory": f}
    d.update(kw)
    return {"id": i, "version": 2, "data": d}


DOCS = {
    "items": [
        item("T01", {"session": "tm-a", "cadence": "daily", "last_run_at": None, "next_due": "2026-11-20T08:00:00Z"},
             title="tm-a: no run reported yet"),
        item("T02", {"session": "tm-b", "cadence": "2x-daily", "last_run_at": "2026-11-19T08:00:00Z", "next_due": "2026-11-19T20:00:00Z",
                     "state": "moving"}, progress={"pct": 100}),
        item("T03", {"session": "tm-c", "cadence": "6h", "last_run_at": "2026-11-20T09:00:00Z", "next_due": "2026-11-20T15:00:00Z",
                     "state": "moving"}, progress={"pct": 100}, title="Factory run (6h): tm-c"),
        item("T04", {"session": "tm-d", "cadence": "weekly", "next_due": "2026-11-01T00:00:00Z"}),
        item("T05", {"session": "tm-park", "cadence": "daily", "last_run_at": "2026-11-10T00:00:00Z", "next_due": "2026-11-11T00:00:00Z"}),
        item("T06", {"session": "tm-e", "cadence": "0h"}),
        {"id": "T07", "version": 1, "data": {"kind": "task", "status": "done", "factory": {"session": "tm-a", "cadence": "daily"}}},
        {"id": "T08", "version": 1, "data": {"kind": "decision", "status": "open"}},
        item("T09", {"session": "tm-f", "cadence": "daily", "last_run_at": "2026-11-18T00:00:00.500000Z", "next_due": "2026-11-19T00:00:00Z"}),
    ],
    "sessions": [
        {"id": "S1", "version": 1, "data": {"name": "tm-park", "status": "Parked since 11-12"}},
        {"id": "S2", "version": 1, "data": {"name": "tm-b", "status": "Active", "goal": "G02 factory"}},
        {"id": "S3", "version": 1, "data": {"name": "tm-c", "status": None, "goal": "G2"}},
        {"id": "S4", "version": 1, "data": {"name": "tm-exit", "status": "Exited"}},
    ],
    "goals": [
        {"id": "G01", "version": 1, "data": {"kind": "factory", "lifecycle": "active", "sessions": ["tm-new", "tm-b", 5, "tm-exit"]}},
        {"id": "G02", "version": 1, "data": {"kind": "factory", "lifecycle": "done", "sessions": ["tm-gone"]}},
        {"id": "G03", "version": 1, "data": {"kind": "directed", "lifecycle": "active", "sessions": ["tm-mon", "tm-new"]}},
    ],
}

MSGS = [
    {"ts": "2026-11-20T09:30:00Z", "kind": "done", "session": "mcp:tm-a", "text": "Factory run: 3 issues, 1 PR. More text."},
    {"ts": "2026-11-20T10:30:00Z", "kind": "done", "session": "tm-a-old", "text": "summary: factory pass clean\nsecond line"},
    {"ts": "2026-11-20T11:30:00Z", "kind": "done", "session": "mcp:tm-a", "text": "spec PR merged"},
    {"ts": "2026-11-20T13:30:00Z", "kind": "done", "session": "mcp:tm-a", "text": "factory from the future"},
    {"ts": "2026-11-20T10:00:00Z", "kind": "progress", "session": "tm-b", "text": "factory"},
    {"ts": "2026-11-20T07:00:00.250000Z", "kind": "done", "sender": "tm-b", "text": "the factoryline is " + "long " * 30},
    {"ts": "bad", "kind": "done", "session": "tm-c", "text": "factory"},
    {"ts": "2026-11-20T10:00:00Z", "kind": "done", "session": "tm-c", "text": "   \n  "},
    {"ts": "2026-11-20T10:01:00Z", "kind": "done", "session": "tm-c", "text": "  "},
    {"ts": "2026-11-20T11:00:00Z", "kind": "done", "session": "tm-c", "text": "FACTORY! all green; ok"},
    {"ts": "2026-11-19T11:00:00Z", "kind": "done", "session": "tm-mon", "text": "factory_run done"},
    {"ts": "2026-11-19T12:00:00Z", "kind": "done", "session": "tm-new", "text": "summary   :   a Factory  pass. next"},
]
PM = "\n".join(json.dumps(m) for m in MSGS) + "\nnot json tm-a\n"

SUMMARIES = ["", "  \n ", "summary: x", "Summary :  y.  ", "First sentence. Second", "Ends here!  more", "no stop here",
             "word " * 30, "a" * 95, "aaaa, " * 20, "Hi.\tthere", "dots... and more", "x." * 60]
REPORTS = ["factory", "Factory run", "factory_run", "the factoryline", "pre-factory-post", "FACTORY.", "factor", "", None, "éfactory"]
CADENCES = ["daily", "2x-daily", "12h", "0h", "h", "-3h", "weekly", 5, "07h"]


def run(fn):
    try:
        return {"ok": fn()}
    except ValueError as e:
        return {"error": str(e)}


with tempfile.TemporaryDirectory() as inbox:
    with open(os.path.join(inbox, "pm-messages.jsonl"), "w", encoding="utf-8") as f:
        f.write(PM)
    out = {"now": NOW, "docs": DOCS, "pm": PM}
    out["cadence"] = [[c, run(lambda c=c: ft.parse_cadence(c))] for c in CADENCES]
    out["summaries"] = [[s, ft.summarize(s)] for s in SUMMARIES]
    out["reports"] = [[r, ft.is_factory_report(r)] for r in REPORTS]
    out["last_done"] = {s: ft.last_done_msg(s, inbox) for s in ("tm-a", "tm-b", "tm-c", "tm-mon", "tm-zz", "tm-a-old")}
    store = FakeStore(DOCS)
    ft._store = lambda root: store
    out["check"] = {"overdue": [list(r) for r in ft.check(NOW, inbox=inbox)], "writes": store.writes}
    store2 = FakeStore(DOCS)
    ft._store = lambda root: store2
    out["check_nowrite"] = {"overdue": [list(r) for r in ft.check(NOW, inbox=inbox, write=False)], "writes": store2.writes}
    out["alert"] = ft.overdue_alert_parts([tuple(r) for r in out["check"]["overdue"]])
    out["alert_one"] = ft.overdue_alert_parts([("T01", "tm-a", "2026-11-20T08:00:00Z")])
    out["alert_none"] = ft.overdue_alert_parts([])

    # seed: ids come from the counter the Rust test injects (T10, T11, ...)
    store3 = FakeStore(DOCS)
    ft._store = lambda root: store3
    ids = iter(["T10", "T11", "T12", "T13", "T14"])
    ft.derive.next_id = lambda *a, **k: next(ids)
    ft.derive.snapshot = lambda *a, **k: None
    ft.dids.read_counters = lambda root: {}
    ft.dids.record_issued = lambda *a, **k: None
    out["seed"] = {"made": [list(m) for m in ft.seed(NOW, inbox=inbox)], "writes": store3.writes}
    for w in out["seed"]["writes"]:
        w["data"]["detail"] = re.sub(r"^Standing factory task \(\w+ IN0035\)", "Standing factory task (Owner IN0035)", w["data"]["detail"])

    # auto_send over a few cycles, with a state file carried between them
    sends = []

    def send(s, text):
        sends.append([s, text])
        return True, "ok"

    cycles = []
    store4 = FakeStore(DOCS)
    ft._store = lambda root: store4
    for k, (t, band, idle) in enumerate([(NOW, "open", {"tm-a": True, "tm-d": False}), (NOW + 600, "open", {}),
                                         (NOW + 4000, "closed", {}), (NOW + 4000, "open", {}), (NOW + 8000, "open", {}),
                                         (NOW + 12000, "open", {}), (NOW + 16000, None, {})]):
        res = ft.auto_send(t, lambda s, idle=idle: idle.get(s, True), send, inbox=inbox, band=band)
        st = open(os.path.join(inbox, ft.SEND_STATE), encoding="utf-8").read()
        cycles.append({"now": t, "band": band, "idle": idle, "out": [list(r) for r in res], "state": st})
    log = open(os.path.join(inbox, ft.SEND_LOG), encoding="utf-8").read()
    label = sends[0][1].split(" ", 1)[0].lstrip("[")   # the owner label the script hard-codes, read from its own cue
    out["auto"] = {"cycles": cycles, "log": log.replace(inbox, "<INBOX>"),
                   "sends": [[s, t.replace(inbox, "<INBOX>").replace(label + " Architect", "Owner Architect")] for s, t in sends],
                   "actions": {n: open(os.path.join(inbox, "factory-actions", n), encoding="utf-8").read()
                               for n in sorted(os.listdir(os.path.join(inbox, "factory-actions")))}}
    out["auto"]["log"] = out["auto"]["log"].replace(label + " Architect", "Owner Architect")

    # The script over a state the port wrote (#12301): `status` and `unknown_alerted` are kept and not read.
    state_path = os.path.join(inbox, ft.SEND_STATE)
    port_state = {"tm-a": {"due": "2026-11-20T08:00:00Z", "sends": 2, "last": NOW, "alerted": True, "status": "unknown", "unknown_alerted": True},
                  "tm-b": {"due": "2026-11-19T20:00:00Z", "sends": 1, "last": NOW, "status": "sent"},
                  "tm-d": {"due": "2026-11-01T00:00:00Z", "sends": 1, "last": NOW, "status": "refused"},
                  "tm-f": {"due": "2026-11-19T00:00:00Z", "sends": 2, "last": NOW, "alerted": True, "status": "sending"}}
    with open(state_path, "w", encoding="utf-8") as f:
        json.dump(port_state, f)
    out["rollback"] = {"state_in": json.dumps(port_state), "cycles": []}
    for t in (NOW + 600, NOW + 4000):
        sent = []
        res = ft.auto_send(t, lambda s: s != "tm-e", lambda s, text, sent=sent: (sent.append(s) or True, "ok"), inbox=inbox, band="open")
        out["rollback"]["cycles"].append({"now": t, "out": [list(r) for r in res], "sent": sent, "state": open(state_path, encoding="utf-8").read()})
print(json.dumps(out, indent=1))
