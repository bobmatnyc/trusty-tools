"""il_check.py: the daily check that every live session has a readable Intent Ledger and that the shown goals equal it (#14005).

Why: the Intent Ledger is the authoritative store and the dashboard only reflects it. A session whose ledger is missing or
damaged, or a check that no longer runs, must show on the dashboard and never read as fine.
What: fleet-poll.py calls step() after every cycle. On the first call of a UTC day it runs CHECKS and writes the outcome to
local/il-check.json, atomically: {schema, at, result, error, sessions, pending, findings, findings_total}. result is ok, failed (a
finding, or the check itself raised) or unknown (a tmux server or a session's directory could not be read; `error` names each such session as not judged). A result that is not ok, or that left a session
younger than GRACE_S without a ledger (`pending`), is run again after RETRY_S on the same day. The day is read back from that file,
so a restarted poller neither repeats nor skips it. dashboard_il.aggregate() serves read() as `daily_check` in GET /api/il, whose
status is that result, or missed (older than LATE_S), never (no file), or failed for a file that cannot be used.
Read-only toward every ledger and every tmux server. IL_CHECK=off switches the run off (the tests); the result then ages.
Test: tests/test_il_check.py, tests/test_dashboard_il.py
"""
import json
import os
import subprocess
import sys
import time
from datetime import datetime, timezone

HERE = os.path.dirname(os.path.abspath(__file__))
if HERE not in sys.path:   # fleet-poll.py loads this file by path
    sys.path.insert(0, HERE)

RESULT_FILE = "il-check.json"
RESULTS = ("ok", "failed", "unknown")
SCHEMA = 1
RETRY_S = 3600                     # a result that is not final is run again on the same day after this long
GRACE_S = 1800                     # a session this young may still lack its ledger; below RETRY_S, so the next run judges it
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
    out = {"status": "never", "result": None, "at": "", "age_s": None, "late_after_s": LATE_S, "sessions": None, "pending": [],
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
                sessions=doc.get("sessions"), findings=doc["findings"], pending=doc.get("pending") or [],
                findings_total=total if isinstance(total, int) else len(doc["findings"]), error=str(doc.get("error") or ""))


def due(path, now):
    """True unless a usable result of this UTC day exists that is final (ok, nothing pending) or younger than RETRY_S."""
    try:
        doc, at = _load(path, now)
        final = doc["result"] == "ok" and not doc.get("pending")
        return _utc(at).date() != _utc(now).date() or (not final and now - at >= RETRY_S)
    except (OSError, ValueError, RecursionError):
        return True


def live_sessions(now, run=None):
    """({name: {"young": bool, "cwds": [directory per tmux server, None where it was not read]}}, whether every tmux server and every session's directory was read), by
    dashboard_fleet's rules: every live agent session (is_agent_pane), the Architect's included and its poller's not.
    When an answer could not be read, a session that only a pane list shows counts too, and a name whose program was not read is listed
    without a directory (#14244). The programs may be asked twice: an agent program in either answer makes the name an agent's, and a
    plain shell in one answer is enough when the other was not read. A server that answers nothing shows no name: only the second value says so.
    Test: test_a_directory_answer_that_cannot_be_read_is_unknown, test_one_name_on_two_servers_with_one_unread_is_not_judged_and_not_ok,
    test_each_session_an_answer_shows_and_that_was_not_read_is_named, test_a_session_only_the_first_program_answer_shows_is_named"""
    import dashboard_fleet
    from dashboard_harness_base import is_agent_pane
    kw = {"run": run} if run else {}
    tmux = dashboard_fleet.tmux_sessions(**kw)
    fleet = dashboard_fleet.fleet_status((), (), tmux, None, now)["sessions"]
    names = {n for n, s in fleet.items() if s["alive"] and not s.get("helper")}
    whole = tmux is not None and not tmux.partial
    shown, unsure = {}, set()
    servers, placed = dashboard_fleet.server_cwds(shown=shown, **kw) if names or not whole else ([], True)
    cwds = dict(zip(shown, servers))
    on = {n: set(ws) for n, ws in tmux.servers.items()} if tmux is not None else {}   # {name: the servers an answer shows it on}

    def show(answers):
        for w, rows in answers:
            for n in rows:
                on.setdefault(n, set()).add(w)
    show(shown.items())
    if not (whole and placed):   # #14244: a name without `tm-` is an agent's only by its program; where that was not read it may be one
        first = tmux.programs if tmux is not None else {}
        again, unread = _programs(kw.get("run", subprocess.run), {w for ws in on.values() for w in ws} | set(shown) | set(first))
        programs = [*first.items(), *again.items()]
        show(programs)
        others = on.keys() - names - {dashboard_fleet.POLLER}
        names |= {n for n in others if is_agent_pane(n, "") or any(is_agent_pane(n, c) for _, p in programs for c in p.get(n, ()))}
        unsure = {n for n in others - names if any(w in unread and not any(n in p for v, p in programs if v == w) for w in on[n])}
    created = tmux.created if tmux is not None else {}   # a name no session list gave has no known age: a missing ledger is pending
    live = {n: {"young": now - created.get(n, now) < GRACE_S,
                "cwds": [cwds.get(w, {}).get(n) for w in sorted(on[n])] if n in names else [None]} for n in sorted(names | unsure)}
    return live, whole and placed and not unjudged(live)


