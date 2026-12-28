"""dashboard_harness_base.py: the Live view's window constants and bounded-read helpers (split from
dashboard_harness.py, #10571; bodies moved verbatim).

Why: dashboard_harness.py and dashboard_fleet.py both read transcripts and inbox files through the same bounded
helpers; one module keeps them in one place and keeps both files under the 500-SLOC cap.
What: WINDOW_S, ACTIVITY_S, IDLE_PARK_MIN, SLOW_TOKENS_1H, TEXT_MAX, TAIL_BYTES; _iso, one_line, tail_lines,
tail_json and read_json; file_loc (moved here for #13273); encode_cwd and fold_worktree (moved here for #12663); CACHE_TTL_S and HarnessCache (moved here for #10698); is_agent_pane and tmux_sessions (#14005: which sessions are an agent's); ask_tmux, TmuxSessions and is_alive (#13273: every tmux server, found as fleet_poll_io.list_panes finds them). dashboard_harness.py re-exports the names it uses.
Test: tests/test_dashboard_harness.py, tests/test_dashboard_concurrency.py, tests/test_dashboard_worktrees.py
"""
import importlib.util
import json
import os
import re
import subprocess
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime, timezone


def _load_poller_module(name):
    # By path, as dashboard_pane_tail.py loads fleet-poll.py: a copy of our own, so bind() below never steers a loaded poller.
    spec = importlib.util.spec_from_file_location(name + "_for_dashboard", os.path.join(os.path.dirname(os.path.abspath(__file__)), name + ".py"))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


fleet_poll_io = _load_poller_module("fleet_poll_io")
fleet_poll_io.bind(_load_poller_module("fleet_poll_cfg"))   # workspace_servers reads WORKSPACE_PREFIX from it

_SECRET = re.compile(r"(?i)(secret|token|password|passwd|api[_-]?key|bearer)\s*[:=]\s*\S+")
WINDOW_S = 30 * 60
ACTIVITY_S = 10 * 60               # a message or Architect transcript write this recent means the node is active (not park)
IDLE_PARK_MIN = 15
SLOW_TOKENS_1H = 20000
TEXT_MAX = 160
TAIL_BYTES = 256 * 1024
CACHE_TTL_S = 15.0   # was 4.0: each rebuild walks the transcript trees and holds the GIL (50-64% CPU with Live open); the page polls every 15 s
TMUX_TIMEOUT_S = 3.0   # one ask_tmux, however many servers it asks
TMUX_GONE = ("no server running", "No such file or directory")   # tmux's stderr when no server is behind the socket


class TmuxSessions(set):
    """Live tmux session names; `partial` is True when some server could not be read, so a missing name may still be live (#13273).
    `created` maps a name to its session's creation time, 0 when tmux gave none (#14005). `servers` maps it to the servers that list it, as ask_tmux names them.
    `programs` is {server: pane_rows of its programs}, {} when they were not asked: it also holds names no session list gave (#14244)."""
    partial = False

    def __init__(self, names=()):
        super().__init__(names)
        self.created = {}
        self.servers = {}   # #14244: one name on two servers is two sessions
        self.programs = {}


def ask_tmux(args, run, asked=None):
    """Why: a PM may run on the default tmux server or on a `tm-ws-*` workspace server (#13273).
    What: one entry per server, the default first: its stdout, "" when the server is gone, None when it could not be read. The servers are
    those of fleet_poll_io.list_panes: TMUX_SOCKET pins one, else the default and every workspace server. They are asked at the same time
    under one deadline of TMUX_TIMEOUT_S, so stuck servers do not add up. Read-only: callers pass list-* commands. `-u`: without a UTF-8
    locale (a LaunchAgent has none) tmux prints `_` for every tab, so a caller that splits at tabs also counts a row without one as unread.
    `asked`, when a list, gets the name of the server behind each entry; an entry past its end is a server that was not asked (#14244).
    Test: tests/test_dashboard_worktrees.py::TestEveryTmuxServer, tests/test_tmux_without_locale.py"""
    deadline = time.monotonic() + TMUX_TIMEOUT_S
    pinned = os.environ.get("TMUX_SOCKET", "")
    unread, servers = [], [["-S", pinned]] if pinned else [[]]
    if not pinned:
        try:
            servers += [["-L", n] for n in fleet_poll_io.workspace_servers(fleet_poll_io.socket_dir(), unread)]
        except OSError as e:
            unread.append(str(e))   # the socket directory itself cannot be listed
    if asked is not None:
        asked += [" ".join(where) for where in servers]

    def ask(where):
        try:
            r = run(["tmux", "-u", *where, *args], capture_output=True, text=True, errors="replace", timeout=max(0.1, deadline - time.monotonic()))
        except (OSError, subprocess.SubprocessError):
            return None
        if r.returncode != 0:
            return "" if any(g in (r.stderr or "") for g in TMUX_GONE) else None
        return r.stdout
    with ThreadPoolExecutor(len(servers)) as pool:
        return list(pool.map(ask, servers)) + [None] * len(unread)


