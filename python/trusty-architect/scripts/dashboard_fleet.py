"""dashboard_fleet.py: the Live view's fleet and session-status rules (split from dashboard_harness.py, #10571;
bodies moved verbatim).

Why: dashboard_harness.py passed the 500-SLOC cap; the status mapping, the tmux probe and GET /api/fleet are one
cohesive block.
What: collect_messages, resolve_target, dir_mtime, architect_state, map_state, the four STATUSES with
session_status and fleet_status (POLLER, the Architect's own poller session, is a helper row, never a managed session),
tmux_sessions (from dashboard_harness_base), the factory task helpers, and the session worktree list (pane_cwds, parse_worktrees,
collect_worktrees: read-only `git worktree list --porcelain`, one row per worktree of a session's repository; session_sid_dirs, session_agent_ids and
agent_worktrees: the rows that are agent-<id> worktrees of the session's own subagents, read from events.jsonl ids and the subagents dirs;
earlier_agent_worktrees: those still on disk of sessions no shown row owns, per repository, with owner and last event time;
worktree_sizes and attach_sizes: each row's `bytes` from the tm daemon's cached disk survey, for the Worktrees view's bars).
dashboard_harness.py re-exports every name.
Test: tests/test_dashboard_harness.py, tests/test_dashboard_routes.py, tests/test_dashboard_worktrees.py
"""
import glob
import json
import math
import os
import re
import subprocess
import sys
import time
from datetime import datetime, timezone

from dashboard_harness_base import (
    ACTIVITY_S, IDLE_PARK_MIN, SLOW_TOKENS_1H, WINDOW_S, _iso, ask_tmux, encode_cwd, fold_worktree, is_alive, one_line, pane_rows, tail_json, tmux_sessions)


def collect_messages(inbox, now):
    """(messages, sources) from pm-messages (in) and relays (out), newest last, within WINDOW_S."""
    msgs, src = [], {}
    for name, fname, direction in (("messages", "pm-messages.jsonl", "in"), ("relays", "relays.jsonl", "out")):
        rows = tail_json(os.path.join(inbox, fname))
        if rows is None:
            src[name] = "missing"
            continue
        n = 0
        for r in rows:
            t = _iso(r.get("ts"))
            if t is None or now - t > WINDOW_S or not r.get("session"):
                continue
            n += 1
            msgs.append({"ts": r["ts"], "epoch": int(t), "dir": direction, "session": str(r["session"]),
                         "kind": str(r.get("kind") or ("relay" if direction == "out" else "msg")), "text": one_line(r.get("text"))})
        src[name] = "ok" if n else "empty"
    msgs.sort(key=lambda m: m["epoch"])
    return msgs, src


def resolve_target(to, names):
    """The tmux session a SendMessage `to` names (exact, tm-<to>, or name minus -NN); the raw value when none match."""
    if to in names:
        return to
    for n in names:
        if n == "tm-" + to or re.sub(r"-\d+$", "", n) in (to, "tm-" + to):
            return n
    return to


def dir_mtime(projects_dir, d):
    """Newest write time under a transcript project dir (main transcripts and subagent transcripts); 0 when none."""
    best = 0
    try:
        for e in os.scandir(os.path.join(projects_dir, d)):
            if e.is_file() and e.name.endswith(".jsonl"):
                best = max(best, e.stat().st_mtime)
            elif e.is_dir():
                for p in glob.glob(os.path.join(e.path, "subagents", "agent-*.jsonl")):
                    best = max(best, os.stat(p).st_mtime)
    except OSError:
        pass
    return best


def architect_state(last_write, last_msg, user_state, now):
    """ok when its transcript or a message changed within ACTIVITY_S; park only when sleeping and idle that long; else slow."""
    if max(last_write or 0, last_msg or 0) >= now - ACTIVITY_S:
        return "ok"
    return "park" if user_state == "sleeping" else "slow"


