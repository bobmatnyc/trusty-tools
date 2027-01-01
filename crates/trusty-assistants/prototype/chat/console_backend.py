"""Live backend: the Trusty Assistants instance ``uat`` through the console.

Why: the owner wants a real connection to TA, not synthetic chat (MB1796,
Architect GO 2026-12-03). The console already fronts each instance's ask
daemon, so the prototype talks to the console and never to a provider.
What: ``ConsoleBackend.list_ids`` reads ``GET /api/console/assistants`` (the
instances the console serves); ``ask`` makes one
``POST /api/console/assistants/<id>/ask`` with ``{"question": ...}`` (plus
``"thread_key"`` when the window has a thread id, #12453) and the
console's own ``Origin``; ``turns`` reads
``GET /api/console/assistants/<id>/turns``; ``create_plan`` (#13112) makes one
``POST /api/console/assistants/<id>/plans``. The id defaults to ``uat``.
#12453 I7: an ask made with a ``key`` (the chat turn id) can be stopped from
another thread with ``cancel(key)``: its socket is shut down, the console
drops its daemon stream (the daemon's cancel signal), and ``ask`` raises
``Cancelled``. The loopback backend's sockets go to
``127.0.0.1:<port>``, the port default 17954 (``--console-port``, #12453:
a second console on the Mac); it never sends an owner token.
See #12453, #13070: the one other backend is the owner backend, built only
by ``owner_route.OwnerRoute`` for an ask that carried the valid owner token:
``tailnet_host`` must be an IPv4 address in the Tailscale CGNAT range, it must have an
``owner_token_file``, and every request it makes carries ``X-TA-Owner-Token``
from that file, with ``Origin`` and ``Host`` naming that tailnet listener.
Either way the connection class refuses any address but the backend's own.
Test: ``test_live.py``, ``test_owner_route.py``.

All custom prototype code will be ported to Tauri and Rust.
"""

from __future__ import annotations

import http.client
import json
import re
import socket
import sys
import threading
from typing import Any, Callable, Iterable, Optional

CONSOLE_HOST = "127.0.0.1"
CONSOLE_PORT = 17954
INSTANCE = "uat"
ASK_KIND_DIGEST = "digest"  # #13525: the page may name it on a turn
ASK_KIND_SHORTCUT = "shortcut_result"  # #14459: only this server names it (request_routes.py)
ASK_KINDS = (ASK_KIND_DIGEST, ASK_KIND_SHORTCUT)  # the console accepts these two; any other is 400 bad_kind
ASK_TIMEOUT = 180.0  # uat's own ask timeout is 120 s; the console adds a little
TURNS_TIMEOUT = 10.0
STATUS_TIMEOUT = 2.0  # #14811: the assistant list waits on this
# #14492: the `origin` of an answer of the Architect (trusty-console `architect_answers.rs`)
ARCHITECT_ORIGIN = "architect"
PLAN_TIMEOUT = 30.0  # #13112: the console's `ta plan add` runs under a 20 s limit
MAX_REPLY_BYTES = 1024 * 1024
PROGRESS_HEADER = "X-TA-Progress"  # #14098: asks the console for its step stream
NDJSON = "application/x-ndjson"  # #14098: the console's step stream; one JSON object per line
INSTANCE_RE = re.compile(r"^[A-Za-z0-9_-]{1,64}$")
# #12453: the console's thread_key rule; ASCII only, matched with fullmatch (``$`` accepts a trailing newline).
THREAD_KEY_RE = re.compile(r"[A-Za-z0-9_-]{1,64}", re.ASCII)


class BackendError(Exception):
    """A failed console call; ``str()`` is the text the page shows."""


class Cancelled(BackendError):
    """#12453 I7: the ask was stopped by ``ConsoleBackend.cancel``."""


class ConsoleStatus(BackendError):
    """A console answer outside 2xx: its ``status``, and its ``error`` and ``kind`` texts, if any (#13112)."""

    def __init__(self, text: str, status: int, error: Optional[str], kind: Optional[str] = None) -> None:
        super().__init__(text)
        self.status = status
        self.error = error
        self.kind = kind  # #14811


