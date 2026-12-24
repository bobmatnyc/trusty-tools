"""il_check.py: the daily check that every live session has a readable Intent Ledger (#14005).

Why: the Intent Ledger is the authoritative store and the dashboard only reflects it. A session whose ledger is missing or
damaged, or a check that no longer runs, must show on the dashboard and never read as fine.
What: fleet-poll.py calls step() after every cycle. On the first call of a UTC day it runs CHECKS and writes the outcome to
local/il-check.json, atomically: {schema, at, result, error, sessions, findings, findings_total}. result is ok, failed (a
finding, or the check itself raised) or unknown (a tmux server could not be read). The day is read back from that file, so a
restarted poller neither repeats nor skips it. dashboard_il.aggregate() serves read() as `daily_check` in GET /api/il, whose
status is that result, or missed (older than LATE_S), never (no file), or failed for a file that cannot be used.
Read-only toward every ledger and every tmux server. IL_CHECK=off switches the run off (the tests); the result then ages.
Test: tests/test_il_check.py, tests/test_dashboard_il.py
"""
import json
import os
import sys
import time
from datetime import datetime, timezone

HERE = os.path.dirname(os.path.abspath(__file__))
if HERE not in sys.path:   # fleet-poll.py loads this file by path
    sys.path.insert(0, HERE)

RESULT_FILE = "il-check.json"
RESULTS = ("ok", "failed", "unknown")
SCHEMA = 1
MARGIN_S = 2 * 3600                # a run is due at the first cycle of a UTC day: room for a long cycle or a restart
LATE_S = 24 * 3600 + MARGIN_S      # an older result is `missed`
AHEAD_S = 300                      # a result stamped further ahead than this is not believed
MAX_FINDINGS = 100                 # findings kept in the file; findings_total counts all
MAX_RESULT = 256 << 10
TIME = "%Y-%m-%dT%H:%M:%SZ"


def result_path(schedule_path):
    """The result file: beside il-schedule.json in the Architect's local/, the one path the poller and the server share."""
    return os.path.join(os.path.dirname(os.path.abspath(schedule_path)), RESULT_FILE)


def _utc(epoch):
    return datetime.fromtimestamp(epoch, timezone.utc)


def _load(path, now):
    """(document, epoch of its `at`). Raises FileNotFoundError when absent; OSError, ValueError or RecursionError when unusable."""
    if os.path.getsize(path) > MAX_RESULT:
        raise ValueError("too large")
    with open(path, encoding="utf-8") as f:
        doc = json.load(f)
    if (not isinstance(doc, dict) or doc.get("schema") != SCHEMA or doc.get("result") not in RESULTS
            or not isinstance(doc.get("at"), str) or not isinstance(doc.get("findings"), list)
            or (doc["result"] == "ok" and (doc["findings"] or doc.get("error")))):
        raise ValueError("bad shape")
    at = datetime.strptime(doc["at"], TIME).replace(tzinfo=timezone.utc).timestamp()
    if at > now + AHEAD_S:
        raise ValueError("its time is in the future")
    return doc, at


def read(path, now):
    """The `daily_check` object of GET /api/il; never raises. `status` is what to show; `result` is the last recorded one.
    Test: test_a_result_older_than_a_day_and_the_margin_is_missed, test_a_corrupt_result_reads_as_failed_and_is_run_again"""
    out = {"status": "never", "result": None, "at": "", "age_s": None, "late_after_s": LATE_S, "sessions": None,
           "findings": [], "findings_total": 0, "error": ""}
    try:
        doc, at = _load(path, now)
    except FileNotFoundError:
        return out
    except (OSError, ValueError, RecursionError) as e:
        return dict(out, status="failed", error=f"{RESULT_FILE} is unusable: {type(e).__name__}")
    age = max(0, int(now - at))
    total = doc.get("findings_total")
    return dict(out, status="missed" if age > LATE_S else doc["result"], result=doc["result"], at=doc["at"], age_s=age,
                sessions=doc.get("sessions"), findings=doc["findings"],
                findings_total=total if isinstance(total, int) else len(doc["findings"]), error=str(doc.get("error") or ""))


