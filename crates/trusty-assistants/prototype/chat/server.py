"""Trusty Assistants chat front-end prototype server (#12453, MB1796).

Why: the owner tests the chat screen from a laptop and a phone before any
Tauri or Rust work starts. It makes no provider call and reads no
credential: live mode asks the console, mock mode replays a script.
What: a stdlib HTTP server bound to 127.0.0.1 only. ``--backend mock``
(default, for tests) serves two scripted assistants from ``mock_stream.py``;
``--backend console`` serves the instances the console lists, through
``console_backend.py``. Every per-assistant route sits under
``/api/assistants/<id>/`` and reads only that assistant's state
(``assistants.py``); the same routes without the prefix answer for the
default assistant (``uat`` live, ``mock-a`` mock). Only ids in the allowlist
(``--assistants``; live default ``uat`` alone) are listed or served; any other
id answers 404 with no console request. ``--allow-origin`` adds exact tailnet
origins to the POST check; ``--label`` is a build label for the page header.

- ``GET /`` serves ``static/index.html``; ``GET /design/...`` serves the
  Foundry tokens, styles, favicon and fonts from the repo (``design_assets.py``).
- ``GET /api/build`` answers ``{"build": <id>}``, the id ``build_id.py`` computed at start;
  ``GET /`` carries the same id in its ``ta-build`` meta tag.
- ``GET /api/assistants`` answers ``{"mode", "backend", "default",
  "assistants": [{"id", "name", "instructions", "state", "answering"}]}``;
  live mode reads the list from the console on every call.
- ``POST <prefix>/chat/attach?name=<file>`` stores the raw body (5 MB cap)
  under ``<run dir>/<id>/attachments`` and answers ``{"id", "name", "size"}``.
- ``POST <prefix>/chat/turn`` with ``{"text": ..., "attachments": [ids]}``
  answers ``{"turn_id": ..., "attachments": [{"id", "name", "size"}]}``.
- ``GET <prefix>/chat/stream/<turn_id>`` is a Server-Sent Events stream with
  ``chunk`` events (conversational text), ``tool`` events carrying only
  ``{"state": "running"|"done"}``, at most one ``viz`` event after the text
  (``viz.py``), and a final ``done`` event. A turn streams
  once; a second read answers 410. In console mode the stream is one
  ``chunk`` with the console's final answer, then ``done``; a backend failure
  is one ``failure`` event ``{"error": ...}``, then ``done``. No tool events.
- ``GET <prefix>/chat/history`` answers ``{"mode", "backend", "turns"}``; in
  console mode ``turns`` are that instance's turns from the console, each with
  a ``turn_id`` clips can cite.
- ``GET|POST <prefix>/clips``, ``POST <prefix>/briefs`` and
  ``POST <prefix>/briefs/<id>/share``: see ``workspace.py``. Share answers a
  preview only; nothing is sent.
- ``GET <prefix>/briefs``, ``<prefix>/briefs/<id>``, ``<prefix>/tasks``, ``<prefix>/plans``, the brief page,
  and ``POST <prefix>/plans`` (#13112): ``drawer_routes.py``.
- ``GET /api/docs/roots|list|read``, read-only, under ``--doc-root`` folders only: ``doc_routes.py``.
- ``GET /docs``, ``GET /api/docs/blocks|recent``, ``POST /api/docs/create|block|append|undo|ask``: ``doc_write_routes.py``.
- ``GET /api/threads``, ``<prefix>/projects``, ``POST <prefix>/threads/<id>/project``: ``thread_routes.py`` (#12617).
- ``POST <prefix>/threads/<id>/turns/<turn id>/request/answer|dismiss``: ``request_routes.py`` (#12453 Part F).
- ``POST <prefix>/chat/turn`` with ``device_inference``, ``POST <prefix>/chat/turn/<turn id>/bedrock-result``: ``device_turn.py``.
- ``GET <prefix>/threads/<id>/files/<name>``, ``<prefix>/chat/attachments/<id>``: ``turn_files.py`` (#12615).

Every GET checks ``Host`` first (``host_allowed``) and every POST checks ``Origin``
(``origin_allowed``), both in ``origin_guard.py``; a POST with no Origin needs the owner token (#13159). Tool names, arguments and results go only to ``ToolLedger``, the server-side
stand-in for the Intent Ledger, keyed by turn id. No route serves it.
Test: ``test_server.py``, ``test_workspace.py``, ``test_live.py``, ``test_assistants.py``, ``test_viz.py``, ``test_drawer.py``, ``test_doc_roots.py``, ``test_longform.py``, ``test_get_host.py``, ``test_threads.py``, ``test_reload.py``.

All custom prototype code will be ported to Tauri and Rust.
"""


