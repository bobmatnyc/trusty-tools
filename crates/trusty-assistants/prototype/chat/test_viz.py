"""Headless tests for the inline visualization (#12453, MB1796 fourth iteration).

Why: an answer may carry one table or bar chart. Its text must arrive first,
the viz must belong to its own turn and assistant, and a viz that cannot be
drawn must leave the text intact.
What: ``ExtractTests`` checks ``viz.extract`` directly. ``StreamVizTests`` reads
the SSE stream in mock mode and against fake consoles: order chunk, viz,
done; an invalid block keeps the text and sends a viz marked unavailable; a
Markdown table yields a table viz; one assistant's viz never reaches the
other's stream or history; history turns re-derive their viz.

Run: ``python3 -m unittest -v test_viz`` from this directory.
"""

from __future__ import annotations

import json
import sys
import threading
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))

import console_backend  # noqa: E402
import mock_stream  # noqa: E402
import server  # noqa: E402
import test_assistants  # noqa: E402
import viz  # noqa: E402
from test_assistants import Client, FakeTwoConsole, MockCase  # noqa: E402

server.ChatHandler.log_message = lambda *_args: None

BAD_BLOCK = 'Totals below.\n\n```viz\n{"kind": "bar", "labels": ["a", "b"], "values": [1, "two"]}\n```\n'
TABLE_ANSWER = (
    "Three synthetic numbers:\n\n| item | count |\n|---|---:|\n| alpha | 3 |\n| beta | 5 |\n| gamma | 8 |\n\n"
    "Source: synthetic fixture"
)
TABLE_VIZ = {
    "kind": "table",
    "title": "",
    "columns": ["item", "count"],
    "rows": [["alpha", "3"], ["beta", "5"], ["gamma", "8"]],
    "source": "synthetic fixture",
    "text": "Three synthetic numbers:",
}


class ExtractTests(unittest.TestCase):
    def test_valid_block_is_cut_from_the_text(self) -> None:
        self.assertEqual(viz.extract(mock_stream.VIZ_ANSWER), (mock_stream.VIZ_TEXT, mock_stream.VIZ_PAYLOAD))

    def test_block_wins_over_a_table_and_plain_text_has_none(self) -> None:
        both = TABLE_ANSWER + "\n\n" + mock_stream.VIZ_ANSWER
        self.assertEqual(viz.extract(both)[1]["kind"], "bar")
        self.assertEqual(viz.extract(TABLE_ANSWER), (TABLE_ANSWER, TABLE_VIZ))
        self.assertEqual(viz.extract("no data here | just a pipe"), ("no data here | just a pipe", None))

    def test_table_viz_carries_the_text_without_the_table(self) -> None:
        shown, found = viz.extract(TABLE_ANSWER)
        self.assertEqual(shown, TABLE_ANSWER, "the raw answer is the fallback")
        self.assertEqual(found["text"], "Three synthetic numbers:")
        self.assertEqual(found["rows"][0], ["alpha", "3"])
        both = "Before.\n\n| a | b |\n|--|--|\n| 1 | 2 |\n\nAfter.\n**Source:** here"
        self.assertEqual(viz.extract(both)[1]["text"], "Before.\n\nAfter.")
        # no Source: line, so the default caption consumed nothing
        self.assertEqual(viz.extract("Hi.\n\n| a |\n|--|\n| 1 |")[1]["text"], "Hi.")

    def test_invalid_blocks_keep_the_text_and_are_unavailable(self) -> None:
        cases = {
            "string value": BAD_BLOCK,
            "not JSON (never evaluated)": "x\n```viz\n__import__('os').system('true')\n```",
            "NaN": '```viz\n{"kind": "bar", "labels": ["a"], "values": [NaN]}\n```',
            "negative": '```viz\n{"kind": "bar", "labels": ["a"], "values": [-1]}\n```',
            "bool value": '```viz\n{"kind": "bar", "labels": ["a"], "values": [true]}\n```',
            "length mismatch": '```viz\n{"kind": "bar", "labels": ["a", "b"], "values": [1]}\n```',
            "unknown kind": '```viz\n{"kind": "pie", "labels": ["a"], "values": [1]}\n```',
            "too many bars": json.dumps({"kind": "bar", "labels": ["l"] * 25, "values": [1] * 25}),
            "long label": json.dumps({"kind": "bar", "labels": ["x" * 81], "values": [1]}),
            "ragged table": json.dumps({"kind": "table", "columns": ["a", "b"], "rows": [["1"]]}),
        }
        for name, answer in cases.items():
            if "```" not in answer:  # a bare JSON case: fence it
                answer = "```viz\n" + answer + "\n```"
            with self.subTest(name):
                text, found = viz.extract(answer)
                self.assertEqual(text, answer)
                self.assertEqual(found["kind"], "unavailable", found)

    def test_oversized_markdown_table_is_unavailable(self) -> None:
        big = "| n |\n|---|\n" + "".join(f"| {i} |\n" for i in range(21))
        self.assertEqual(viz.extract(big)[1]["kind"], "unavailable")