def _programs(run, known):
    """({server: {session: [program of each pane]}}, the servers whose programs were not all read), `known` servers that could not be asked
    included. A server that is gone since is read and empty (#14244)."""
    from dashboard_harness_base import ask_tmux, pane_rows
    asked = []
    texts = ask_tmux(["list-panes", "-a", "-F", "#{session_name}\t#{pane_current_command}"], run, asked)
    unread = {w for w, t in zip(asked, texts) if t is None or any("\t" not in line for line in t.splitlines())}
    return {w: pane_rows(t) for w, t in zip(asked, texts)}, unread | (known - set(asked) if len(texts) > len(asked) else set())


def unjudged(live):
    """The names in live_sessions()'s dict with a session whose directory was not read (#14244)."""
    return [n for n, i in live.items() if None in i["cwds"]]


def _home(cwd, roots):
    """The deepest of `roots` (real paths) that holds `cwd`; None when none does."""
    real = os.path.realpath(cwd)
    held = [r for r in roots if real == r or real.startswith(r.rstrip(os.sep) + os.sep)]
    return max(held, key=len) if held else None


def session_ledgers(name, cwds, view):
    """[(project or None, [rows])]: the view's rows that are session `name`'s ledger, per known project it runs in (#14005).

    In a known project only that project's row of the name counts, so one name in two projects stays two sessions. Without such a row the
    project's unnamed ledgers count (a folder named by a uuid, datg's old single file): a readable one, else all. A session
    in no known project is matched by name alone. The Architect's ledger lies outside its project, so its row counts by name.
    Test: tests/test_il_check.py::test_a_uuid_folder_or_an_old_single_file_is_not_no_ledger"""
    named = [r for r in view["sessions"] if r["session"] == name]
    own = [r for r in named if r["architect"]]
    project = {id(r): os.path.realpath(r["project"]) for r in view["sessions"]}
    roots = {os.path.realpath(r) for r in view.get("roots", ())} | set(project.values())
    homes = sorted({h for h in (_home(c, roots) for c in cwds) if h})
    if own or not homes:
        return [(None, own or named)]
    out = []
    for home in homes:
        rows = [r for r in named if project[id(r)] == home]
        spare = [r for r in view["sessions"] if r["unnamed"] and project[id(r)] == home]
        out.append((home, rows or [r for r in spare if not r["error"]][:1] or spare))
    return out


def check_ledgers(live, view):
    """A finding for each live session without a ledger (`missing`), and for each of its ledgers that has an `error`. A session whose
    directory was not read is not judged: by name alone it could get another project's ledger, or none; its run is `unknown`."""
    out = []
    for name, cwds in ((n, [c for c in i["cwds"] if c]) for n, i in live.items()):
        for _, rows in session_ledgers(name, cwds, view) if cwds else ():
            if not rows:
                out.append({"session": name, "problem": "no ledger found in its project, or in any project the dashboard knows", "missing": True})
            out += [{"session": name, "problem": r["error"], "missing": r["error"] == "state.json missing"} for r in rows if r["error"]]
    return out


SHOWN = ("id", "rank", "title", "finish", "status")   # what the Goals section takes from the ledger


