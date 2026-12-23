"""Offline Telegram progress checks (#14098). No bot, credentials or live user data."""

import io
import sys
import time
import unittest
from pathlib import Path
from unittest.mock import Mock, patch

import activity
from activity import DRAFT_REFRESH, MIN_INTERVAL, THINKING, TYPING_EVERY, Preview, Timeline
from transport import Chat


class Activity(unittest.TestCase):
    def test_thinking_starts_at_the_model_start_then_the_tool_label_then_thinking_again(self):
        t = Timeline()
        t.receive("progress", {"state": "dispatched"}, now=0)
        t.receive("keepalive", {}, now=0)
        self.assertIsNone(t.render(1), "no draft text and no clock before a real model start")
        t.receive("inference", {"state": "running", "prompt": "secret"}, now=2)
        self.assertEqual(t.render(3), f"⚙ {THINKING} · 1s")
        t.receive("inference", {"state": "done"}, now=4)
        t.receive(
            "tool",
            {"name": "mcp__metro-north__get_train_schedule", "state": "running", "arguments": "secret"},
            now=5,
        )
        self.assertEqual(t.render(7), "⚙ Metro-North departures · 2s\n✓ Model call")
        t.receive("tool", {"state": "failed", "name": "secret", "result": "secret"}, now=8)
        self.assertEqual(t.render(9).splitlines()[0], "⚙ Working", "the clock stops with its step")
        t.receive("inference", {"state": "running"}, now=10)
        self.assertEqual(t.render(10).splitlines()[0], f"⚙ {THINKING} · 0s")
        self.assertIn("× Tool call", t.render(10))
        self.assertNotIn("secret", t.render(10))

    def test_many_steps_keep_three_lines_and_a_count(self):
        t = Timeline()
        t.receive("inference", {"state": "done"}, now=0)
        for _ in range(10):
            t.receive("tool", {"state": "done", "name": "memory_recall"}, now=0)
        self.assertEqual(len(t.render(5).splitlines()), 5)
        self.assertIn("Model calls: 1 · Tool calls: 10", t.render(5))


class Schedule(unittest.TestCase):
    def preview(self, fail=()):
        calls = []

        def call(method, **body):
            calls.append((method, body))
            if method in fail:
                raise RuntimeError("offline")
            return True

        return Preview(Mock(call=call), 42, clock=lambda: 0), calls

    def test_typing_first_then_one_draft_on_a_real_step_and_one_call_per_second(self):
        p, calls = self.preview()
        self.assertEqual(p.tick(0), "sendChatAction")
        self.assertIsNone(p.tick(1), "no draft before a model start")
        p.timeline.receive("inference", {"state": "running"}, now=1.5)
        self.assertEqual(p.tick(2), "sendMessageDraft")
        self.assertEqual(calls[-1][1]["text"], f"⚙ {THINKING} · 0s")
        self.assertGreater(calls[-1][1]["draft_id"], 0)
        self.assertEqual(p.tick(2 + TYPING_EVERY), "sendChatAction", "typing again before its 5 s end")
        # The step's seconds change the text; each tick makes at most one call.
        for second in range(7, 30):
            self.assertIn(p.tick(second), ("sendMessageDraft", "sendChatAction", None))
        self.assertEqual(len({c[1]["draft_id"] for c in calls if c[0] == "sendMessageDraft"}), 1)
        self.assertLessEqual(len(calls), 30 / MIN_INTERVAL)
        self.assertTrue(all(c[1]["chat_id"] == 42 for c in calls))

    def test_an_unchanged_draft_is_shown_again_before_its_30_seconds_end(self):
        p, calls = self.preview()
        p.typing = False
        p.timeline.receive("tool", {"state": "done", "name": "web_search"}, now=0)
        self.assertEqual(p.tick(0), "sendMessageDraft")
        self.assertIsNone(p.tick(DRAFT_REFRESH - 1))
        self.assertEqual(p.tick(DRAFT_REFRESH), "sendMessageDraft")
        self.assertLess(DRAFT_REFRESH, 30)

    def test_a_failed_draft_leaves_typing_and_both_failing_ends_the_worker(self):
        p, calls = self.preview(fail=("sendMessageDraft",))
        p.timeline.receive("inference", {"state": "running"}, now=0)
        p.tick(0)
        p.tick(1)
        self.assertFalse(p.drafting)
        self.assertTrue(p.typing)
        p, calls = self.preview(fail=("sendMessageDraft", "sendChatAction"))
        p.timeline.receive("inference", {"state": "running"}, now=0)
        with patch.object(activity, "MIN_INTERVAL", 0.01), p:
            p.worker.join(3)
            self.assertFalse(p.worker.is_alive(), "the worker ends by itself")
        self.assertEqual([c[0] for c in calls], ["sendChatAction", "sendMessageDraft"])


