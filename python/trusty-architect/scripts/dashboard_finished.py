"""dashboard_finished.py: the finished subagents of each session, for the root and Live pages (GET /api/harness).

Why: the Live Subagents list shows only running agents. After a tm fleet restart, or during clean-up, the owner needs to see what each
session's agents did and which of them left a worktree behind.
What: finished_agents lists every agent-<id>.jsonl under <projects>/<encoded cwd>/<Claude session id>/subagents/ for the given (id, dir)
pairs, minus the agents shown as running; per agent: type and task from agent-<id>.meta.json, finish time (the last record time in the
transcript tail, else the file mtime), context size at the last request and, for a transcript that fits the read window, the output-token sum.
worktree_index and the entry's worktree_path / worktree_exists cross-reference the worktree rows already collected: no git call.
earlier_finished_agents does the same per former tmux session (one entry merging all its Claude session ids, with the orphan reason from
dashboard_former), also when no agent worktree of it remains. Cost: one directory listing per pair, one stat per
file, then for the FIN_CAP newest files one meta read (META_MAX) and one tail read (FIN_TAIL); a result is kept by (size, mtime) because a
finished transcript does not change. A field that cannot be derived is left out. A failure (unreadable or malformed file, bad mtime,
non-UTF-8 session id) gives fewer entries or fewer fields and one deduplicated stderr line; nothing raises.
Test: tests/test_dashboard_finished.py
"""
import json
import math
import os
import re
import sys

from dashboard_fleet import _AGENT_FILE, _WT_DIR, POLLER, SID_SCANS, _safe
from dashboard_former import orphan_of
from dashboard_harness_base import _iso, encode_cwd, fold_worktree, one_line

FIN_CAP = 20            # most recent finished agents listed per session; `total` carries the full count
FIN_TAIL = 64 * 1024    # bytes read from the end of one transcript; a file this small is read whole
META_MAX = 16 * 1024    # bytes read from one meta file
FIN_OWNERS = 10         # former tmux sessions (newest first) listed with their finished agents
SESSION_IDS = 20        # Claude session ids named per former session; `session_count` carries the full count
ARCHITECT = os.environ.get("ARCHITECT_SESSION") or "tm-architect"   # infrastructure like the poller: never a former PM session
_WT_MARK = "/.claude/worktrees/"
_TOKEN_KEYS = ("input_tokens", "cache_read_input_tokens", "cache_creation_input_tokens")
_scandir, _open = os.scandir, open   # seams for the failure-arm tests
_LOGGED = set()                      # reasons already on stderr: the 4 s cache would repeat a standing failure forever
_memo = {}                           # transcript path -> ((size, mtime_ns), derived fields, worktreePath)


def _log(reason):
    if reason not in _LOGGED:
        _LOGGED.add(reason)
        sys.stderr.write(f"dashboard: finished agents: {reason}\n")


def _epoch(v):
    """Finite positive time as int seconds, else None."""
    return int(v) if isinstance(v, (int, float)) and math.isfinite(v) and v > 0 else None


def _clean(sid):
    """True for a session id that is valid UTF-8 text (a lone surrogate would raise at the filesystem) and safe as a path part."""
    try:
        str(sid).encode("utf-8")
    except UnicodeEncodeError:
        _log("a non-UTF-8 session id was skipped")
        return False
    return _safe(sid)


def _read(path, n, tail=False):
    """(up to n bytes from the start or the end of the file, its size). Raises OSError."""
    with _open(path, "rb") as f:
        size = f.seek(0, os.SEEK_END)
        f.seek(max(0, size - n) if tail else 0)
        return f.read(n), size


def _meta(path):
    """agent-<id>.meta.json as a dict; {} when absent (an agent without one is normal), unreadable or not a JSON object (the last two logged once)."""
    try:
        data = _read(path, META_MAX)[0]
    except FileNotFoundError:
        return {}
    except OSError:
        _log("a subagent meta file cannot be read")
        return {}
    try:
        m = json.loads(data.decode("utf-8", "replace"))
    except ValueError:
        _log("a subagent meta file is not valid JSON")
        return {}
    return m if isinstance(m, dict) else {}


