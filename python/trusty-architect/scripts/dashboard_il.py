"""dashboard_il.py: read-only aggregate of every Intent Ledger (datg and dbatg stores) for the Architect dashboard.

Why: the owner Df7 (2026-10-21 08:14Z): "There should be no separate architect IL page. The architect IL page should be ALL
IL entries, a consolidation of individual sessions, including the architects."
What: aggregate() loads the Architect's IL, every local/il-schedule.json session, and every datg state.json under the
known project roots (legacy `.trusty-mpm/datg/state.json` and per-PM `.trusty-mpm/datg/<session>/state.json`), plus every
`tm dbatg` ledger under them (`.trusty-mpm/dbatg/<session>/state.json`, #14005), and returns one row per session of a project.
A session with several ledgers: the one count_first() names fills the row, and `other_ledgers` lists the rest as
{store, state_path, written_at, error}. A missing or corrupt state.json becomes a row with `error` set; nothing here raises on bad data and
nothing is ever written (files are opened for reading only). Served by dashboard-serve.py as GET /api/il (architect
mode only). Output: {generated_at, totals, sessions: [{session, code, architect, project, state_path, store, schema, other_ledgers, error, unnamed, absent, main, v,
written_at, written_epoch, age_s, stale, task, next, goals, items, tasks, counts}]}. Every item and task carries
`session`. Only open/answered items and open/running tasks are listed; done work lives in the ledger archive.
`daily_check` is il_check.read(): the poller's daily check of the live sessions' ledgers, with its age and status (#14005).
Test: tests/test_dashboard_il.py
"""
import json
import os
import re
import time
from datetime import datetime, timezone

import il_check

STALE_S = 24 * 3600          # a ledger not written for a day is flagged stale
MAX_STATE = 2 << 20          # a state.json past 2 MB is an error row (datg refuses writes past its caps.datg_size_refuse bar, 64 KB by default)
SESSION_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$")
DEFAULT_ARCHITECT_SESSION = "tm-architect"
STORES = ("datg", "dbatg")   # #14005: the directories under .trusty-mpm/ that hold ledgers: datg.py's and `tm dbatg`'s
UUID_RE = re.compile(r"^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$", re.I)   # #14005: a ledger folder named by a Claude session id, not by a tmux session
SCHEMA = 1                   # the newest state.json schema this reader knows; `tm dbatg` writes the field, datg.py does not (absent = 1)
ANSWER_MAX = 300


def architect_session():
    """The Architect's tmux session name: ARCHITECT_SESSION, else tm-architect. Read per call, never cached."""
    # #10161: no session name is built into a shipped script; il-archive.py reads the same variable.
    return os.environ.get("ARCHITECT_SESSION") or DEFAULT_ARCHITECT_SESSION


def _read_schedule(path):
    """The `sessions` list of il-schedule.json as [{name, project, code}]; unreadable file or bad entries give fewer."""
    try:
        with open(path, encoding="utf-8") as f:
            data = json.load(f)
    except (OSError, ValueError):
        return []
    rows = data.get("sessions") if isinstance(data, dict) else None
    out = []
    for e in rows if isinstance(rows, list) else []:
        if isinstance(e, dict) and isinstance(e.get("name"), str) and e["name"] and isinstance(e.get("project"), str) and e["project"]:
            out.append({"name": e["name"], "project": e["project"], "code": e["code"] if isinstance(e.get("code"), str) else ""})
    return out


def _only_lock(path):
    """True when a ledger folder holds `.lock` and nothing else: no ledger was ever written there (#14005)."""
    try:
        return os.listdir(path) == [".lock"]
    except OSError:
        return False


def _dbatg_files(project):
    """[(session, state.json path, "dbatg")] for a project's `tm dbatg` ledgers, one per <session> directory (#14005).
    There is no legacy single file. A directory without state.json is listed, so it reads as a missing ledger, unless it holds
    only `.lock`; a store root
    that cannot be listed is one entry with no session name, so it reads as unreadable."""
    base = os.path.join(project, ".trusty-mpm", "dbatg")
    try:
        subs = sorted(os.listdir(base))
    except FileNotFoundError:
        return []
    except OSError:
        return [(None, os.path.join(base, "state.json"), "dbatg")]
    return [(s, os.path.join(base, s, "state.json"), "dbatg") for s in subs
            if SESSION_RE.match(s) and os.path.isdir(os.path.join(base, s)) and not _only_lock(os.path.join(base, s))]


def _state_files(project, stores=("datg",)):
    """[(session or None, state.json path, store)] of a project: datg's legacy file, each datg per-PM directory, then dbatg's."""
    return (_datg_files(project) if "datg" in stores else []) + (_dbatg_files(project) if "dbatg" in stores else [])