def map_state(raw, idle_min, tokens_1h, blocked, agents=(), messaged=False):
    if blocked:
        return "stop"
    # ar-Tf9: a session whose subagents are writing transcripts is working even when the main thread reads idle.
    live_ag = [a for a in agents if a.get("state") in ("ok", "slow")]
    if live_ag:
        return "ok" if any(a["state"] == "ok" for a in live_ag) else "slow"
    if raw is None:
        return "slow" if messaged else "park"
    if raw == "working":
        return "slow" if tokens_1h is not None and tokens_1h < SLOW_TOKENS_1H else "ok"
    return "slow" if messaged or (idle_min or 0) <= IDLE_PARK_MIN else "park"


STATUSES = ("working", "waiting", "paused", "inactive")
# The Architect's own poller is infrastructure, a helper and never a managed session; named as fleet_poll_cfg.py names it (#10571).
ARCHITECT = os.environ.get("ARCHITECT_SESSION") or "tm-architect"   # #13273: named for fleet_names, which leaves it out
POLLER = os.environ.get("ARCHITECT_POLL_SESSION") or f"{ARCHITECT}-poll"
PAUSED_DOC = ("parked", "refreshing")   # doc states meaning "deliberately held, session alive"
GONE_KEEP_S = 24 * 3600            # a session doc whose tmux session is gone stays listed (inactive) this long


def session_status(doc_state, alive, raw=None, agents_running=False):
    """One of STATUSES. inactive: no live tmux session, or its pane no longer runs Claude (raw "exited").
    paused: a live session the Architect or the owner parked or is refreshing (doc state). working: a live pane or subagent is running a tool.
    waiting: everything else alive (idle at the prompt, blocked, waiting on a decision or CI). Test: scripts/test_dashboard_status.py"""
    if not alive or raw == "exited":
        return "inactive"
    if doc_state in PAUSED_DOC:
        return "paused"
    if agents_running or raw == "working" or (raw is None and doc_state == "working"):
        return "working"
    return "waiting"


def _iso_epoch(v):
    try:
        return datetime.strptime(str(v)[:19], "%Y-%m-%dT%H:%M:%S").replace(tzinfo=timezone.utc).timestamp()
    except ValueError:
        return 0.0


def fleet_status(session_docs, goal_docs, tmux, live, now=None):
    """{"sessions": {name: {status, alive, managed}}, "count", "inactive"}. Managed = a live agent session (tmux_sessions; the poller is a `helper` instead), plus a
    session doc with no live tmux session that changed within GONE_KEEP_S (a session that just ended stays visible as inactive, then retires).
    With tmux unknown (None) or partial a name also counts as alive when the poller's live file reports it. goal_docs is unused and kept for callers.
    Test: scripts/test_dashboard_status.py"""
    now = time.time() if now is None else now
    live = live or {}
    docs = {d.get("name"): d for d in session_docs if isinstance(d, dict) and d.get("name")}
    names = set(docs) | set(live) | (tmux or set())
    out = {}
    for n in sorted(names):
        if n == POLLER:   # #14005: shown, so the rows equal `tmux ls`; never managed, so it has no control and no pane read
            if is_alive(n, tmux, live):
                out[n] = {"status": "waiting", "alive": True, "managed": False, "helper": True}
            continue
        alive = is_alive(n, tmux, live)
        doc = docs.get(n) or {}
        st = session_status(doc.get("state"), alive, (live.get(n) or {}).get("state"))
        if alive or (n in docs and now - _iso_epoch(doc.get("updated")) <= GONE_KEEP_S):
            out[n] = {"status": st, "alive": alive, "managed": True}
    return {"sessions": out, "count": len(out), "inactive": sum(1 for v in out.values() if v["status"] == "inactive")}


