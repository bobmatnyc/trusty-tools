"""A Pending action block reaches the page as stored (#12453).

Why: the owner approves on the strength of the block, so the window must not
strip, extract or redraw any of it (``pending_action.py``).
What: ``GateTests`` checks the one decision (where the block starts). The shape
tests run each shape inside a block through the live stream, the mock stream
(one chunk, and a chunk split inside the header) and history, and assert the
text equals the stored text byte for byte, no thread is named and no viz is
made. ``BeforeTests`` checks that text before the header is still transformed.
Fixtures are synthetic.
Test: this file is the test; run ``python3 -m unittest -v test_pending_action``.
"""

from __future__ import annotations

import sys
import threading
import unittest
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parent))

import console_backend  # noqa: E402
import mock_stream  # noqa: E402
import pending_action  # noqa: E402
import test_live  # noqa: E402
from test_live import FakeConsole  # noqa: E402
from test_threads import ChatCase  # noqa: E402

HEADER = "Pending action wa-0000000001 (reply yes to approve):"
VIZ_SPAN = '```viz\n{"kind": "bar", "title": "Hours", "labels": ["Tue", "Wed"], "values": [2, 3]}\n```'
TABLE = "| item | count |\n|---|---:|\n| alpha | 3 |\n| beta | 5 |"
NAME_LINE = "thread-name: Fixture approval"
SOURCE = "Source: example.com calendar"


def block(body: str, fence: str = "```") -> str:
    return f"{HEADER}\n{fence}\n{body}\n{fence}"


class GateTests(unittest.TestCase):
    def test_the_first_header_line_starts_the_block(self) -> None:
        text = f"intro\n\n{block('x')}\nPending action wa-2 (again):\nmore"
        head, blk = pending_action.split(text)
        self.assertEqual((head, blk), ("intro\n\n", text[len("intro\n\n"):]))

    def test_no_header_means_no_block(self) -> None:
        for text in ("plain", "See Pending action wa-1 here\n", "pending action wa-1\n", "Pending actions\n", "Pending action"):
            self.assertEqual(pending_action.split(text), (text, ""), text)

    def test_a_header_split_over_chunks_is_found(self) -> None:
        gate = pending_action.PendingGate()
        out = [gate.feed(c) for c in ("intro\nPen", "ding act", "ion wa-1 (x):\n", "```\nbody")]
        self.assertEqual(out, [("intro\n", ""), ("", ""), ("", "Pending action wa-1 (x):\n"), ("", "```\nbody")])

    def test_a_held_partial_line_that_never_becomes_a_header_is_head_text(self) -> None:
        gate = pending_action.PendingGate()
        self.assertEqual(gate.feed("intro\nPending"), ("intro\n", ""))
        self.assertEqual((gate.finish(), gate.in_block), ("Pending", False))


