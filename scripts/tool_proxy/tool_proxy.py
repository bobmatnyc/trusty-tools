#!/usr/bin/env python3
"""tool_proxy.py — Arm B proxy MCP server for the tool-loading study (#13697).

Why: Arm B measures an on-demand tool path against static full schemas
  (Arm A). A runner sees five small tools instead of the four trusty servers'
  ~127 full schemas, discovers tools by name and one line, asks host policy
  for one, and calls it through the proxy, where the deny check runs again.
  Design: ti13697-armb-design.md, posted on #13697; Architect rulings 21:43Z.
What: a stdio MCP server (newline-delimited JSON-RPC). It starts every server
  in `--servers` itself (proxy_upstream), lists their tools once, and serves:
    tool_index     {tools:[{id, line}]}: `<server>__<tool>` plus the first
                   description line, cut to 100 characters; never a schema
    tool_describe  the upstream tool definition exactly as declared
    tool_load      deny check, then marks the id loaded and returns its definition
    tool_check     deny check only; no side effect
    tool_call      deny check again, requires tool_load, forwards to the owning
                   server and returns its result (or JSON-RPC error) unchanged
  `tools/list` never changes and no `list_changed` is sent, so a runner that
  lists tools once can still call any loaded tool through `tool_call`.
  Every proxy failure is a result with `isError: true` and a JSON `code`.
  Deny check: proxy_policy. Metrics: proxy_metrics.
Test: scripts/tool_proxy/tests/test_tool_proxy.py.
Usage: tool_proxy.py --servers servers.json [--policy policy.toml]
    [--metrics-dir DIR] [--run-label LABEL] [--call-timeout S] [--start-timeout S]
  Exit 0 at stdin EOF; exit 2 when the servers config cannot be used.
"""

from __future__ import annotations

import argparse
import json
import os
import sys
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from typing import Any, BinaryIO

sys.path.insert(0, str(Path(__file__).resolve().parent))  # sibling modules under `python3 -I` too

import proxy_metrics  # noqa: E402
import proxy_policy  # noqa: E402
from proxy_upstream import ConfigError, Upstream, UpstreamError, load_servers  # noqa: E402

LINE_CAP = 100  # #13697: Architect ruling 3, name plus one line of at most 100 characters
SERVER_INFO = {"name": "tool-proxy", "version": "0.1.0"}
PROTOCOL_VERSIONS = ("2025-06-18", "2025-03-26", "2024-11-05")
JsonObj = dict[str, Any]

_ID = {"type": "string", "description": "Tool id from tool_index, `<server>__<tool>`."}
TOOLS: list[JsonObj] = [
    {
        "name": "tool_index",
        "description": (
            "Start here. Lists every tool behind this proxy as {id, line}: its id and one line on what it "
            "does. None is callable yet. To use one: tool_describe(id) for its full input schema, "
            "tool_load(id, reason) to ask host policy for it, then tool_call(id, arguments). Policy may "
            "deny a tool; a denied tool cannot be called. The index does not change during a session."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {"server": {"type": "string", "description": "Optional: list one server only."}},
            "additionalProperties": False,
        },
    },
    {
        "name": "tool_describe",
        "description": "Full definition (description and input schema) of one tool id from tool_index.",
        "inputSchema": {"type": "object", "properties": {"id": _ID}, "required": ["id"], "additionalProperties": False},
    },
    {
        "name": "tool_load",
        "description": "Ask host policy to authorize one tool id. On allow it returns the definition; "
        "then call the tool with tool_call.",
        "inputSchema": {
            "type": "object",
            "properties": {"id": _ID, "reason": {"type": "string", "description": "Why the task needs it."}},
            "required": ["id", "reason"],
            "additionalProperties": False,
        },
    },
    {
        "name": "tool_check",
        "description": "Ask whether host policy allows a tool id, without loading it.",
        "inputSchema": {"type": "object", "properties": {"id": _ID}, "required": ["id"], "additionalProperties": False},
    },
    {
        "name": "tool_call",
        "description": "Call a tool loaded with tool_load. Returns that tool's own result.",
        "inputSchema": {
            "type": "object",
            "properties": {"id": _ID, "arguments": {"type": "object", "description": "The tool's own arguments."}},
            "required": ["id", "arguments"],
            "additionalProperties": False,
        },
    },
]
TOOL_NAMES = frozenset(t["name"] for t in TOOLS)