FACTORY_TASK = "Monitor boards for roadmap and bug/maintenance issues and address"   # the owner ruling 2026-10-24: the standing task of every factory session
FACTORY_DONE = ("done", "closed", "parked", "archived")
def factory_sessions(goal_docs):
    """Session names listed by a live goal of kind 'factory' (the dashboard store records factory this way, not by name)."""
    return {s for g in goal_docs or () if isinstance(g, dict) and g.get("kind") == "factory" and g.get("lifecycle") not in FACTORY_DONE
            for s in g.get("sessions") or () if isinstance(s, str)}


def session_tasks(name, item_docs, factory):
    """[{id, title, state}] for the pie: the session's task items (state open|blocked|done), plus the standing factory task
    (state 'factory') for a factory session. Withdrawn tasks (wont_do) are left out."""
    out = [{"id": "factory", "title": FACTORY_TASK, "state": "factory"}] if name in factory else []
    for i in item_docs:
        if not isinstance(i, dict) or i.get("kind") != "task" or i.get("session") != name or i.get("status") not in ("open", "done"):
            continue
        st = "done" if i["status"] == "done" else "blocked" if i.get("blocks_session") else "open"
        out.append({"id": str(i.get("id") or ""), "title": one_line(i.get("title"), 80), "state": st})
    return out




def pane_cwds(run=subprocess.run):
    """{tmux session: pane_current_path} from `list-panes -a` on every tmux server (ask_tmux); the active pane of the active window wins, else
    the first pane; a name on two servers keeps the first server's. {} when tmux cannot be asked. Read-only: list-panes changes nothing."""
    out = {}
    for paths in server_cwds(run)[0]:
        out = {**paths, **out}
    return out


def server_cwds(run=subprocess.run, shown=None):
    """([pane_cwds of each tmux server on its own], whether every server's answer was read), so one name on two servers keeps both
    directories (#14005). An answer with a row without a tab was not read. `shown`, when a dict, gets {server: pane_rows}, in the same order (#14244)."""
    asked = []
    texts = ask_tmux(["list-panes", "-a", "-F", "#{session_name}\t#{window_active}#{pane_active}\t#{pane_current_path}"], run, asked)
    if shown is not None:
        shown.update((w, pane_rows(t)) for w, t in zip(asked, texts))
    return [_active_paths(t or "") for t in texts], all(t is not None and all("\t" in line for line in t.splitlines()) for t in texts)


def _active_paths(text):
    """pane_cwds of one server's `list-panes` output."""
    out, active = {}, set()
    for line in text.splitlines():
        name, _, rest = line.partition("\t")
        flags, _, path = rest.partition("\t")
        if not name or not path:
            continue
        if name not in out or (flags == "11" and name not in active):
            out[name] = path
            if flags == "11":
                active.add(name)
    return out


def parse_worktrees(text):
    """Rows from `git worktree list --porcelain`: {path, head, branch, detached, bare, locked, prunable}.
    Blocks are separated by a blank line; `branch refs/heads/x` gives branch "x" (None when detached or bare); `locked` and
    `prunable` may carry a reason, which is dropped. A block without a `worktree <path>` line is skipped."""
    rows = []
    for block in re.split(r"\n\s*\n", text or ""):
        row = {"path": "", "head": "", "branch": None, "detached": False, "bare": False, "locked": False, "prunable": False}
        for line in block.splitlines():
            key, _, val = line.partition(" ")
            if key == "worktree":
                row["path"] = val
            elif key == "HEAD":
                row["head"] = val.strip()
            elif key == "branch":
                row["branch"] = val[len("refs/heads/"):] if val.startswith("refs/heads/") else val
            elif key in ("detached", "bare", "locked", "prunable"):
                row[key] = True
        if row["path"]:
            rows.append(row)
    return rows


_WT_LOGGED = set()   # (session, reason) already on stderr: the 15 s cache would repeat a standing failure forever


def _wt_log(name, reason):
    if (name, reason) not in _WT_LOGGED:
        _WT_LOGGED.add((name, reason))
        sys.stderr.write(f"dashboard: worktrees for {name}: {reason}\n")


