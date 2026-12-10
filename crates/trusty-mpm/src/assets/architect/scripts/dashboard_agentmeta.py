"""dashboard_agentmeta.py: the agent details and last-event times behind the root page's Worktrees view (GET /api/harness `worktree_meta`).

Why: the Worktrees view lists the worktrees attached to a shown session or its agents (and former sessions' agents still on disk). Its rows
expand to show which agent made the worktree and for what task; the page has no other source for that, and a shown session carries no
last-event time.
What: worktree_meta returns {"agents": {agent id: {agent_type, description, model, finished}}, "last_event": {tmux session: epoch}}.
Agents are those of the listed agent worktrees only (a shown session's `agent_worktrees`, its `current` row when that is an agent-<id> dir, and
`earlier_agent_worktrees`), read from <projects>/<encoded dir>/<Claude session id>/subagents/agent-<id>.meta.json; the encoded dirs are the repo's and
those of the session's events rows. Each read is at most META_MAX bytes and cached by (size, mtime_ns) with at most META_KEEP entries; only the
four fields above are kept, description through one_line (secret-looking values redacted). last_event is the newest events-row time per shown session.
No git call. A missing, unreadable, oversized, malformed or non-UTF-8 file, a wrong-typed field or an unusable mtime gives fewer details and one
deduplicated stderr line per reason; nothing raises.
Test: tests/test_dashboard_worktree_view.py
"""
import json
import os
import sys

from dashboard_fleet import _WT_DIR, _ok_name, _safe
from dashboard_harness_base import _iso, encode_cwd, fold_worktree, one_line

META_MAX = 16 * 1024    # bytes read from one meta file; a bigger file is not read
META_KEEP = 512         # cached meta files; the cache is cleared when it grows past this
META_ROWS = 400         # agent worktrees looked up in one snapshot
_stat, _open = os.stat, open   # seams for the failure-arm tests
_LOGGED = set()                # reasons already on stderr: the 15 s cache would repeat a standing failure forever
_memo = {}                     # path -> ((size, mtime_ns), details dict or None)


def _log(reason):
    if reason not in _LOGGED:
        _LOGGED.add(reason)
        sys.stderr.write(f"dashboard: agent meta: {reason}\n")


def _text(v, n):
    """A short single-line string, or None for anything that is not non-empty text."""
    return (one_line(v, n) or None) if isinstance(v, str) else None


def _details(meta):
    """{agent_type, description, model, finished} of one meta object, keeping only well-typed fields; {} when none is usable."""
    out = {"agent_type": _text(meta.get("agentType"), 80), "description": _text(meta.get("description"), 200), "model": _text(meta.get("model"), 80),
           "finished": meta.get("finished") if isinstance(meta.get("finished"), bool) else None}
    return {k: v for k, v in out.items() if v is not None}


def _read(path):
    """(details or None, found): details of one meta file, found False when the file does not exist. Failures are logged once and give (None, True)."""
    try:
        st = _stat(path)
    except FileNotFoundError:
        return None, False
    except OSError:
        _log("a meta file cannot be examined")
        return None, True
    mt = getattr(st, "st_mtime_ns", None)
    key = (st.st_size, mt) if isinstance(mt, int) and not isinstance(mt, bool) and mt > 0 else None
    if key is None:
        _log("a meta file has no usable modification time; it is read without the cache")
    elif _memo.get(path, (None,))[0] == key:
        return _memo[path][1], True
    out = None
    if st.st_size > META_MAX:
        _log("a meta file is larger than %d bytes; it was not read" % META_MAX)
    else:
        try:
            with _open(path, "rb") as f:
                data = f.read(META_MAX + 1)
            meta = json.loads(data.decode("utf-8")) if len(data) <= META_MAX else None
            if isinstance(meta, dict):
                out = _details(meta)
            else:
                _log("a meta file is not a JSON object" if meta is not None else "a meta file is larger than %d bytes; it was not read" % META_MAX)
        except OSError:
            _log("a meta file cannot be read")
            return None, True   # a permission fix does not change the mtime: never cached
        except (ValueError, RecursionError):   # malformed JSON, bytes that are not UTF-8, or nesting deeper than the parser allows
            _log("a meta file is not valid UTF-8 JSON")
    if key is not None:
        if len(_memo) >= META_KEEP:
            _memo.clear()
        _memo[path] = (key, out)
    return out, True


def _targets(sessions, earlier):
    """[(agent id, Claude session id or None, repo path)] of the listed agent worktrees, once per id, at most META_ROWS."""
    seen, out = set(), []

    def add(row, sid, repo):
        m = _WT_DIR.match(os.path.basename((row.get("path") or "").rstrip(os.sep))) if isinstance(row, dict) else None
        if m and m.group(1) not in seen and len(out) < META_ROWS:
            seen.add(m.group(1))
            out.append((m.group(1), sid if isinstance(sid, str) and _ok_name(sid) else None, repo))

    for s in sessions or []:
        rows = [r for r in s.get("worktrees") or [] if isinstance(r, dict)]
        repo = rows[0].get("path") if rows else None
        for r in rows:
            if r.get("current"):
                add(r, s.get("current_session_id"), repo)
        for w in s.get("agent_worktrees") or []:
            add(w, w.get("session_id") if isinstance(w, dict) else None, repo)
    for g in earlier or []:
        for w in (g.get("worktrees") or []) if isinstance(g, dict) else []:
            add(w, w.get("session_id") if isinstance(w, dict) else None, g.get("repo"))
    return out


def worktree_meta(projects_dir, ev_rows, sessions, earlier, names):
    """{"agents": {agent id: details}, "last_event": {tmux session: epoch seconds}} for the Worktrees view.
    Pre: `sessions` and `earlier` are build()'s session dicts and earlier_agent_worktrees' result, `ev_rows` the events.jsonl rows (None allowed),
    `names` the shown session names. Post: an agent appears only when it owns a listed agent worktree and its meta file gave a usable field;
    last_event has a key per shown session that has an events row with a readable time. Test: tests/test_dashboard_worktree_view.py::TestAgentMeta"""
    dirs, last = {}, {}
    for r in ev_rows or []:
        if not isinstance(r, dict):
            continue
        sid, cwd, tmux, t = r.get("session_id"), r.get("cwd"), r.get("tmux_session"), _iso(r.get("ts"))
        if _safe(sid) and isinstance(cwd, str):
            dirs.setdefault(sid, set()).add(fold_worktree(encode_cwd(cwd)))
        if isinstance(tmux, str) and tmux in names and t is not None:
            last[tmux] = max(last.get(tmux, 0), int(t))
    agents, missing = {}, False
    for aid, sid, repo in _targets(sessions, earlier):
        if not sid:
            continue
        cand = sorted(dirs.get(sid, ())) + ([encode_cwd(repo)] if isinstance(repo, str) and repo else [])
        found = False
        for d in dict.fromkeys(cand):
            got, found = _read(os.path.join(projects_dir, d, sid, "subagents", "agent-%s.meta.json" % aid))
            if found:
                if got:
                    agents[aid] = got
                break
        missing = missing or not found
    if missing:
        _log("a listed agent worktree has no meta file")
    return {"agents": agents, "last_event": last}
