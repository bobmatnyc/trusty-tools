"""The schedule confirm card's create proxy, ``POST <prefix>/plans`` (#13112).

Why: the card creates a plan only on the owner's click, through the console's
existing create route, with the browser's zone and nothing the page did not send.
What: a console-mode server against a test-only loopback console stub that
records each POST. A valid body reaches the console unchanged, with the
console's own ``Origin``; an extra field, a missing zone or a foreign page
``Origin`` reaches nothing; a console 400 keeps its status and ``ta``'s
message; mock mode answers 503. Fixtures are synthetic.
Run: ``python3 -m unittest -v test_plan_create`` from this directory.
"""

from __future__ import annotations

import json
import sys
import threading
import unittest
import urllib.error
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parent))

import server  # noqa: E402
from console_backend import ConsoleBackend  # noqa: E402

BODY = {"instruction": "Summarize my unread email", "rule": {"kind": "daily", "at": "08:00"},
        "title": "Morning mail", "tz": "Europe/Berlin"}
PLAN = {"plan": {"id": "a1b2c3d4e5f6", "title": "Morning mail", "tz": "Europe/Berlin", "state": "active"}}


class PostStub(ThreadingHTTPServer):
    """Test-only loopback console: answers each POST with ``answer`` and records it."""

    daemon_threads = True

    def __init__(self) -> None:
        super().__init__(("127.0.0.1", 0), PostHandler)
        self.answer: tuple[int, Any] = (201, PLAN)
        self.posts: list[tuple[str, str | None, Any]] = []


class PostHandler(BaseHTTPRequestHandler):
    server: PostStub

    def log_message(self, *_args: Any) -> None:
        pass

    def do_POST(self) -> None:  # noqa: N802
        raw = self.rfile.read(int(self.headers.get("Content-Length", "0")))
        self.server.posts.append((self.path, self.headers.get("Origin"), json.loads(raw)))
        status, body = self.server.answer
        data = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


def post(base: str, path: str, body: Any, origin: str | None = None) -> tuple[int, Any]:
    req = urllib.request.Request(base + path, data=json.dumps(body).encode(), method="POST",
                                 headers={"Content-Type": "application/json", "Origin": origin or base})  # #13159
    try:
        with urllib.request.urlopen(req, timeout=10) as r:
            return r.status, json.load(r)
    except urllib.error.HTTPError as e:
        with e:
            return e.code, json.load(e)


class PlanCreateTests(unittest.TestCase):
    def setUp(self) -> None:
        self.stub = PostStub()
        threading.Thread(target=self.stub.serve_forever, daemon=True).start()
        self.srv = server.make_server(port=0, delay=0.0, backend=ConsoleBackend(port=self.stub.server_address[1]))
        self.base = "http://127.0.0.1:%d" % self.srv.server_address[1]
        threading.Thread(target=self.srv.serve_forever, daemon=True).start()

    def tearDown(self) -> None:
        for s in (self.srv, self.stub):
            s.shutdown()
            s.server_close()

    def test_a_valid_body_reaches_the_console_unchanged_with_its_origin(self) -> None:
        status, got = post(self.base, "/api/assistants/uat/plans", BODY, origin=self.base)
        self.assertEqual((status, got), (201, PLAN))
        console = f"http://127.0.0.1:{self.stub.server_address[1]}"
        self.assertEqual(self.stub.posts, [("/api/console/assistants/uat/plans", console, BODY)])
        no_title = {k: v for k, v in BODY.items() if k != "title"}
        self.assertEqual(post(self.base, "/api/assistants/uat/plans", no_title)[0], 201)
        self.assertEqual(self.stub.posts[-1][2], no_title)
        linked = {**BODY, "origin_thread": "thr_0123456789abcdef"}  # #13112: the card's thread
        self.assertEqual(post(self.base, "/api/assistants/uat/plans", linked)[0], 201)
        self.assertEqual(self.stub.posts[-1][2], linked)
        check = {**BODY, "check": {"source": "email", "account": "work", "selection": ["INBOX"]}}  # #12800
        self.assertEqual(post(self.base, "/api/assistants/uat/plans", check)[0], 201)
        self.assertEqual(self.stub.posts[-1][2], check)

    def test_a_body_the_card_never_sends_reaches_no_console(self) -> None:
        for bad in ({**BODY, "monitor": True}, {k: v for k, v in BODY.items() if k != "tz"}, {**BODY, "tz": " "},
                    {**BODY, "instruction": ""}, {**BODY, "rule": "daily"}, {**BODY, "title": 3}, [BODY],
                    {**BODY, "origin_thread": "thr/../x"}, {**BODY, "origin_thread": ""},
                    {**BODY, "origin_thread": "x" * 65}, {**BODY, "origin_thread": 7},
                    {**BODY, "check": None}, {**BODY, "check": "email"}, {**BODY, "account": "work"}):
            status, got = post(self.base, "/api/assistants/uat/plans", bad)
            self.assertEqual(status, 400, (bad, got))
        self.assertEqual(self.stub.posts, [])

    def test_a_foreign_origin_is_refused_before_the_console(self) -> None:
        status, got = post(self.base, "/api/assistants/uat/plans", BODY, origin="http://attacker.example")
        self.assertEqual(status, 403, got)
        self.assertEqual(self.stub.posts, [])

    def test_a_console_400_keeps_its_status_and_message(self) -> None:
        self.stub.answer = (400, {"error": "unknown time zone `Mars/Base`"})
        self.assertEqual(post(self.base, "/api/assistants/uat/plans", BODY),
                         (400, {"error": "unknown time zone `Mars/Base`"}))
        self.stub.answer = (503, {"error": "the ta binary was not found", "kind": "ta_missing"})
        self.assertEqual(post(self.base, "/api/assistants/uat/plans", BODY)[0], 502)


class MockModeTests(unittest.TestCase):
    def test_mock_mode_creates_nothing(self) -> None:
        srv = server.make_server(port=0, delay=0.0)
        threading.Thread(target=srv.serve_forever, daemon=True).start()
        try:
            status, got = post("http://127.0.0.1:%d" % srv.server_address[1], "/api/plans", BODY)
        finally:
            srv.shutdown()
            srv.server_close()
        self.assertEqual(status, 503, got)


if __name__ == "__main__":
    unittest.main(verbosity=2)
