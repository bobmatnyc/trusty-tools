"""No ``thread-name:`` line reaches the page, on any read or stream path (#12453).

Why: the owner saw the thread name inline in a reply. The console stores the
raw answer with its name line, so every path that serves reply text must
strip it, whatever markdown marks the line carries.
What: for each decorated name line in ``LINES``, ``StreamAndHistoryTests``
runs one live answer through the stream, the thread read after it and the
console history. ``StoredLineTests`` writes a raw line into a saved thread
file (as an older build or another writer could), restarts the server and
reads the thread and a branch of it. ``MockTableTests`` streams a mock table
chunk that ends in a name line and checks the viz takeaway. ``PageTests``
runs the page's own renderer under Node with a saved reply that still holds
a name line. ``BlockTailTests`` puts the name line AFTER a Pending action
block on every path: the line is dropped, the block stays byte for byte and
the thread is named from it. Fixtures are synthetic.
Run: ``python3 -m unittest -v test_name_hidden`` from this directory.
"""

from __future__ import annotations

import json
import re
import shutil
import sys
import threading
import unittest
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parent))

import console_backend  # noqa: E402
import mock_stream  # noqa: E402
import test_live  # noqa: E402
from test_live import FakeConsole  # noqa: E402
from test_threads import ChatCase  # noqa: E402

NAME = "Fixture plan"
LINES = [
    f"thread-name: {NAME}",
    f"**thread-name:** {NAME}",
    f"*thread-name*: {NAME}",
    f"`thread-name: {NAME}`",
    f"- thread-name: {NAME}",
    f"> **Thread-Name:** {NAME}",
    f"__thread-name__: {NAME}",
]
BODY = "Answer for the fixture."
TAG_RE = re.compile(r"thread[-_ ]?name", re.IGNORECASE)
BLK = "Pending action wa-0000000001 (reply yes to approve):\n```\nSend the note.\n```"
UNFENCED = "Pending action wa-0000000002 (reply yes to approve): send the note."
TABLE = "| item | count |\n|---|---:|\n| alpha | 3 |\n| beta | 5 |"


def texts_of(turn: dict[str, Any]) -> list[str]:
    """Every reply text a saved turn hands the page: reply, result, work text steps and the viz takeaway."""
    out = [turn.get("reply") or "", turn.get("result") or ""]
    out += [str(s.get("text", "")) for s in turn.get("work") or [] if s.get("kind") == "text"]
    viz = turn.get("viz") or {}
    return out + ([viz["text"]] if isinstance(viz.get("text"), str) else [])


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

    def assert_hidden(self, texts: list[str], where: str) -> None:
        for t in texts:
            self.assertIsNone(TAG_RE.search(t), f"{where}: {t!r}")

    def thread_turns(self, tid: str) -> list[dict[str, Any]]:
        status, item = self.call(f"/api/assistants/uat/threads/{tid}")
        self.assertEqual(status, 200, item)
        return item["turns"]

    def stored_raw(self, line: str) -> str:
        self.patch("FAKE_ANSWER", BODY)
        d = self.turn("uat", "plan the fixture")
        self.stream("uat", d["turn_id"])
        tid = d["thread"]["id"]
        path = self.run_dir / "uat" / "threads" / f"{tid}.json"
        item = json.loads(path.read_text(encoding="utf-8"))
        raw = f"{BODY}\n\n{line}"
        turn = item["turns"][0]
        turn.update(reply=raw, result=raw, work=[{"kind": "text", "text": raw}, {"kind": "tool", "ms": 5}])
        path.write_text(json.dumps(item), encoding="utf-8")
        self.restart()
        self.call("/api/assistants")
        return tid


class StreamAndHistoryTests(LiveCase):
    def test_a_live_answer_streams_and_reads_back_without_its_name_line(self) -> None:
        for line in LINES:
            with self.subTest(line=line):
                self.patch("FAKE_ANSWER", f"{BODY}\n\n{line}")
                d = self.turn("uat", "plan the fixture")
                events = self.stream("uat", d["turn_id"])
                self.assert_hidden([e[1].get("text", "") for e in events if e[0] in ("chunk", "viz")], "stream")
                self.assertEqual([e[1]["name"] for e in events if e[0] == "thread"], [NAME])
                self.assert_hidden([x for t in self.thread_turns(d["thread"]["id"]) for x in texts_of(t)], "thread read")

    def test_history_answers_carry_no_name_line(self) -> None:
        turns = [{"at": "2026-12-03T07:00:00+00:00", "question": "q", "answer": f"{BODY}\n\n{line}"} for line in LINES]
        self.patch("FAKE_TURNS", turns)
        status, body = self.call("/api/assistants/uat/chat/history")
        self.assertEqual(status, 200, body)
        self.assertEqual([t["answer"] for t in body["turns"]], [BODY] * len(LINES))