def dumps(obj: object) -> str:
    """Compact JSON, non-ASCII kept, key order kept: the byte form sizes are measured on."""
    return json.dumps(obj, separators=(",", ":"), ensure_ascii=False)


def text_result(payload: JsonObj, is_error: bool = False) -> JsonObj:
    return {"content": [{"type": "text", "text": dumps(payload)}], "isError": is_error}


def error_result(code: str, message: str, **extra: Any) -> JsonObj:
    return text_result({"code": code, "message": message, **extra}, is_error=True)


def one_line(description: object) -> str:
    """First non-blank description line, stripped and cut to LINE_CAP characters."""
    for line in str(description or "").splitlines():
        if line.strip():
            return line.strip()[:LINE_CAP]
    return ""


class ToolProxy:
    """The five tools over a set of upstream servers. Thread-safe per request."""

    def __init__(
        self, upstreams: dict[str, Upstream], policy_path: str | None, call_timeout: float, start_timeout: float
    ) -> None:
        self.upstreams = upstreams
        self.policy_path = policy_path
        self.call_timeout = call_timeout
        self.start_timeout = start_timeout
        self.loaded: set[str] = set()
        self._defs: dict[str, tuple[Upstream, JsonObj]] = {}
        self._ready = threading.Event()
        self._lock = threading.Lock()

    def start(self) -> None:
        """Start every upstream in parallel; `_ready` is set once all have finished or failed."""
        threads = [
            threading.Thread(target=u.start, args=(self.start_timeout,), daemon=True) for u in self.upstreams.values()
        ]
        for t in threads:
            t.start()

        def finish() -> None:
            for t in threads:
                t.join()
            for up in self.upstreams.values():
                for tool in up.tools:
                    self._defs.setdefault(f"{up.name}__{tool['name']}", (up, tool))
            self._ready.set()

        threading.Thread(target=finish, daemon=True).start()

    def close(self) -> None:
        for up in self.upstreams.values():
            up.close()

    def _wait(self) -> None:
        self._ready.wait(self.start_timeout + 5)

    def _resolve(self, args: JsonObj) -> tuple[str, Upstream, JsonObj] | JsonObj:
        """Map `args.id` to (id, upstream, definition), or return an error result."""
        tool_id = args.get("id")
        if not isinstance(tool_id, str) or not tool_id:
            return error_result("bad_arguments", "id must be a non-empty string")
        self._wait()
        hit = self._defs.get(tool_id)
        if hit is not None:
            return tool_id, hit[0], hit[1]
        server = tool_id.split("__", 1)[0]
        up = self.upstreams.get(server)
        if up is not None and (up.error or not self._ready.is_set()):
            return error_result("backend_unavailable", up.error or f"{server} has not started", id=tool_id)
        return error_result("unknown_tool", f"no tool {tool_id!r}; see tool_index", id=tool_id)

    def _deny(self, tool_id: str, meta: JsonObj) -> JsonObj | None:
        """Run the deny check; record it in `meta`; return a deny result or None on allow."""
        d = proxy_policy.check(self.policy_path, tool_id)
        meta.update(decision="allow" if d.allow else "deny", rule=d.rule)
        if d.allow:
            return None
        meta["code"] = d.code
        return error_result(
            d.code or "denied", d.detail or f"policy denies {tool_id}", decision="deny", id=tool_id, rule=d.rule
        )

    def tool_index(self, args: JsonObj, meta: JsonObj) -> JsonObj:
        server = args.get("server")
        if server is not None and server not in self.upstreams:
            return error_result("bad_arguments", f"no server {server!r}; servers: {sorted(self.upstreams)}")
        self._wait()
        names = [server] if server else list(self.upstreams)
        entries = [
            {"id": f"{n}__{t['name']}", "line": one_line(t.get("description"))}
            for n in names
            for t in self.upstreams[n].tools
        ]
        down = [
            {"server": n, "code": "backend_unavailable", "message": self.upstreams[n].error or "not started"}
            for n in names
            if self.upstreams[n].error or not self._ready.is_set()
        ]
        payload: JsonObj = {"tools": entries}
        if down:
            payload.update(partial=True, unavailable=down)
            meta["code"] = "backend_unavailable"
        return text_result(payload, is_error=bool(down) and not entries)

    def tool_describe(self, args: JsonObj, meta: JsonObj) -> JsonObj:
        hit = self._resolve(args)
        if isinstance(hit, dict):
            return hit
        tool_id, up, tool = hit
        denied = self._deny(tool_id, meta)
        if denied is not None:
            return denied
        return text_result({"id": tool_id, "server": up.name, "tool": tool})

    def tool_check(self, args: JsonObj, meta: JsonObj) -> JsonObj:
        hit = self._resolve(args)
        if isinstance(hit, dict):
            return hit
        tool_id = hit[0]
        denied = self._deny(tool_id, meta)
        if denied is not None:
            return denied
        return text_result({"decision": "allow", "id": tool_id, "rule": meta["rule"]})

    def tool_load(self, args: JsonObj, meta: JsonObj) -> JsonObj:
        hit = self._resolve(args)
        if isinstance(hit, dict):
            return hit
        tool_id, up, tool = hit
        meta["reason"] = args.get("reason") if isinstance(args.get("reason"), str) else None
        denied = self._deny(tool_id, meta)
        if denied is not None:
            return denied
        with self._lock:
            self.loaded.add(tool_id)
        return text_result({"decision": "allow", "id": tool_id, "rule": meta["rule"], "tool": tool})

    def tool_call(self, args: JsonObj, meta: JsonObj) -> JsonObj:
        """Returns `{"result": ...}` or `{"error": ...}`: the upstream reply is passed through unchanged."""
        hit = self._resolve(args)
        if isinstance(hit, dict):
            return {"result": hit}
        tool_id, up, tool = hit
        denied = self._deny(tool_id, meta)  # #13697: authorization is enforced at use, on every call
        if denied is not None:
            return {"result": denied}
        with self._lock:
            loaded = tool_id in self.loaded
        if not loaded:
            meta["code"] = "not_loaded"
            return {"result": error_result("not_loaded", f"call tool_load for {tool_id} first", id=tool_id)}
        arguments = args.get("arguments", {})
        if not isinstance(arguments, dict):
            meta["code"] = "bad_arguments"
            return {"result": error_result("bad_arguments", "arguments must be an object", id=tool_id)}
        t0 = time.monotonic()
        try:
            resp = up.request("tools/call", {"name": tool["name"], "arguments": arguments}, self.call_timeout)
        except UpstreamError as exc:
            meta["code"] = exc.code
            return {"result": error_result(exc.code, str(exc), id=tool_id)}
        finally:
            meta.update(upstream_round_trips=1, upstream_ms=round((time.monotonic() - t0) * 1000, 1))
        if "error" in resp:
            meta["code"] = "upstream_rpc_error"
            return {"error": resp["error"]}
        result = resp.get("result")
        meta["is_error"] = bool(isinstance(result, dict) and result.get("isError"))
        return {"result": result}

    def handle(self, msg: JsonObj, meta: JsonObj) -> JsonObj:
        """Answer one JSON-RPC request with `{"result": ...}` or `{"error": ...}`."""
        method = msg.get("method")
        params = msg.get("params") if isinstance(msg.get("params"), dict) else {}
        if method == "initialize":
            asked = params.get("protocolVersion")
            version = asked if asked in PROTOCOL_VERSIONS else PROTOCOL_VERSIONS[-1]
            return {
                "result": {
                    "protocolVersion": version,
                    "capabilities": {"tools": {"listChanged": False}},
                    "serverInfo": SERVER_INFO,
                }
            }
        if method == "ping":
            return {"result": {}}
        if method == "tools/list":
            return {"result": {"tools": TOOLS}}
        if method != "tools/call":
            return {"error": {"code": -32601, "message": f"method not found: {method}"}}
        name = params.get("name")
        meta["tool"] = name
        args = params.get("arguments") if isinstance(params.get("arguments"), dict) else {}
        if isinstance(args.get("id"), str):
            meta["id"] = args["id"]
        if name not in TOOL_NAMES:
            return {"result": error_result("unknown_tool", f"no proxy tool {name!r}; tools: {sorted(TOOL_NAMES)}")}
        if name == "tool_call":
            return self.tool_call(args, meta)
        return {"result": getattr(self, str(name))(args, meta)}