def _list_worktrees(name, cwd, run, timeout=3):
    """Parsed worktrees of the repository holding `cwd`; [] for a cwd that is no directory or no git repo, and when git fails (logged once).
    Output is decoded with errors="replace": a non-UTF-8 path or branch name shows U+FFFD instead of raising."""
    if not cwd or not os.path.isdir(cwd):
        return []
    try:
        r = run(["git", "-C", cwd, "worktree", "list", "--porcelain"], capture_output=True, text=True, errors="replace",
                timeout=timeout, stdin=subprocess.DEVNULL)
    except (OSError, subprocess.SubprocessError) as e:
        _wt_log(name, f"git failed ({type(e).__name__})")
        return []
    if r.returncode != 0:
        if "not a git repository" not in (r.stderr or ""):
            _wt_log(name, f"git exited {r.returncode}: {(r.stderr or '').strip()[:200]}")
        return []
    return parse_worktrees(r.stdout)


def _inside(cwd, path):
    return cwd == path or cwd.startswith(path.rstrip(os.sep) + os.sep)


WT_BUDGET_S = 5.0   # total time one collect_worktrees may spend in git; each call gets min(3 s, what is left)


class Worktrees(dict):
    """collect_worktrees result, {session: rows}; `partial` is True when the time budget skipped a cwd, so a [] may mean "not collected"."""
    partial = False


def collect_worktrees(names, pane, recorded, run=subprocess.run, budget_s=WT_BUDGET_S, clock=time.monotonic):
    """{session: [row + short + current]} for `names`: the repository of its pane cwd (`pane`), else of its recorded project path (`recorded`).
    `short` is the 7-character HEAD; `current` marks the one worktree holding the session's cwd (the deepest, as worktrees nest).
    A session whose cwd is not a git repo, or where git fails, gets [] and never raises. Read-only: only `git worktree list` runs.
    One collection spends at most `budget_s` seconds in git: the deadline is checked between calls and a call's timeout is min(3, time left).
    A cwd reached after the budget is spent shows [] this round, one stderr line says so, and the result's `partial` is True."""
    memo, out = {}, Worktrees()
    deadline = clock() + budget_s
    for n in names:
        cwd = pane.get(n) or (recorded or {}).get(n)
        if not cwd:
            out[n] = []
            continue
        if cwd not in memo:
            left = deadline - clock()
            if left <= 0:
                _wt_log("all sessions", "time budget spent; later sessions show no worktrees this round")
                out.partial = True
                memo[cwd] = []
            else:
                memo[cwd] = _list_worktrees(n, cwd, run, min(3, left))
        real = os.path.realpath(cwd)
        rows = [dict(r, short=r["head"][:7], current=False) for r in memo[cwd]]
        hits = [r for r in rows if not r["bare"] and _inside(real, os.path.realpath(r["path"]))]
        if hits:
            max(hits, key=lambda r: len(os.path.realpath(r["path"])))["current"] = True
        out[n] = rows
    return out


# ---- the worktrees a session's own subagents created (#12663) ----
# Claude Code puts a subagent's worktree at <repo>/.claude/worktrees/agent-<agentId> and records the subagent at
# <claude config>/projects/<encoded cwd>/<claude session id>/subagents/agent-<agentId>.jsonl; the agent id joins the two.
# Gap: only ids in the events tail the caller passes are known, and a session with no event there shows no agent worktrees.
_AGENT_FILE = re.compile(r"^agent-([A-Za-z0-9]+)\.jsonl$")
_AGENT_CWD = re.compile(r"/\.claude/worktrees/agent-([A-Za-z0-9]+)(?:/|$)")


def _safe(part):
    return isinstance(part, str) and bool(part) and part not in (".", "..") and "/" not in part and "\x00" not in part