from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import sys
import tempfile
import threading
import urllib.parse
from http import HTTPStatus
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any, Optional

import app_dirs
import build_id
import design_assets
import device_turn
import doc_routes
import doc_write_routes
import drawer_routes
import owner_route
import pending_action
import request_routes
import thread_names
import architect_chat
import thread_routes
import turn_files
import turn_stream
import usage_report
from assistants import Assistant, Registry
from console_backend import ASK_KIND_DIGEST, CONSOLE_PORT, BackendError, ConsoleBackend, check_port
from origin_guard import check_origin, host_allowed, origin_allowed
from tool_ledger import ToolLedger
from workspace import MAX_ATTACHMENT_BYTES, Workspace, WorkspaceError, share_preview

HERE = Path(__file__).resolve().parent
INDEX_HTML = HERE / "static" / "index.html"
LOOPBACK = "127.0.0.1"
DEFAULT_PORT = 47615
MAX_BODY = 16 * 1024
MAX_TURN_ATTACHMENTS = 5
PREFIX_RE = re.compile(r"^/api/assistants/([^/]{1,64})(/.*)$")
STREAM_RE = re.compile(r"^/api/chat/stream/([A-Za-z0-9_-]{1,64})$")
SHARE_RE = re.compile(r"^/api/briefs/([A-Za-z0-9_-]{1,64})/share$")


class ChatServer(ThreadingHTTPServer):
    """HTTP server holding the assistant registry, the ledger and the delay."""

    daemon_threads = True

    def __init__(
        self,
        port: int,
        delay: float,
        ledger: ToolLedger,
        run_dir: Optional[Path],
        backend: Optional[ConsoleBackend] = None,
        allow: Optional[list[str]] = None,
        allow_origins: tuple[str, ...] = (),
        label: str = "",
    ) -> None:
        # Flags are checked before the socket is bound, so a refusal leaks nothing.
        self.allow_origins = tuple(check_origin(o) for o in allow_origins)
        # No run dir (tests): a private temp dir, removed by server_close.
        self._tmp = None if run_dir else tempfile.TemporaryDirectory(prefix="ta-chat-")
        try:
            self.assistants = Registry(run_dir or Path(self._tmp.name), backend, allow)
        except ValueError:
            if self._tmp is not None:
                self._tmp.cleanup()
            raise
        super().__init__((LOOPBACK, port), ChatHandler)
        self.delay = delay
        self.label = label
        self.backend = backend  # None: mock stream (tests only)
        self.owner_route = owner_route.OwnerRoute(None)  # #13070: no token file, every ask on loopback
        self.device_turns = device_turn.DeviceTurns(device_turn.DeviceConfig())  # no account suffix: refuses every sign
        self.assistants_dir: Optional[Path] = None  # ta homes; the delegated-tasks ledger fallback (drawer_routes)
        self.doc_roots = doc_routes.DocRoots(())  # #12595: --doc-root folders; none by default
        self.default_projects: dict[str, str] = {}  # #12617: --default-project, per assistant
        self.registry_home: Optional[Path] = None  # #12453: home of the read-only project registry; None reads none
        self.ledger = ledger
        self.build_id = build_id.compute(HERE)  # #12453: fixed at start; the page asks for it to offer a reload

    def server_close(self) -> None:
        super().server_close()
        if self._tmp is not None:
            self._tmp.cleanup()

    def assistant(self, aid: str) -> Optional[Assistant]:
        """The assistant ``aid``; live mode re-reads the console list once on a miss.

        An id outside the allowlist is None before any console request.
        """
        if not self.assistants.allows(aid):
            return None
        found = self.assistants.get(aid)
        if found is None and self.backend is not None:
            try:
                self.assistants.refresh()
            except BackendError:
                return None
            found = self.assistants.get(aid)
        return found

    @property
    def default(self) -> Assistant:
        found = self.assistants.get(self.assistants.default_id)
        assert found is not None  # registered in Registry.__init__
        return found

    @property
    def workspace(self) -> Workspace:
        """The default assistant's workspace (the unprefixed routes' one)."""
        return self.default.workspace