class StoredLineTests(LiveCase):
    """A thread file that still holds a raw name line is stripped when read."""

    def test_a_reloaded_thread_never_serves_a_stored_name_line(self) -> None:
        for line in LINES:
            with self.subTest(line=line):
                turn = self.thread_turns(self.stored_raw(line))[0]
                self.assert_hidden(texts_of(turn), "thread read")
                self.assertEqual((turn["reply"], turn["result"]), (BODY, BODY))

    def test_a_branch_of_a_raw_thread_serves_no_name_line(self) -> None:
        tid = self.stored_raw(LINES[1])
        turn_id = self.thread_turns(tid)[0]["turn_id"]
        status, child = self.call("/api/assistants/uat/threads", {"parent": tid, "from_turn": turn_id})
        self.assertEqual(status, 200, child)
        self.assert_hidden([x for t in self.thread_turns(child["id"]) for x in texts_of(t)], "branch read")

    def test_a_pending_action_block_after_the_name_line_stays_whole(self) -> None:
        blk = "Pending action wa-0000000001 (reply yes to approve):\n```\nSend the note.\n```"
        tid = self.stored_raw(f"{LINES[0]}\n\n{blk}")
        self.assertEqual(self.thread_turns(tid)[0]["reply"], f"{BODY}\n\n{LINES[0]}\n\n{blk}")  # #13196: not last, shown


class MockTableTests(ChatCase):
    def test_a_mock_table_takeaway_carries_no_name_line(self) -> None:
        self.call("/api/assistants")
        self.srv.assistant("mock-b").script = (mock_stream.Text(f"Totals:\n\n{TABLE}\n\n**thread-name:** {NAME}"),)
        d = self.turn("mock-b", "count the fixture")
        events = self.stream("mock-b", d["turn_id"])
        vizzes = [e[1] for e in events if e[0] == "viz"]
        self.assertEqual([v["kind"] for v in vizzes], ["table"])
        for t in [e[1].get("text", "") for e in events if e[0] == "chunk"] + [v.get("text", "") for v in vizzes]:
            self.assertIsNone(TAG_RE.search(t), t)
        status, item = self.call(f"/api/assistants/mock-b/threads/{d['thread']['id']}")
        self.assertEqual(status, 200, item)
        for t in texts_of(item["turns"][0]):
            self.assertIsNone(TAG_RE.search(t), t)


@unittest.skipUnless(shutil.which("node"), "node is not installed")
class PageTests(unittest.TestCase):
    """The page's renderer drops a name line a saved reply still holds; the rest of the reply stays."""

    def test_the_renderer_never_draws_a_name_line(self) -> None:
        import test_reply_render

        for line in (LINES[0], LINES[1], LINES[5]):
            with self.subTest(line=line):
                got = test_reply_render.render(f"{BODY}\n\n{line}")
                drawn = json.dumps(got["history"])
                self.assertIsNone(TAG_RE.search(drawn), drawn)
                self.assertIn(BODY, drawn)

    def test_the_renderer_never_draws_a_name_line_after_the_block(self) -> None:
        import test_pending_action_client

        lines = (LINES[0], LINES[1], LINES[5])
        got = test_pending_action_client.run([{"reply": f"{BODY}\n\n{BLK}\n\n{line}"} for line in lines])
        for line, drawn in zip(lines, got["history"]):
            with self.subTest(line=line):
                self.assertEqual(drawn["pres"], [BLK])
                self.assertIsNone(TAG_RE.search(json.dumps(drawn)), drawn)


class BlockTailTests(LiveCase):
    """#12453: a name line after the Pending action block is dropped and names the thread; the block stays."""

    def test_a_streamed_answer_drops_a_name_line_after_the_block(self) -> None:
        for line in LINES:
            with self.subTest(line=line):
                self.patch("FAKE_ANSWER", f"{BODY}\n\n{BLK}\n\n{line}")
                d = self.turn("uat", "plan the fixture")
                events = self.stream("uat", d["turn_id"])
                self.assertEqual([e[1]["text"] for e in events if e[0] == "chunk"], [f"{BODY}\n\n{BLK}"])
                self.assertEqual([e[1]["name"] for e in events if e[0] == "thread"], [NAME])
                self.assertEqual(self.thread_turns(d["thread"]["id"])[0]["reply"], f"{BODY}\n\n{BLK}")

    def test_history_drops_a_name_line_after_the_block(self) -> None:
        turns = [{"at": "2026-12-03T07:00:00+00:00", "question": "q", "answer": f"{BODY}\n\n{BLK}\n\n{line}"} for line in LINES]
        self.patch("FAKE_TURNS", turns)
        status, body = self.call("/api/assistants/uat/chat/history")
        self.assertEqual(status, 200, body)
        self.assertEqual([t["answer"] for t in body["turns"]], [f"{BODY}\n\n{BLK}"] * len(LINES))

    def test_a_stored_name_line_after_the_block_is_not_served(self) -> None:
        for line in LINES:
            with self.subTest(line=line):
                turn = self.thread_turns(self.stored_raw(f"{BLK}\n\n{line}"))[0]
                self.assert_hidden(texts_of(turn), "thread read")
                self.assertEqual((turn["reply"], turn["result"]), (f"{BODY}\n\n{BLK}",) * 2)

    def test_an_unfenced_block_loses_only_its_last_name_line(self) -> None:
        import pending_action

        for line in LINES:
            with self.subTest(line=line):
                raw = f"{BODY}\n\n{UNFENCED}\n{line}"
                self.assertEqual(pending_action.process(raw), (f"{BODY}\n\n{UNFENCED}", None, NAME))
                self.assertEqual(pending_action.hide_names(raw), f"{BODY}\n\n{UNFENCED}")


if __name__ == "__main__":
    unittest.main(verbosity=2)
