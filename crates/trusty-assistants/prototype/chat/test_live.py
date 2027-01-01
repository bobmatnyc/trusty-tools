"""Headless tests for live mode (``--backend console``) against a fake console.

Why: live mode must make exactly one console ask per turn, show the console's
answer as one chunk, show a backend failure as a failure (never mock text),
open no socket but the console's, and refuse foreign-origin writes.
What: a fake console on a free loopback port records each request; its port
reaches ``ConsoleBackend`` through its ``port`` parameter. No real
console is contacted.

Run: ``python3 -m unittest -v test_live`` from this directory.
"""

from __future__ import annotations

import json
import socket
import sys
import tempfile
import threading
import unittest
import urllib.error
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))

import console_backend  # noqa: E402
import mock_stream  # noqa: E402
import server  # noqa: E402
import thread_names  # noqa: E402
from test_server import parse_sse, tailnet  # noqa: E402

server.ChatHandler.log_message = lambda *_args: None

FAKE_ANSWER = "ORCHID-7 from the fake console"
FAKE_TURNS = [
    {"at": "2026-12-03T07:00:00+00:00", "question": "earlier question", "answer": "earlier answer"},
]


class FakeConsole(ThreadingHTTPServer):
    """Records requests; answers ask and turns with canned bodies or a status."""

    daemon_threads = True

    def __init__(self) -> None:
        super().__init__(("127.0.0.1", 0), FakeHandler)
        self.requests: list[dict[str, Any]] = []
        self.status = 200
        self.kind = "ask"  # the ``kind`` of a refused ask


class FakeHandler(BaseHTTPRequestHandler):
    server: FakeConsole

    def log_message(self, *_args: Any) -> None:
        pass

    def _reply(self, status: int, body: Any) -> None:
        data = json.dumps(body).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def _record(self, body: bytes) -> None:
        self.server.requests.append(
            {"method": self.command, "path": self.path, "origin": self.headers.get("Origin"), "body": body}
        )

    def do_GET(self) -> None:  # noqa: N802
        self._record(b"")
        self._reply(200, {"instance": "uat", "order": "oldest_first", "turns": FAKE_TURNS})

    def do_POST(self) -> None:  # noqa: N802
        self._record(self.rfile.read(int(self.headers.get("Content-Length", "0"))))
        if self.server.status != 200:
            self._reply(self.server.status, {"error": "the assistant could not answer", "kind": self.server.kind})
            return
        self._reply(200, {"instance": "uat", "answer": FAKE_ANSWER})


class LiveCase(unittest.TestCase):
    def setUp(self) -> None:
        self.fake = FakeConsole()
        self.fake_port = self.fake.server_address[1]
        threading.Thread(target=self.fake.serve_forever, daemon=True).start()
        self.start_chat(self.fake_port)

    def start_chat(self, console_port: int) -> None:
        backend = console_backend.ConsoleBackend(port=console_port)
        self.srv = server.make_server(port=0, delay=0.0, backend=backend)
        self.port = self.srv.server_address[1]
        self.base = "http://127.0.0.1:%d" % self.port
        threading.Thread(target=self.srv.serve_forever, daemon=True).start()

    def tearDown(self) -> None:
        self.srv.shutdown()
        self.srv.server_close()
        self.fake.shutdown()
        self.fake.server_close()

    def post(self, path: str, body: bytes, origin: str | None = None) -> tuple[int, Any]:
        headers = {"Content-Type": "application/json"}
        headers["Origin"] = self.base if origin is None else origin  # #13159: the page's Origin by default
        req = urllib.request.Request(self.base + path, data=body, headers=headers)
        try:
            with urllib.request.urlopen(req, timeout=10) as r:
                return r.status, json.load(r)
        except urllib.error.HTTPError as e:
            with e:
                return e.code, json.load(e)

    def turn(self, text: str = "what is on this week?") -> list[tuple[str, dict]]:
        status, body = self.post("/api/chat/turn", json.dumps({"text": text}).encode(), self.base)
        self.assertEqual(status, 200, body)
        with urllib.request.urlopen(self.base + "/api/chat/stream/" + body["turn_id"], timeout=10) as r:
            self.turn_id = body["turn_id"]
            return parse_sse(r.read().decode("utf-8"))