def _datg_files(project):
    """[(subdir name or None, state.json path, "datg")] for a project: the legacy file, then each per-PM directory."""
    base = os.path.join(project, ".trusty-mpm", "datg")
    found = []
    legacy = os.path.join(base, "state.json")
    if os.path.exists(legacy):
        found.append((None, legacy, "datg"))
    try:
        subs = sorted(os.listdir(base))
    except OSError:
        return found
    for s in subs:
        p = os.path.join(base, s, "state.json")
        if SESSION_RE.match(s) and os.path.isfile(p):
            found.append((s, p, "datg"))
    return found


def discover(projects, schedule_path, architect_il, stores=("datg",)):
    """Ordered, de-duplicated [{session, code, architect, project, state_path, store, legacy}] (state_path keyed by realpath).
    Order of precedence: the Architect, then schedule entries (their names win), then project roots.
    `stores` defaults to datg alone: the relay checks and /api/viz read these paths too, and #14005 changes only /api/il."""
    sched = _read_schedule(schedule_path)
    out, seen = [], set()

    def add(session, code, project, path, architect=False, store="datg", legacy=False, absent=False):
        key = os.path.realpath(path)
        if key in seen:
            return
        seen.add(key)
        out.append({"session": session, "code": code, "architect": architect, "project": project, "state_path": path,
                    "store": store, "legacy": legacy, "absent": absent, "named": architect and session == arch_name})

    arch_real = os.path.realpath(architect_il) if architect_il else ""
    arch_name = next((e["name"] for e in sched if os.path.realpath(e["project"]) == arch_real), architect_session())
    if architect_il:
        files = _state_files(architect_il, stores)
        if files:
            for sub, p, store in files:
                add(arch_name if sub is None else sub, "", architect_il, p, True, store, sub is None)
        else:
            base = os.path.join(architect_il, ".trusty-mpm", "datg")
            add(arch_name, "", architect_il, os.path.join(base, "state.json"), architect=True, absent=not os.path.isdir(base))
    for e in sched:
        if os.path.realpath(e["project"]) == arch_real:
            continue
        files = _state_files(e["project"], stores)
        if not files:   # scheduled but no ledger on disk: report it, do not hide it
            add(e["name"], e["code"], e["project"], os.path.join(e["project"], ".trusty-mpm", "datg", "state.json"))
        for sub, p, store in files:
            add(e["name"] if sub is None else sub, e["code"], e["project"], p, store=store, legacy=sub is None)
    for name in sorted(projects or {}):
        root = projects[name]
        for sub, p, store in _state_files(root, stores):
            add(name if sub is None else sub, "", root, p, store=store, legacy=sub is None)
    return out


def count_first(meta):
    """Sort key: of one session's ledgers in one project, the lowest one counts (#14005).

    The rule is tm's own (`resolve_stamp` in its turn_task_stamp module): an existing dbatg ledger is final, readable or not, because
    dbatg is the canonical store and datg the older prototype's. Then datg/<session>/, then datg's legacy single file. A
    state.json that does not exist never outranks one that does. datg.py differs for its own calls: it uses datg/<session>/
    whenever that exists, and only refuses to fall back to the legacy file; `other_ledgers` keeps that case visible."""
    return (not os.path.exists(meta["state_path"]), meta["store"] != "dbatg", meta["legacy"])


def one_per_session(metas):
    """[(the ledger that counts, [the others])] in discovery order, one per (project, session)."""
    groups = {}
    for m in metas:
        groups.setdefault((os.path.realpath(m["project"]), m["session"]), []).append(m)
    ranked = [sorted(g, key=count_first) for g in groups.values()]
    return [(g[0], g[1:]) for g in ranked]


def load_session(meta, others, now):
    """load_one() of the ledger that counts, with the session's other ledgers named in `other_ledgers`."""
    row = load_one(meta, now)
    for m in others:
        o = load_one(m, now)
        row["other_ledgers"].append({k: o[k] for k in ("store", "state_path", "written_at", "error")})
    return row


def _iso_to_epoch(s):
    try:
        return int(datetime.strptime(s, "%Y-%m-%dT%H:%MZ").replace(tzinfo=timezone.utc).timestamp())
    except (TypeError, ValueError):
        return None


def _s(v, n=None):
    v = v if isinstance(v, str) else ("" if v is None else str(v))
    return v[:n] if n else v


def _row(meta, error=None):
    return {"session": meta["session"], "code": meta["code"], "architect": meta["architect"], "project": meta["project"],
            "state_path": meta["state_path"], "store": meta["store"], "schema": None, "other_ledgers": [], "error": error,
            # #14005. unnamed: the file does not say whose it is. absent: this Architect has no ledger store at all. main: the ledger the Goals section shows.
            "unnamed": meta["legacy"] or bool(UUID_RE.match(meta["session"] or "")), "absent": meta["absent"], "main": False,
            "v": None, "written_at": "", "written_epoch": None, "age_s": None, "stale": False, "task": "", "next": "", "goals": [], "items": [], "tasks": [],
            "counts": {"goals": 0, "items_open": 0, "items_answered": 0, "tasks_open": 0, "tasks_running": 0}}


