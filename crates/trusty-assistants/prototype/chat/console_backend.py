"""Live backend: the Trusty Assistants instance ``uat`` through the console.

Why: the owner wants a real connection to TA, not synthetic chat (MB1796,
Architect GO 2026-12-03). The console already fronts each instance's ask
daemon, so the prototype talks to the console and never to a provider.
What: ``ConsoleBackend.list_ids`` reads ``GET /api/console/assistants`` (the
instances the console serves); ``ask`` makes one
``POST /api/console/assistants/<id>/ask`` with ``{"question": ...}`` and the
console's own ``Origin``; ``turns`` reads
``GET /api/console/assistants/<id>/turns``. The id defaults to ``uat``. Every
socket goes to
``127.0.0.1:<port>``, the port default 17954 (``--console-port``, #12453:
a second console on the Mac); the connection class refuses any other
address. The host is loopback only and has no option.
Test: ``test_live.py``.

All custom prototype code will be ported to Tauri and Rust.
"""

from __future__ import annotations

import http.client
import json
import re
from typing import Any, Optional

CONSOLE_HOST = "127.0.0.1"
CONSOLE_PORT = 17954
INSTANCE = "uat"
ASK_TIMEOUT = 180.0  # uat's own ask timeout is 120 s; the console adds a little
TURNS_TIMEOUT = 10.0
MAX_REPLY_BYTES = 1024 * 1024
INSTANCE_RE = re.compile(r"^[A-Za-z0-9_-]{1,64}$")


class BackendError(Exception):
    """A failed console call; ``str()`` is the text the page shows."""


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


def check_port(port: object) -> int:
    """Return ``port`` as an int in 1..65535, else ``ValueError``."""
    value = int(str(port), 10)
    if not 0 < value < 65536:
        raise ValueError(f"bad console port {port}: expected 1-65535")
    return value


class ConsoleBackend:
    """The console's assistants routes (list, ask, turns, handoffs).

    Why: the host is fixed to ``127.0.0.1``; ``port`` (``--console-port``,
    default 17954) picks which loopback console, so a Mac can run a second one.
    Test: ``test_live.ConsolePortTests``.
    """

    def __init__(self, port: int = CONSOLE_PORT) -> None:
        port = check_port(port)
        self._addr = (CONSOLE_HOST, port)
        self.origin = f"http://{CONSOLE_HOST}:{port}"

    def describe(self, instance: str = INSTANCE) -> str:
        return f"instance {instance} via console {self.origin}"

    def _call(self, method: str, path: str, body: Optional[dict[str, Any]], timeout: float) -> Any:
        conn = _PinnedConnection(self._addr[0], self._addr[1], self._addr, timeout)
        headers = {"Origin": self.origin, "Accept": "application/json"}
        data = None
        if body is not None:
            data = json.dumps(body).encode("utf-8")
            headers["Content-Type"] = "application/json"
        try:
            conn.request(method, path, body=data, headers=headers)
            resp = conn.getresponse()
            raw = resp.read(MAX_REPLY_BYTES + 1)
        except BackendError:
            raise
        except TimeoutError:
            raise BackendError(f"console {method} {path}: no answer within {timeout:.0f} s") from None
        except OSError as e:
            raise BackendError(f"console {method} {path}: {e}") from None
        except http.client.HTTPException as e:
            raise BackendError(f"console {method} {path}: bad HTTP response: {e!r}") from None
        finally:
            conn.close()
        if len(raw) > MAX_REPLY_BYTES:
            raise BackendError(f"console {method} {path}: reply over {MAX_REPLY_BYTES} bytes")
        try:
            parsed = json.loads(raw.decode("utf-8"))
        except ValueError:
            parsed = None
        if not 200 <= resp.status < 300:
            raise BackendError(_failure_text(method, path, resp.status, parsed, raw))
        if not isinstance(parsed, dict):
            raise BackendError(f"console {method} {path}: HTTP {resp.status} with a body that is not a JSON object")
        return parsed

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

    def ask(self, question: str, instance: str = INSTANCE) -> str:
        """One question to ``instance``; the final answer text, or ``BackendError``."""
        path = f"/api/console/assistants/{check_instance(instance)}/ask"
        body = self._call("POST", path, {"question": question}, ASK_TIMEOUT)
        answer = body.get("answer")
        if "error" in body or not isinstance(answer, str) or not answer.strip():
            raise BackendError(f"console ask: malformed answer body: {json.dumps(body)[:300]}")
        return answer

    def turns(self, limit: int = 50, instance: str = INSTANCE) -> list[dict[str, str]]:
        """The newest turns of ``instance``, oldest first, as ``{at, question, answer}``."""
        path = f"/api/console/assistants/{check_instance(instance)}/turns?limit={int(limit)}"
        body = self._call("GET", path, None, TURNS_TIMEOUT)
        turns = body.get("turns")
        if not isinstance(turns, list):
            raise BackendError("console turns: body has no turns list")
        out = []
        for t in turns:
            if not isinstance(t, dict) or not all(isinstance(t.get(k), str) for k in ("at", "question", "answer")):
                raise BackendError("console turns: a turn is not {at, question, answer}")
            out.append({"at": t["at"], "question": t["question"], "answer": t["answer"]})
        return out


    def handoffs(self, instance: str = INSTANCE) -> dict[str, Any]:
        """The console's delegated-task body for ``instance``, unvalidated (#12453).

        ``drawer_routes.tasks_state`` checks its shape; a non-2xx answer raises ``BackendError``.
        """
        path = f"/api/console/assistants/{check_instance(instance)}/handoffs"
        return self._call("GET", path, None, TURNS_TIMEOUT)

def _failure_text(method: str, path: str, status: int, parsed: Any, raw: bytes) -> str:
    """``HTTP <status>`` plus the console's error, kind and hint fields."""
    if isinstance(parsed, dict):
        parts = [str(parsed[k]) for k in ("error", "kind", "hint") if parsed.get(k)]
        detail = "; ".join(parts) or json.dumps(parsed)[:300]
    else:
        detail = raw.decode("utf-8", "replace")[:300] or "(empty body)"
    return f"console {method} {path}: HTTP {status}: {detail}"
