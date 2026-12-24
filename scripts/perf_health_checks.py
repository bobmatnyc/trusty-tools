#!/usr/bin/env python3
"""perf_health_checks.py: known-answer, count, freshness and footprint checks for
trusty-search and trusty-memory, at any load (#14231).

Why: search answers got worse on four days in December and nobody was told. A
  check with a known answer, run on every timer tick, sees that within 30 min.
What: `tick` makes the read-only calls of the data file, grades them, replaces
  the state file and appends the alerts that are due. Delivery of alerts is not
  done here. It never sends a memory recall, which would raise the rank of the
  drawers it returns. Modules: scripts/lib/perf_health_{calls,rules,state}.py.

Usage:
  python3 -I scripts/perf_health_checks.py tick --data FILE --state-dir DIR [--max-seconds N]
  python3 -I scripts/perf_health_checks.py init --state-dir DIR
      mark the next tick as the first, so its missing state is no alert
  python3 -I scripts/perf_health_checks.py pause --state-dir DIR --minutes N --reason TEXT
  python3 -I scripts/perf_health_checks.py resume --state-dir DIR
  The last stdout line is a one-line summary.
Exit: 0 ok; 10 warn: a first failure, a value over its warn limit, or paused;
  11 alert: a check is in the bad state; 20 the run itself failed; 2 usage.
  A known failure that has not changed exits 0 and is counted in the summary.
Test: scripts/tests/test_perf_health_checks.py
"""

import argparse
import fcntl
import json
import os
import signal
import sys
import threading
import time
from pathlib import Path

sys.dont_write_bytecode = True  # leave no __pycache__ in the checkout
sys.path.insert(0, str(Path(__file__).resolve().parent / "lib"))

import perf_health_calls as calls_mod  # noqa: E402
import perf_health_rules as rules  # noqa: E402
import perf_health_state as store  # noqa: E402

OK, WARN, ALERT, RUN_FAILED = 0, 10, 11, 20


class RunError(Exception):
    """The run could not be done; no state was written."""


def _apply(state, spec, result, load, now, limits):
    """Record one result in the state; add its alert to the outbox when one is due."""
    entry = {**store.new_entry(), **state["checks"].get(spec["id"], {})}
    entry["repeat_s"] = limits["repeat_after_h"] * 3600
    due = store.advance(entry, result, now, spec.get("fail_after", limits["fail_after"]),
                        spec.get("known_failure", {}).get("code"))
    del entry["repeat_s"]
    entry.update(result=result["status"], code=result["code"], detail=result["detail"],
                 load=load, last_run=now)
    state["checks"][spec["id"]] = entry
    if due:
        state["outbox"].append({
            "id": f"{spec['id']}|{due}|{int(now)}", "ts": store.iso(now), "check": spec["id"],
            "kind": due, "code": result["code"], "detail": result["detail"], "load": load,
            "since": store.iso(entry["since"]), "failures": entry["failures"]})


def _summary(state, live, paused, data, load, seconds):
    """(exit code, one line)."""
    entries = {i: state["checks"][i] for i in live}
    bad = sorted(i for i, e in entries.items() if e["state"] == "bad")
    weak = sorted(i for i, e in entries.items() if e["state"] not in ("bad", "known")
                  and e["result"] in ("fail", "warn", "blocked"))
    changing = [i for i, e in entries.items() if e["state"] == "known" and e["target"] != "known"]
    code = ALERT if bad else WARN if weak or changing or paused else OK
    word = {OK: "ok", WARN: "warn", ALERT: "alert"}[code]

    def named(ids):
        return "" if not ids else " (" + ", ".join(f"{i} {entries[i]['code']}" for i in ids) + ")"
    parts = [f"{len(entries)} checks", f"{len(bad)} bad{named(bad)}",
             f"{len(weak + changing)} warn{named(weak + changing)}",
             f"{sum(e['state'] == 'known' for e in entries.values())} known",
             f"{sum(e['result'] == 'ungraded' for e in entries.values())} ungraded",
             f"{len(data['not_checked'])} not checked", f"{len(state['outbox'])} alerts written",
             "load " + ("/".join(f"{v:.1f}" for v in load) if load else "unknown"),
             f"{seconds:.1f} s"]
    if paused:
        parts.insert(0, state["checks"]["engine.pause"]["detail"].replace("\n", " "))
    return code, f"perf-health {word}: " + ", ".join(parts)