def make_server(
    host: str = LOOPBACK,
    port: int = DEFAULT_PORT,
    delay: float = 0.25,
    ledger: Optional[ToolLedger] = None,
    run_dir: Optional[Path] = None,
    backend: Optional[ConsoleBackend] = None,
    allow: Optional[list[str]] = None,
    allow_origins: tuple[str, ...] = (),
    label: str = "",
) -> ChatServer:
    """Build the server; refuse any host other than 127.0.0.1.

    Why: the prototype is a loopback test fixture; the tailnet entry the
    Architect adds proxies to loopback, so no other bind is ever needed.
    Test: ``test_server.BindTests.test_refuses_non_loopback_host``.
    """
    if host != LOOPBACK:
        raise ValueError(f"refusing to bind {host!r}: loopback {LOOPBACK} only")
    return ChatServer(port, delay, ledger or ToolLedger(), run_dir, backend, allow, allow_origins, label)


def history_id(turn: dict[str, str]) -> str:
    """Stable turn id for a console history turn, so clips can cite it."""
    digest = hashlib.sha256((turn["at"] + "\0" + turn["question"]).encode("utf-8"))
    return "hist_" + digest.hexdigest()[:16]


class BadRequest(Exception):
    """A request body the handler refuses; carries the HTTP status."""

    def __init__(self, status: int, message: str) -> None:
        super().__init__(message)
        self.status = status