class Lifecycle(unittest.TestCase):
    """The draft ends with the turn: the answer, or the one failure message."""

    def channel(self, ask):
        from channel import Channel

        sends = []

        class Bot:
            def call(self, method, **body):
                sends.append((method, body))
                if method == "getMe":
                    return {"id": 7, "username": "ta_izzie_bot", "is_bot": True}
                if method == "sendMessage":
                    return {"message_id": len(sends)}
                return True

        chat = Mock(assistant="izzie", link=None)
        chat.ask.side_effect = ask
        tmp = Path(self.enterContext(__import__("tempfile").TemporaryDirectory()))
        c = Channel(tmp / "bot.db", Bot(), chat, "ta_izzie_bot", 42)
        self.addCleanup(c.db.close)
        return c, sends

    def test_a_failed_turn_ends_its_draft_with_one_failure_message_and_no_later_draft(self):
        import run

        FAILED = "I couldn't confirm completion. Check TA before retrying."

        def ask(text, tid, progress=None):
            progress("inference", {"state": "running"})
            raise RuntimeError("TA could not complete the request")

        c, sends = self.channel(ask)
        with patch.object(activity, "MIN_INTERVAL", 0.01):
            run.dispatch(c, {"update_id": 1, "message": {"chat": {"id": 42, "type": "private"},
                                                         "from": {"id": 42}, "text": "hello"}})
            time.sleep(0.2)  # a preview left running would send again meanwhile
        messages = [b for m, b in sends if m == "sendMessage"]
        self.assertEqual([m["text"] for m in messages], [FAILED], "one failure message, no second warning")
        last = max(i for i, (m, _) in enumerate(sends) if m == "sendMessage")
        self.assertFalse(any(m == "sendMessageDraft" for m, _ in sends[last:]), "no draft after the end")

    def test_a_turn_with_no_text_still_ends_its_draft_with_one_message(self):
        def ask(text, tid, progress=None):
            progress("inference", {"state": "running"})
            return "thr_1", ""

        c, sends = self.channel(ask)
        c.converse("hello", None)
        self.assertEqual(len([m for m, _ in sends if m == "sendMessage"]), 1)

    def test_an_answered_turn_stops_the_draft_before_the_reply(self):
        def ask(text, tid, progress=None):
            progress("tool", {"state": "running", "name": "gmail_search"})
            return "thr_1", "The answer"

        c, sends = self.channel(ask)
        c.converse("hello", None)
        messages = [b["text"] for m, b in sends if m == "sendMessage"]
        self.assertEqual(messages, ["The answer"])
        last = max(i for i, (m, _) in enumerate(sends) if m == "sendMessage")
        self.assertFalse(any(m in ("sendMessageDraft", "sendChatAction") for m, _ in sends[last:]))


class Stream(unittest.TestCase):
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
            self.assertIn("Memory lookup", t.render())
            self.assertNotIn("private", t.render())


if __name__ == "__main__":
    sys.exit(unittest.main(verbosity=2))
