"""The run's control socket: `<run-dir>/ctl.sock`, mode 0600 (#14140).

Why: the agent holds the node pipe; every other verb reaches it through one
local socket only the owner can open.
What: one JSON line in, one JSON line out per connection. `listen` binds
with a 0177 umask so the socket is never readable by others, then chmods
it 0600; `request` is the client.
Test: `tests.test_flow.FlowTest.test_full_rehearsal_flow`.
"""
# #14140: control socket.

from __future__ import annotations

import json
import os
import socket
from pathlib import Path
from typing import Any

MAX_PATH = 100  # sun_path is 104 bytes on macOS


def listen(path: Path) -> socket.socket:
    """Bind and listen on `path`, owner-only."""
    if len(str(path)) > MAX_PATH:
        raise OSError(f"socket path too long ({len(str(path))} > {MAX_PATH}): {path}")
    if path.exists():
        path.unlink()
    sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    old = os.umask(0o177)
    try:
        sock.bind(str(path))
    finally:
        os.umask(old)
    os.chmod(path, 0o600)
    sock.listen(8)
    return sock


def read_line(conn: socket.socket) -> bytes:
    """Read up to the first newline."""
    buf = b""
    while b"\n" not in buf:
        chunk = conn.recv(65536)
        if not chunk:
            break
        buf += chunk
    return buf.split(b"\n", 1)[0]


def request(path: Path, op: str, timeout: float = 180.0, **fields: Any) -> dict[str, Any]:
    """Send one op to the agent and return its answer."""
    sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    sock.settimeout(timeout)
    try:
        sock.connect(str(path))
        sock.sendall(json.dumps({"op": op, **fields}).encode() + b"\n")
        line = read_line(sock)
    finally:
        sock.close()
    if not line:
        raise ConnectionResetError("the agent closed the connection without an answer")
    return json.loads(line)


def ask_to_end(path: Path, op: str) -> dict[str, Any] | None:
    """#14692: `stop` or `shutdown`; `None` when an agent that was ending took its socket away first. That is no proof
    that it is gone: only the run directory's lock is (`cli._wait_agent_gone`).
    Test: `tests.test_stop_paths.EndingAgentTest`.
    """
    try:
        return request(path, op)
    except (FileNotFoundError, ConnectionError):
        return None


def reachable(path: Path) -> bool:
    """Whether an agent answers on `path`."""
    if not path.exists():
        return False
    try:
        return bool(request(path, "ping", timeout=5).get("ok"))
    except OSError:
        return False


def patch_held(path: Path) -> str | None:
    """#14187: why a finished run does not end. From its agent, as run.json cannot be written on a full disk."""
    try:
        return request(path, "ping", timeout=5).get("patch_held") if path.exists() else None
    except (OSError, ValueError):
        return None                             # no agent