class Answer(str):
    """An ask's answer text; ``files`` names what the ask saved for its thread (#12832 Dc4).

    #13193: ``owner`` is the console's word on whether the ask ran with the owner's write
    tools; ``None`` when the reply has no bool ``owner`` (an older console), never a guess.
    #13525: ``drafts`` is the reply's ``drafts`` list as received, for display only; ``[]`` when absent.
    """

    files: tuple[str, ...]
    owner: Optional[bool]
    drafts: list[Any]

    def __new__(cls, text: str, files: Iterable[str] = (), owner: Optional[bool] = None,
                drafts: Optional[list[Any]] = None) -> "Answer":
        self = super().__new__(cls, text)
        self.files = tuple(files)
        self.owner = owner
        self.drafts = list(drafts or [])
        return self


class _PinnedConnection(http.client.HTTPConnection):
    """An HTTP connection that refuses any address but the pinned one."""

    def __init__(self, host: str, port: int, allowed: tuple[str, int], timeout: float) -> None:
        if (host, port) != allowed:
            raise BackendError(f"refusing to connect to {host}:{port}; only {allowed[0]}:{allowed[1]}")
        super().__init__(host, port, timeout=timeout)
        self._allowed = allowed

    def connect(self) -> None:
        # Checked again at connect time, so a changed host or a tunnel cannot slip by.
        if (self.host, self.port) != self._allowed or self._tunnel_host:
            raise BackendError(f"refusing to connect to {self.host}:{self.port}")
        super().connect()


def check_instance(instance: str) -> str:
    """Return ``instance`` if it is a plain id; it becomes a URL path segment."""
    if not isinstance(instance, str) or not INSTANCE_RE.match(instance):
        raise BackendError(f"bad instance id {instance!r}")
    return instance


def check_thread_key(thread_key: object) -> str:
    """Return ``thread_key`` if the console accepts it, else ``BackendError`` (#12453).

    The console answers HTTP 400 ``bad_thread_key`` to anything but 1 to 64 characters
    of ``[A-Za-z0-9_-]``; refusing it here means the ask is never sent without the key.
    """
    if not isinstance(thread_key, str) or not THREAD_KEY_RE.fullmatch(thread_key):
        raise BackendError(f"bad thread_key {thread_key!r}: expected 1-64 characters of [A-Za-z0-9_-]")
    return thread_key


def check_port(port: object) -> int:
    """Return ``port`` as an int in 1..65535, else ``ValueError``."""
    value = int(str(port), 10)
    if not 0 < value < 65536:
        raise ValueError(f"bad console port {port}: expected 1-65535")
    return value