def shown_goals(view):
    """{"state", "goals"}: the Goals section's ledger values for a GET /api/il reply, as goalView() in templates/dashboard/index.html
    computes them. state: ok; none (no Architect ledger: the section is empty); unreadable (the section says so).
    Test: tests/test_dashboard_goal_ledger.py, one set of cases for both"""
    rows = [r for r in view["sessions"] if r["architect"]] if isinstance(view, dict) and isinstance(view.get("sessions"), list) else None
    row = next((r for r in rows or () if r.get("main")), rows[0] if rows else None)
    if rows is not None and (row is None or row.get("absent")):
        return {"state": "none", "goals": []}
    if row is None or row["error"]:
        return {"state": "unreadable", "goals": []}
    return {"state": "ok", "goals": [{k: g[k] for k in SHOWN} for g in row["goals"]]}


def main_ledger(view):
    """The Architect's ledger file behind shown_goals(), parsed anew; None when there is none or it cannot be parsed."""
    path = next((r["state_path"] for r in view["sessions"] if r["architect"] and r.get("main")), "")
    if not os.path.isfile(path):   # a named pipe would block here
        return None
    try:
        with open(path, encoding="utf-8") as f:
            return json.load(f)
    except (OSError, ValueError):
        return None


def check_goals(live, view):
    """A finding when the Goals section cannot be shown, and for each goal it shows with other values than the ledger file has (#14005)."""
    import dashboard_il
    shown = shown_goals(view)
    who = next((r["session"] for r in view["sessions"] if r["architect"] and r.get("main")), dashboard_il.architect_session())
    if shown["state"] == "none":
        return []
    ledger = view.get("ledger")
    if shown["state"] != "ok" or not isinstance(ledger, dict) or not isinstance(ledger.get("goals"), list):
        return [{"session": who, "problem": "the Goals section has no readable ledger to show"}]
    want = [{k: "" if g.get(k) is None and k != "rank" else g.get(k) for k in SHOWN} if isinstance(g, dict) else {"id": "(not a goal)"} for g in ledger["goals"]]
    left, out = list(shown["goals"]), []
    for g in want:
        if g in left:
            left.remove(g)
        else:
            out.append(g["id"])
    return [{"session": who, "problem": f"goal {i} is not shown as the ledger has it"} for i in out + [g["id"] for g in left if g["id"] not in out]]


# Each check is f(live_sessions()'s dict, GET /api/il view) -> [{session, problem}], with `missing` for a session that has no ledger yet.
CHECKS = (("ledgers", check_ledgers), ("goals", check_goals))


def run_checks(root, now, run=None):
    """The result document of one run over the Architect directory `root`, with the dashboard server's own inputs."""
    import dashboard_docs
    import dashboard_il
    live, all_read = live_sessions(now, run)
    local = os.path.join(root, "local")
    projects = dashboard_docs.load_projects(root)
    for _ in range(3):   # a ledger written between the two reads is no difference: read both again
        view = dashboard_il.aggregate(projects, os.path.join(local, "il-schedule.json"), os.path.join(local, "il"), now)
        view.update(roots=list(projects.values()), ledger=main_ledger(view))
        if not check_goals(live, view):
            break
    findings = [dict(f, check=name) for name, check in CHECKS for f in check(live, view)]
    pending = sorted({f["session"] for f in findings if f.get("missing") and live[f["session"]].get("young")})
    findings = [{k: v for k, v in f.items() if k != "missing"} for f in findings if not (f.get("missing") and f["session"] in pending)]
    # An unread server may hold sessions nobody looked at, and a session without its directory is not judged: such a run is never ok.
    result = "unknown" if not all_read else "failed" if findings else "ok"
    unread = unjudged(live)
    error = "" if all_read else "a tmux server or a session's directory could not be read" + ("; not judged: " + ", ".join(unread) if unread else "")
    return _doc(now, result, error, len(live), findings, pending)


def _doc(now, result, error, sessions, findings, pending=()):
    return {"schema": SCHEMA, "at": _utc(now).strftime(TIME), "result": result, "error": error, "sessions": sessions,
            "pending": list(pending)[:MAX_FINDINGS], "findings": findings[:MAX_FINDINGS], "findings_total": len(findings)}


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
