"""Offline Telegram progress checks. No bot, credentials or live user data."""

import io
import threading
import unittest
from unittest.mock import Mock, patch

from activity import Preview, Timeline
from transport import Chat


class Activity(unittest.TestCase):
    def test_real_steps_only(self):
        t = Timeline()
        t.receive("progress", {"state": "dispatched"})
        t.receive("keepalive", {})
        self.assertEqual(t.render(1.8), "⚙ With your assistant · 1s")
        t.receive("inference", {"state": "running", "prompt": "secret"})
        self.assertIn("Model call in progress", t.render(2))
        t.receive("inference", {"state": "done"})
        t.receive(
            "tool",
            {
                "name": "mcp__metro-north__get_train_schedule",
                "state": "running",
                "arguments": "secret",
            },
        )
        self.assertEqual(
            t.render(3), "⚙ Metro-North departures in progress · 3s\n✓ Model call"
        )
        t.receive("tool", {"state": "failed", "name": "secret", "result": "secret"})
        self.assertIn("× Tool call", t.render(4))
        self.assertNotIn("secret", t.render(4))
        for _ in range(10):
            t.receive("tool", {"state": "done", "name": "memory_recall"})
        self.assertEqual(len(t.render(5).splitlines()), 5)
        self.assertIn("Model calls: 1 · Tool calls: 11", t.render(5))

    def test_one_draft_until_final(self):
        calls = []
        first, second = threading.Event(), threading.Event()

        def send(method, **body):
            calls.append((method, body))
            (first if len(calls) == 1 else second).set()
            return True

        with Preview(Mock(call=send), 42) as receive:
            self.assertTrue(first.wait(2))
            receive("tool", {"state": "running", "name": "gmail_search"})
            self.assertTrue(second.wait(3))
        self.assertEqual(len(calls), 2)
        self.assertEqual(calls[0][0], "sendMessageDraft")
        self.assertEqual(calls[0][1]["draft_id"], calls[1][1]["draft_id"])
        self.assertGreater(calls[0][1]["draft_id"], 0)
        self.assertIn("Gmail search", calls[1][1]["text"])
        self.assertEqual(calls[1][1]["chat_id"], 42)

    def test_fallback_stops(self):
        bot = Mock()
        bot.call.side_effect = RuntimeError("offline")
        preview = Preview(bot, 42)
        with preview:
            preview.worker.join(1)
        self.assertFalse(preview.worker.is_alive())
        self.assertEqual(
            [c.args[0] for c in bot.call.call_args_list],
            ["sendMessageDraft", "sendChatAction"],
        )

    def test_sse(self):
        with patch("transport.http.client.HTTPConnection") as conn:
            start = io.BytesIO(b'{"thread":{"id":"thread"},"turn_id":"turn"}')
            stream = io.BytesIO(
                b'event: inference\ndata: {"state":"running"}\n\nevent: tool\ndata: invalid\n\nevent: tool\ndata: {"state":"done","name":"memory_recall","result":"private"}\n\nevent: chunk\ndata: {"text":"answer"}\n\nevent: done\ndata: {}\n\n'
            )
            start.status = stream.status = 200
            conn.return_value.getresponse.side_effect = [start, stream]
            t = Timeline()
            self.assertEqual(
                Chat("izzie").ask("fixture", progress=t.receive), ("thread", "answer")
            )
            calls = conn.return_value.request.call_args_list
            self.assertNotIn("X-TA-Progress", calls[0].args[3])
            self.assertEqual(calls[1].args[3]["X-TA-Progress"], "1")
            self.assertIn("Memory lookup", t.render(1))
            self.assertNotIn("private", t.render(1))