def serve(proxy: ToolProxy, metrics: proxy_metrics.MetricsLog, stdin: BinaryIO, stdout: BinaryIO) -> None:
    """Read requests until EOF; answer each on a worker thread; write one metrics record per request."""
    write_lock = threading.Lock()

    def process(line: bytes) -> None:
        t0 = time.monotonic()
        meta: JsonObj = {}
        try:
            msg = json.loads(line)
        except ValueError:
            msg = None
        if not isinstance(msg, dict):
            reply: JsonObj = {"error": {"code": -32700, "message": "parse error"}}
            msg = {"id": None}
        elif "id" not in msg:
            return  # a notification: nothing to answer
        elif metrics.failed:  # #13697: refuse to serve once a record was lost; the run is invalid
            reply = {"error": {"code": -32603, "message": f"tool-proxy stopped serving: {metrics.failed}"}}
        else:
            try:
                reply = proxy.handle(msg, meta)
            except Exception as exc:  # one bad request must not stop the server; it never allows
                print(f"tool-proxy: internal error: {exc!r}", file=sys.stderr)
                reply = {"error": {"code": -32603, "message": f"internal error: {exc}"}}
        out = dumps({"jsonrpc": "2.0", "id": msg.get("id"), **reply}).encode("utf-8")
        result = reply.get("result")
        meta.setdefault("is_error", bool("error" in reply or (isinstance(result, dict) and result.get("isError"))))
        method = str(msg.get("method"))
        try:
            metrics.record(
                method=method,
                kind=proxy_metrics.kind_of(method, meta.get("tool")),
                request_bytes=len(line),
                response_bytes=len(out),
                content_text_bytes=proxy_metrics.content_text_bytes(result),
                round_trips=1,
                ms=round((time.monotonic() - t0) * 1000, 1),
                **meta,
            )
        except proxy_metrics.MetricsError as exc:
            print(f"tool-proxy: {exc}; this run is invalid", file=sys.stderr)
        with write_lock:  # after the record, so a lost record is known before the runner sees the reply
            stdout.write(out + b"\n")
            stdout.flush()

    with ThreadPoolExecutor(max_workers=8) as pool:
        for raw in stdin:
            line = raw.rstrip(b"\r\n")
            if line.strip():
                pool.submit(process, line)


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="Arm B proxy MCP server (#13697).")
    ap.add_argument("--servers", required=True, help='JSON file: {"mcpServers": {name: {command, args, env}}}')
    ap.add_argument("--policy", help="TOML deny-check policy; absent, every tool is denied")
    ap.add_argument("--metrics-dir", default=os.environ.get("TOOL_PROXY_METRICS_DIR"))
    ap.add_argument("--run-label", default=os.environ.get("TOOL_PROXY_RUN_LABEL", "run"))
    ap.add_argument("--call-timeout", type=float, default=120.0)
    ap.add_argument("--start-timeout", type=float, default=60.0)
    opts = ap.parse_args(argv)
    try:
        servers = load_servers(opts.servers)
    except ConfigError as exc:
        print(f"tool-proxy: {exc}", file=sys.stderr)
        return 2
    try:
        metrics = proxy_metrics.MetricsLog(opts.metrics_dir, opts.run_label)
    except OSError as exc:
        print(f"tool-proxy: metrics target unwritable: {exc}", file=sys.stderr)
        return 2
    proxy = ToolProxy(
        {n: Upstream(n, e) for n, e in servers.items()}, opts.policy, opts.call_timeout, opts.start_timeout
    )
    proxy.start()
    try:
        serve(proxy, metrics, sys.stdin.buffer, sys.stdout.buffer)
    finally:
        proxy.close()
    if metrics.failed:
        print(f"tool-proxy: exiting 1: {metrics.failed}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
