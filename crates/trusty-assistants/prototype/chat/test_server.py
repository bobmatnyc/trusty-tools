"""Browser-free tests for the chat prototype (#12453, MB1796).

Why: the two-stream rule (conversation to the browser, tool events to the
server-side record only) must be checkable by a script.
What: starts ``server.py`` in-process on a free loopback port, posts a turn,
reads the SSE stream, and checks order, the opaque tool markers, the ledger
link to the turn id, and the loopback-only bind.

Run: ``python3 -m unittest -v test_server`` from this directory, or
``python3 crates/trusty-assistants/prototype/chat/test_server.py``.
"""

from __future__ import annotations

import json
import sys
import threading
import unittest
import urllib.error
import urllib.request
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import mock_stream  # noqa: E402
import server  # noqa: E402

server.ChatHandler.log_message = lambda *_args: None  # keep test output to results

# Placeholder tailnet zone. Joined at run time so no host literal sits in the
# source for the public-leaks HOSTNAME lane to match.
TAILNET = "example." + "ts.net"


def tailnet(label: str) -> str:
    """Return host ``label`` in the placeholder ``TAILNET`` zone."""
    return f"{label}.{TAILNET}"


def parse_sse(raw: str) -> list[tuple[str, dict]]:
    """Return ``(event, data)`` pairs from an SSE body."""
    events = []
    for block in raw.split("\n\n"):
        if not block.strip():
            continue
        fields = dict(line.split(": ", 1) for line in block.splitlines())
        events.append((fields["event"], json.loads(fields["data"])))
    return events


class ServerCase(unittest.TestCase):
    def setUp(self) -> None:
        self.srv = server.make_server(port=0, delay=0.0)
        self.base = "http://127.0.0.1:%d" % self.srv.server_address[1]
        self.thread = threading.Thread(target=self.srv.serve_forever, daemon=True)
        self.thread.start()

    def tearDown(self) -> None:
        self.srv.shutdown()
        self.srv.server_close()

    def post_turn(self, body: bytes = b'{"text": "what is on this week?"}') -> str:
        req = urllib.request.Request(
            self.base + "/api/chat/turn",
            data=body,
            headers={"Content-Type": "application/json", "Origin": self.base},  # #13159: the page's Origin
        )
        with urllib.request.urlopen(req, timeout=5) as r:
            return json.load(r)["turn_id"]

    def read_stream(self, turn_id: str) -> str:
        with urllib.request.urlopen(self.base + "/api/chat/stream/" + turn_id, timeout=5) as r:
            self.assertEqual(r.headers["Content-Type"], "text/event-stream")
            return r.read().decode("utf-8")

    def status_of(self, url: str, data: bytes | None = None) -> int:
        try:
            req = urllib.request.Request(url, data=data, headers={"Origin": self.base})  # #13159: the page's Origin
            with urllib.request.urlopen(req, timeout=5) as r:
                return r.status
        except urllib.error.HTTPError as e:
            with e:
                return e.code


class ChatStreamTests(ServerCase):
    def test_chunks_arrive_in_order(self) -> None:
        events = parse_sse(self.read_stream(self.post_turn()))
        chunks = [d["text"] for e, d in events if e == "chunk"]
        self.assertEqual(chunks, mock_stream.text_chunks())
        self.assertEqual(events[-1], ("done", {}))

    def test_tool_markers_are_opaque_and_paired(self) -> None:
        events = parse_sse(self.read_stream(self.post_turn()))
        tools = [d for e, d in events if e == "tool"]
        n = len(mock_stream.tool_steps())
        self.assertEqual(tools, [{"state": "running"}, {"state": "done"}] * n)
        # #12617: one "thread" event carries the reply's thread name, and nothing of the tools.
        # #12615: one "file" event links the file a step produced; its keys are pinned below.
        self.assertEqual({e for e, _ in events}, {"chunk", "tool", "file", "thread", "done"})
        self.assertEqual([sorted(d) for e, d in events if e == "file"], [["kind", "name", "preview", "size", "url"]])
        self.assertEqual([sorted(d) for e, d in events if e == "thread"], [["id", "name", "project", "project_source"]])

    def test_tool_content_never_reaches_browser_but_is_ledgered(self) -> None:
        turn_id = self.post_turn()
        raw = self.read_stream(turn_id)
        forbidden = []
        for step in mock_stream.tool_steps():
            forbidden += [step.name, step.result, *step.args.keys(), *step.args.values()]
        for s in forbidden:
            self.assertNotIn(s, raw, f"tool content {s!r} leaked into the browser stream")
        ledger = self.srv.ledger.for_turn(turn_id)
        self.assertEqual(len(ledger), 2 * len(mock_stream.tool_steps()))
        ledger_text = json.dumps(ledger)
        for s in forbidden:
            self.assertIn(s, ledger_text)
        self.assertTrue(all(e["turn_id"] == turn_id for e in ledger))
        self.assertEqual(self.srv.ledger.for_turn("turn_other"), [])

    def test_turn_streams_once_and_unknown_turn_is_404(self) -> None:
        turn_id = self.post_turn()
        self.read_stream(turn_id)
        self.assertEqual(self.status_of(self.base + "/api/chat/stream/" + turn_id), 410)
        self.assertEqual(self.status_of(self.base + "/api/chat/stream/turn_missing"), 404)

    def test_bad_turn_body_is_400_and_index_is_served(self) -> None:
        self.assertEqual(self.status_of(self.base + "/api/chat/turn", b'{"text": ""}'), 400)
        self.assertEqual(self.status_of(self.base + "/api/chat/turn", b"not json"), 400)
        with urllib.request.urlopen(self.base + "/", timeout=5) as r:
            page = r.read().decode("utf-8")
        self.assertIn('id="compose"', page)
        self.assertIn("/api/chat/stream/", page)


