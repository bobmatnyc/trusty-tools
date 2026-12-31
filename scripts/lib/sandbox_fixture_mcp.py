"""sandbox_fixture_mcp.py: a stdio MCP server that lists recorded tools and runs none (#14169).

Why: a parity rerun must load each MCP server the assistant's config names, so
ta's prompt builder offers the same tools it offers live. A real connector
would reach the network, a token or the Keychain.
What: reads TOOLS_JSON once, a JSON list of {"name", "description",
"inputSchema"} objects (the server's recorded tools/list). Answers
`initialize` and `tools/list` from it, echoing each request id; answers every
`tools/call` with an MCP error result, because ta's fixture layer
(TA_ASK_TOOL_FIXTURE) answers each call before it could reach a server.
Notifications get no reply. Standard library json and sys only: no network,
no file read after start, no write.
Usage: python3 -I sandbox_fixture_mcp.py NAME TOOLS_JSON
Test: scripts/sandbox_fixture_mcp_selftest.sh.
"""
import json
import sys

NOT_RUN = "sandbox stub: calls are answered by the engine's fixture layer; nothing ran"


def tools_from(path):
    """The recorded tool list at `path`; each entry needs a string name."""
    with open(path, encoding="utf-8") as handle:
        tools = json.load(handle)
    if not isinstance(tools, list) or not all(isinstance(t, dict) and isinstance(t.get("name"), str) for t in tools):
        raise SystemExit("sandbox_fixture_mcp: TOOLS_JSON must be a list of tools with names")
    return [{"name": t["name"], "description": t.get("description", ""),
             "inputSchema": t.get("inputSchema", {"type": "object", "properties": {}})} for t in tools]


def reply(name, tools, message):
    """The response to one JSON-RPC `message`, or None for a notification or unknown method."""
    if "id" not in message:
        return None
    method, rid = message.get("method"), message["id"]
    if method == "initialize":
        result = {"protocolVersion": "2024-11-05", "capabilities": {"tools": {}},
                  "serverInfo": {"name": f"{name}-fixture-stub", "version": "0.1.0"}}
    elif method == "tools/list":
        result = {"tools": tools}
    elif method == "tools/call":
        result = {"content": [{"type": "text", "text": NOT_RUN}], "isError": True}
    else:
        return {"jsonrpc": "2.0", "id": rid, "error": {"code": -32601, "message": "method not found"}}
    return {"jsonrpc": "2.0", "id": rid, "result": result}


def main(argv):
    if len(argv) != 3:
        raise SystemExit("usage: sandbox_fixture_mcp.py NAME TOOLS_JSON")
    name, tools = argv[1], tools_from(argv[2])
    for line in sys.stdin:
        try:
            message = json.loads(line)
        except ValueError:
            continue
        out = reply(name, tools, message) if isinstance(message, dict) else None
        if out is not None:
            sys.stdout.write(json.dumps(out) + "\n")
            sys.stdout.flush()


if __name__ == "__main__":
    main(sys.argv)
