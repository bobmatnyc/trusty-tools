"""The console ask carries the window's thread id as ``thread_key`` (#12453).

Why: the console keeps one ask thread per instance unless the ask names a
thread. The chat window's thread id must reach the console, and a thread id
the console would refuse must never turn into an ask on the instance thread.
What: a fake console (``test_live.FakeConsole``) records each ask body.
``BackendTests`` drives ``ConsoleBackend.ask`` with and without a thread id
and with ids that break the server rule (1 to 64 characters of
``[A-Za-z0-9_-]``). ``WindowTests`` drives a chat turn through the chat
server and checks the body the console received: the thread id as both
``thread_key`` and ``thread_id`` (#12832). No real console is contacted.
Run: ``python3 -m unittest -v test_thread_key`` from this directory.
"""

from __future__ import annotations

import json
import sys
import threading
import unittest
import urllib.request
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parent))

import console_backend  # noqa: E402
import thread_names  # noqa: E402
from test_live import FAKE_ANSWER, FakeConsole  # noqa: E402
from test_threads import ChatCase  # noqa: E402

GOOD_ID = "thr_0123456789abcdef"


def posts(fake: FakeConsole) -> list[dict[str, Any]]:
    """The JSON bodies of every POST the fake console received."""
    return [json.loads(r["body"]) for r in fake.requests if r["method"] == "POST"]


class FakeCase(unittest.TestCase):
    def start_fake(self) -> FakeConsole:
        fake = FakeConsole()
        threading.Thread(target=fake.serve_forever, daemon=True).start()
        self.addCleanup(fake.server_close)
        self.addCleanup(fake.shutdown)
        return fake


class BackendTests(FakeCase):
    def setUp(self) -> None:
        self.fake = self.start_fake()
        self.backend = console_backend.ConsoleBackend(port=self.fake.server_address[1])

    def test_a_thread_key_rides_in_the_body_and_the_question_is_unchanged(self) -> None:
        self.assertEqual(self.backend.ask("hello", thread_key=GOOD_ID), FAKE_ANSWER)
        self.assertEqual(posts(self.fake), [{"question": "hello", "thread_key": GOOD_ID}])

    def test_the_cancel_key_is_not_the_thread_key(self) -> None:
        self.backend.ask("hello", key="turn_abc", thread_key=GOOD_ID)
        self.assertEqual(posts(self.fake), [{"question": "hello", "thread_key": GOOD_ID}])

    def test_no_thread_key_sends_the_body_exactly_as_before(self) -> None:
        self.backend.ask("hello")
        self.backend.ask("again", key="turn_abc")
        self.assertEqual(posts(self.fake), [{"question": "hello"}, {"question": "again"}])
        for body in posts(self.fake):
            self.assertNotIn("thread_key", body)  # not null, not an empty string

    def test_no_thread_sends_no_thread_id(self) -> None:
        self.backend.ask("hello")
        self.backend.ask("again", thread_key=GOOD_ID)
        self.assertEqual(posts(self.fake), [{"question": "hello"}, {"question": "again", "thread_key": GOOD_ID}])
        for body in posts(self.fake):
            self.assertNotIn("thread_id", body)  # not null, not an empty string

    def test_the_server_rule_limits_pass(self) -> None:
        for good in ("a", "A-z_0", "x" * 64):
            self.backend.ask("q", thread_key=good)
        self.assertEqual([b["thread_key"] for b in posts(self.fake)], ["a", "A-z_0", "x" * 64])

    def test_a_thread_id_that_breaks_the_rule_fails_and_sends_nothing(self) -> None:
        bad = ["", "x" * 65, "thr 1", "thr.1", "thr/1", "thr:1", "id\n", "\nid", "café", "١٢", 7, b"abc"]
        for value in bad:
            with self.subTest(value=value), self.assertRaises(console_backend.BackendError) as caught:
                self.backend.ask("hello", thread_key=value)  # type: ignore[arg-type]
            self.assertIn("thread_key", str(caught.exception))
        self.assertEqual(posts(self.fake), [], "a refused thread id must never become an ask")


class WindowTests(FakeCase, ChatCase):
    def setUp(self) -> None:
        self.fake = self.start_fake()
        self.backend = console_backend.ConsoleBackend(port=self.fake.server_address[1])
        super().setUp()

    def stream_turn(self, d: dict[str, Any]) -> None:
        with urllib.request.urlopen(f"{self.base}/api/assistants/uat/chat/stream/{d['turn_id']}", timeout=10) as r:
            r.read()

    def test_a_window_ask_carries_its_thread_id_as_thread_key_and_thread_id(self) -> None:
        first = self.turn("uat", "first question")
        self.stream_turn(first)
        tid = first["thread"]["id"]
        second = self.turn("uat", "second question", thread=tid)
        self.stream_turn(second)
        other = self.turn("uat", "a new window")
        self.stream_turn(other)
        oid = other["thread"]["id"]
        self.assertEqual(posts(self.fake), [
            {"question": thread_names.ask_text("first question"), "thread_key": tid, "thread_id": tid},
            {"question": thread_names.ask_text("second question"), "thread_key": tid, "thread_id": tid},
            {"question": thread_names.ask_text("a new window"), "thread_key": oid, "thread_id": oid},
        ])
        self.assertNotEqual(tid, other["thread"]["id"])

    def test_every_thread_id_the_prototype_makes_passes_the_server_rule(self) -> None:
        for _ in range(25):
            tid = self.turn("uat", "q")["thread"]["id"]
            self.assertTrue(console_backend.THREAD_KEY_RE.fullmatch(tid), tid)


if __name__ == "__main__":
    unittest.main(verbosity=2)