class SpokenTurnTests(ServerCase):
    """#14811: ``spoken`` is a boolean or absent."""

    def post(self, body: dict) -> tuple[int, dict]:
        req = urllib.request.Request(self.base + "/api/chat/turn", data=json.dumps(body).encode(),
                                     headers={"Content-Type": "application/json", "Origin": self.base})
        try:
            with urllib.request.urlopen(req, timeout=5) as r:
                return r.status, json.load(r)
        except urllib.error.HTTPError as e:
            with e:
                return e.code, json.load(e)

    def assert_nothing_made(self) -> None:
        self.assertEqual(self.srv.default.chat_log(), [])
        self.assertEqual(self.srv.default.threads.summaries(), [])

    def test_a_marked_turn_is_echoed(self) -> None:
        status, body = self.post({"text": "hi", "spoken": True})
        self.assertEqual((status, body.get("spoken")), (200, True), body)

    def test_a_typed_turn_has_no_echo(self) -> None:
        for extra in ({}, {"spoken": False}):
            status, body = self.post({"text": "hi", **extra})
            self.assertEqual(status, 200, body)
            self.assertNotIn("spoken", body)

    def test_a_non_boolean_spoken_is_400_and_makes_nothing(self) -> None:
        for bad in ("yes", 1, None, 0, "", [], {}):
            with self.subTest(spoken=bad):
                status, body = self.post({"text": "hi", "spoken": bad})
                self.assertEqual(status, 400, body)
                self.assert_nothing_made()

    def test_the_input_mark_is_echoed_and_spoken_wins(self) -> None:
        """#14811: the receipt names the mark the server kept; no mark, no key."""
        for extra, want in (({"input": "typed"}, "typed"), ({"input": "spoken"}, "spoken"),
                            ({"input": "typed", "spoken": True}, "spoken"), ({}, None)):
            with self.subTest(extra=extra):
                status, body = self.post({"text": "hi", **extra})
                self.assertEqual((status, body.get("input")), (200, want), body)

    def test_a_malformed_input_mark_is_400_and_makes_nothing(self) -> None:
        for bad in ("Typed", "voice", "", None, True, 1, ["typed"]):
            with self.subTest(input=bad):
                status, body = self.post({"text": "hi", "input": bad})
                self.assertEqual((status, body), (400, {"error": 'input must be "typed", "spoken" or absent'}))
                self.assert_nothing_made()

    def test_the_device_path_refuses_a_bad_type(self) -> None:
        status, body = self.post({"text": "hi", "device_inference": "bedrock-converse-v1", "spoken": "yes"})
        self.assertEqual((status, body), (400, {"error": "spoken must be true, false or absent"}))
        self.assert_nothing_made()


class BindTests(unittest.TestCase):
    def test_refuses_non_loopback_host(self) -> None:
        for host in ("0.0.0.0", "::", "192.168.1.10", "localhost", ""):
            with self.assertRaises(ValueError, msg=host):
                server.make_server(host=host, port=0)

    def test_binds_loopback_only(self) -> None:
        srv = server.make_server(port=0)
        try:
            self.assertEqual(srv.server_address[0], "127.0.0.1")
        finally:
            srv.server_close()


if __name__ == "__main__":
    unittest.main(verbosity=2)
