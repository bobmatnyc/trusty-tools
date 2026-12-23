"""Goldens for the W3d2 work driver and goal reconcile ports (#12293).

Runs the frozen Architect scripts on synthetic inputs and prints JSON. Rig values the scripts
hard-code (skip globs, the owner names in `waiting_on`) are replaced with synthetic ones first, the
same values the Rust tests inject. #12294 C4b: the scripts are exported at the freeze commit
(freeze_source.extract) and the output records it under `source`.
Usage: python3 -I -B gen_driver.py <architect checkout> <freeze sha> > driver.json
"""
import json
import os
import sys
import tempfile

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
import freeze_source  # noqa: E402

CHECKOUT, FREEZE = sys.argv[1], sys.argv[2]
SRC = freeze_source.extract(CHECKOUT, FREEZE)
sys.path.insert(0, SRC)
import work_driver as wd  # noqa: E402

wd.SKIP_GLOBS = ("tm-skip-*", "tm-arch?", "tm-[xy]z")
wd.OWNER_WHO = ("owner", "lead")

NOW = 1795176000.0


def unblocked_cases():
    states = [
        {},
        {"tasks": [{"id": "zyx-T0b", "status": "open"}, {"id": "zyx-T1c", "status": "done"}]},
        {"tasks": [{"id": "zyx-T0b", "status": "running"}],
         "session": {"waiting_on": [{"who": "Owner", "what": "answer on ZYX-T0B"}]}},
        {"tasks": [{"id": "zyx-T0b", "status": "open"}],
         "session": {"waiting_on": [{"who": "peer", "what": "zyx-T0b"}], "owed": [{"ref": "#12", "check": "ci"}]}},
        {"tasks": [], "session": {"owed": [{"ref": "#12"}, {"check": "lint"}, "junk"],
                                  "waiting_on": [{"who": "lead", "what": "#12 please"}]}},
        {"tasks": [{"id": "zyx-T0b", "status": "open"}, "junk", {"status": "open"}],
         "session": {"waiting_on": [{"who": "owner", "what": "zyx-t0b"}, {"who": "owner"}]}},
        {"tasks": [{"id": "zyx-T0b", "status": "open"}], "session": "not a dict"},
        {"tasks": [{"id": "zyx-T0b", "status": "parked"}], "session": {"owed": []}},
    ]
    return [{"state": s, "expected": list(wd.unblocked_work(s))} for s in states]


def glob_cases():
    names = ["tm-skip-a", "tm-skip-", "tm-archx", "tm-arch", "tm-archxy", "tm-xz", "tm-yz", "tm-zz", "TM-SKIP-a", "tm-other"]
    return [{"name": n, "expected": wd.skipped_by_name(n)} for n in names]


def run_step(case):
    with tempfile.TemporaryDirectory() as inbox:
        if case.get("state_in") is not None:
            with open(os.path.join(inbox, wd.STATE_NAME), "w", encoding="utf-8") as f:
                f.write(case["state_in"])
        sends = []

        def send(s, text):
            sends.append([s, text])
            ok, msg = case["send"].get(s, [True, "sent"])
            return ok, msg

        def il_fn(s):
            return tuple(case["il"].get(s, [0, "IL missing or unreadable"]))

        stamp_fn = (lambda s: case["stamps"].get(s)) if case.get("stamps") is not None else None
        printed = []
        real_print = print

        def cap(*a, **k):
            printed.append(" ".join(str(x) for x in a))
        import builtins
        builtins.print = cap
        try:
            alerts = wd.step(case["now"], [tuple(p) for p in case["panes"]], case["band"], case["projection"], il_fn, send,
                             lambda s: case["idle"].get(s, True), inbox, case.get("dry_run", False),
                             (lambda kind, fp, detail, session: {"kind": kind, "fp": fp, "detail": detail, "session": session}),
                             tuple(case.get("quiet", ())), case.get("multi"), stamp_fn)
        finally:
            builtins.print = real_print

        def rd(name):
            p = os.path.join(inbox, name)
            if not os.path.exists(p):
                return None
            with open(p, encoding="utf-8") as f:
                return f.read()
        return {"alerts": alerts, "sends": sends, "log": rd(wd.LOG_NAME), "state": rd(wd.STATE_NAME), "printed": printed}


