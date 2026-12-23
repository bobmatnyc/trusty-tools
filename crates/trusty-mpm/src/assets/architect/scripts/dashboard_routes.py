"""dashboard_routes.py: the dashboard routes added after the D3b split, one function per route (#10571).

Why: dashboard_http.py holds the request plumbing, the guard and the read-only views; the routes the prototype added
since (online doc edits, attachments, the Fleet and Projects views, the shared design tokens, the CLI Profiles view)
would take it past the 500-SLOC cap, so they live here and take the handler as their first argument.
What: `doc_put` (PUT /doc/<project>/<rel>, architect mode, same-origin, base_sha256 compare-and-swap, atomic replace,
one content-free line per save in <inbox>/doc-edits.jsonl); `attach` (POST /api/attach/<item id>?name=<file> stores an
Intent Ledger attachment, GET /api/attach/<item id>/<stored name> serves it sandboxed; dashboard_attach.py); `fleet`
(GET /api/fleet: count plus working|waiting|paused|inactive per managed session); `projects` (GET /api/projects;
dashboard_projects.py, with the watch state from the watch_changes docs); `key_names` (GET /api/projects/key-names[?refresh=1]:
the Secrets list by owner/project, key names only; dashboard_keynames.py, #10350); `cli_profiles` (GET /api/cli-profiles, only when the optional cli_profiles module is present,
else 404); `pane` (GET /api/pane?session=<tm-name>&lines=<n>: a managed session's masked pane tail, #11065 phase 3);
`static` (GET /static/<name>, the fixed STATIC_FILES names only). Every function returns the handler's
_send/_err result. Standard library only.
Test: tests/test_dashboard_doc.py, tests/test_dashboard_attach.py, tests/test_dashboard_routes.py,
tests/test_dashboard_pane_route.py, tests/test_dashboard_keynames.py
"""
import hashlib
import json
import os
import stat
import sys
import tempfile
import threading
from datetime import datetime, timezone
from urllib.parse import parse_qs, unquote

import dashboard_attach
import dashboard_docs as docs
import dashboard_harness
import dashboard_page as page
import dashboard_pane_tail
import dashboard_store as ds

try:
    import cli_profiles as cli_profiles_mod  # the CLI Profiles view; optional, not shipped yet (#10571)
except ImportError:
    cli_profiles_mod = None

_DOC_PUT_LOCK = threading.Lock()


def _architect_get(h):
    """True when the request was refused (the 404/405 is sent); False when it may proceed (architect mode, GET/HEAD).

    #11065: h._err returns None, so a "None means proceed" contract let a refused request run its route as well.
    """
    if h.server.config.get("mode") != "architect":
        h._err(404, "not_found", "no such path")
        return True
    if h.command not in ("GET", "HEAD"):
        h._err(405, "method_not_allowed", "GET only")
        return True
    return False


def doc_put(h, raw_path, origin_allowed, digits):
    """PUT /doc/<project>/<rel> {text, base_sha256}: overwrite an existing .md the reader can open. Architect mode only
    (404 otherwise). Needs a same-origin Origin header, the same path rules as GET, text up to MAX_EDIT bytes, and
    base_sha256 equal to the file's current hash (409 with the current hash otherwise). Atomic: temp file in the same
    dir, mode kept, os.replace. No create, rename or delete. The edit only writes the file; the owning PM commits it."""
    if h.server.config.get("mode") != "architect":
        return h._err(404, "not_found", "no such path")
    origin = h.headers.get("Origin")
    if origin is None or not origin_allowed(origin, h.server.server_address[1], getattr(h.server, "tailnet_names", frozenset())):
        return h._err(403, "permission_denied", "same-origin Origin required")
    segs = [unquote(x) for x in raw_path.split("/")[2:]]
    real = docs.resolve_doc(h.server.projects(), segs[0], segs[1:]) if segs else None
    if real is None or os.sep + ".git" + os.sep in real + os.sep:
        return h._err(404, "not_found", "no such document")
    raw = (h.headers.get("Content-Length") or "").strip()
    if not digits.fullmatch(raw):
        return h._err(400, "bad_request", "bad Content-Length")
    if int(raw) > 4 * docs.MAX_EDIT:   # JSON escaping can inflate the text; the exact byte limit is checked below
        return h._err(413, "too_large", "request body too large")
    try:
        obj = json.loads(h.rfile.read(int(raw)) or b"{}")
    except ValueError:
        return h._err(400, "bad_request", "request body is not valid JSON")
    text, base = (obj.get("text"), obj.get("base_sha256")) if isinstance(obj, dict) else (None, None)
    if not isinstance(text, str) or not isinstance(base, str) or not base:
        return h._err(400, "bad_request", "body needs text and base_sha256 strings")
    data = text.encode("utf-8")
    if len(data) > docs.MAX_EDIT:
        return h._err(413, "too_large", "document over 1 MB")
    with _DOC_PUT_LOCK:
        with open(real, "rb") as f:
            cur = hashlib.sha256(f.read()).hexdigest()
        if cur != base:
            return h._send(409, {"error": "document changed on disk", "code": "conflict", "sha256": cur})
        _replace(real, data)
    new = hashlib.sha256(data).hexdigest()
    try:
        os.makedirs(h.server.inbox, exist_ok=True)
        with open(os.path.join(h.server.inbox, "doc-edits.jsonl"), "a", encoding="utf-8") as f:
            f.write(json.dumps({"ts": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"), "project": segs[0], "rel": "/".join(segs[1:]),
                                "old_sha256": cur, "new_sha256": new, "bytes": len(data)}) + "\n")
    except OSError as e:
        sys.stderr.write(f"doc-edits log write failed: {e!r}\n")
    return h._send(200, {"ok": True, "sha256": new, "bytes": len(data)})