def session_sid_dirs(rows, names):
    """{tmux session: {(Claude session id, encoded transcript dir)}} for the sessions in `names`, from events.jsonl rows.
    Pre: rows are events.jsonl dicts. A row with a bad session id, a non-text cwd or a session outside `names` is skipped; a worktree cwd folds into its repo's dir.
    Test: tests/test_dashboard_former.py::TestEra::test_agent_worktrees_carry_their_session_and_era"""
    seen = {}
    for r in rows or []:
        s, sid, cwd = (r.get("tmux_session"), r.get("session_id"), r.get("cwd")) if isinstance(r, dict) else (None, None, None)
        if isinstance(s, str) and s in names and isinstance(cwd, str) and _safe(sid):
            seen.setdefault(s, set()).add((sid, fold_worktree(encode_cwd(cwd))))
    return seen


def session_agent_ids(projects_dir, rows, names, sid_of=None):
    """{tmux session: {agent id}} for the sessions in `names`. Pre: rows are events.jsonl dicts; an id is the text after `agent-`.
    sid_of, when a dict, is filled with {(tmux session, agent id): Claude session id or None}: the subagents dir is authoritative, else the event row's id.
    Test: tests/test_dashboard_former.py::TestEra::test_agent_worktrees_carry_their_session_and_era"""
    out = {n: set() for n in names}
    sid_of = {} if sid_of is None else sid_of
    for r in rows or []:
        s, cwd = (r.get("tmux_session"), r.get("cwd")) if isinstance(r, dict) else (None, None)
        m = _AGENT_CWD.search(cwd) if isinstance(s, str) and s in out and isinstance(cwd, str) else None
        if m:
            out[s].add(m.group(1))   # the subagent's own hook event: its cwd is the worktree it created
            sid_of.setdefault((s, m.group(1)), r.get("session_id") if _safe(r.get("session_id")) else None)
    for s, pairs in session_sid_dirs(rows, out).items():
        for sid, d in pairs:
            try:
                for e in os.scandir(os.path.join(projects_dir, d, sid, "subagents")):
                    m = _AGENT_FILE.match(e.name)
                    if m:
                        out[s].add(m.group(1))
                        sid_of[(s, m.group(1))] = sid
            except OSError:
                continue   # no subagents dir: the session spawned none
    return out


def agent_worktrees(rows, ids):
    """The rows (current one excluded: it is the session's own line) whose directory is agent-<id> for an id in `ids`, sorted by path."""
    hit = []
    for r in rows or []:
        m = re.match(r"^agent-([A-Za-z0-9]+)$", os.path.basename((r.get("path") or "").rstrip(os.sep)))
        if m and m.group(1) in ids and not r.get("current") and not r.get("bare"):
            hit.append(r)
    return sorted(hit, key=lambda r: r["path"])


# ---- agent worktrees whose session is no longer a shown row (#12663) ----
# Why: a row lists only its own subagents' worktrees; those left by a tmux session that is not running or not shown matched no row.
# What: earlier_agent_worktrees lists them per repository of the shown sessions, for worktrees that are or were attached to a Claude
# session: an events row names the owner (tmux name, Claude session id, that id's last event time), else agent-<id>.jsonl exists under
# <projects>/<encoded repo>/*/subagents/ (session id and file mtime, tmux unknown). No git call; bounded by SID_SCANS, DIR_SCANS and
# EARLIER_ROWS. A failure (unreadable dir, missing subagents dir, bad mtime, non-UTF-8 name) gives fewer rows or a null time and one
# deduped stderr line; nothing raises.
# Test: tests/test_dashboard_earlier_worktrees.py
EARLIER_ROWS = 200   # worktrees served in all
SID_SCANS = 200      # (Claude session id, dir) subagents dirs listed from events rows
DIR_SCANS = 300      # newest session dirs listed per repository in the projects fallback
_WT_DIR = re.compile(r"^agent-([A-Za-z0-9]+)$")
_scandir, _stat = os.scandir, os.stat   # seams for the failure-arm tests
_WHO = "earlier agent worktrees"