def pane_rows(text):
    """{session: [the rest of each of its rows]} of one server's `list-panes` output; a row without a tab names no session (#14244)."""
    out = {}
    for name, tab, rest in (line.partition("\t") for line in (text or "").splitlines()):
        if name and tab:
            out.setdefault(name, []).append(rest)
    return out


# #14005: the programs whose pane is an agent's: tm's own names and any `claude*` (as is_claude_command in the tm daemon), codex, tcode,
# and a bare version number, the process name Claude Code's native build gives itself.
AGENT_COMMAND = re.compile(r"claude|^(tm|trusty-mpm|tcode|codex)$|^\d+\.\d+\.\d+", re.I)


def is_agent_pane(session, command):
    """The rule for a live agent session (#14005): a tmux session is one when tm made it (its name starts with `tm-`), or when one of its
    panes runs an agent program (AGENT_COMMAND) in the foreground. A pane at a plain shell, an editor or any other program is none.
    Test: tests/test_dashboard_agent_sessions.py"""
    return session.startswith("tm-") or bool(AGENT_COMMAND.search((command or "").strip()))


def tmux_sessions(run=subprocess.run):
    """TmuxSessions: the live agent sessions (is_agent_pane) of every tmux server (ask_tmux), `partial` when one could not be read, `created`
    their creation times; None when no server could be read. A server that is gone counts as read and empty.
    The panes are listed only when a name without `tm-` is there to decide."""
    asked = []
    texts = ask_tmux(["list-sessions", "-F", "#{session_created} #{session_name}"], run, asked)
    if all(t is None for t in texts):
        return None
    created, servers, programs = {}, {}, {}
    for server, line in ((w, line) for w, t in zip(asked, texts) for line in (t or "").splitlines()):
        at, name = re.match(r"(?:(\d{9,}) )?(.*)", line.strip()).groups()
        if name:   # one name on two servers: the newer session's time
            created[name] = max(created.get(name, 0), int(at or 0))
            servers.setdefault(name, set()).add(server)
    out = TmuxSessions(n for n in created if is_agent_pane(n, ""))
    if len(out) < len(created):
        where = []
        panes = ask_tmux(["list-panes", "-a", "-F", "#{session_name}\t#{pane_current_command}"], run, where)
        programs = {w: pane_rows(t) for w, t in zip(where, panes)}
        rows = [line.partition("\t") for t in panes for line in (t or "").splitlines()]
        out.update(n for n, _, cmd in rows if n in created and is_agent_pane(n, cmd))
        texts = texts + panes + [None for _, tab, _ in rows if not tab]
    out.partial, out.created, out.servers, out.programs = None in texts, created, servers, programs
    return out


def is_alive(name, tmux, live):
    """True when tmux lists `name`; where tmux is unknown (None) or partial, also when the poller's live file reports it."""
    return name in (tmux or ()) or ((tmux is None or getattr(tmux, "partial", False)) and name in (live or {}))


def encode_cwd(cwd):
    """Claude's transcript directory name for a cwd (every non-alphanumeric byte becomes "-")."""
    return re.sub(r"[^A-Za-z0-9-]", "-", cwd or "")


def fold_worktree(dirname):
    """A worktree cwd's transcript dir folds into its repo's dir."""
    return dirname.split("--claude-worktrees-")[0]