class LiveTurnTests(LiveCase):
    def test_one_turn_is_one_post_and_one_chunk(self) -> None:
        events = self.turn("Reply with the word ORCHID-7 and nothing else.")
        posts = [r for r in self.fake.requests if r["method"] == "POST"]
        self.assertEqual(len(posts), 1)
        self.assertEqual(posts[0]["path"], "/api/console/assistants/uat/ask")
        # #12617, #12453: the question carries the request note and the naming request; nothing else is added.
        asked = thread_names.ask_text("Reply with the word ORCHID-7 and nothing else.")
        # #12890: the ask may also carry thread_id.
        sent = json.loads(posts[0]["body"])
        sent.pop("thread_id", None)
        # #12453: the ask also carries the window's thread id as thread_key (``test_thread_key.py``).
        self.assertRegex(sent.pop("thread_key"), r"^thr_[0-9a-f]{16}$")
        self.assertEqual(sent, {"question": asked})
        self.assertEqual(posts[0]["origin"], "http://127.0.0.1:%d" % self.fake_port)
        self.assertEqual(events, [("chunk", {"text": FAKE_ANSWER}), ("done", {})])

    def test_clip_validates_against_the_real_reply(self) -> None:
        self.turn()
        ok, _ = self.post("/api/clips", json.dumps({"turn_id": self.turn_id, "excerpt": "ORCHID-7"}).encode())
        self.assertEqual(ok, 200)
        mock_text = mock_stream.text_chunks()[0].strip()
        bad, _ = self.post("/api/clips", json.dumps({"turn_id": self.turn_id, "excerpt": mock_text}).encode())
        self.assertEqual(bad, 400)

    def test_history_shows_console_turns(self) -> None:
        with urllib.request.urlopen(self.base + "/api/chat/history", timeout=10) as r:
            body = json.load(r)
        self.assertEqual(body["mode"], "console")
        self.assertEqual([(t["question"], t["answer"]) for t in body["turns"]], [("earlier question", "earlier answer")])
        gets = [r for r in self.fake.requests if r["method"] == "GET"]
        self.assertEqual(gets[0]["path"], "/api/console/assistants/uat/turns?limit=50")
        clip, _ = self.post("/api/clips", json.dumps({"turn_id": body["turns"][0]["turn_id"], "excerpt": "earlier"}).encode())
        self.assertEqual(clip, 200)

    def assert_failure_without_mock(self, events: list[tuple[str, dict]], needle: str) -> None:
        self.assertEqual([e for e, _ in events], ["failure", "done"])
        self.assertIn(needle, events[0][1]["error"])
        raw = json.dumps(events)
        for chunk in mock_stream.text_chunks():
            self.assertNotIn(chunk.strip(), raw)

    def test_backend_500_is_a_visible_failure(self) -> None:
        self.fake.status = 500
        self.assert_failure_without_mock(self.turn(), "HTTP 500: the assistant could not answer; ask")

    def test_refused_connection_is_a_visible_failure(self) -> None:
        with socket.socket() as s:  # a loopback port with no listener
            s.bind(("127.0.0.1", 0))
            dead = s.getsockname()[1]
        self.srv.shutdown()
        self.srv.server_close()
        self.start_chat(dead)
        self.assert_failure_without_mock(self.turn(), "refused")

    def test_sockets_open_only_to_the_console_port(self) -> None:
        allowed = {("127.0.0.1", self.fake_port), ("127.0.0.1", self.port)}
        real_connect = socket.socket.connect
        seen = []

        def guard(sock: socket.socket, address: Any) -> Any:
            seen.append(tuple(address[:2]))
            if tuple(address[:2]) not in allowed:
                raise AssertionError(f"connect to {address!r}")
            return real_connect(sock, address)

        with mock.patch.object(socket.socket, "connect", guard):
            self.turn()
            urllib.request.urlopen(self.base + "/api/chat/history", timeout=10).close()
        self.assertIn(("127.0.0.1", self.fake_port), seen)
        with self.assertRaises(console_backend.BackendError):
            console_backend._PinnedConnection("127.0.0.1", 80, ("127.0.0.1", self.fake_port), 1)
        with self.assertRaises(console_backend.BackendError):
            console_backend._PinnedConnection("localhost", self.fake_port, ("127.0.0.1", self.fake_port), 1)

    def test_production_backend_defaults_to_17954(self) -> None:
        self.assertEqual(console_backend.ConsoleBackend().origin, "http://127.0.0.1:17954")


class SpokenAskTests(LiveCase):
    """#14811: the console ask carries ``spoken: true`` for a marked turn only."""

    def asked(self, extra: dict[str, Any]) -> dict[str, Any]:
        status, body = self.post("/api/chat/turn", json.dumps({"text": "yes", **extra}).encode())
        self.assertEqual(status, 200, body)
        with urllib.request.urlopen(self.base + "/api/chat/stream/" + body["turn_id"], timeout=10) as r:
            r.read()
        return json.loads([r for r in self.fake.requests if r["method"] == "POST"][-1]["body"])

    def test_a_marked_turn_is_asked_as_spoken(self) -> None:
        self.assertIs(self.asked({"spoken": True}).get("spoken"), True)

    def test_a_typed_turn_has_no_spoken_key(self) -> None:
        for extra in ({}, {"spoken": False}):
            self.assertNotIn("spoken", self.asked(extra))

    def test_only_a_typed_mark_is_asked_as_typed(self) -> None:
        """#14811: ``input: typed`` goes to the console as ``input``; no mark sends no key; spoken wins."""
        self.assertEqual(self.asked({"input": "typed"}).get("input"), "typed")
        self.assertNotIn("input", self.asked({}))
        said = self.asked({"input": "typed", "spoken": True})
        self.assertEqual((said.get("spoken"), said.get("input")), (True, None))