def due(path, now):
    """True unless a usable result of this UTC day exists."""
    try:
        return _utc(_load(path, now)[1]).date() != _utc(now).date()
    except (OSError, ValueError, RecursionError):
        return True


def live_sessions(now, run=None):
    """(live session names, whether every tmux server was read), both by dashboard_fleet's rules (#13273): the live `tm-*`
    sessions, the Architect's included and its poller's not."""
    import dashboard_fleet
    tmux = dashboard_fleet.tmux_sessions(run) if run else dashboard_fleet.tmux_sessions()
    fleet = dashboard_fleet.fleet_status((), (), tmux, None, now)["sessions"]
    return sorted(n for n, s in fleet.items() if s["alive"]), tmux is not None and not tmux.partial


def check_ledgers(live, view):
    """A finding for each live session with no row in the GET /api/il view, and for each of its rows that has an `error`."""
    rows = {}
    for r in view["sessions"]:
        rows.setdefault(r["session"], []).append(r)
    out = []
    for name in live:
        if name not in rows:
            out.append({"session": name, "problem": "no ledger found in the projects the dashboard knows"})
        out += [{"session": name, "problem": r["error"]} for r in rows.get(name, ()) if r["error"]]
    return out


# Each check is f(live session names, GET /api/il view) -> [{session, problem}].
# SECOND CHECK GOES HERE (#14005): the shown goals equal the ledger's. Its rule is not decided, so there is none yet.
CHECKS = (("ledgers", check_ledgers),)


def run_checks(root, now, run=None):
    """The result document of one run over the Architect directory `root`, with the dashboard server's own inputs."""
    import dashboard_docs
    import dashboard_il
    live, all_read = live_sessions(now, run)
    local = os.path.join(root, "local")
    view = dashboard_il.aggregate(dashboard_docs.load_projects(root), os.path.join(local, "il-schedule.json"),
                                  os.path.join(local, "il"), now)
    findings = [dict(f, check=name) for name, check in CHECKS for f in check(live, view)]
    # An unread server may hold sessions nobody looked at, so its run is never ok; what was found is still listed.
    result = "unknown" if not all_read else "failed" if findings else "ok"
    return _doc(now, result, "" if all_read else "a tmux server could not be read", len(live), findings)


def _doc(now, result, error, sessions, findings):
    return {"schema": SCHEMA, "at": _utc(now).strftime(TIME), "result": result, "error": error, "sessions": sessions,
            "findings": findings[:MAX_FINDINGS], "findings_total": len(findings)}


def _write(path, doc):
    """Atomic: a reader sees the old result or the new one, and a failed write leaves the old one."""
    os.makedirs(os.path.dirname(path), exist_ok=True)
    tmp = f"{path}.tmp.{os.getpid()}"
    try:
        with open(tmp, "w", encoding="utf-8") as f:
            json.dump(doc, f, ensure_ascii=False)
            f.flush()
            os.fsync(f.fileno())
        os.replace(tmp, path)
    except BaseException:
        if os.path.exists(tmp):
            os.unlink(tmp)
        raise


def step(root, now=None, dry_run=False, log=None, checks=run_checks):
    """The poller's entry, once per cycle: the result document when a run was due, else None. Never raises.
    A run that raises is saved as failed. A result that cannot be saved is logged, and the next cycle tries again.
    Test: test_a_check_that_raises_is_recorded_as_failed, test_a_restarted_poller_neither_repeats_nor_skips_a_day"""
    def say(msg):
        try:
            if log:
                log(msg)
        except Exception:   # a full disk must not stop the poller here
            pass
    try:
        now = time.time() if now is None else now
        path = result_path(os.path.join(root, "local", "il-schedule.json"))
        if dry_run or os.environ.get("IL_CHECK") == "off" or not due(path, now):
            return None
        try:
            doc = checks(root, now)
        except Exception as e:
            doc = _doc(now, "failed", f"the check raised {type(e).__name__}: {e}"[:300], None, [])
        _write(path, doc)
        say(f"il-check {doc['result']} findings={doc['findings_total']}" + (f" ({doc['error']})" if doc["error"] else ""))
        return doc
    except Exception as e:
        say(f"il-check ERROR {type(e).__name__}: {e}; no result saved")
        return None