class Paths:
    """Mixin: ``play(reply)`` runs one reply through a path and returns ``(text, viz events, name events)``."""

    names_thread = True  # the path can name a thread (history cannot)

    def play(self, reply: str) -> tuple[str, list[dict[str, Any]], list[dict[str, Any]]]:
        raise NotImplementedError

    @staticmethod
    def collect(events: list[tuple[str, dict]]) -> tuple[str, list[dict[str, Any]], list[dict[str, Any]]]:
        text = "".join(d["text"] for e, d in events if e == "chunk")
        return text, [d for e, d in events if e == "viz"], [d for e, d in events if e == "thread"]

    def assert_as_stored(self, reply: str) -> None:
        text, vizzes, named = self.play(reply)
        self.assertEqual(text, reply)
        self.assertEqual(vizzes, [])
        self.assertEqual(named, [])

    # criterion 1(a), 2
    def test_a_thread_name_line_in_the_block_stays_and_names_nothing(self) -> None:
        self.assert_as_stored("Plan ready.\n\n" + block(f"Move the review.\n{NAME_LINE}\nMore."))

    # criterion 1(b), 2
    def test_a_viz_span_in_the_block_stays_as_text(self) -> None:
        self.assert_as_stored("Plan ready.\n\n" + block(f"Chart:\n{VIZ_SPAN}\nEnd.", "````"))

    # criterion 1(c), 2
    def test_table_rows_in_the_block_stay_as_text(self) -> None:
        self.assert_as_stored("Plan ready.\n\n" + block(f"Rows:\n{TABLE}\nEnd."))

    # criterion 1(d): a guard, a lone Source line was never transformed at the base commit
    def test_a_source_line_in_the_block_stays(self) -> None:
        self.assert_as_stored("Plan ready.\n\n" + block(f"Check:\n{SOURCE}\nEnd."))

    # criterion 3
    def test_the_real_shape_arrives_whole(self) -> None:
        body = f"Reschedule the review\n{TABLE}\n{SOURCE}\n{NAME_LINE}\n{VIZ_SPAN}\nEnd of display text"
        self.assert_as_stored("Plan ready.\n\n" + block(body, "````"))

    def test_a_reply_that_is_only_the_block_arrives_whole(self) -> None:
        self.assert_as_stored(block(f"{TABLE}\n{SOURCE}\n{NAME_LINE}", "````"))

    # criterion 4
    def test_text_before_the_header_is_still_transformed(self) -> None:
        blk = block(f"{TABLE}\n{NAME_LINE}\n{SOURCE}", "````")
        text, vizzes, named = self.play(f"Plan ready.\n{NAME_LINE} before\n\n{blk}")
        self.assertEqual(text, f"Plan ready.\n{NAME_LINE} before\n\n{blk}")  # #13196: not the last line, so shown
        self.assertEqual(vizzes, [])
        if self.names_thread:
            self.assertEqual(named, [])

    def test_a_viz_before_the_header_is_still_extracted(self) -> None:
        blk = block(f"{TABLE}\n{SOURCE}")
        text, vizzes, _ = self.play(f"Intro.\n\n{VIZ_SPAN}\n\n{blk}")
        self.assertEqual(text, "Intro.\n\n" + blk)
        self.assertEqual([v["kind"] for v in vizzes], ["bar"])

    def test_a_table_before_the_header_draws_and_the_block_stays_in_the_redraw(self) -> None:
        blk = block(f"{NAME_LINE}\n{TABLE}")
        text, vizzes, _ = self.play(f"Totals:\n\n{TABLE}\n\n{blk}")
        self.assertEqual(text, f"Totals:\n\n{TABLE}\n\n{blk}")
        self.assertEqual([v["kind"] for v in vizzes], ["table"])
        self.assertEqual(vizzes[0]["rows"], [["alpha", "3"], ["beta", "5"]])
        self.assertTrue(vizzes[0]["text"].endswith("\n\n" + blk), vizzes[0]["text"])

    # criterion 5
    def test_a_mid_line_or_lower_case_header_does_not_start_a_block(self) -> None:
        reply = f"Intro.\nSee Pending action wa-1 mid-line.\npending action wa-2 lower.\n{NAME_LINE}\n{TABLE}"
        text, vizzes, named = self.play(reply)
        self.assertIn(NAME_LINE, text)  # #13196: the table follows it, so it is not the last line
        self.assertTrue(text.startswith("Intro.\nSee Pending action wa-1 mid-line.\npending action wa-2 lower."), text)
        self.assertEqual([v["kind"] for v in vizzes], ["table"])
        if self.names_thread:
            self.assertEqual(named, [])


class LiveCase(ChatCase):
    def setUp(self) -> None:
        self.fake = FakeConsole()
        threading.Thread(target=self.fake.serve_forever, daemon=True).start()
        self.addCleanup(self.fake.server_close)
        self.addCleanup(self.fake.shutdown)
        self.backend = console_backend.ConsoleBackend(port=self.fake.server_address[1])
        super().setUp()

    def patch(self, name: str, value: Any) -> None:
        old = getattr(test_live, name)
        setattr(test_live, name, value)
        self.addCleanup(setattr, test_live, name, old)


class LiveStreamTests(Paths, LiveCase):
    def play(self, reply: str) -> tuple[str, list[dict[str, Any]], list[dict[str, Any]]]:
        self.patch("FAKE_ANSWER", reply)
        return self.collect(self.stream("uat", self.turn("uat", "plan the fixture")["turn_id"]))


class HistoryTests(Paths, LiveCase):
    names_thread = False

    def play(self, reply: str) -> tuple[str, list[dict[str, Any]], list[dict[str, Any]]]:
        self.patch("FAKE_TURNS", [{"at": "2026-12-03T07:00:00+00:00", "question": "q", "answer": reply}])
        status, body = self.call("/api/chat/history")
        self.assertEqual(status, 200, body)
        turn = body["turns"][0]
        # history carries one viz per turn; the page draws it
        return turn["answer"], [turn["viz"]] if turn["viz"] else [], []


class MockStreamTests(Paths, ChatCase):
    chunker = staticmethod(lambda reply: [reply])

    def play(self, reply: str) -> tuple[str, list[dict[str, Any]], list[dict[str, Any]]]:
        self.call("/api/assistants")
        self.srv.assistant("mock-b").script = tuple(mock_stream.Text(c) for c in self.chunker(reply))
        return self.collect(self.stream("mock-b", self.turn("mock-b", "plan the fixture")["turn_id"]))


class MockSplitHeaderTests(MockStreamTests):
    """The same replies, cut mid-header and mid-line, so the gate and the name filter hold text back."""

    @staticmethod
    def chunker(reply: str) -> list[str]:
        at = reply.find("Pending action")
        if at < 0:
            return [reply[:5], reply[5:]]
        return [reply[: at + 3], reply[at + 3 : at + 9], reply[at + 9 : at + 40], reply[at + 40 :]]


class MockPartialHeaderTests(MockStreamTests):
    """A reply ending in the first words of a header that never completes keeps that text."""

    def test_a_partial_header_at_the_end_is_shown(self) -> None:
        text, _, _ = self.play("Intro.\nPending acti")
        self.assertEqual(text, "Intro.\nPending acti")


if __name__ == "__main__":
    unittest.main(verbosity=2)
