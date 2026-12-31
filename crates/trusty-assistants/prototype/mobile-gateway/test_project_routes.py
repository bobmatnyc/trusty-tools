"""The gateway forwards a thread's project accept, dismiss and unlink posts to ta-chat (#14797).

Why: the owner acts on a thread's project suggestion from a paired phone too.
What: ``RouteTests`` checks the POST allowlist regex and the access-log
template; ``ForwardTests`` posts each route signed on a paired session to a
fake chat server, which records the method and path and answers 404 for an
unknown thread, and checks that answer reaches the phone unchanged.
Run: ``python3 -m unittest -v test_project_routes`` from this directory.
"""

from __future__ import annotations

import json
import sys
import unittest
from http.server import BaseHTTPRequestHandler
from pathlib import Path
from unittest import mock

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import access_log  # noqa: E402
import gateway  # noqa: E402
import test_access_log  # noqa: E402

THREAD = "/api/assistants/izzie/threads/thr_0123456789abcdef/project/"
UNKNOWN = "/api/assistants/izzie/threads/thr_ffffffffffffffff/project/"
ACTIONS = ("accept", "dismiss", "unlink")


class RouteTests(unittest.TestCase):
    def test_only_the_three_actions_are_allowed(self) -> None:
        post = gateway.routes["POST"]
        for action in ACTIONS:
            self.assertTrue(post.fullmatch(THREAD + action), action)
            self.assertIsNone(gateway.routes["GET"].fullmatch(THREAD + action), "POST only")
        for bad in (THREAD + "acceptx", THREAD + "accept/x", THREAD + "remove", THREAD,
                    THREAD.replace("thr_0123456789abcdef", "..") + "accept"):
            self.assertIsNone(post.fullmatch(bad), bad)

    def test_the_access_log_keeps_only_the_assistant_id(self) -> None:
        self.assertEqual(access_log.route("POST", THREAD + "unlink"),
                         ("/api/assistants/izzie/threads/{thread}/project/unlink", "thread_write"))


class Recording(BaseHTTPRequestHandler):
    """Fake chat server: records each forwarded request; 404 for the unknown thread."""

    seen: list = []

    def log_message(self, *_):
        pass

    def do_POST(self):  # noqa: N802
        self.rfile.read(int(self.headers.get("Content-Length", "0")))
        Recording.seen.append((self.command, self.path))
        status, answer = (404, {"error": "unknown thread"}) if "thr_ffff" in self.path else (200, {"project": "notes"})
        data = json.dumps(answer).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


class ForwardTests(test_access_log.GatewayCase):
    def setUp(self) -> None:
        Recording.seen = []
        patcher = mock.patch.object(test_access_log, "Upstream", Recording)
        patcher.start()
        self.addCleanup(patcher.stop)
        super().setUp()

    def test_each_action_is_forwarded_with_its_method_and_path(self) -> None:
        handle = self.pair()
        for action in ACTIONS:
            Recording.seen = []
            status, body, *_ = self.signed(handle, "POST", THREAD + action, b"{}")
            self.assertEqual((status, json.loads(body)), (200, {"project": "notes"}), action)
            self.assertEqual(Recording.seen, [("POST", THREAD + action)])

    def test_an_unknown_thread_answers_the_servers_error(self) -> None:
        handle = self.pair()
        status, body, *_ = self.signed(handle, "POST", UNKNOWN + "accept", b"{}")
        self.assertEqual((status, json.loads(body)), (404, {"error": "unknown thread"}))
        self.assertEqual(Recording.seen, [("POST", UNKNOWN + "accept")])


if __name__ == "__main__":
    unittest.main()