def _ok_name(name):
    """True for a name that is valid UTF-8 text (a surrogate-escaped byte from the filesystem is not) and safe as a path part."""
    if not isinstance(name, str):   # #12663: an events row's session_id may be missing or not text
        return False
    try:
        name.encode("utf-8")
    except UnicodeEncodeError:
        _wt_log(_WHO, "a non-UTF-8 directory name was skipped")
        return False
    return _safe(name)


def _mtime(path):
    """Finite positive mtime as int, or None (logged once) when the file cannot be read or the time is not a usable number."""
    try:
        m = _stat(path).st_mtime
        if not isinstance(m, (int, float)) or not math.isfinite(m) or m <= 0:
            raise ValueError(m)
        return int(m)
    except (OSError, ValueError, OverflowError):
        _wt_log(_WHO, "a subagent file has no usable modification time")
        return None


def _agent_files(dirpath, quiet_missing=False):
    """{agent id: file path} under one subagents dir; {} (logged once) when it cannot be listed.
    quiet_missing: an absent dir is silent (an events row names a session that may have spawned no agent); other errors still log."""
    out = {}
    try:
        with _scandir(dirpath) as it:
            for e in it:
                m = _AGENT_FILE.match(e.name)
                if m:
                    out[m.group(1)] = os.path.join(dirpath, e.name)
    except FileNotFoundError:
        if not quiet_missing:
            _wt_log(_WHO, "a session directory has no readable subagents directory")
    except OSError:
        _wt_log(_WHO, "a session directory has no readable subagents directory")
    return out


class _Events:
    """What the events rows say: last event per Claude session id, and owners found by event cwd or by subagents dir."""

    def __init__(self, projects_dir, rows, wanted):
        self.last, self.owner = {}, {}   # sid -> (epoch|None, tmux); agent id -> (sid, tmux)
        pairs = {}
        for r in rows or []:
            if not isinstance(r, dict):
                continue
            s, sid, cwd, t = r.get("tmux_session"), r.get("session_id"), r.get("cwd"), _iso(r.get("ts"))
            if not isinstance(s, str) or not isinstance(cwd, str) or not _ok_name(sid):
                continue
            m = _AGENT_CWD.search(cwd)
            if m and m.group(1) in wanted:
                self.owner.setdefault(m.group(1), (sid, s))
            if sid not in self.last or (t or 0) >= (self.last[sid][0] or 0):
                self.last[sid] = (int(t) if t else None, s)
            pairs[(sid, fold_worktree(encode_cwd(cwd)))] = self.last[sid][0] or 0
        for (sid, d), _ in sorted(pairs.items(), key=lambda kv: -kv[1])[:SID_SCANS]:
            if wanted <= set(self.owner):
                break
            for aid in _agent_files(os.path.join(projects_dir, d, sid, "subagents"), quiet_missing=True):
                if aid in wanted:
                    self.owner.setdefault(aid, (sid, self.last[sid][1]))


def _dir_scan(projects_dir, repo_path, wanted):
    """{agent id: (sid, mtime)} for `wanted` ids found under <projects>/<encoded repo>/*/subagents/, newest session dirs first."""
    base, found, dirs = os.path.join(projects_dir, encode_cwd(repo_path)), {}, []
    try:
        with _scandir(base) as it:
            for e in it:
                if e.is_dir() and _ok_name(e.name):
                    dirs.append((e.stat().st_mtime, e.name))
    except OSError:
        if os.path.isdir(projects_dir):
            _wt_log(_WHO, "a projects directory for a repository cannot be listed")
        return found
    for _, sid in sorted(dirs, reverse=True)[:DIR_SCANS]:
        for aid, p in _agent_files(os.path.join(base, sid, "subagents")).items():
            if aid in wanted and aid not in found:
                found[aid] = (sid, _mtime(p))
        if wanted <= set(found):
            break
    return found