class StreamVizTests(MockCase):
    def test_viz_answer_streams_chunk_then_viz_then_done(self) -> None:
        turn_id = self.turn("mock-a", "show me a chart of this week")
        events = self.stream("mock-a", turn_id)
        self.assertEqual([e for e, _ in events], ["chunk", "viz", "done"])
        self.assertEqual(events[0][1], {"text": mock_stream.VIZ_TEXT})
        self.assertEqual(events[1][1], mock_stream.VIZ_PAYLOAD)
        a = self.srv.assistant("mock-a")
        self.assertEqual((a.reply_of(turn_id), a.viz_of(turn_id)), (mock_stream.VIZ_TEXT, mock_stream.VIZ_PAYLOAD))

    def test_mock_b_never_streams_a_viz(self) -> None:
        self.stream("mock-a", self.turn("mock-a", "a chart please"))
        events = self.stream("mock-b", self.turn("mock-b", "a chart please"))
        self.assertNotIn("viz", [e for e, _ in events])
        self.assertNotIn("viz", [e for e, _ in self.stream("mock-a", self.turn("mock-a", "what is on?"))])


class LiveVizTests(unittest.TestCase, Client):
    """Two fake console instances: ``uat`` answers with a viz, ``other`` without."""

    def setUp(self) -> None:
        answers = {"uat": "plain", "other": "MAPLE-3 from other"}
        turns = {
            "uat": [{"at": "2026-12-03T07:00:00+00:00", "question": "q", "answer": mock_stream.VIZ_ANSWER}],
            "other": [{"at": "2026-12-03T07:05:00+00:00", "question": "q2", "answer": "other answer"}],
        }
        for target, values in ((test_assistants.ANSWERS, answers), (test_assistants.TURNS, turns)):
            patch = mock.patch.dict(target, values)
            patch.start()
            self.addCleanup(patch.stop)
        self.fake = FakeTwoConsole()
        threading.Thread(target=self.fake.serve_forever, daemon=True).start()
        backend = console_backend.ConsoleBackend(port=self.fake.server_address[1])
        self.srv = server.make_server(port=0, delay=0.0, backend=backend, allow=["uat", "other"])
        self.base = "http://127.0.0.1:%d" % self.srv.server_address[1]
        threading.Thread(target=self.srv.serve_forever, daemon=True).start()

    def tearDown(self) -> None:
        self.srv.shutdown()
        self.srv.server_close()
        self.fake.shutdown()
        self.fake.server_close()

    def answer(self, aid: str, text: str) -> list[tuple[str, dict]]:
        test_assistants.ANSWERS[aid] = text
        return self.stream(aid, self.turn(aid, "question"))

    def test_invalid_viz_keeps_the_text_and_is_marked_unavailable(self) -> None:
        events = self.answer("uat", BAD_BLOCK)
        self.assertEqual([e for e, _ in events], ["chunk", "viz", "done"])
        self.assertEqual(events[0][1], {"text": BAD_BLOCK})
        self.assertEqual(events[1][1]["kind"], "unavailable")

    def test_markdown_table_answer_yields_a_table_viz(self) -> None:
        events = self.answer("uat", TABLE_ANSWER)
        self.assertEqual(events, [("chunk", {"text": TABLE_ANSWER}), ("viz", TABLE_VIZ), ("done", {})])

    def test_over_bound_table_keeps_the_raw_text_as_the_fallback(self) -> None:
        big = "| a |\n|---|\n" + "| x |\n" * 25
        events = self.answer("uat", "Too many rows.\n\n" + big)
        self.assertEqual(events[0][1], {"text": "Too many rows.\n\n" + big})
        self.assertEqual(events[1][1]["kind"], "unavailable")
        self.assertNotIn("text", events[1][1])

    def test_viz_stays_with_its_own_assistant_and_turn(self) -> None:
        self.call("/api/assistants")
        test_assistants.ANSWERS["uat"] = mock_stream.VIZ_ANSWER
        turn_a = self.turn("uat", "question")
        self.assertEqual(self.stream("uat", turn_a)[1], ("viz", mock_stream.VIZ_PAYLOAD))
        turn_b = self.turn("other", "question")
        events_b = self.stream("other", turn_b)
        self.assertEqual(events_b, [("chunk", {"text": "MAPLE-3 from other"}), ("done", {})])
        uat, other = self.srv.assistant("uat"), self.srv.assistant("other")
        self.assertEqual(uat.viz_of(turn_a), mock_stream.VIZ_PAYLOAD)
        self.assertIsNone(other.viz_of(turn_a))
        self.assertIsNone(other.viz_of(turn_b))

    def test_history_turns_re_derive_their_viz(self) -> None:
        status, body = self.call("/api/assistants/uat/chat/history")
        self.assertEqual(status, 200, body)
        self.assertEqual(body["turns"][0]["answer"], mock_stream.VIZ_TEXT)
        self.assertEqual(body["turns"][0]["viz"], mock_stream.VIZ_PAYLOAD)
        status, body = self.call("/api/assistants/other/chat/history")
        self.assertIsNone(body["turns"][0]["viz"])
        self.assertNotIn("Planned hours", json.dumps(body))


if __name__ == "__main__":
    unittest.main(verbosity=2)
