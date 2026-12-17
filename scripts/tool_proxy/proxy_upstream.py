"""proxy_upstream.py — the proxy's MCP stdio client for one upstream server (#13697).

Why: Arm B puts one proxy in front of the four trusty MCP servers. The proxy
  starts each server itself, lists its tools once, and forwards `tool_call`
  to it. The commands come from a config file, so the same proxy runs on
  macOS and on a Linux build host.
What: `load_servers(path)` reads `{"mcpServers": {name: {command, args, env,
  cwd}}}` (the `.mcp.json` shape). `Upstream.start()` spawns one server,
  sends `initialize` and `notifications/initialized`, and pages `tools/list`
  through `nextCursor`. A reader thread routes responses to waiting callers
  by JSON-RPC id. `request()` returns the server's response message as
  received. A server that exits fails every waiting call as
  `backend_unavailable`; a call past its timeout raises `backend_timeout`.
Test: scripts/tool_proxy/tests/test_tool_proxy.py (`CallTests`, `IndexTests`, `ConfigTests`).
"""

from __future__ import annotations

import json
import os
import queue
import subprocess
import sys
import threading
from typing import Any

CHILD_PROTOCOL_VERSION = "2024-11-05"  # what crates/trusty-mcp answers
JsonObj = dict[str, Any]


class UpstreamError(Exception):
    """A failed upstream exchange; `code` is `backend_unavailable` or `backend_timeout`."""

    def __init__(self, code: str, message: str) -> None:
        super().__init__(message)
        self.code = code


class ConfigError(Exception):
    """The servers config file is missing or malformed."""


def _str_list(value: object, what: str) -> list[str]:
    if not isinstance(value, list) or not all(isinstance(v, str) for v in value):
        raise ConfigError(f"{what} must be a list of strings")
    return value


def load_servers(path: str) -> dict[str, JsonObj]:
    """Read the upstream servers config; raise ConfigError on any problem."""
    try:
        with open(path, encoding="utf-8") as fh:
            data = json.load(fh)
    except (OSError, ValueError) as exc:
        raise ConfigError(f"cannot read servers config {path}: {exc}") from exc
    servers = data.get("mcpServers") if isinstance(data, dict) else None
    if not isinstance(servers, dict) or not servers:
        raise ConfigError("servers config needs a non-empty mcpServers object")
    out: dict[str, JsonObj] = {}
    for name, entry in servers.items():
        if "__" in name or not name:
            raise ConfigError(f"server name {name!r} must be non-empty and must not contain '__'")
        if not isinstance(entry, dict) or not isinstance(entry.get("command"), str):
            raise ConfigError(f"server {name!r} needs a string command")
        if entry.get("type", "stdio") != "stdio":
            raise ConfigError(f"server {name!r}: only stdio servers are supported")
        env = entry.get("env", {})
        if not isinstance(env, dict) or not all(isinstance(v, str) for v in env.values()):
            raise ConfigError(f"server {name!r}: env must map names to strings")
        cwd = entry.get("cwd")
        if cwd is not None and not isinstance(cwd, str):
            raise ConfigError(f"server {name!r}: cwd must be a string")
        out[name] = {
            "command": entry["command"],
            "args": _str_list(entry.get("args", []), f"server {name!r} args"),
            "env": env,
            "cwd": cwd,
        }
    return out