def earlier_agent_worktrees(projects_dir, ev_rows, sessions):
    """[{repo, worktrees: [{path, branch, short, detached, locked, tmux_session, session_id, last_event, last_event_from}]}], repos by path.
    Pre: `sessions` are build()'s session dicts (their `worktrees` rows carry `current`, `agent_worktrees` the listed agent rows).
    Post: no path that a session row shows (own line or Agent worktrees) is returned, nor a non-agent worktree, a prunable one (git lists it,
    the directory is gone) or one with no known owner;
    last_event is epoch seconds or None; last_event_from is "events", "subagent_file" or None; tmux_session is None when unknown.
    Test: test_a_former_sessions_agent_worktrees_are_listed_with_owner_and_time, test_no_event_row_falls_back_to_the_subagent_file"""
    shown, repos = set(), {}
    for s in sessions or []:
        rows = s.get("worktrees") or []
        shown.update(r["path"] for r in rows if r.get("current"))
        shown.update(r["path"] for r in s.get("agent_worktrees") or [])
        if rows:
            repos.setdefault(rows[0]["path"], rows)
    cand = {}   # repo -> [(id, row)]
    for key, rows in repos.items():
        hit = [(m.group(1), r) for r in rows for m in [_WT_DIR.match(os.path.basename((r.get("path") or "").rstrip(os.sep)))]
               if m and not r.get("bare") and not r.get("prunable") and r["path"] not in shown]
        if hit:
            cand[key] = hit
    if not cand:
        return []
    ev = _Events(projects_dir, ev_rows, {i for hit in cand.values() for i, _ in hit})
    out = []
    for key in sorted(cand):
        rows, hit = repos[key], cand[key]
        todo = {i for i, _ in hit if i not in ev.owner}
        base = next((r["path"] for r in rows if not r.get("bare")), key)
        files = _dir_scan(projects_dir, base, todo) if todo else {}
        items = []
        for aid, r in hit:
            tmux = sid = when = src = None
            if aid in ev.owner:
                sid, tmux = ev.owner[aid]
            elif aid in files:
                sid, when = files[aid]
                src = "subagent_file" if when else None
            else:
                continue   # attached to no session: not listed
            if sid in ev.last:
                when, tmux = ev.last[sid][0], ev.last[sid][1]
                src = "events" if when else src
            items.append({"path": r["path"], "branch": r.get("branch"), "short": r.get("short") or (r.get("head") or "")[:7],
                          "detached": bool(r.get("detached")), "locked": bool(r.get("locked")), "tmux_session": tmux, "session_id": sid,
                          "last_event": when, "last_event_from": src if when else None})
        if items:
            items.sort(key=lambda w: (-(w["last_event"] or 0), w["path"]))
            out.append({"repo": key, "worktrees": items})
    left = EARLIER_ROWS
    for g in out:
        g["worktrees"] = g["worktrees"][:left]
        left -= len(g["worktrees"])
    return [g for g in out if g["worktrees"]]


# ---- worktree sizes for the Worktrees view's bars ----
# The bytes come from the tm daemon's cached `disk_survey` (its shared DirSizeIndex), over tm's socket. The dashboard
# never walks a directory or runs `du`. One read measured 4.9 ms (median of 5), so the {path: bytes} map is refreshed
# lazily, on a request, once it is older than SIZE_TTL_S; no thread.
SIZE_TTL_S = 300.0
SIZE_TIMEOUT_S = 2.0
SIZE_MAX_FRAME = 16 << 20   # the whole-fleet survey is ~1.3 MB on a 1,600-worktree host
_sizes = {"at": None, "map": {}}


