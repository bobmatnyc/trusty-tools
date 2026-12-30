#!/usr/bin/env python3
"""fake_architect_mcp.py — a stand-in Architect MCP server for test_voice_test_report.py (#14013).

Why: the reporter's tests must never reach the real Architect inbox.
What: speaks newline-delimited JSON-RPC on stdio like `trusty-architect-mcp serve`
  (initialize, tools/call architect_send | architect_get_reply) and appends each
  tools/call to FAKE_ARCHITECT_LOG as one JSON line. FAKE_ARCHITECT_MODE picks the
  behaviour: ok (default), refuse (isError result), crash (exit 3, no reply),
  hang (sleep past the client timeout). FAKE_ARCHITECT_REPLY is the get_reply text;
  unset means "pending", as the real server answers with no reply.
Test: drives scripts/tests/test_voice_test_report.py.
"""

import hashlib
import json
import os
import sys
import time


def result(rid, text, is_error=False):
    body = {"content": [{"type": "text", "text": text}], "isError": is_error}
    return {"jsonrpc": "2.0", "id": rid, "result": body}


def main():
    mode = os.environ.get("FAKE_ARCHITECT_MODE", "ok")
    log = os.environ.get("FAKE_ARCHITECT_LOG")
    for raw in sys.stdin:
        line = raw.strip()
        if not line:
            continue
        req = json.loads(line)
        rid = req.get("id")
        if rid is None:
            continue  # a notification
        if req.get("method") == "initialize":
            out = {"jsonrpc": "2.0", "id": rid, "result": {"protocolVersion": "2025-06-18",
                                                            "capabilities": {"tools": {}},
                                                            "serverInfo": {"name": "architect"}}}
        else:
            params = req.get("params", {})
            if log:
                with open(log, "a", encoding="utf-8") as f:
                    f.write(json.dumps(params) + "\n")
            if mode == "crash":
                sys.exit(3)
            if mode == "hang":
                time.sleep(30)
            if mode == "refuse":
                out = result(rid, "refused: text contains control characters", True)
            elif params.get("name") == "architect_send":
                text = params["arguments"]["text"]
                mid = hashlib.sha1((text + str(time.time_ns())).encode()).hexdigest()[:12]
                out = result(rid, f"queued id={mid} kind=blocker. Read the answer with architect_get_reply(id).")
            else:
                reply = os.environ.get("FAKE_ARCHITECT_REPLY")
                out = result(rid, f"[2026-12-21T20:00:00Z] {reply}" if reply else "pending")
        sys.stdout.write(json.dumps(out) + "\n")
        sys.stdout.flush()


if __name__ == "__main__":
    main()