def load_one(meta, now):
    """One ledger row. Never raises: a missing, oversized, unparsable or mis-shaped state.json sets `error`."""
    row = _row(meta)
    path = meta["state_path"]
    try:
        if os.path.getsize(path) > MAX_STATE:
            return _row(meta, "state.json too large")
        if not os.path.isfile(path):   # #14005: opening a named pipe would block the poller for good
            return _row(meta, "state.json unreadable: not a regular file")
        with open(path, encoding="utf-8") as f:
            st = json.load(f)
    except FileNotFoundError:
        return _row(meta, "state.json missing")
    except (OSError, ValueError) as e:
        return _row(meta, f"state.json unreadable: {type(e).__name__}")
    if not isinstance(st, dict) or not all(isinstance(st.get(k), list) for k in ("goals", "items", "tasks")):
        return _row(meta, "state.json has a bad shape")
    # #14005: the two stores share one shape, but `tm dbatg` adds `schema` and omits `session` until its first record.
    schema = 1 if st.get("schema") is None else st["schema"]
    if not isinstance(schema, int) or isinstance(schema, bool):
        return _row(meta, "state.json has a bad shape")
    if schema > SCHEMA:
        return _row(meta, f"state.json has schema {schema}; this reader knows {SCHEMA}")
    row["schema"] = schema
    sess = st.get("session") if isinstance(st.get("session"), dict) else {}
    name = meta["session"]
    row["code"] = _s(st.get("code")) or meta["code"]
    row["v"] = st.get("v") if isinstance(st.get("v"), int) else None
    row["written_at"] = _s(sess.get("written_at"))
    ep = sess.get("written_epoch")
    ep = ep if isinstance(ep, int) and not isinstance(ep, bool) else _iso_to_epoch(row["written_at"])
    row["written_epoch"] = ep
    if ep is not None:
        row["age_s"] = max(0, int(now - ep))
        row["stale"] = row["age_s"] > STALE_S
    row["task"], row["next"] = _s(sess.get("task")), _s(sess.get("next"))
    for g in st["goals"]:
        if isinstance(g, dict):
            row["goals"].append({"id": _s(g.get("id")), "rank": g.get("rank") if isinstance(g.get("rank"), int) else None,
                                 "title": _s(g.get("title")), "finish": _s(g.get("finish")), "status": _s(g.get("status")),
                                 "maps": _s(g.get("maps")).strip(), "session": name})
    row["goals"].sort(key=lambda g: (g["rank"] is None, g["rank"] or 0, g["id"]))
    for it in st["items"]:
        if isinstance(it, dict) and it.get("status") in ("open", "answered"):
            row["items"].append({"id": _s(it.get("id")), "kind": _s(it.get("kind")), "status": it["status"],
                                 "goal": _s(it.get("goal")), "title": _s(it.get("title")),
                                 "answer": _s(it.get("answer"), ANSWER_MAX), "esc": it.get("esc") or None, "session": name})
    for t in st["tasks"]:
        if isinstance(t, dict) and t.get("status") in ("open", "running"):
            row["tasks"].append({"id": _s(t.get("id")), "goal": _s(t.get("goal")), "title": _s(t.get("title")),
                                 "status": t["status"], "to": _s(t.get("to")), "session": name})
    c = row["counts"]
    c["goals"] = len(row["goals"])
    c["items_open"] = sum(1 for i in row["items"] if i["status"] == "open")
    c["items_answered"] = sum(1 for i in row["items"] if i["status"] == "answered")
    c["tasks_open"] = sum(1 for t in row["tasks"] if t["status"] == "open")
    c["tasks_running"] = sum(1 for t in row["tasks"] if t["status"] == "running")
    return row


def aggregate(projects, schedule_path, architect_il, now=None):
    """The consolidated view: Architect first, then sessions by name. Read-only."""
    now = time.time() if now is None else now
    metas = one_per_session(discover(projects, schedule_path, architect_il, STORES))
    rows = [load_session(m, others, now) for m, others in metas]
    # #14005: the Architect's own ledger is the one with its session's name, readable or not; without one, the newest readable.
    arch = [(m["named"], not r["error"], r["written_epoch"] or 0, r) for (m, _), r in zip(metas, rows) if r["architect"]]
    if arch:
        max(arch, key=lambda a: a[:3])[3]["main"] = True
    rows.sort(key=lambda r: (not r["architect"], r["session"].lower()))
    totals = {"sessions": len(rows), "errors": sum(1 for r in rows if r["error"]), "items_open": 0, "items_answered": 0,
              "tasks_open": 0, "tasks_running": 0}
    for r in rows:
        for k in ("items_open", "items_answered", "tasks_open", "tasks_running"):
            totals[k] += r["counts"][k]
    return {"generated_at": datetime.fromtimestamp(now, timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
            "totals": totals, "sessions": rows,
            "daily_check": il_check.read(il_check.result_path(schedule_path), now)}