def _survey_reply(path=None, timeout=SIZE_TIMEOUT_S, clock=time.monotonic):
    """The raw reply to one `disk_survey` tools/call over tm's socket (mpm.mcp.dispatch). Raises OSError or ValueError.
    `timeout` is ONE deadline over connect, send and every recv; budget_seconds 1 asks for the daemon's cached pass."""
    import fleet_poll_deps   # lazy: tm's socket path, derived as tm does
    import socket
    end = clock() + timeout

    def left():   # the socket timeout for the next step: what is left of the one deadline
        if clock() >= end:
            raise TimeoutError("disk_survey read passed its deadline")
        return end - clock()
    call = {"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "disk_survey", "arguments": {"budget_seconds": 1}}}
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
        s.settimeout(left())
        s.connect(path or fleet_poll_deps.socket_path())
        s.settimeout(left())
        s.sendall((json.dumps({"jsonrpc": "2.0", "id": 1, "method": "mpm.mcp.dispatch", "params": call}) + "\n").encode())
        s.shutdown(socket.SHUT_WR)
        buf = bytearray()
        while not buf.endswith(b"\n"):
            s.settimeout(left())
            chunk = s.recv(1 << 20)
            if not chunk:
                break
            buf += chunk
            if len(buf) > SIZE_MAX_FRAME:
                raise ValueError("reply over the frame cap")
    return bytes(buf)


def survey_sizes(raw):
    """{worktree path: bytes} from one mpm.mcp.dispatch reply; a row with no measured byte count is left out.
    An RPC error, a tool error or any other shape raises (KeyError, TypeError, ValueError, ...), never an empty map.
    A reply other than `partial: false` with `freshness` live or cached raises too: a cut-short map is never shown as complete.
    Test: tests/test_dashboard_worktrees.py::TestSizes"""
    res = json.loads(raw)["result"]["result"]   # the socket's JSON-RPC result is the whole MCP response
    if res.get("isError"):
        raise ValueError("disk_survey answered with a tool error")
    survey = json.loads(res["content"][0]["text"])
    if survey.get("freshness") not in ("live", "cached") or survey.get("partial") is not False:
        raise ValueError("disk_survey answered with no complete pass")
    out = {}
    for p in survey["root"]["projects"] or []:
        for w in p.get("worktrees") or []:
            b, path = w.get("bytes"), w.get("path")
            if isinstance(b, int) and not isinstance(b, bool) and b >= 0 and isinstance(path, str) and path:
                out[path] = b
    return out


def worktree_sizes(fetch=None, clock=time.monotonic, ttl=SIZE_TTL_S):
    """The cached {path: bytes} map, re-read when older than `ttl`. Any failure gives {} (rows without bars) and one stderr line.
    A failed read waits out the same `ttl` before the next try, so a down daemon costs one socket dial per 5 minutes.
    Test: tests/test_dashboard_worktrees.py::TestSizes"""
    now = clock()
    if _sizes["at"] is not None and now - _sizes["at"] < ttl:
        return _sizes["map"]
    _sizes["at"] = now
    try:
        _sizes["map"] = (fetch or (lambda: survey_sizes(_survey_reply())))()
    except Exception as e:  # noqa: BLE001 - a size failure must never break the view
        _wt_log("the size bars", f"disk survey unavailable ({type(e).__name__}); rows show no size")
        _sizes["map"] = {}
    return _sizes["map"]


def attach_sizes(snap, sizes):
    """`snap` with `bytes` set on every worktree row whose exact path `sizes` holds; other rows get no `bytes` (never a guess).
    Rows are copied, never mutated, so cached lists are not changed. Test: tests/test_dashboard_worktrees.py::TestSizes"""
    if not sizes:
        return snap

    def sized(rows):
        return [dict(r, bytes=sizes[r["path"]]) if isinstance(r, dict) and isinstance(r.get("path"), str) and r["path"] in sizes else r
                for r in rows or []]
    for s in snap.get("sessions") or []:
        s["worktrees"], s["agent_worktrees"] = sized(s.get("worktrees")), sized(s.get("agent_worktrees"))
    for g in (snap.get("earlier_agent_worktrees") or []) + (snap.get("former_sessions") or []):
        g["worktrees"] = sized(g.get("worktrees"))
    return snap