def _scan(path):
    """{finished, ctx_k, tokens} from the last FIN_TAIL bytes of a transcript (a key is absent when not derivable); None when unreadable.
    finished: newest record timestamp. ctx_k: input + cache tokens of the last request that reports usage. tokens: output tokens summed once
    per request id, only when the whole file was read (a tail would give a partial sum). Lines that are not JSON objects are skipped, logged once."""
    try:
        data, size = _read(path, FIN_TAIL, tail=True)
    except OSError:
        _log("a subagent transcript cannot be read")
        return None
    lines = data.decode("utf-8", "replace").splitlines()
    if size > FIN_TAIL:
        lines = lines[1:]   # the window cut the first line
    last, ctx, req, bad = None, None, {}, 0
    for ln in lines:
        if not ln.strip():
            continue
        try:
            r = json.loads(ln)
        except ValueError:
            r = None
        if not isinstance(r, dict):
            bad += 1
            continue
        t = _iso(r.get("timestamp"))
        last = t if t is not None and (last is None or t > last) else last
        m = r.get("message")
        u = m.get("usage") if r.get("type") == "assistant" and isinstance(m, dict) else None
        if isinstance(u, dict) and isinstance(u.get("output_tokens"), int):
            req[r.get("requestId") or r.get("uuid")] = u["output_tokens"]
            ctx = sum(u[k] for k in _TOKEN_KEYS if isinstance(u.get(k), int)) or ctx
    if bad:
        _log("a subagent transcript has lines that are not JSON; they were skipped")
    out = {}
    if _epoch(last):
        out["finished"] = _epoch(last)
    if ctx:
        out["ctx_k"] = round(ctx / 1000, 1)
    if req and size <= FIN_TAIL:
        out["tokens"] = sum(req.values())
    return out


def _derive(path, st):
    """(fields, meta worktreePath) of one transcript, kept by (size, mtime) when both files read cleanly."""
    key = (st.st_size, st.st_mtime_ns)
    hit = _memo.get(path)
    if hit and hit[0] == key:
        return hit[1], hit[2]
    meta, scan = _meta(path[: -len(".jsonl")] + ".meta.json"), _scan(path)
    fields = dict(scan or {})
    for k, src, n in (("type", "agentType", 60), ("task", "description", 100)):
        if isinstance(meta.get(src), str) and meta[src].strip():
            fields[k] = one_line(meta[src], n)
    wtp = meta.get("worktreePath") if isinstance(meta.get("worktreePath"), str) and meta["worktreePath"] else None
    if scan is not None:
        if len(_memo) > 2000:
            _memo.clear()
        _memo[path] = (key, fields, wtp)
    return fields, wtp


def worktree_index(row_lists):
    """{by_aid: {agent id: path of its live worktree row}, roots: {non-bare worktree paths}} over the rows collect_worktrees gathered.
    A prunable row (git lists it, the directory is gone) is not live. No git call."""
    by_aid, roots = {}, set()
    for rows in row_lists:
        for r in rows or []:
            p = r.get("path") if isinstance(r, dict) else None
            if not isinstance(p, str) or not p or r.get("bare"):
                continue
            roots.add(p)
            m = _WT_DIR.match(os.path.basename(p.rstrip(os.sep)))
            if m and not r.get("prunable"):
                by_aid[m.group(1)] = p
    return {"by_aid": by_aid, "roots": roots}


def _worktree(idx, aid, meta_path):
    """(path, exists): exists is True for a live row, False when the meta names a worktree under a repository whose rows were collected and
    none matches, None when it cannot be told (no rows for that repository, or the meta names no worktree)."""
    if aid in idx["by_aid"]:
        return idx["by_aid"][aid], True
    if meta_path:
        return meta_path, (False if _WT_MARK in meta_path and meta_path.split(_WT_MARK)[0] in idx["roots"] else None)
    return None, None


def finished_agents(projects_dir, pairs, running, idx):
    """{"total": N, "items": [entry]} for the (Claude session id, encoded dir) pairs; items are the FIN_CAP newest, newest first.
    entry: {id, session_id, finished?, finished_from?, type?, task?, tokens?, ctx_k?, worktree_path?, worktree_exists?}; finished is epoch
    seconds and finished_from "record" or "mtime". `running` holds the 8-character ids the Subagents list already shows; they are left out.
    Test: tests/test_dashboard_finished.py::TestCollection, tests/test_dashboard_finished.py::TestFailureArms"""
    found = {}
    for sid, d in sorted(pairs):
        if not _clean(sid):
            continue
        base = os.path.join(projects_dir, d, sid, "subagents")
        try:
            with _scandir(base) as it:
                for e in it:
                    m = _AGENT_FILE.match(e.name)
                    if not m or m.group(1)[:8] in running or m.group(1) in found:
                        continue
                    try:
                        found[m.group(1)] = (os.path.join(base, e.name), e.stat(), sid)
                    except OSError:
                        _log("a subagent file cannot be examined")
        except FileNotFoundError:
            continue   # no subagents dir: that session spawned none
        except OSError:
            _log("a subagents directory cannot be listed")
    newest = sorted(found.items(), key=lambda kv: (-(_epoch(kv[1][1].st_mtime) or 0), kv[0]))[:FIN_CAP]
    items = []
    for aid, (path, st, sid) in newest:
        fields, wtp = _derive(path, st)
        item = dict(fields, id=aid, session_id=sid)
        if "finished" in item:
            item["finished_from"] = "record"
        elif _epoch(st.st_mtime):
            item["finished"], item["finished_from"] = _epoch(st.st_mtime), "mtime"
        else:
            _log("a subagent file has no usable modification time")
        wt, exists = _worktree(idx, aid, wtp)
        if wt:
            item["worktree_path"] = wt
        if exists is not None:
            item["worktree_exists"] = exists
        items.append(item)
    items.sort(key=lambda x: (-(x.get("finished") or 0), x["id"]))
    return {"total": len(found), "items": items}