class ConsoleBackend:
    """The console's assistants routes (list, ask, turns, handoffs, plans).

    Why: the host is fixed to ``127.0.0.1``; ``port`` (``--console-port``,
    default 17954) picks which loopback console, so a Mac can run a second one.
    Test: ``test_live.ConsolePortTests``.
    """

    def __init__(self, port: int = CONSOLE_PORT, tailnet_host: Optional[str] = None,
                 owner_token_file: Optional[Any] = None) -> None:
        port = check_port(port)
        host = CONSOLE_HOST
        if tailnet_host is not None or owner_token_file is not None:  # #13070: the owner backend
            import owner_route  # late: owner_route imports this module
            if tailnet_host is None or owner_token_file is None:
                raise BackendError("an owner backend needs both a tailnet host and an owner token file")
            host = owner_route.check_tailnet_host(tailnet_host)
        self._owner_token_file = owner_token_file
        self._addr = (host, port)
        self.origin = f"http://{host}:{port}"
        self._lock = threading.Lock()  # #12453 I7: guards the two tables below
        self._open: dict[str, socket.socket] = {}  # key -> the running ask's socket
        self._cancelled: set[str] = set()  # keys cancelled, ask running or not yet connected

    def describe(self, instance: str = INSTANCE) -> str:
        return f"instance {instance} via console {self.origin}"

    def cancel(self, key: str) -> None:
        """Stop the ask made with ``key``; one not yet connected is refused when it connects.

        Why: the ask blocks its caller's thread for the whole model run, so only
        closing its socket from here stops it (#12453 I7).
        What: marks ``key`` cancelled and shuts its socket down both ways; the
        console sees the hang-up and drops its daemon stream. The owning thread
        closes the socket; ``ask`` raises ``Cancelled`` and forgets ``key``.
        Test: ``test_cancel.LiveCancelTests``.
        """
        with self._lock:
            self._cancelled.add(key)
            sock = self._open.get(key)
        if sock is not None:
            try:
                sock.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass  # already closed by its owner

    def _connect(self, conn: http.client.HTTPConnection, key: Optional[str]) -> None:
        """Connect ``conn``; with a ``key``, register its socket for ``cancel`` (#12453 I7)."""
        conn.connect()
        if key is None:
            return
        with self._lock:
            if key in self._cancelled:
                raise Cancelled("cancelled")
            self._open[key] = conn.sock

    def _call(self, method: str, path: str, body: Optional[dict[str, Any]], timeout: float,
              key: Optional[str] = None, on_activity: Optional[Callable[[Any], None]] = None) -> Any:
        conn = _PinnedConnection(self._addr[0], self._addr[1], self._addr, timeout)
        headers = {"Origin": self.origin, "Accept": "application/json"}
        if on_activity is not None:  # #14098: the console's step stream, only when a client asked
            headers[PROGRESS_HEADER] = "1"
        if self._owner_token_file is not None:  # #13070: only the owner backend has a file
            import owner_route
            token = owner_route.read_token(self._owner_token_file)
            if token is None:
                raise BackendError("owner token unavailable; the owner ask was not sent")
            headers[owner_route.OWNER_TOKEN_HEADER] = token
        data = None
        if body is not None:
            data = json.dumps(body).encode("utf-8")
            headers["Content-Type"] = "application/json"
        try:
            self._connect(conn, key)
            conn.request(method, path, body=data, headers=headers)
            resp = conn.getresponse()
            status = resp.status
            if on_activity is not None and status == 200 and resp.getheader("Content-Type", "").startswith(NDJSON):
                status, raw = _read_steps(resp, on_activity, f"console {method} {path}")
            else:
                raw = resp.read(MAX_REPLY_BYTES + 1)
        except BackendError:
            raise
        except (OSError, http.client.HTTPException) as e:
            if self._was_cancelled(key):
                raise Cancelled("cancelled") from None
            if isinstance(e, TimeoutError):
                raise BackendError(f"console {method} {path}: no answer within {timeout:.0f} s") from None
            if isinstance(e, OSError):
                raise BackendError(f"console {method} {path}: {e}") from None
            raise BackendError(f"console {method} {path}: bad HTTP response: {e!r}") from None
        finally:
            conn.close()
            if key is not None and self._was_cancelled(key, forget=True):
                raise Cancelled("cancelled")  # a reply that raced the cancel is dropped
        if len(raw) > MAX_REPLY_BYTES:
            raise BackendError(f"console {method} {path}: reply over {MAX_REPLY_BYTES} bytes")
        try:
            parsed = json.loads(raw.decode("utf-8"))
        except ValueError:
            parsed = None
        if not 200 <= status < 300:
            error = parsed.get("error") if isinstance(parsed, dict) else None
            kind = parsed.get("kind") if isinstance(parsed, dict) else None
            raise ConsoleStatus(_failure_text(method, path, status, parsed, raw), status,
                                error if isinstance(error, str) else None, kind if isinstance(kind, str) else None)
        if not isinstance(parsed, dict):
            raise BackendError(f"console {method} {path}: HTTP {status} with a body that is not a JSON object")
        return parsed

    def _was_cancelled(self, key: Optional[str], forget: bool = False) -> bool:
        if key is None:
            return False
        with self._lock:
            hit = key in self._cancelled
            if forget:
                self._cancelled.discard(key)
                self._open.pop(key, None)
            return hit

    def list_ids(self) -> list[str]:
        """The instance ids the console serves, in the console's order.

        Test: ``test_assistants.LiveSelectorTests.test_list_comes_from_the_console``.
        """
        body = self._call("GET", "/api/console/assistants", None, TURNS_TIMEOUT)
        items = body.get("instances")
        if not isinstance(items, list):
            raise BackendError("console list: body has no instances list")
        out = []
        for item in items:
            if not isinstance(item, dict) or not isinstance(item.get("id"), str):
                raise BackendError("console list: an instance is not {id}")
            out.append(check_instance(item["id"]))
        return out

    def ask(self, question: str, instance: str = INSTANCE, key: Optional[str] = None,
            thread_key: Optional[str] = None, thread: Optional[str] = None,
            kind: Optional[str] = None, on_activity: Optional[Callable[[Any], None]] = None,
            reply_feedback: Optional[list[tuple[str, bool]]] = None,
            attachments: Optional[list[str]] = None, spoken: bool = False,
            turn_input: Optional[str] = None) -> str:
        """One question to ``instance``; the final answer text, or ``BackendError``.

        With ``key``, ``cancel(key)`` from another thread stops it: ``Cancelled`` (#12453 I7).
        Why: the console keeps one ask thread per instance unless the ask names one (#12453).
        What: ``thread_key`` (the window's thread id, not the cancel ``key``) goes in the body as
        ``thread_key``; None leaves the body ``{"question"}``. An id the console would refuse
        (``THREAD_KEY_RE``) raises ``BackendError`` before any request, never an ask on the instance thread.
        #13193: the reply's bool ``owner`` rides on the ``Answer``; anything else is ``None``.
        #13525: the reply's ``drafts`` list rides on the ``Answer`` unchanged; a non-list is dropped.
        ``kind`` goes in the body as ``kind``; only one of ``ASK_KINDS``, else ``BackendError`` before any request.
        #14098: with ``on_activity`` the ask sends ``X-TA-Progress: 1`` and each step ``activity`` object of
        the console's ``application/x-ndjson`` answer goes to ``on_activity`` as it arrives; the final line's
        ``status`` and ``body`` are then read as the plain answer is. Without it the request is unchanged.
        #14330: ``attachments``, upload names of ``thread`` (``ask_attachments.staged``), go in the body as
        ``attachments``; none leaves the body unchanged. A console without them answers 400, a failure.
        #14811: ``spoken`` goes in the body as ``spoken: true``; a typed ask has no such key.
        ``turn_input`` (``"typed"`` or ``"spoken"``) goes in the body as ``input``; None sends no key.
        Test: ``test_ask_attachments.LiveTurnTests``, ``test_thread_key.py``, ``test_write_tools.AskOwnerTests``, ``test_draft_dialog.AskDraftsTests``,
        ``test_live_steps.BackendStepTests``.
        """
        path = f"/api/console/assistants/{check_instance(instance)}/ask"
        payload: dict[str, Any] = {"question": question}
        if thread_key is not None:  # #12453: the console routes the ask to this thread
            payload["thread_key"] = check_thread_key(thread_key)
        if thread is not None:
            payload["thread_id"] = thread
        if reply_feedback and thread_key and kind is None:
            payload["reply_feedback"] = reply_feedback
        if kind is not None:  # #13525, #14459: the console refuses any other kind
            if kind not in ASK_KINDS:
                raise BackendError(f"bad ask kind {kind!r}: only {', '.join(ASK_KINDS)}")
            payload["kind"] = kind
        if attachments:
            payload["attachments"] = attachments
        if spoken:  # #14811
            payload["spoken"] = True
        if turn_input is not None:  # #14811: the console refuses any other value
            payload["input"] = turn_input
        body = self._call("POST", path, payload, ASK_TIMEOUT, key, on_activity)
        answer = body.get("answer")
        files = body.get("files", [])
        if "error" in body or not isinstance(answer, str) or not answer.strip():
            raise BackendError(f"console ask: malformed answer body: {json.dumps(body)[:300]}")
        if not isinstance(files, list) or not all(isinstance(f, str) for f in files):
            raise BackendError(f"console ask: files is not a list of names: {json.dumps(body)[:300]}")
        owner = body.get("owner")
        drafts = body.get("drafts")
        if drafts is not None and not isinstance(drafts, list):  # #13525: the reply still shows, without drafts
            sys.stderr.write(f"console ask: drafts is not a list, dropped: {json.dumps(drafts)[:120]}\n")
            drafts = None
        return Answer(answer, files, owner if isinstance(owner, bool) else None, drafts)  # #13193, #13525

    def status(self, instance: str = INSTANCE) -> dict[str, Any]:
        """The console's daemon status body for ``instance``, unvalidated (#14811).

        ``capability`` reads its ``features``; a non-2xx answer raises ``ConsoleStatus``.
        Test: ``test_assistants.FeatureTests``.
        """
        path = f"/api/console/assistants/{check_instance(instance)}/status"
        return self._call("GET", path, None, STATUS_TIMEOUT)

    def turns(self, limit: int = 50, instance: str = INSTANCE) -> list[dict[str, Any]]:
        """The newest turns of ``instance``, oldest first, as ``{at, question, answer}``.

        #13112: a turn's ``origin`` and ``plan`` are kept when they are strings (a scheduled run).
        #12800: so is a routine check's ``check``, ``{title, failed}``.
        #14492: and the ``thread_key`` of an answer of the Architect, the chat it belongs to.
        """
        path = f"/api/console/assistants/{check_instance(instance)}/turns?limit={int(limit)}"
        body = self._call("GET", path, None, TURNS_TIMEOUT)
        turns = body.get("turns")
        if not isinstance(turns, list):
            raise BackendError("console turns: body has no turns list")
        out = []
        for t in turns:
            if not isinstance(t, dict) or not all(isinstance(t.get(k), str) for k in ("at", "question", "answer")):
                raise BackendError("console turns: a turn is not {at, question, answer}")
            kept: dict[str, Any] = {k: t[k] for k in ("origin", "plan") if isinstance(t.get(k), str)}
            if t.get("origin") == ARCHITECT_ORIGIN and isinstance(t.get("thread_key"), str):
                kept["thread_key"] = t["thread_key"]
            check = t.get("check")
            if isinstance(check, dict) and isinstance(check.get("title"), str) and isinstance(check.get("failed"), bool):
                kept["check"] = {"title": check["title"], "failed": check["failed"]}
            out.append({"at": t["at"], "question": t["question"], "answer": t["answer"], **kept})
        return out


    def handoffs(self, instance: str = INSTANCE) -> dict[str, Any]:
        """The console's delegated-task body for ``instance``, unvalidated (#12453).

        ``drawer_routes.tasks_state`` checks its shape; a non-2xx answer raises ``BackendError``.
        """
        path = f"/api/console/assistants/{check_instance(instance)}/handoffs"
        return self._call("GET", path, None, TURNS_TIMEOUT)

    def plans(self, instance: str = INSTANCE) -> dict[str, Any]:
        """The console's plan list body for ``instance``, unvalidated (#12865).

        ``drawer_routes.plans_state`` checks its shape; a non-2xx answer raises ``BackendError``.
        """
        path = f"/api/console/assistants/{check_instance(instance)}/plans"
        return self._call("GET", path, None, TURNS_TIMEOUT)

    def create_plan(self, body: dict[str, Any], instance: str = INSTANCE) -> dict[str, Any]:
        """One ``POST /api/console/assistants/<id>/plans`` with ``body`` as given (#13112).

        ``drawer_routes.plan_body`` builds the body; a non-2xx answer raises ``ConsoleStatus``.
        Test: ``test_plan_create.PlanCreateTests``.
        """
        path = f"/api/console/assistants/{check_instance(instance)}/plans"
        return self._call("POST", path, body, PLAN_TIMEOUT)

