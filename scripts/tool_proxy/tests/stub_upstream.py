#!/usr/bin/env python3
"""stub_upstream.py — a stub upstream MCP stdio server for the tool-proxy tests (#13697).

Why: the tests must not start the real trusty servers; this stands in for one.
What: `stub_upstream.py --name NAME [--page-size N] [--crash]`. Serves
  `initialize`, `tools/list` (paged through `nextCursor`) and `tools/call` for
  `TOOLS[NAME]`. Writes compact UTF-8 JSON, as serde_json does. Tools:
  `echo` returns {server, tool, arguments}; `fail` returns an `isError`
  result; `rpc_error` answers with a JSON-RPC error; `slow` sleeps 3 s.
  `--crash` exits before the handshake.
Test: used by scripts/tool_proxy/tests/test_tool_proxy.py.
"""

from __future__ import annotations

import argparse
import json
import sys
import time

_OBJ = {"type": "object", "properties": {"text": {"type": "string"}}, "additionalProperties": False}
TOOLS: dict[str, list[dict[str, object]]] = {
    "alpha": [
        {"name": "echo", "description": "Echo the arguments back.\nSecond line is never indexed.", "inputSchema": _OBJ},
        {"name": "fail", "description": "Always returns an error result.", "inputSchema": {"type": "object"}},
        {"name": "rpc_error", "description": "Answers with a JSON-RPC error.", "inputSchema": {"type": "object"}},
        {"name": "slow", "description": "Sleeps three seconds.", "inputSchema": {"type": "object"}},
        {
            "name": "long_desc",
            "description": "Résumé search — " + "a very long first line " * 8 + "\n\nmore detail",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": {"type": "string", "description": "Query text, e.g. “café”."},
                    "filters": {"type": "array", "items": {"type": "object", "properties": {"k": {"type": "integer"}}}},
                    "limit": {"type": "number", "default": 1.5},
                },
                "required": ["query"],
            },
            "annotations": {"readOnlyHint": True},
        },
    ],
    "beta": [
        {"name": "echo", "description": "Beta echo.", "inputSchema": _OBJ},
        {"name": "secret", "description": "A tool the test policy denies.", "inputSchema": {"type": "object"}},
    ],
}


def send(msg: dict[str, object]) -> None:
    sys.stdout.write(json.dumps(msg, separators=(",", ":"), ensure_ascii=False) + "\n")
    sys.stdout.flush()


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--name", required=True)
    ap.add_argument("--page-size", type=int, default=2)
    ap.add_argument("--crash", action="store_true")
    opts = ap.parse_args()
    if opts.crash:
        print("stub_upstream: crashing on purpose", file=sys.stderr)
        return 3
    tools = TOOLS[opts.name]
    for raw in sys.stdin:
        msg = json.loads(raw)
        if "id" not in msg:
            continue
        method, params, rid = msg.get("method"), msg.get("params") or {}, msg["id"]
        if method == "initialize":
            send(
                {
                    "jsonrpc": "2.0",
                    "id": rid,
                    "result": {
                        "protocolVersion": params["protocolVersion"],
                        "capabilities": {"tools": {}},
                        "serverInfo": {"name": f"stub-{opts.name}", "version": "0"},
                    },
                }
            )
        elif method == "tools/list":
            start = int(params.get("cursor") or 0)
            page: dict[str, object] = {"tools": tools[start : start + opts.page_size]}
            if start + opts.page_size < len(tools):
                page["nextCursor"] = str(start + opts.page_size)
            send({"jsonrpc": "2.0", "id": rid, "result": page})
        elif method == "tools/call":
            name, args = params.get("name"), params.get("arguments")
            if name == "rpc_error":
                send({"jsonrpc": "2.0", "id": rid, "error": {"code": -32000, "message": "stub rpc failure"}})
                continue
            if name == "slow":
                time.sleep(3)
            body = {"server": opts.name, "tool": name, "arguments": args}
            result = {
                "content": [{"type": "text", "text": json.dumps(body, ensure_ascii=False)}],
                "isError": name == "fail",
            }
            send({"jsonrpc": "2.0", "id": rid, "result": result})
        else:
            send({"jsonrpc": "2.0", "id": rid, "error": {"code": -32601, "message": "no such method"}})
    return 0


if __name__ == "__main__":
    sys.exit(main())