class Upstream:
    """One upstream MCP stdio server, its tool list, and a request channel to it."""

    def __init__(self, name: str, entry: JsonObj) -> None:
        self.name = name
        self.entry = entry
        self.tools: list[JsonObj] = []
        self.error: str | None = None
        self._proc: subprocess.Popen[bytes] | None = None
        self._pending: dict[int, queue.Queue[JsonObj | None]] = {}
        self._lock = threading.Lock()
        self._write_lock = threading.Lock()
        self._next_id = 0
        self._alive = False

    def start(self, timeout: float) -> None:
        """Spawn, handshake and list tools; on failure set `self.error` instead of raising."""
        try:
            env = {**os.environ, **self.entry["env"]}
            self._proc = subprocess.Popen(
                [self.entry["command"], *self.entry["args"]],
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=sys.stderr,
                env=env,
                cwd=self.entry["cwd"],
            )
            self._alive = True
            threading.Thread(target=self._read_loop, name=f"upstream-{self.name}", daemon=True).start()
            init = self.request(
                "initialize",
                {
                    "protocolVersion": CHILD_PROTOCOL_VERSION,
                    "capabilities": {},
                    "clientInfo": {"name": "tool-proxy", "version": "0.1.0"},
                },
                timeout,
            )
            if "error" in init:
                raise UpstreamError("backend_unavailable", f"initialize failed: {init['error']}")
            self._send({"jsonrpc": "2.0", "method": "notifications/initialized"})
            self.tools = self._list_tools(timeout)
        except Exception as exc:  # #13697: any start failure marks the server unavailable, never silent
            self.error = f"{self.name}: {type(exc).__name__}: {exc}"
            print(f"tool-proxy: upstream {self.error}", file=sys.stderr)
            self.close()

    def _list_tools(self, timeout: float) -> list[JsonObj]:
        tools: list[JsonObj] = []
        cursor: str | None = None
        while True:
            params: JsonObj = {"cursor": cursor} if cursor else {}
            resp = self.request("tools/list", params, timeout)
            result = resp.get("result")
            if not isinstance(result, dict) or not isinstance(result.get("tools"), list):
                raise UpstreamError("backend_unavailable", f"tools/list failed: {resp.get('error', resp)}")
            tools.extend(t for t in result["tools"] if isinstance(t, dict) and isinstance(t.get("name"), str))
            cursor = result.get("nextCursor")
            if not cursor:
                return tools

    def request(self, method: str, params: JsonObj, timeout: float) -> JsonObj:
        """Send one request; return the response message (`result` or `error`) unchanged."""
        slot: queue.Queue[JsonObj | None] = queue.Queue(maxsize=1)
        with self._lock:
            if not self._alive:
                raise UpstreamError("backend_unavailable", f"{self.name} is not running")
            self._next_id += 1
            req_id = self._next_id
            self._pending[req_id] = slot
        try:
            self._send({"jsonrpc": "2.0", "id": req_id, "method": method, "params": params})
            try:
                resp = slot.get(timeout=timeout)
            except queue.Empty as exc:
                raise UpstreamError("backend_timeout", f"{self.name} gave no answer to {method} in {timeout}s") from exc
        finally:
            with self._lock:
                self._pending.pop(req_id, None)
        if resp is None:
            raise UpstreamError("backend_unavailable", f"{self.name} exited during {method}")
        return resp

    def _send(self, msg: JsonObj) -> None:
        proc = self._proc
        if proc is None or proc.stdin is None:
            raise UpstreamError("backend_unavailable", f"{self.name} is not running")
        line = json.dumps(msg, separators=(",", ":"), ensure_ascii=False).encode("utf-8") + b"\n"
        try:
            with self._write_lock:
                proc.stdin.write(line)
                proc.stdin.flush()
        except (BrokenPipeError, OSError, ValueError) as exc:
            raise UpstreamError("backend_unavailable", f"{self.name} closed its input: {exc}") from exc

    def _read_loop(self) -> None:
        proc = self._proc
        assert proc is not None and proc.stdout is not None
        for raw in proc.stdout:
            try:
                msg = json.loads(raw)
            except ValueError:
                print(f"tool-proxy: {self.name} wrote a non-JSON line", file=sys.stderr)
                continue
            if not isinstance(msg, dict):
                continue
            if "method" in msg:
                if "id" in msg:  # a server-to-client request: the proxy offers no client features
                    err = {"code": -32601, "message": "tool-proxy does not serve client requests"}
                    try:
                        self._send({"jsonrpc": "2.0", "id": msg["id"], "error": err})
                    except UpstreamError:
                        pass
                continue
            with self._lock:
                slot = self._pending.get(msg.get("id")) if isinstance(msg.get("id"), int) else None
            if slot is not None:
                try:
                    slot.put_nowait(msg)
                except queue.Full:  # a duplicate id from the server; keep the first answer
                    pass
        with self._lock:
            self._alive = False
            for slot in self._pending.values():
                try:
                    slot.put_nowait(None)
                except queue.Full:  # its answer already arrived; leave it
                    pass

    def close(self) -> None:
        """Close the server's input and wait briefly for it to exit; terminate it if it does not."""
        proc = self._proc
        if proc is None:
            return
        try:
            if proc.stdin is not None:
                proc.stdin.close()
            proc.wait(timeout=3)
        except (OSError, subprocess.TimeoutExpired):
            proc.terminate()
            try:
                proc.wait(timeout=3)
            except subprocess.TimeoutExpired:
                proc.kill()
