"""The gateway passes a device turn's bedrock-result POST to ta-chat with its two headers.

Why: the phone posts the raw Bedrock reply to
``/api/assistants/<id>/chat/turn/<turn_id>/bedrock-result``; ta-chat needs
``X-TA-Bedrock-Round`` and ``X-TA-Bedrock-Status`` to settle the turn, and the
gateway forwards a fixed header set.
What: ``RouteTests`` checks the POST allowlist regex and the access-log
template; ``ForwardTests`` posts a signed result on a paired session to a
fake chat server and records the forwarded path and headers.
Run: ``python3 -m unittest -v test_bedrock_route`` from this directory.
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

RESULT = "/api/assistants/izzie/chat/turn/turn_0123456789abcdef/bedrock-result"


class RouteTests(unittest.TestCase):
    def test_only_a_well_formed_result_path_is_allowed(self) -> None:
        post = gateway.routes["POST"]
        self.assertTrue(post.fullmatch(RESULT))
        for bad in ("/api/assistants/izzie/chat/turn/turn_0123456789ABCDEF/bedrock-result",
                    "/api/assistants/izzie/chat/turn/turn_0123456789abcde/bedrock-result",
                    "/api/assistants/izzie/chat/turn/turn_0123456789abcdef/bedrock-result/x",
                    "/api/assistants/izzie/chat/turn/turn_0123456789abcdef/result",
                    "/api/assistants/izzie/chat/turn/../bedrock-result"):
            self.assertIsNone(post.fullmatch(bad), bad)
        self.assertIsNone(gateway.routes["GET"].fullmatch(RESULT), "POST only")

    def test_the_access_log_keeps_only_the_assistant_id(self) -> None:
        self.assertEqual(access_log.route("POST", RESULT),
                         ("/api/assistants/izzie/chat/turn/{turn}/bedrock-result", "device_result"))


class Recording(BaseHTTPRequestHandler):
    """Fake chat server: records each forwarded request's path and headers."""

    seen: list = []

    def log_message(self, *_):
        pass

    def do_POST(self):  # noqa: N802
        body = self.rfile.read(int(self.headers.get("Content-Length", "0")))
        Recording.seen.append((self.path, dict(self.headers.items()), body))
        data = b'{"committed": true}'
        self.send_response(200)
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

    def post(self, path: str, extra: dict) -> int:
        handle = self.pair()
        original = self.call
        self.call = lambda m, p, b, h: original(m, p, b, {**h, **extra})
        try:
            return self.signed(handle, "POST", path, json.dumps({"stopReason": "end_turn"}).encode())[0]
        finally:
            self.call = original

    def test_the_round_and_status_headers_reach_ta_chat(self) -> None:
        self.assertEqual(self.post(RESULT, {"X-TA-Bedrock-Round": "1", "X-TA-Bedrock-Status": "200"}), 200)
        path, headers, body = Recording.seen[0]
        self.assertEqual(path, RESULT)
        self.assertEqual((headers.get("X-TA-Bedrock-Round"), headers.get("X-TA-Bedrock-Status")), ("1", "200"))
        self.assertEqual(json.loads(body), {"stopReason": "end_turn"})

    def test_other_routes_never_forward_them(self) -> None:
        self.post("/api/assistants/izzie/chat/turn", {"X-TA-Bedrock-Round": "1"})
        self.assertNotIn("X-TA-Bedrock-Round", Recording.seen[0][1])

    def test_a_question_is_answered_or_dismissed_by_a_paired_signed_post(self) -> None:
        # See #14331: the same checks as the other thread posts.
        turn = "/api/assistants/izzie/threads/thr_0123456789abcdef/turns/turn_0123456789abcdef/request/"
        body = b'{"id": "pick", "values": {"slot": "pm"}}'
        handle = self.pair()
        for path in (turn + "answer", turn + "dismiss"):
            Recording.seen = []
            self.assertEqual(self.call("POST", path, body, {})[0], 401, "no session")
            self.assertEqual(self.call("POST", path, body, {"X-TA-Session": handle})[0], 401, "not signed")
            self.assertEqual(self.signed("0" * 64, "POST", path, body)[0], 401, "no such session")
            self.assertEqual(self.signed(handle, "GET", path, b"")[0], 404)
            self.assertEqual(Recording.seen, [])
            self.assertEqual(self.signed(handle, "POST", path, body)[0], 200)
            self.assertEqual([(seen[0], seen[2]) for seen in Recording.seen], [(path, body)])

    def test_paths_near_a_questions_answer_stay_refused(self) -> None:
        turn = "/api/assistants/izzie/threads/thr_0123456789abcdef/turns/turn_0123456789abcdef/request/"
        near = [turn + "answer/x", turn + "answer?x=1", turn + "reopen", turn, turn + "%61nswer", turn + "../name",
                turn.replace("turn_0123456789abcdef", "") + "answer", turn.replace("turn_0123456789abcdef", "..") + "answer",
                turn.replace("thr_0123456789abcdef", "") + "answer", turn.replace("thr_0123456789abcdef", "..") + "answer",
                turn.replace("/request/", "%2Frequest%2F") + "answer", turn.replace("cdef/request", "cde/request") + "answer",
                turn.replace("cdef/request", "CDEF/request") + "answer", turn.replace("izzie", "a%2Fb") + "answer",
                turn.replace("/api/assistants/izzie", "/api") + "answer"]
        handle = self.pair()
        for path in near:
            with self.subTest(path=path):
                self.assertEqual(self.signed(handle, "POST", path, b"{}")[0], 404)
        self.assertEqual(Recording.seen, [])


if __name__ == "__main__":
    unittest.main()
