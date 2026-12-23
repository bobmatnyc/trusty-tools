"""Only a reply's last line names its thread, on the whole-reply and the stream path (#13196).

Why: a fenced, quoted or mid-reply ``thread-name:`` line was removed and named
the thread; the stream filter and the whole-reply strip must also agree.
What: every case of the shared fixture ``tests/fixtures/name_lines.json``
(#13197, also read by the native app) runs through ``split_name``,
``split_block_name``, ``pending_action.process`` and ``hide_names``, and through ``NameFilter`` fed
one character at a time and cut at every split point; each must give the
case's shown text and name.
Run: ``python3 -m unittest -v test_name_lines`` from this directory.
"""

from __future__ import annotations

import json
import sys
import unittest
from pathlib import Path
from typing import Any, Optional

sys.path.insert(0, str(Path(__file__).resolve().parent))

import pending_action  # noqa: E402
import thread_names  # noqa: E402

FIXTURE = Path(__file__).resolve().parent.parent.parent / "tests" / "fixtures" / "name_lines.json"
CASES: list[dict[str, Any]] = json.loads(FIXTURE.read_text(encoding="utf-8"))["cases"]


def streamed(chunks: list[str]) -> tuple[str, Optional[str]]:
    """The text a ``NameFilter`` shows for ``chunks``, ``finish`` included, and the name it takes."""
    f = thread_names.NameFilter()
    head = "".join(f.feed(c) for c in chunks)
    tail, name = f.finish()
    return head + tail, name


class NameLineCaseTests(unittest.TestCase):
    def test_the_fixture_has_every_case(self) -> None:
        self.assertGreaterEqual(len(CASES), 10)
        self.assertEqual(len({c["id"] for c in CASES}), len(CASES))

    def test_the_whole_reply_paths(self) -> None:
        for c in CASES:
            with self.subTest(case=c["id"]):
                want = (c["text"], c["name"])
                self.assertEqual(thread_names.split_name(c["input"]), want)
                self.assertEqual(pending_action.split_block_name(c["input"]), want)
                self.assertEqual(pending_action.process(c["input"]), (c["text"], None, c["name"]))
                self.assertEqual(pending_action.hide_names(c["input"]), c["text"])

    def test_the_stream_one_character_at_a_time(self) -> None:
        for c in CASES:
            with self.subTest(case=c["id"]):
                self.assertEqual(streamed(list(c["input"])), (c["text"], c["name"]))

    def test_the_stream_at_every_split_point(self) -> None:
        for c in CASES:
            raw = c["input"]
            for cut in range(len(raw) + 1):
                with self.subTest(case=c["id"], cut=cut):
                    self.assertEqual(streamed([raw[:cut], raw[cut:]]), (c["text"], c["name"]))

    def test_the_gated_stream_flushes_at_the_header_and_keeps_counting_fences(self) -> None:
        for c in CASES:  # the mock stream's path: a PendingGate, then ``flush`` at the block's first text
            with self.subTest(case=c["id"]):
                f, gate, out = thread_names.NameFilter(), pending_action.PendingGate(), []
                parts = [gate.feed(ch) for ch in c["input"]] + [(gate.finish(), "")]
                first = next((i for i, (_, b) in enumerate(parts) if b), -1)
                for i, (head, block) in enumerate(parts):
                    out.append(f.feed(head))
                    if i == first:
                        out.append(f.flush())
                    out.append(f.feed(block))
                tail, name = f.finish()
                self.assertEqual(("".join(out) + tail, name), (c["text"], c["name"]))

    def test_the_stream_never_sends_part_of_the_name_line(self) -> None:
        for c in CASES:
            with self.subTest(case=c["id"]):
                f = thread_names.NameFilter()
                early = "".join(f.feed(ch) for ch in c["input"])
                self.assertTrue(c["text"].startswith(early), early)  # held, never sent and taken back

    def test_a_case_after_a_pending_block_is_judged_on_the_block(self) -> None:
        blk = "Pending action wa-0000000001 (reply yes to approve):\n```\nSend the note.\n```\n\n"
        for c in CASES:
            with self.subTest(case=c["id"]):
                text, _, name = pending_action.process(blk + c["input"])
                self.assertEqual(name, c["name"])
                self.assertEqual(text, blk + c["text"])


if __name__ == "__main__":
    unittest.main(verbosity=2)