def _former_owners(ev_rows, earlier, shown):
    """{key: {tmux_session, sids: {Claude session id: last event epoch|None}, pairs: {(sid, dir)}, last_event, wt}}, one per former tmux session.
    A former session is a tmux name in the events rows (or an earlier-worktree owner) that no shown row carries, the poller and the Architect
    aside; an owner with no tmux name is keyed by its Claude session id. wt: it owns a listed earlier worktree."""
    skip, owners = set(shown or ()) | {POLLER, ARCHITECT}, {}

    def add(tmux, sid, when, d, wt=False):
        if not _clean(sid) or not isinstance(d, str):
            return
        tmux = tmux if isinstance(tmux, str) else None
        o = owners.setdefault(tmux or "\0" + sid, {"tmux_session": tmux, "sids": {}, "pairs": set(), "last_event": None, "wt": False})
        o["sids"][sid] = max(o["sids"].get(sid) or 0, when or 0) or None
        o["pairs"].add((sid, d))
        o["last_event"] = max(o["last_event"] or 0, when or 0) or None
        o["wt"] = o["wt"] or wt
    for g in earlier or []:
        for w in (g.get("worktrees") or []) if isinstance(g, dict) else []:
            if isinstance(w, dict) and isinstance(g.get("repo"), str) and w.get("tmux_session") not in skip:
                add(w.get("tmux_session"), w.get("session_id"), w.get("last_event"), fold_worktree(encode_cwd(g["repo"])), True)
    for r in ev_rows or []:
        s = r.get("tmux_session") if isinstance(r, dict) else None
        if isinstance(s, str) and s not in skip and isinstance(r.get("cwd"), str):
            add(s, r.get("session_id"), _epoch(_iso(r.get("ts"))), fold_worktree(encode_cwd(r["cwd"])))
    return owners


def earlier_finished_agents(projects_dir, ev_rows, earlier, idx, shown=(), records=None):
    """[{tmux_session, session_id, session_ids, session_count, last_event, total, items, orphan}] one per former tmux session (all its Claude session ids
    merged; session_id is the newest, session_ids at most SESSION_IDS newest first), newest first, at most FIN_OWNERS.
    Pre: `earlier` is earlier_agent_worktrees' result, `shown` the shown session names, `records` daemon_records' result (None: orphan "unknown").
    Post: a former session is listed when it has finished agents or an earlier worktree, whether or not any worktree remains on disk; owners of an earlier
    worktree are tried first; orphan is orphan_of's dict; at most SID_SCANS (session id, dir) listings per call.
    Test: tests/test_dashboard_finished.py::TestCollection::test_earlier_sessions_list_their_finished_agents, tests/test_dashboard_former.py::TestFormer"""
    out, left = [], SID_SCANS
    for o in sorted(_former_owners(ev_rows, earlier, shown).values(), key=lambda o: (not o["wt"], -(o["last_event"] or 0), o["tmux_session"] or "", min(o["sids"]))):
        if len(out) >= FIN_OWNERS or left <= 0:
            break
        pairs = sorted(o["pairs"])[:left]
        left -= len(pairs)
        fin = finished_agents(projects_dir, pairs, set(), idx)
        if not (fin["total"] or o["wt"]):
            continue
        sids = sorted(o["sids"], key=lambda s: (-(o["sids"][s] or 0), s))
        out.append({"tmux_session": o["tmux_session"], "session_id": sids[0], "session_ids": sids[:SESSION_IDS], "session_count": len(sids),
                    "last_event": o["last_event"], **fin, "orphan": orphan_of(records, o["tmux_session"], o["last_event"])})
    out.sort(key=lambda e: (-(e["last_event"] or 0), e["tmux_session"] or "", e["session_id"]))
    return out