def _replace(real, data):
    """Write `data` over `real` atomically: a temp file in the same dir, the file's mode kept, os.replace."""
    mode = stat.S_IMODE(os.stat(real).st_mode)
    fd, tmp = tempfile.mkstemp(prefix=".doc-edit-", dir=os.path.dirname(real))
    try:
        with os.fdopen(fd, "wb") as f:
            f.write(data)
            f.flush()
            os.fsync(f.fileno())
        os.chmod(tmp, mode)
        os.replace(tmp, real)
    except BaseException:
        try:
            os.unlink(tmp)
        except OSError:
            pass
        raise


def attach(h, rest, q, digits):
    """POST /api/attach/<item id>?name=<file>: raw body, stored as an IL attachment and recorded on the item;
    GET /api/attach/<item id>/<stored name>: a recorded file, read-only, sandboxed (dashboard_attach.py)."""
    if h.command in ("GET", "HEAD") and len(rest) == 2:
        data, ctype, inline = dashboard_attach.serve_file(h.server.store, rest[0], unquote(rest[1]))
        h._csp = "default-src 'none'; sandbox"
        h._extra = None if inline else {"Content-Disposition": 'attachment; filename="%s"' % unquote(rest[1])}
        return h._send(200, data, ctype if inline else "application/octet-stream", cache="private, max-age=60")
    if h.command != "POST" or len(rest) != 1:
        return h._err(405, "method_not_allowed", "POST /api/attach/<item id>?name=<file>")
    raw = (h.headers.get("Content-Length") or "").strip()
    if not digits.fullmatch(raw):
        raise ds.StoreError("bad Content-Length")
    n = int(raw)
    if n > dashboard_attach.max_bytes():   # refuse before reading; the connection closes with the response
        return h._err(413, "too_large", f"file is {n} bytes; the limit is {dashboard_attach.max_bytes()}")
    name = (q.get("name") or [""])[0]
    root = h.server.store.root if h.server.config.get("mode") == "session" else None
    return h._send(201, dashboard_attach.handle_upload(h.server.store, rest[0], name, h.rfile, n, h.server.il_schedule,
                                                       h.server.architect_il, root, actor=h._actor()))


def _fleet_snapshot(sv):
    """The /api/fleet body, from sv.fleet_cache (~15 s); /api/pane reads its managed set from the same build (#11180)."""
    def build():
        live = dashboard_harness.read_json(os.path.join(sv.inbox, "dashboard-live.json"))
        return dashboard_harness.fleet_status([d["data"] for d in sv.store.list_docs("sessions")],
                                              [d["data"] for d in sv.store.list_docs("goals")],
                                              dashboard_harness.tmux_sessions(), live)
    return sv.fleet_cache.get(build)


def fleet(h):
    """GET /api/fleet: {sessions: {name: {status, alive, managed}}, count, inactive}; architect mode only, cached ~15 s."""
    if _architect_get(h):
        return None
    return h._send(200, _fleet_snapshot(h.server))


def projects(h):
    """GET /api/projects: registry projects with sessions, stack, config, custom agents and watch state; architect mode only."""
    if _architect_get(h):
        return None
    sess_ids = {d["data"].get("name"): d["id"] for d in h.server.store.list_docs("sessions")
                if isinstance(d["data"], dict) and d["data"].get("name")}   # the row id is the doc id, not a data field
    # #10896: the Watch / Unwatch requests, read per request so a just-queued one shows at once
    return h._send(200, h.server.projects_view.get(sess_ids, h.server.store.list_docs("watch_changes")))


def _same_origin(h):
    """True when the browser says the request came from this page (#10350): Sec-Fetch-Site same-origin, or an allowed Origin."""
    if (h.headers.get("Sec-Fetch-Site") or "").lower() == "same-origin":
        return True
    origin = h.headers.get("Origin")
    if not origin:
        return False
    from dashboard_http import origin_allowed   # deferred: dashboard_http imports this module
    return origin_allowed(origin, h.server.server_address[1], getattr(h.server, "tailnet_names", frozenset()))


def key_names(h, url):
    """GET /api/projects/key-names[?refresh=1]: secret key names by owner/project, never a value; architect mode only.

    #10350: the view runs `tm secrets list` per registered project and keeps only key-name lines (dashboard_keynames).
    A refresh skips the cache and runs tm again, so only a same-origin request may ask for one: Sec-Fetch-Site
    same-origin, or an Origin the write guard admits. Any other request (a cross-site no-cors GET) gets the cache."""
    if _architect_get(h):
        return None
    refresh = (parse_qs(url.query).get("refresh") or [""])[0] == "1" and _same_origin(h)
    return h._send(200, h.server.key_names.get(refresh=refresh))