class SpokenRefusalCodeTests(LiveCase):
    """#14811: a fixed code when the daemon is too old for a spoken turn."""

    def failure(self, spoken: bool, status: int, kind: str) -> dict[str, Any]:
        self.fake.status, self.fake.kind = status, kind
        code, body = self.post("/api/chat/turn", json.dumps({"text": "yes", "spoken": spoken}).encode())
        self.assertEqual(code, 200, body)
        with urllib.request.urlopen(self.base + "/api/chat/stream/" + body["turn_id"], timeout=10) as r:
            events = parse_sse(r.read().decode("utf-8"))
        return next(data for event, data in events if event == "failure")

    def test_a_spoken_turn_refused_as_too_old_carries_the_code(self) -> None:
        got = self.failure(True, 502, "protocol_mismatch")
        self.assertEqual(got.get("code"), "spoken_marker_unsupported", got)
        self.assertIn("HTTP 502", got["error"])
        self.assertIn("protocol_mismatch", got["error"])

    def test_other_failures_carry_no_code(self) -> None:
        for case in ((False, 502, "protocol_mismatch"), (True, 502, "ask"), (True, 500, "protocol_mismatch")):
            with self.subTest(case=case):
                self.assertNotIn("code", self.failure(*case))


class ConsolePortTests(unittest.TestCase):
    """``--console-port`` reaches the backend; the host stays 127.0.0.1 (#12453)."""

    def build(self, *argv: str) -> server.ChatServer:
        with tempfile.TemporaryDirectory() as run:
            srv, _pid = server.build(["--port", "0", "--backend", "console", "--run-dir", run, *argv])
        self.addCleanup(srv.server_close)
        return srv

    def test_flag_reaches_the_backend_origin_and_pinned_address(self) -> None:
        srv = self.build("--console-port", "17955")
        self.assertEqual(srv.backend.origin, "http://127.0.0.1:17955")
        self.assertEqual(srv.backend._addr, ("127.0.0.1", 17955))

    def test_default_is_17954(self) -> None:
        self.assertEqual(self.build().backend.origin, "http://127.0.0.1:17954")

    def test_out_of_range_port_is_refused(self) -> None:
        for bad in ("0", "65536", "x"):
            with mock.patch("sys.stderr"), self.assertRaises(SystemExit):
                self.build("--console-port", bad)


class OriginTests(LiveCase):
    ROUTES = [
        ("/api/chat/turn", b'{"text": "hi"}'),
        ("/api/chat/attach?name=a.txt", b"abc"),
        ("/api/clips", b'{"turn_id": "x", "excerpt": "y"}'),
        ("/api/briefs", b'{"from": "chat"}'),
        ("/api/briefs/b1/share", b'{"target": "slack"}'),
    ]

    def test_foreign_origin_is_refused_on_every_write_route(self) -> None:
        for path, body in self.ROUTES:
            for origin in ("https://evil.example", "http://127.0.0.1:1", "null"):
                status, _ = self.post(path, body, origin)
                self.assertEqual(status, 403, (path, origin))
        self.assertEqual([r for r in self.fake.requests if r["method"] == "POST"], [])

    def test_own_origin_passes(self) -> None:
        self.turn()  # posts the turn with the page's own Origin
        status, _ = self.post("/api/briefs", b'{"from": "chat"}', self.base)
        self.assertEqual(status, 200)

    def test_origin_rule(self) -> None:
        allowed = server.origin_allowed
        self.assertTrue(allowed(None, "127.0.0.1:47615", 47615))
        self.assertTrue(allowed("http://localhost:47615", "localhost:47615", 47615))
        self.assertTrue(allowed("https://" + tailnet("box"), tailnet("box"), 47615))
        self.assertFalse(allowed("http://" + tailnet("box"), tailnet("box"), 47615))
        self.assertFalse(allowed("http://evil.example:47615", "evil.example:47615", 47615))
        self.assertFalse(allowed("https://evil.example", "evil.example", 47615))


if __name__ == "__main__":
    unittest.main(verbosity=2)