def _iso(ts):
    try:
        return datetime.strptime(ts[:19], "%Y-%m-%dT%H:%M:%S").replace(tzinfo=timezone.utc).timestamp()
    except (ValueError, TypeError):
        return None


def one_line(text, n=TEXT_MAX):
    s = _SECRET.sub(lambda m: m.group(1) + "=[redacted]", " ".join(str(text or "").split()))
    return s if len(s) <= n else s[: n - 1] + "…"


def tail_lines(path, nbytes=TAIL_BYTES):
    """Last nbytes of a file as complete lines; [] when absent. Bounded read."""
    try:
        with open(path, "rb") as f:
            f.seek(0, os.SEEK_END)
            size = f.tell()
            f.seek(max(0, size - nbytes))
            data = f.read()
    except OSError:
        return None
    lines = data.decode("utf-8", "replace").splitlines()
    return lines[1:] if size > nbytes else lines


def tail_json(path, nbytes=TAIL_BYTES):
    """Parsed JSON-object lines from the tail; None when the file is absent."""
    lines = tail_lines(path, nbytes)
    if lines is None:
        return None
    out = []
    for ln in lines:
        try:
            r = json.loads(ln)
        except ValueError:
            continue
        if isinstance(r, dict):
            out.append(r)
    return out


def read_json(path):
    try:
        with open(path, encoding="utf-8") as f:
            r = json.load(f)
        return r if isinstance(r, dict) else None
    except (OSError, ValueError):
        return None


_loc_cache = {}   # path -> ((mtime_ns, size), loc)


def file_loc(path):
    """Physical line count of the file's current contents (blank and comment lines included), cached by mtime+size.
    Empty file -> 0; missing, unreadable or binary (NUL byte) -> None (the UI shows an em dash, never a fake 0)."""
    try:
        st = os.stat(path)
        if not os.path.isfile(path):
            return None
        key = (st.st_mtime_ns, st.st_size)
        hit = _loc_cache.get(path)
        if hit and hit[0] == key:
            return hit[1]
        n, last = 0, b"\n"
        with open(path, "rb") as fh:
            for chunk in iter(lambda: fh.read(1 << 20), b""):
                if b"\0" in chunk:
                    n = None
                    break
                n += chunk.count(b"\n")
                last = chunk[-1:]
        if n is not None and last != b"\n":
            n += 1
    except OSError:
        return None
    if len(_loc_cache) > 4096:
        _loc_cache.clear()
    _loc_cache[path] = (key, n)
    return n


class HarnessCache:
    """Serve one build() result for CACHE_TTL_S so concurrent pages and polls share one scan; a failed build's error is shared for CACHE_TTL_S.
    swr=True (stale-while-revalidate): once a value exists, an expired get() returns it at once and rebuilds on one background
    thread, so a slow build under host load never holds a request (Live "timed out"). The first get() still builds inline."""

    def __init__(self, ttl=CACHE_TTL_S, clock=time.time, swr=False):
        self.ttl, self.clock, self.swr, self._at, self._val, self._err = ttl, clock, swr, 0.0, None, None
        self._lock = threading.Lock()   # #10161: concurrent requests share one build() instead of racing two
        self._refreshing = False

    def _refresh(self, fn):
        try:
            val = fn()
            with self._lock:
                self._val, self._at = val, self.clock()
        except Exception as e:  # noqa: BLE001 - keep serving the stale value; the next expired get() retries
            import sys
            sys.stderr.write(f"harness refresh failed: {e!r}\n")
        finally:
            with self._lock:
                self._refreshing = False

    def get(self, fn):
        with self._lock:
            t = self.clock()
            if self.swr and self._val is not None:
                if t - self._at >= self.ttl and not self._refreshing:
                    self._refreshing = True
                    threading.Thread(target=self._refresh, args=(fn,), daemon=True).start()
                return self._val
            if self._val is None or t - self._at >= self.ttl:
                if self._err and t - self._err[1] < self.ttl:
                    raise self._err[0]   # #10698: requests queued behind a failed build share its error, not N re-runs
                try:
                    self._val, self._at, self._err = fn(), t, None
                except Exception as e:
                    self._err = (e, self.clock())
                    raise
            return self._val