def cli_profiles(h, url):
    """GET /api/cli-profiles: per-profile auth status (names only) and mappings; 404 while cli_profiles is not shipped."""
    if cli_profiles_mod is None:
        return h._err(404, "not_found", "no such path")
    if _architect_get(h):
        return None
    try:
        return h._send(200, cli_profiles_mod.snapshot(h.server.cli_profiles or cli_profiles_mod.DEFAULT_FILE,
                                                      runner=h.server.cli_runner, refresh="refresh" in parse_qs(url.query)))
    except cli_profiles_mod.ProfileError as e:
        return h._err(500, "cli_profiles_unreadable", str(e))


PANE_SESSION_MAX = 200   # characters; a longer ?session= is a 400, never a tmux lookup
PANE_LINES_DIGITS_MAX = 6   # #11180: int() refuses over 4300 digits (a 500); the clamp makes more than 6 pointless


def _managed_sessions(sv):
    """Names /api/fleet lists as managed, or None when the fleet build fails or returns no session map (#11180)."""
    try:
        sessions = _fleet_snapshot(sv).get("sessions")
    except Exception as e:  # noqa: BLE001 - any failure means the managed set is unknown; the caller fails closed
        sys.stderr.write(f"pane: managed set unavailable: {e!r}\n")
        return None
    if not isinstance(sessions, dict):
        return None
    return {n for n, v in sessions.items() if isinstance(v, dict) and v.get("managed")}


def pane(h, url):
    """GET /api/pane?session=<tm-name>&lines=<n>: {session, lines, captured_at, truncated}; architect mode only.

    Why: a Decision shows the session's most recent pane lines (#11065 phase 3). The dashboard reads them at click
    time; nothing is stored and nothing goes on the daemon bus. Only managed sessions: list_panes covers every tmux
    server, including personal shells (#11180).
    What: `session` is required and matched exactly; `lines` defaults to 40 and is clamped into [10, 200] by
    dashboard_pane_tail.clamp_lines, a non-integer or one over PANE_LINES_DIGITS_MAX digits is a 400. `session`
    must be in the /api/fleet managed set (_fleet_snapshot) before any pane lookup: outside it is 404 not_running,
    and a set that cannot be built is 503 fleet_unavailable (fail closed). The tail comes from h.server.pane_tail
    (default dashboard_pane_tail.session_pane_tail: masked, line-capped, cached 3 s in memory). `captured_at` is
    ISO-8601 UTC. 404 not_running when no tmux session has that exact name, 503 capture_failed when tmux did not
    answer; the failure detail goes to stderr only. The Host/Origin guard in dashboard_http.py runs before this.
    Test: tests/test_dashboard_pane_route.py
    """
    if _architect_get(h):
        return None
    q = parse_qs(url.query)
    name = (q.get("session") or [""])[0]
    if not name or len(name) > PANE_SESSION_MAX:
        return h._err(400, "bad_request", f"session must be 1..{PANE_SESSION_MAX} characters")
    raw = (q.get("lines") or [None])[0]
    # isdigit alone passes "²"; the length cap keeps int() under its digit limit (#11180)
    if raw is not None and not (raw.isascii() and raw.isdigit() and len(raw) <= PANE_LINES_DIGITS_MAX):
        return h._err(400, "bad_request", "lines must be an integer")
    n = dashboard_pane_tail.clamp_lines(None if raw is None else int(raw))
    managed = _managed_sessions(h.server)
    if managed is None:
        return h._err(503, "fleet_unavailable", "managed sessions unavailable")
    if name not in managed:   # same answer as a stopped session: the route does not reveal other tmux sessions
        return h._err(404, "not_running", "no running session with that name")
    tail = h.server.pane_tail(name, n)
    if isinstance(tail, dashboard_pane_tail.PaneTailFailure):
        sys.stderr.write(f"pane tail {tail.kind}: {tail.detail}\n")
        if tail.kind == dashboard_pane_tail.NOT_RUNNING:
            return h._err(404, "not_running", "no running session with that name")
        return h._err(503, "capture_failed", "pane capture failed")
    at = datetime.fromtimestamp(tail.captured_at, timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    return h._send(200, {"session": tail.session, "lines": list(tail.lines), "captured_at": at, "truncated": tail.truncated})


def static(h, parts):
    """GET /static/<name>: the shared design tokens (both modes). Fixed name list; any other name is a 404."""
    if len(parts) != 1 or parts[0] not in page.STATIC_FILES:
        return h._err(404, "not_found", "no such file")
    path = os.path.join(h.server.static, parts[0])
    if not os.path.isfile(path):
        return h._err(404, "not_found", "no such file")
    with open(path, "rb") as f:
        data = f.read()
    return h._send(200, data, "text/css; charset=utf-8")
