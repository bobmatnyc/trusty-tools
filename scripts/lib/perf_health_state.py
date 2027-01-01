"""perf_health_state.py: the state file, the alert rule and the pause (#14231).

Why: a warning seen on every run is not read, so an alert is due only when a
  check turns from good to bad and when it turns back.
What:
  state.json     one entry per check, count history, and the alerts of the last
                 tick (`outbox`). Replaced by rename, so a killed write leaves
                 the old file. The outbox is flushed after the write and again
                 on the next tick by id, so a kill between the two neither
                 loses an alert nor writes it twice.
  alerts-due.jsonl  append-only, one alert a line: id, ts, check, change (bad or
                 recovered), text. The timer delivers them; nothing here does
  pause.json     a pause and its end
  first-run      marker from `init`; without it a missing state is an alert
Test: scripts/tests/test_perf_health_checks.py
"""

import json
import math
import os
from datetime import datetime, timezone

STATE, ALERTS, PAUSE, MARKER = "state.json", "alerts-due.jsonl", "pause.json", "first-run"
OK_STATES = ("new", "ok", "bad", "known")
HELD = ("blocked", "ungraded")
_NUM = (int, float)


def iso(epoch):
    return datetime.fromtimestamp(epoch, timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def write_atomic(path, obj):
    temp = path.with_name(path.name + ".tmp")
    with open(temp, "w", encoding="utf-8") as out:
        json.dump(obj, out, indent=1, sort_keys=True)
        out.write("\n")
        out.flush()
        os.fsync(out.fileno())
    os.replace(temp, path)


def new_entry():
    return {"state": "new", "since": None, "failures": 0, "target": None, "streak_start": None,
            "last_run": None, "known_failure": False}


def new_state():
    return {"version": 1, "last_run": None, "pause_since": None, "series": {}, "daily": {},
            "checks": {}, "outbox": []}


def _number(value):
    return isinstance(value, _NUM) and not isinstance(value, bool) and math.isfinite(value)


def _well_formed(state):
    """True when every field a later tick reads has its type."""
    def maybe(value):
        return value is None or _number(value)
    try:
        return (state["version"] == 1 and maybe(state["last_run"]) and maybe(state["pause_since"])
                and all(_number(n) for points in state["series"].values()
                        for point in points for n in (point[0], point[1]))
                and all(e["state"] in OK_STATES and isinstance(e["failures"], int)
                        and e["target"] in (None, "bad", "known")
                        and all(maybe(e[k]) for k in ("since", "streak_start"))
                        for e in state["checks"].values())
                and all(isinstance(d["date"], str) and _number(d["count"])
                        and maybe(d["change_pct"]) and _number(d["max_fall_pct"])
                        for days in state["daily"].values() for d in days)
                and all(isinstance(a["id"], str) for a in state["outbox"]))
    except (KeyError, TypeError, AttributeError, IndexError, OverflowError):
        return False


def load_state(folder):
    """(state, fault). A fault is a missing or corrupt file; a corrupt one is kept aside."""
    path = folder / STATE
    try:
        state = json.loads(path.read_text(encoding="utf-8"))
    except FileNotFoundError:
        first = (folder / MARKER).exists()
        return new_state(), None if first else ("missing", "no state file, and no first-run marker")
    except (OSError, ValueError):
        state = None
    if _well_formed(state):
        return state, None
    os.replace(path, folder / "state.corrupt.json")
    return new_state(), ("corrupt", "state file unreadable; kept as state.corrupt.json; "
                                    "earlier check states are lost")


def flush_alerts(folder, records):
    """Append the records whose id is not in the file yet."""
    if not records:
        return
    path = folder / ALERTS
    old = path.read_bytes() if path.exists() else b""
    seen = set()
    for line in old.splitlines():
        try:
            seen.add(json.loads(line)["id"])
        except (ValueError, KeyError, TypeError):
            continue  # a line cut by a kill; its record is written again below
    text = "".join(json.dumps(r, sort_keys=True) + "\n" for r in records if r["id"] not in seen)
    if not text:
        return
    with open(path, "ab") as out:
        out.write((b"\n" if old and not old.endswith(b"\n") else b"") + text.encode())
        out.flush()
        os.fsync(out.fileno())


def advance(entry, result, now, fail_after, known_code=None):
    """Move one entry by one result; "bad" or "recovered" when an alert is due, else None.

    States: new, ok, bad, known. `known` is a failure the data file lists with
    this code. It is silent until it changes: another failure is due as bad, a
    pass as recovered. A bad check that falls back to its known failure is silent:
    nothing came back. A result held back (blocked, ungraded) moves nothing. A warn does not clear a bad state: the value must
    fall below the warn limit first.
    """
    before, status = entry["state"], result["status"]
    due = None

    def become(state, since):
        entry.update(state=state, since=since)

    if status == "ok" or (status == "warn" and before != "bad"):
        entry.update(failures=0, target=None, streak_start=None)
        if before != "ok":
            become("ok", now)
            due = "recovered" if before in ("bad", "known") else None
    elif status == "warn":
        entry.update(failures=0, target=None, streak_start=None)
    elif status == "fail":
        target = "known" if known_code and result["code"] == known_code else "bad"
        if entry["target"] == target:
            entry["failures"] += 1
        else:
            entry.update(target=target, failures=1, streak_start=now)
        if target != before:
            if target == "known" and before == "new":
                become("known", now)
            elif entry["failures"] >= fail_after:
                become(target, entry["streak_start"])
                due = "bad" if target == "bad" else None
    entry["known_failure"] = entry["state"] == "known"
    return due


def read_pause(folder, state, now, max_s):
    """(paused, outcome for engine.pause). An unusable pause is never honoured.

    `pause_since` spans pauses set back to back, so renewing one before it ends
    cannot silence the checks for longer than the limit.
    """
    path = folder / PAUSE
    try:
        pause = json.loads(path.read_text(encoding="utf-8"))
        begun, until, reason = pause["since"], pause["until"], pause["reason"]
        if not (_number(begun) and _number(until) and isinstance(reason, str)):
            raise ValueError
        iso(until)
    except FileNotFoundError:
        state["pause_since"] = None
        return False, {"status": "ok", "code": "", "detail": "no pause"}
    except (OSError, ValueError, KeyError, TypeError, OverflowError):
        return False, {"status": "fail", "code": "pause-unreadable",
                       "detail": "pause file cannot be read, checks run; clear it with resume"}
    if now >= until:
        path.unlink()
        state["pause_since"] = None
        return False, {"status": "ok", "code": "", "detail": f"pause ended at {iso(until)}"}
    if state["pause_since"] is None:
        state["pause_since"] = min(begun, now)
    if until - state["pause_since"] > max_s:
        return False, {"status": "fail", "code": "pause-too-long",
                       "detail": f"paused {iso(state['pause_since'])} to {iso(until)}, limit "
                                 f"{max_s / 3600:g} h, checks run; clear it with resume"}
    # The reason stays in the pause file: a recovery alert quotes this detail (#14231).
    return True, {"status": "ok", "code": "", "detail": f"paused until {iso(until)}"}
