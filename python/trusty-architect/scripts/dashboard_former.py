"""dashboard_former.py: the tm daemon's session records, the current-or-earlier label, former sessions and their orphan reason (GET /api/harness).

Why: after saving sessions, closing tmux, restarting the computer and recovering with `tm fleet`, the owner wants per session the
worktrees attached before the restart and now, and for each session that was not recovered, which worktrees it left and why it is
left over. No record links an old session to its successor: a recovered session keeps its tmux name, and its Claude session id changes.
What: daemon_sessions_path locates <tm root>/session-manager/sessions.json (TRUSTY_MPM_ROOT, else the install's config dir, as the
Projects view does); daemon_records reads it read-only, at most DAEMON_MAX bytes, kept by (size, mtime_ns), as {tmux name: [record]}.
current_sids names each shown session's current Claude session id: the newest events row when it is not older than the daemon record's
creation, else the record's claude_session_id, else none. era / tag_agent_worktrees label each agent worktree "current" or "earlier" by that id.
former_sessions turns earlier_agent_worktrees' rows into one entry per former tmux session (all its Claude session ids merged), each with its
worktrees, session ids, last event and orphan; a session with no worktree on disk is not listed. orphan_of says why a former session (no shown row carries its tmux name) is left over:
running_at_restart (its record ended unexpectedly, or is still active), ended_earlier (its record was stopped deliberately, or every
record is newer than its last event), unknown (no record, or the file cannot be used). Nothing here invents a restart time.
A missing, unreadable, oversized or malformed file, and a record with a time that cannot be read, give "unknown" and one deduplicated
stderr line; nothing raises.
Test: tests/test_dashboard_former.py
"""
import json
import os
import sys

from dashboard_fleet import _WT_DIR, POLLER, _ok_name, _safe
from dashboard_harness_base import _iso

DAEMON_MAX = 4 * 1024 * 1024    # bytes read from sessions.json; a bigger file is not read
SESSION_IDS = 20                # Claude session ids named per former session; `session_count` carries the full count
ARCHITECT = os.environ.get("ARCHITECT_SESSION") or "tm-architect"   # infrastructure like the poller: never a former PM session
RESTART = "running at restart, not recovered"
_TEXT = {"running_at_restart": RESTART, "ended_earlier": "ended earlier", "unknown": "unknown"}
_stat, _open = os.stat, open    # seams for the failure-arm tests
_LOGGED = set()                 # reasons already on stderr: the 15 s cache would repeat a standing failure forever
_memo = {}                      # path -> ((size, mtime_ns), {tmux name: [record]} or None)


def _log(reason):
    if reason not in _LOGGED:
        _LOGGED.add(reason)
        sys.stderr.write(f"dashboard: daemon sessions: {reason}\n")


def daemon_sessions_path(env=None, home=None):
    """<tm root>/session-manager/sessions.json, or None (logged once) when the install paths cannot be resolved. Test: test_the_path_follows_the_tm_root_resolution"""
    import dashboard_projects   # lazy: only the HTTP handler needs the path
    try:
        return os.path.join(dashboard_projects.mpm_root(env, home), "session-manager", "sessions.json")
    except dashboard_projects.RegistryError:
        _log("the install paths cannot be resolved")
        return None


def _record(r):
    """(tmux name, {state, created, terminal, stop_cause, claude_sid}) of one daemon record; None when it names no tmux session or a time cannot be read."""
    name = r.get("tmux_name") if isinstance(r, dict) else None
    if not isinstance(name, str) or not name:
        return None
    created, ended = _iso(r.get("created_at")), r.get("terminal_at")
    terminal = _iso(ended) if ended else None
    if created is None or (ended and terminal is None):
        _log("a record has a time that cannot be read; it was skipped")
        return None
    cause, sid = r.get("stop_cause"), r.get("claude_session_id")
    return name, {"state": str(r.get("state") or ""), "created": int(created), "terminal": None if terminal is None else int(terminal),
                  "stop_cause": cause if isinstance(cause, str) and cause else None, "claude_sid": sid if _safe(sid) else None}


def daemon_records(path):
    """{tmux name: [record]} from sessions.json ({"sessions": {id: record}}); None when it cannot be used (every reason logged once).
    Test: test_daemon_records_are_read_bounded_and_cached, TestFailureArms"""
    if not path:
        return None
    try:
        st = _stat(path)
    except FileNotFoundError:
        _log("the file is missing")
        return None
    except OSError:
        _log("the file cannot be examined")
        return None
    key = (st.st_size, st.st_mtime_ns)
    if _memo.get(path, (None,))[0] == key:
        return _memo[path][1]
    out, why = None, None
    if st.st_size > DAEMON_MAX:
        why = "the file is larger than %d bytes; it was not read" % DAEMON_MAX
    else:
        try:
            with _open(path, "rb") as f:
                data = f.read(DAEMON_MAX + 1)
            recs = json.loads(data.decode("utf-8")) if len(data) <= DAEMON_MAX else None
            why = None if len(data) <= DAEMON_MAX else "the file is larger than %d bytes; it was not read" % DAEMON_MAX
        except OSError:
            recs, why = None, "the file cannot be read"
        except (ValueError, RecursionError):   # malformed JSON, bytes that are not UTF-8, or nesting deeper than the parser allows
            recs, why = None, "the file is not valid JSON"
        recs = recs.get("sessions") if isinstance(recs, dict) else None
        if isinstance(recs, dict):
            out = {}
            for r in recs.values():
                got = _record(r)
                if got:
                    out.setdefault(got[0], []).append(got[1])
        else:
            why = why or "the file has no sessions object"
    if why:
        _log(why)
    if len(_memo) > 16:
        _memo.clear()
    _memo[path] = (key, out)
    return out


