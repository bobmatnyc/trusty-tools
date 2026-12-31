"""The gateway passes a device turn's bedrock-result POST to ta-chat with its two headers (#13199).

Why: the phone posts the raw Bedrock reply to
``/api/assistants/<id>/chat/turn/<turn_id>/bedrock-result``; ta-chat needs
``X-TA-Bedrock-Round`` and ``X-TA-Bedrock-Status`` to settle the turn. This
tree's gateway lacked the route, so a phone behind it got 404.
What: ``RouteTests`` checks the POST allowlist regex; ``ForwardTests`` posts
signed results through a live MobileServer to a fake chat server that records
the forwarded path and headers and, like ta-chat, answers 409
``rounds_unsupported`` for any round but 1. Unsigned and retired-handle posts
are refused before the chat server sees them (#13125 active_for_new).
Run: ``python3 -I -m unittest -v`` from this directory.
"""

import json
import unittest
from unittest import mock

import gateway
import test_mobile_gateway as harness
from mobile_sessions import RENEW_DOMAIN

RESULT = "/api/assistants/izzie/chat/turn/turn_0123456789abcdef/bedrock-result"


class RouteTests(unittest.TestCase):
    def test_only_a_well_formed_result_path_is_allowed(self):
        post = gateway.routes["POST"]
        self.assertTrue(post.fullmatch(RESULT))
        for bad in ("/api/assistants/izzie/chat/turn/turn_0123456789ABCDEF/bedrock-result",
                    "/api/assistants/izzie/chat/turn/turn_0123456789abcde/bedrock-result",
                    "/api/assistants/izzie/chat/turn/turn_0123456789abcdef/bedrock-result/x",
                    "/api/assistants/izzie/chat/turn/turn_0123456789abcdef/result",
                    "/api/assistants/izzie/chat/turn/../bedrock-result"):
            self.assertIsNone(post.fullmatch(bad), bad)
        self.assertIsNone(gateway.routes["GET"].fullmatch(RESULT), "POST only")


class Recording(harness.Upstream):
    """Fake ta-chat: records each POST and settles round 1 only."""

    seen = []

    def do_POST(self):  # noqa: N802
        body = self.rfile.read(int(self.headers.get("Content-Length", "0")))
        Recording.seen.append((self.path, dict(self.headers.items()), body))
        round_ = self.headers.get("X-TA-Bedrock-Round")
        status, data = (200, b'{"committed": true}') if (
            round_ in (None, "1") or not self.path.endswith("/bedrock-result")
        ) else (409, b'{"error": "rounds_unsupported"}')
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


class ForwardTests(harness.GatewayHarness):
    def setUp(self):
        Recording.seen = []
        patcher = mock.patch.object(harness, "Upstream", Recording)
        patcher.start()
        self.addCleanup(patcher.stop)
        super().setUp()
        self.enroll()
        self.session = self.unlock()

    def post(self, path, extra=None, session=None, signed=True):
        session = session or self.session
        body = json.dumps({"stopReason": "end_turn"}).encode()
        headers = self.headers(session, path, "POST", body) if signed else {"X-TA-Session": session}
        headers.update(extra or {})
        return self.request("POST", path, json.loads(body), headers)

    def test_the_round_and_status_headers_reach_ta_chat(self):
        code, _ = self.post(RESULT, {"X-TA-Bedrock-Round": "1", "X-TA-Bedrock-Status": "200"})
        self.assertEqual(code, 200)
        path, headers, body = Recording.seen[0]
        self.assertEqual(path, RESULT)
        self.assertEqual((headers.get("X-TA-Bedrock-Round"), headers.get("X-TA-Bedrock-Status")), ("1", "200"))
        self.assertEqual(json.loads(body), {"stopReason": "end_turn"})

    def test_a_later_round_gets_409_rounds_unsupported(self):
        result = self.post(RESULT, {"X-TA-Bedrock-Round": "2", "X-TA-Bedrock-Status": "200"})
        self.assertEqual(result, (409, {"error": "rounds_unsupported"}))
        self.assertEqual(Recording.seen[0][1].get("X-TA-Bedrock-Round"), "2")

    def test_other_routes_never_forward_them(self):
        self.post("/api/assistants/izzie/chat/turn", {"X-TA-Bedrock-Round": "1"})
        self.assertNotIn("X-TA-Bedrock-Round", Recording.seen[0][1])

    def test_an_unsigned_post_is_refused_before_ta_chat(self):
        self.assertEqual(self.post(RESULT, {"X-TA-Bedrock-Round": "1"}, signed=False)[0], 401)
        self.assertEqual(self.post(RESULT, session="0" * 64)[0], 401)
        self.assertEqual(Recording.seen, [])

    def test_a_question_is_answered_only_from_a_paired_signed_in_phone(self):
        # See #14331: a phone's answer or dismissal has the same checks as its other posts.
        turn = "/api/assistants/izzie/threads/thr_0123456789abcdef/turns/turn_0123456789abcdef/request/"
        for path in (turn + "answer", turn + "dismiss"):
            self.assertEqual(self.request("POST", path, {})[0], 401, "no session")
            self.assertEqual(self.post(path, signed=False)[0], 401)
            self.assertEqual(self.post(path, session="0" * 64)[0], 401)
            self.assertEqual(self.request("GET", path, headers=self.headers(self.session, path))[0], 404)
            self.assertEqual(self.post(path + "/x")[0], 404)
        self.assertEqual(Recording.seen, [])
        for path in (turn + "answer", turn + "dismiss"):
            self.assertEqual(self.post(path)[0], 200)
        self.assertEqual([seen[0] for seen in Recording.seen], [turn + "answer", turn + "dismiss"])
        self.assertTrue(self.store.revoke(harness.fingerprint(self.key)))
        self.assertEqual(self.post(turn + "answer")[0], 401, "no longer paired")
        self.assertEqual(len(Recording.seen), 2)

    def test_a_retired_handle_post_is_refused_before_ta_chat(self):
        _, data = self.request("POST", "/mobile/challenge", {"key": self.key})
        challenge = data["challenge"]
        proof = harness.sign(self.phone, "\n".join([RENEW_DOMAIN, self.session, challenge, self.key]))
        payload = dict(key=self.key, session=self.session, challenge=challenge, proof=proof)
        self.assertEqual(self.request("POST", "/mobile/renew", payload)[0], 200)
        self.assertEqual(self.post(RESULT, {"X-TA-Bedrock-Round": "1"})[0], 401)
        self.assertEqual(Recording.seen, [])


if __name__ == "__main__":
    unittest.main()