def _read_steps(resp: Any, on_activity: Callable[[Any], None], what: str) -> tuple[int, bytes]:
    """#14098: each ``{"activity": ...}`` line to ``on_activity``; the final line's ``(status, body bytes)``.

    A line over ``MAX_REPLY_BYTES``, one that is not JSON, or a stream that ends before its final line
    is a ``BackendError``, never an answer.
    """
    while True:
        line = resp.readline(MAX_REPLY_BYTES + 1)
        if not line:
            raise BackendError(f"{what}: the step stream ended without a reply")
        if len(line) > MAX_REPLY_BYTES:
            raise BackendError(f"{what}: reply over {MAX_REPLY_BYTES} bytes")
        try:
            item = json.loads(line.decode("utf-8"))
        except ValueError:
            raise BackendError(f"{what}: a step stream line is not JSON") from None
        if isinstance(item, dict) and "activity" in item:
            on_activity(item["activity"])
        elif isinstance(item, dict) and isinstance(item.get("status"), int) and "body" in item:
            return item["status"], json.dumps(item["body"]).encode("utf-8")
        else:
            raise BackendError(f"{what}: a step stream line is neither a step nor a reply")


def _failure_text(method: str, path: str, status: int, parsed: Any, raw: bytes) -> str:
    """``HTTP <status>`` plus the console's error, kind and hint fields."""
    if isinstance(parsed, dict):
        parts = [str(parsed[k]) for k in ("error", "kind", "hint") if parsed.get(k)]
        detail = "; ".join(parts) or json.dumps(parsed)[:300]
    else:
        detail = raw.decode("utf-8", "replace")[:300] or "(empty body)"
    return f"console {method} {path}: HTTP {status}: {detail}"