def step_cases():
    il = {"tm-a": [2, "2 unblocked of 2 tasks, 0 owed"], "tm-b": [0, "no open task or owed item"],
          "tm-c": [1, "1 unblocked of 1 tasks, 0 owed"], "tm-d": [1, "1 unblocked of 1 tasks, 0 owed"]}
    base = {"now": NOW, "band": "open", "projection": 50.0, "il": il, "idle": {}, "send": {}, "stamps": None}
    cases = []

    def add(name, **kw):
        c = dict(base)
        c.update(kw)
        c["name"] = name
        cases.append(c)

    idle = NOW - 700
    add("fresh_send", panes=[["tm-a", idle], ["tm-b", idle], ["tm-c", None], ["tm-skip-1", idle]])
    add("short_idle", panes=[["tm-a", NOW - 100]])
    add("band_closed", band="closed", panes=[["tm-a", idle]])
    add("band_none", band=None, panes=[["tm-a", idle]])
    add("projection_unknown", projection=None, panes=[["tm-a", idle]])
    add("projection_high", projection=95.0, panes=[["tm-a", idle]])
    add("projection_round", projection=97.5, panes=[["tm-a", idle]])
    add("quiet", quiet=["tm-a"], panes=[["tm-a", idle]])
    add("multi_unknown", multi={"pct": None, "left": 3.0}, panes=[["tm-a", idle]])
    add("multi_high", multi={"pct": 96.5, "left": 3.0}, panes=[["tm-a", idle]])
    add("multi_noleft", multi={"pct": 10.0, "left": 0.0}, panes=[["tm-a", idle]])
    add("multi_ok", multi={"pct": 10.0, "left": 2.5}, projection=None, panes=[["tm-a", idle]])
    add("dry_run", dry_run=True, panes=[["tm-a", idle], ["tm-b", idle]])
    add("busy_box", idle={"tm-a": False}, panes=[["tm-a", idle]])
    add("send_fails", send={"tm-a": [False, "relay refused: " + "x" * 200]}, panes=[["tm-a", idle]])
    st = json.dumps({"tm-a": {"sent": [NOW - 100, NOW - 200, NOW - 90000], "episode": int(idle), "sent_ep": False, "logged": None},
                     "tm-gone": {"sent": [NOW - 50]}, "tm-old": {"sent": [NOW - 90000]}, "tm-junk": 5})
    add("already_sent_episode", state_in=json.dumps({"tm-a": {"sent": [NOW - 100], "episode": int(idle), "sent_ep": True}}),
        panes=[["tm-a", idle]])
    add("cap_reached", state_in=json.dumps({"tm-a": {"sent": [NOW - 100, NOW - 200, NOW - 300]}}), panes=[["tm-a", idle], ["tm-gone", None]])
    add("cap_alerted_recent", state_in=json.dumps({"tm-a": {"sent": [NOW - 100, NOW - 200, NOW - 300], "maxed_alerted": NOW - 10}}),
        panes=[["tm-a", idle]])
    # #12294 C4b (068c6d5478): an old state's malformed maxed_alerted is never read; the cap logs once per episode.
    add("cap_old_maxed_malformed", state_in=json.dumps({"tm-a": {"sent": [NOW - 100, NOW - 200, NOW - 300], "maxed_alerted": "x"}}),
        panes=[["tm-a", idle]])
    add("cap_logged_this_episode", state_in=json.dumps({"tm-a": {"sent": [NOW - 100, NOW - 200, NOW - 300], "episode": int(idle),
                                                                 "sent_ep": False, "logged": "cap 3/24h"}}),
        panes=[["tm-a", idle]])
    add("cap_dry_run", dry_run=True, state_in=json.dumps({"tm-a": {"sent": [NOW - 100, NOW - 200, NOW - 300]}}),
        panes=[["tm-a", idle]])
    add("prune_state", state_in=st, panes=[["tm-a", idle]])
    add("rearm", state_in=json.dumps({"tm-a": {"sent": [NOW - 100], "episode": 5, "sent_ep": True, "logged": "x"}}), panes=[["tm-a", None]])
    add("new_episode", state_in=json.dumps({"tm-a": {"sent": [NOW - 100], "episode": 5, "sent_ep": True, "logged": "skip_list"}}),
        panes=[["tm-a", idle]])
    add("same_reason_once", state_in=json.dumps({"tm-b": {"episode": int(idle), "sent_ep": False,
                                                          "logged": "no_unblocked_work (no open task or owed item)"}}),
        panes=[["tm-b", idle]])
    add("stamp_unchanged", stamps={"tm-a": 1234.5}, state_in=json.dumps({"tm-a": {"sent": [], "cue_stamp": 1234.5}}),
        panes=[["tm-a", idle]])
    add("stamp_changed", stamps={"tm-a": 1300.25}, state_in=json.dumps({"tm-a": {"sent": [], "cue_stamp": 1234.5}}),
        panes=[["tm-a", idle]])
    add("corrupt_state", state_in="{not json", panes=[["tm-a", idle]])
    add("list_state", state_in="[1, 2]", panes=[["tm-a", idle]])
    add("int_since", panes=[["tm-a", int(idle)]])
    out = []
    for c in cases:
        try:
            r = run_step(c)
        except Exception as e:  # noqa: BLE001
            r = {"error": type(e).__name__}
        out.append({"case": c, "expected": r})
    return out


print(json.dumps({"unblocked": unblocked_cases(), "globs": glob_cases(), "step": step_cases(),
                  "source": freeze_source.source(CHECKOUT, FREEZE, ["work_driver.py"], SRC)}, indent=1, sort_keys=True))
