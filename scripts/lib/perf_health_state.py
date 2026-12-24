"""perf_health_state.py: the state file, the alert rule and the pause (#14231).

Why: a warning seen on every run is not read, so an alert is due only when a
  check changes, and once a day while it stays bad.
What:
  state.json     one entry per check, count history, and the alerts of the last
                 tick (`outbox`). Replaced by rename, so a killed write leaves
                 the old file. The outbox is flushed after the write and again
                 on the next tick by id, so a kill between the two neither
                 loses an alert nor writes it twice.
  alerts.ndjson  append-only, one alert record a line
  pause.json     a pause and its end
  first-run      marker from `init`; without it a missing state is an alert
Test: scripts/tests/test_perf_health_checks.py
"""

import json
import os
from datetime import datetime, timezone

STATE, ALERTS, PAUSE, MARKER = "state.json", "alerts.ndjson", "pause.json", "first-run"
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
            "last_run": None, "last_alert": None, "known_failure": False}


def new_state():
    return {"version": 1, "last_run": None, "pause_since": None, "series": {}, "checks": {},
            "outbox": []}


def _number(value):
    return isinstance(value, _NUM) and not isinstance(value, bool)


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
                        and all(maybe(e[k]) for k in ("since", "streak_start", "last_alert"))
                        for e in state["checks"].values())
                and all(isinstance(a["id"], str) for a in state["outbox"]))
    except (KeyError, TypeError, AttributeError, IndexError):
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