def _newest(recs):
    return max(recs, key=lambda r: r["created"]) if recs else None


def current_sids(rows, names, records):
    """{tmux session: its current Claude session id or None} for `names`, from events.jsonl rows and daemon_records' result (None allowed).
    The newest events row (by ts, later rows win ties) names it unless it predates the newest daemon record's creation: then the record's
    claude_session_id when present, else None (every id seen is earlier). Test: test_current_session_comes_from_events_then_the_daemon_record"""
    newest = {}
    for i, r in enumerate(rows or []):
        s, sid = (r.get("tmux_session"), r.get("session_id")) if isinstance(r, dict) else (None, None)
        if isinstance(s, str) and s in names and _safe(sid):
            newest[s] = max(newest.get(s, (0, -1, sid)), ((_iso(r.get("ts")) or 0), i, sid))
    out = {}
    for n in names:
        ev, rec = newest.get(n), _newest((records or {}).get(n))
        out[n] = ev[2] if ev and (rec is None or ev[0] >= rec["created"]) else (rec or {}).get("claude_sid")
    return out


def era(sid, current):
    """"current" for the session's current Claude session id, "earlier" for any other, None when the id is unknown."""
    return None if not sid else "current" if sid == current else "earlier"


def tag_agent_worktrees(rows, tmux, sid_of, current):
    """Copies of the agent worktree rows with `session_id` (session_agent_ids' sid_of[(tmux, agent id)], else None) and `era`."""
    out = []
    for r in rows or []:
        m = _WT_DIR.match(os.path.basename((r.get("path") or "").rstrip(os.sep)))
        sid = sid_of.get((tmux, m.group(1))) if m else None
        out.append(dict(r, session_id=sid, era=era(sid, current)))
    return out


def _see(o, sid, when):
    """Record a Claude session id and its event time (epoch or None) on a former-session owner."""
    if sid:
        o["sids"][sid] = max(o["sids"].get(sid) or 0, when or 0) or None
    o["last_event"] = max(o["last_event"] or 0, when or 0) or None


def former_sessions(ev_rows, earlier, shown=(), records=None):
    """[{tmux_session, session_id, session_ids, session_count, last_event, worktrees, orphan}], one per former tmux session, newest first.
    Pre: `earlier` is earlier_agent_worktrees' result (rows of worktrees that exist on disk), `shown` the shown session names, `records`
    daemon_records' result (None: orphan "unknown"). A former session owns an earlier worktree and is no shown row, the poller or the Architect;
    an owner with no tmux name is keyed by its Claude session id. session_id is the newest, session_ids at most SESSION_IDS newest first, merged
    from the worktrees and every events row of that tmux name. Post: every entry has at least one worktree; orphan is orphan_of's dict.
    Test: tests/test_dashboard_former.py::TestFormerSessions"""
    skip, owners = set(shown or ()) | {POLLER, ARCHITECT}, {}
    for g in earlier or []:
        for w in (g.get("worktrees") or []) if isinstance(g, dict) else []:
            tmux, sid = (w.get("tmux_session"), w.get("session_id")) if isinstance(w, dict) and w.get("path") else (None, None)
            tmux = tmux if isinstance(tmux, str) and tmux else None
            if tmux in skip or not (tmux or _safe(sid)):
                continue
            o = owners.setdefault(tmux or "\0" + sid, {"tmux_session": tmux, "sids": {}, "last_event": None, "worktrees": []})
            _see(o, sid if _safe(sid) else None, w.get("last_event"))
            o["worktrees"].append(dict(w))
    for r in ev_rows or []:
        s, sid = (r.get("tmux_session"), r.get("session_id")) if isinstance(r, dict) else (None, None)
        if isinstance(s, str) and s in owners and _ok_name(sid):
            t = _iso(r.get("ts"))
            _see(owners[s], sid, int(t) if t else None)
    out = []
    for o in owners.values():
        sids = sorted(o["sids"], key=lambda s: (-(o["sids"][s] or 0), s))
        o["worktrees"].sort(key=lambda w: (-(w.get("last_event") or 0), w["path"]))
        out.append({"tmux_session": o["tmux_session"], "session_id": sids[0] if sids else None, "session_ids": sids[:SESSION_IDS], "session_count": len(sids),
                    "last_event": o["last_event"], "worktrees": o["worktrees"], "orphan": orphan_of(records, o["tmux_session"], o["last_event"])})
    out.sort(key=lambda e: (-(e["last_event"] or 0), e["tmux_session"] or "", e["session_id"] or ""))
    return out


def orphan_of(records, tmux, last_event):
    """{reason, text, state, stop_cause, terminal_at} for a former session. The record is the newest one created at or before `last_event`
    (epoch or None); with none, every record is newer than the session's events. terminal_at is epoch seconds or None; the other fields
    are None for "unknown". Test: test_orphan_reason_from_the_daemon_record"""
    recs = (records or {}).get(tmux, []) if tmux else []
    rec = _newest([r for r in recs if r["created"] <= (last_event or 0)])
    reason = "unknown" if not recs else "ended_earlier" if rec is None else \
        "running_at_restart" if rec["stop_cause"] == "unexpected" or (rec["terminal"] is None and rec["state"] == "active") else "ended_earlier"
    rec = rec or {}
    return {"reason": reason, "text": _TEXT[reason], "state": rec.get("state"), "stop_cause": rec.get("stop_cause"), "terminal_at": rec.get("terminal")}
