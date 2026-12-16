"""Live check of page_capture_network in the owner's signed-in Chrome (#13580). Not run in CI.

Why: the fake-Chrome tests (tests/js/netcapture.test.mjs) and the broker tests cannot show what Chrome's real
network events carry for a signed-in page, nor that the shipped extension and broker strip it before the write.
What: drives `trusty-browser-mcp` over stdio as an agent would: `browser_connect`, `browser_select` on the tab
named by TB_LIVE_TAB (which yields the lease), then one `page_capture_network` into a fresh private directory,
then `browser_release`. It asserts on the file without printing any of its contents: mode 0600, entries > 0,
non-zero redaction counts, no `Bearer ` credential and no cookie value left. A failed assertion names the check,
never the offending text.
Run (needs the signed-in profile and an open tab on the page to capture):
  TB_LIVE_TAB=<tab id> [TB_LIVE_PROFILE=<profile>] [TB_LIVE_URL_FILTER=/api/] [TB_MCP=<path>] \
    python3 -m pytest -q crates/trusty-browser/tests/extension/test_netcapture_live.py
Without TB_LIVE_TAB every test is skipped.
Test: `test_a_live_capture_is_private_redacted_and_summary_only`.
"""

import json
import os
import re
import shutil
import stat
import subprocess
import tempfile
from pathlib import Path

import pytest

TAB = os.environ.get("TB_LIVE_TAB")
pytestmark = pytest.mark.skipif(not TAB, reason="live check: set TB_LIVE_TAB to a tab id in the signed-in profile")

MCP = os.environ.get("TB_MCP") or shutil.which("trusty-browser-mcp") or "trusty-browser-mcp"
SUMMARY_KEYS = ["ok", "path", "entries", "bytes", "truncated", "redactions"]
# A cookie or credential value that survived: anything after these that is not the mask.
LEFT = [
    re.compile(r"Bearer (?!\[REDACTED\])[A-Za-z0-9._~+/=-]{8,}"),
    re.compile(r'"(?:cookie|set-cookie)"\s*:\s*"(?!\[REDACTED\]")', re.IGNORECASE),
]


class Mcp:
    """One `trusty-browser-mcp` process spoken to as JSON-RPC lines on stdio."""

    def __init__(self):
        self.proc = subprocess.Popen(
            [MCP], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True
        )
        self.next = 0
        self.rpc("initialize", {"protocolVersion": "2025-06-18", "capabilities": {},
                                "clientInfo": {"name": "netcapture-live", "version": "0"}})
        self.notify("notifications/initialized")

    def notify(self, method):
        self.proc.stdin.write(json.dumps({"jsonrpc": "2.0", "method": method}) + "\n")
        self.proc.stdin.flush()

    def rpc(self, method, params):
        self.next += 1
        self.proc.stdin.write(json.dumps({"jsonrpc": "2.0", "id": self.next, "method": method,
                                          "params": params}) + "\n")
        self.proc.stdin.flush()
        return json.loads(self.proc.stdout.readline())

    def tool(self, name, arguments):
        result = self.rpc("tools/call", {"name": name, "arguments": arguments})["result"]
        # Only the error flag is reported: an error text never carries capture content, but the check stays terse.
        assert result.get("isError") is False, f"{name} failed"
        return result["structuredContent"]

    def close(self):
        self.proc.stdin.close()
        self.proc.wait(timeout=10)


def test_a_live_capture_is_private_redacted_and_summary_only():
    out_dir = Path(tempfile.mkdtemp(prefix="tb-netcap-"))
    os.chmod(out_dir, 0o700)
    out = out_dir / "live.jsonl"
    mcp = Mcp()
    try:
        connect = {"profile": os.environ["TB_LIVE_PROFILE"]} if os.environ.get("TB_LIVE_PROFILE") else {}
        mcp.tool("browser_connect", connect)
        lease = mcp.tool("browser_select", {"tab": int(TAB)})["lease"]
        args = {"lease": lease, "window_ms": 15000, "until": "idle", "out_path": str(out), "reload": True}
        if os.environ.get("TB_LIVE_URL_FILTER"):
            args.update(include_bodies=True, url_filter=os.environ["TB_LIVE_URL_FILTER"])
        summary = mcp.tool("page_capture_network", args)
        mcp.tool("browser_release", {"lease": lease})
    finally:
        mcp.close()
    try:
        assert list(summary) == SUMMARY_KEYS, "the result carries more than the summary"
        assert summary["path"] == str(out), "the file is not at out_path"
        mode = stat.S_IMODE(out.stat().st_mode)
        assert mode == 0o600, f"file mode {oct(mode)}"
        assert summary["entries"] > 0, "nothing was captured"
        counts = summary["redactions"]
        assert counts["headers"] > 0, "no header was redacted"
        text = out.read_text()
        assert len(text.splitlines()) == summary["entries"], "entry count differs from the file"
        for pattern in LEFT:
            assert not pattern.search(text), f"a credential survived ({pattern.pattern[:20]}...)"
        for line in text.splitlines():
            entry = json.loads(line)
            assert "#" not in entry["url"], "a fragment survived"
            query = entry["url"].partition("?")[2]
            assert all(p.endswith("=[REDACTED]") or "=" not in p for p in query.split("&") if p), \
                "a query value survived"
    finally:
        shutil.rmtree(out_dir, ignore_errors=True)