class ChatHandler(BaseHTTPRequestHandler):
    server: ChatServer
    server_version = "ta-chat-prototype/0.3"

    def log_message(self, fmt: str, *args: Any) -> None:
        sys.stderr.write("%s %s\n" % (self.log_date_time_string(), fmt % args))

    def _send_bytes(self, status: int, data: bytes, ctype: str) -> None:
        self.send_response(status)
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(len(data)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.wfile.write(data)

    def _json(self, status: int, body: Any) -> None:
        self._send_bytes(status, json.dumps(body).encode("utf-8"), "application/json")

    def _read_body(self, cap: int) -> bytes:
        try:
            length = int(self.headers.get("Content-Length", "0"))
        except ValueError:
            length = -1
        if length < 0 or length > cap:
            self.close_connection = True  # body left unread; do not reuse
            raise BadRequest(HTTPStatus.REQUEST_ENTITY_TOO_LARGE, "body too large")
        return self.rfile.read(length)

    def _read_json(self) -> dict[str, Any]:
        raw = self._read_body(MAX_BODY)
        try:
            body = json.loads(raw or b"{}")
        except ValueError:
            raise BadRequest(HTTPStatus.BAD_REQUEST, "body is not JSON") from None
        if not isinstance(body, dict):
            raise BadRequest(HTTPStatus.BAD_REQUEST, "body is not a JSON object")
        return body

    def _target(self, path: str) -> tuple[Optional[Assistant], str]:
        """Split ``/api/assistants/<id>/<rest>`` into the assistant and ``/api/<rest>``.

        An unprefixed path answers for the default assistant; an unknown id
        gives ``(None, path)``, which every caller answers 404.
        """
        m = PREFIX_RE.match(path)
        if m is None:
            return self.server.default, path
        return self.server.assistant(m.group(1)), "/api" + m.group(2)

    def do_GET(self) -> None:  # noqa: N802 (stdlib name)
        # #12453: DNS rebinding. Refuse a foreign Host before any routing, so every GET route is covered.
        if not host_allowed(self.headers.get("Host"), self.server.server_address[1], self.server.allow_origins):
            self._send_bytes(HTTPStatus.FORBIDDEN, b"forbidden: Host is not this server\n", "text/plain; charset=utf-8")
            return
        if self.path in ("/", "/index.html"):
            page = design_assets.versioned_page(INDEX_HTML.read_bytes())  # #12453: ?v= on CSS URLs
            page = build_id.stamp(page, self.server.build_id)  # #12453: the build this page came from
            self._send_bytes(HTTPStatus.OK, page, "text/html; charset=utf-8")
            return
        if usage_report.serve(self):
            return
        if self.path.startswith("/design/"):
            self._design()
            return
        if drawer_routes.serve_page(self) or doc_routes.serve(self) or doc_write_routes.serve_get(self):  # #12602 writing
            return
        if self.path == "/api/assistants":
            self._list_assistants()
            return
        if self.path == "/api/build":  # #12453: the page compares this with its stamped id
            self._json(HTTPStatus.OK, {"build": self.server.build_id})
            return
        if thread_routes.serve_global(self):  # #12617: threads of every assistant
            return
        assistant, path = self._target(self.path)
        if assistant is None:
            self._json(HTTPStatus.NOT_FOUND, {"error": "unknown assistant"})
        elif path == "/api/chat/history":
            self._history(assistant)
        elif path == "/api/clips":
            self._json(HTTPStatus.OK, {"clips": assistant.workspace.clips()})
        elif STREAM_RE.match(path):
            self._stream(assistant, STREAM_RE.match(path).group(1))
        elif thread_routes.serve_get(self, assistant, path) or turn_files.serve_get(self, assistant, path):  # #12617, #12615
            pass
        elif not drawer_routes.serve_api(self, assistant, path):
            self._json(HTTPStatus.NOT_FOUND, {"error": "not found"})

    def _design(self) -> None:
        try:
            found = design_assets.read_asset(self.path)
        except OSError as e:
            self._json(HTTPStatus.INTERNAL_SERVER_ERROR, {"error": f"design asset unreadable: {e}"})
            return
        if found is None:
            self._json(HTTPStatus.NOT_FOUND, {"error": "not found"})
            return
        self._send_bytes(HTTPStatus.OK, found[0], found[1])

    def _list_assistants(self) -> None:
        try:
            listed = self.server.assistants.refresh()
        except BackendError as e:
            self._json(HTTPStatus.BAD_GATEWAY, {"error": str(e)})
            return
        backend = self.server.backend
        self._json(
            HTTPStatus.OK,
            {
                "mode": "mock" if backend is None else "console",
                "backend": "mock stream (tests only)" if backend is None else f"console {backend.origin}",
                "default": self.server.assistants.default_id,
                "label": self.server.label,
                "assistants": [a.describe() for a in listed],
            },
        )

    def do_POST(self) -> None:  # noqa: N802 (stdlib name)
        url = urllib.parse.urlsplit(self.path)
        origin = self.headers.get("Origin")
        port = self.server.server_address[1]
        if not origin_allowed(origin, self.headers.get("Host"), port, self.server.allow_origins):
            self.close_connection = True  # body left unread
            self._json(HTTPStatus.FORBIDDEN, {"error": f"origin {origin!r} is not this page's origin"})
            return
        # #13159: no Origin is no same-origin proof; only the owner token admits the POST.
        if origin is None and not owner_route.has_owner_token(self.headers, self.server.owner_route.token_file):
            self.close_connection = True  # body left unread
            self._json(HTTPStatus.FORBIDDEN, {"error": "owner_required"})
            return
        if doc_write_routes.serve_post(self, url.path):  # #12602: also checks Host
            return
        assistant, path = self._target(url.path)
        if assistant is None:
            self.close_connection = True  # body left unread
            self._json(HTTPStatus.NOT_FOUND, {"error": "unknown assistant"})
            return
        ws = assistant.workspace
        share = SHARE_RE.match(path)
        try:
            if path == "/api/chat/attach":
                name = urllib.parse.parse_qs(url.query).get("name", [""])[0]
                root = thread_routes.root_name(self.server, self.headers.get("X-Doc-Root"))  # #12617: a picked file's root
                data = self._read_body(MAX_ATTACHMENT_BYTES)
                self._json(HTTPStatus.OK, ws.store_attachment(name, data, root))
            elif path == "/api/chat/turn":
                body = self._read_json()
                if architect_chat.configured(assistant.id):
                    local = (f"http://127.0.0.1:{port}", f"http://localhost:{port}")
                    if origin not in local and not owner_route.has_owner_token(self.headers, self.server.owner_route.token_file):
                        raise BadRequest(HTTPStatus.FORBIDDEN, "Open Architect on the local Mac or a paired owner device.")
                    if "device_inference" in body or "kind" in body or body.get("attachments"):
                        raise BadRequest(HTTPStatus.BAD_REQUEST, "Architect accepts direct text messages only.")
                    text = body.get("text")
                    if not isinstance(text, str) or len(text) > 3700:
                        raise BadRequest(HTTPStatus.BAD_REQUEST, "Please keep Architect messages within 3,700 characters.")
                if "device_inference" in body:  # a Mac-signed device turn (device_turn.py)
                    self._json(HTTPStatus.OK, self.server.device_turns.begin(self, assistant, body))
                else:
                    self._json(HTTPStatus.OK, self._post_turn(assistant, body))
            elif path == "/api/clips":
                body = self._read_json()
                turn_id = str(body.get("turn_id", ""))
                clip = ws.add_clip(turn_id, assistant.reply_of(turn_id), body.get("excerpt", ""))
                self._json(HTTPStatus.OK, clip)
            elif path == "/api/briefs":
                self._json(HTTPStatus.OK, self._post_brief(assistant, self._read_json()))
            elif share:
                body = self._read_json()
                brief = ws.brief(share.group(1))
                self._json(HTTPStatus.OK, share_preview(brief, str(body.get("target", ""))))
            elif not (device_turn.serve_post(self, assistant, path)  # the device turn's bedrock-result
                      or thread_routes.serve_post(self, assistant, path)  # #12617
                      or request_routes.serve_post(self, assistant, path)  # #12453 Part F: answer, dismiss
                      or drawer_routes.serve_post(self, assistant, path)):  # #13112: the schedule card's create
                self._json(HTTPStatus.NOT_FOUND, {"error": "not found"})
        except (BadRequest, WorkspaceError) as e:
            self._json(e.status, {"error": str(e)})

    def _post_turn(self, assistant: Assistant, body: dict[str, Any]) -> dict[str, Any]:
        text = body.get("text", "")
        ids = body.get("attachments", [])
        if not isinstance(ids, list) or len(ids) > MAX_TURN_ATTACHMENTS:
            raise BadRequest(HTTPStatus.BAD_REQUEST, "attachments must be a short list")
        atts = assistant.workspace.attachment_meta(str(i) for i in ids)
        if not isinstance(text, str) or not (text.strip() or atts):
            raise BadRequest(HTTPStatus.BAD_REQUEST, 'expected {"text": "..."}')
        if self.server.backend is not None and not text.strip():
            # The console ask takes a question only; attachments stay local.
            raise BadRequest(HTTPStatus.BAD_REQUEST, "live mode needs question text; attachments are not sent")
        if "kind" in body and body["kind"] != ASK_KIND_DIGEST:  # #13525: the console takes digest alone
            raise BadRequest(HTTPStatus.BAD_REQUEST, f'kind must be "{ASK_KIND_DIGEST}" or absent')
        if architect_chat.configured(assistant.id):
            body = dict(body, kind="architect-direct")
        return thread_routes.start_turn(self.server, assistant, body, text, atts)  # #12617: every turn has a thread

    def _post_brief(self, assistant: Assistant, body: dict[str, Any]) -> dict[str, Any]:
        if body.get("from") == "chat":
            return assistant.workspace.brief_from_chat(assistant.chat_log())
        ids = body.get("clip_ids")
        if not isinstance(ids, list):
            raise BadRequest(HTTPStatus.BAD_REQUEST, 'expected {"from": "chat"} or {"clip_ids": [...]}')
        return assistant.workspace.brief_from_clips([str(i) for i in ids])

    def _stream(self, assistant: Assistant, turn_id: str) -> None:
        if device_turn.refuse_stream(self, turn_id):  # 409: the phone runs this turn
            return
        err = assistant.claim_turn(turn_id)
        if err == "unknown":
            self._json(HTTPStatus.NOT_FOUND, {"error": "unknown turn"})
            return
        if err == "streamed":
            self._json(HTTPStatus.GONE, {"error": "turn already streamed"})
            return
        self.send_response(HTTPStatus.OK)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Cache-Control", "no-cache")
        self.send_header("X-Accel-Buffering", "no")
        self.send_header("Connection", "close")
        self.end_headers()
        self.close_connection = True
        assistant.begin()
        try:
            if self.server.backend is None:  # #12617: both emitters strip the thread-name line
                turn_stream.emit_script(self, assistant, turn_id)
            elif architect_chat.configured(assistant.id) and assistant.kind_of(turn_id) == "architect-direct":
                turn_stream.emit_architect(self, assistant, turn_id)
            else:  # #13070: a valid owner token picks the console's tailnet listener
                backend = self.server.owner_route.pick(self.headers, self.server.backend, turn_id)
                turn_stream.emit_live(self, assistant, turn_id, backend)
        except (BrokenPipeError, ConnectionResetError):
            pass  # the browser went away mid-turn; the reply is already stored
        finally:
            self.server.owner_route.release(turn_id)
            assistant.end()

    def _send_event(self, event: str, data: dict[str, Any]) -> None:
        self.wfile.write(f"event: {event}\ndata: {json.dumps(data)}\n\n".encode("utf-8"))
        self.wfile.flush()

    def _history(self, assistant: Assistant) -> None:
        backend = self.server.backend
        if backend is None:
            self._json(HTTPStatus.OK, {"mode": "mock", "backend": "mock stream (tests only)", "turns": []})
            return
        try:
            turns = backend.turns(instance=assistant.id)
        except BackendError as e:
            self._json(HTTPStatus.BAD_GATEWAY, {"error": str(e)})
            return
        for t in turns:  # the viz is re-derived from the stored answer on every load
            t["question"] = thread_names.strip_request(t["question"])  # #12617: as the owner typed it
            t["answer"], t["viz"], _ = pending_action.process(t["answer"])  # #12453: a Pending action block stays as stored
            t["turn_id"] = assistant.new_turn(t["question"], [], history_id(t), t["answer"], t["viz"])
        self._json(HTTPStatus.OK, {"mode": "console", "backend": backend.describe(assistant.id), "turns": turns})


def build(argv: Optional[list[str]] = None) -> tuple[ChatServer, Optional[Path]]:
    """Parse the flags; the server and, in app-dir mode, its pid file (``app_dirs.plan``, #12453).

    Test: ``test_live.ConsolePortTests``, ``test_app_dirs.ServerLayoutTests``.
    """
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--port", type=int, default=DEFAULT_PORT)
    parser.add_argument("--delay", type=float, default=0.25, help="seconds per chunk")
    parser.add_argument("--ledger", type=Path, default=None,
                        help="one JSON-lines file mirroring the tool record (default: per assistant, see README)")
    parser.add_argument("--run-dir", type=Path, default=None,
                        help="local dir for attachments and briefs; overrides the platform app dirs (old .run layout)")
    parser.add_argument(
        "--backend",
        choices=("mock", "console"),
        default="mock",
        help="mock: two scripted assistants, for tests only; console: the instances the console lists",
    )
    parser.add_argument("--console-port", type=check_port, default=CONSOLE_PORT,
                        help=f"loopback port of the console (default {CONSOLE_PORT}); the host is always {LOOPBACK}")
    parser.add_argument(
        "--assistants",
        default=None,
        help="comma-separated allowlist of assistant ids; console default: uat only",
    )
    parser.add_argument(
        "--allow-origin",
        action="append",
        default=[],
        help="an exact https://<host>.ts.net origin also allowed on POST routes (repeatable)",
    )
    parser.add_argument("--label", default="", help='build label shown in the page header, e.g. "Test build"')
    parser.add_argument("--assistants-dir", type=Path, default=drawer_routes.env_assistants_dir(),
                        help="ta assistants dir (default $TA_ASSISTANTS_DIR): the read-only delegated-tasks ledger fallback")
    doc_routes.add_args(parser)
    thread_routes.add_args(parser)
    owner_route.add_args(parser)  # #13070
    device_turn.add_args(parser)
    args = parser.parse_args(argv)
    allow = [a.strip() for a in args.assistants.split(",") if a.strip()] if args.assistants else None
    try:
        plan = app_dirs.plan(args.run_dir, args.ledger, args.assistants_dir, HERE / ".run" / "ledger.jsonl")
    except app_dirs.AppDirsError as e:
        parser.error(str(e))
    plan.run_dir.mkdir(parents=True, exist_ok=True)
    backend = ConsoleBackend(args.console_port) if args.backend == "console" else None
    srv = make_server(
        port=args.port,
        delay=args.delay,
        ledger=ToolLedger(plan.ledger, plan.ledger_root),
        run_dir=plan.run_dir,
        backend=backend,
        allow=allow,
        allow_origins=tuple(args.allow_origin),
        label=args.label,
    )
    srv.assistants_dir, srv.doc_roots = args.assistants_dir, doc_routes.configure(parser, args.doc_root)
    srv.default_projects = thread_routes.configure(parser, args.default_project)  # #12617
    srv.owner_route = owner_route.configure(parser, args)  # #13070: owner asks to the tailnet console
    srv.device_turns = device_turn.configure(parser, args)
    srv.registry_home = Path.home()  # #12453: project titles and folders (project_registry.py)
    thread_routes.check_state_dir(parser, srv.doc_roots, plan.run_dir)  # #12617: never under a root
    return srv, plan.pid_file


def main(argv: Optional[list[str]] = None) -> int:
    srv, pid_file = build(argv)
    if pid_file is not None:
        pid_file.parent.mkdir(parents=True, exist_ok=True)
        pid_file.write_text(f"{os.getpid()}\n", encoding="utf-8")
    backend = srv.backend
    mode = f"console {backend.origin}" if backend else "mock stream (tests only)"
    print(
        f"ta chat prototype on http://{LOOPBACK}:{srv.server_address[1]}/ backend: {mode}"
        f" assistants: {','.join(srv.assistants.allow)} extra origins: {list(srv.allow_origins)}"
        f" run dir: {srv.assistants.run_dir}",
        flush=True,
    )
    if srv.device_turns.config.account_suffix:  # the account check off the first begin's path
        threading.Thread(target=srv.device_turns.signer.warm, daemon=True).start()
    try:
        srv.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        srv.server_close()
        if pid_file is not None:
            pid_file.unlink(missing_ok=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
