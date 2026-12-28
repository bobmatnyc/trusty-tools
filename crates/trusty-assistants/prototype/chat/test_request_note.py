"""The ``ta-request`` format note every ask carries (#12453 Part F).

Why: a request is recorded only when the assistant knows the fence format, so
the chat teaches it on each ask; the note must agree with the validator, stay
short, reach the assistant on every ask path, and never be stored or shown.
What: ``NoteTextTests`` read ``owner_requests.FORMAT_NOTE`` against the
validator's constants and parser. ``NoteSendTests`` start ``server.py``
in-process against ``test_live``'s fake console (``test_requests.LiveCase``)
and read what the console was asked, the routes and the thread file. All
content is synthetic.
Run: ``python3 -m unittest -v test_request_note`` from this directory.
"""

from __future__ import annotations

import json
import re
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import owner_requests  # noqa: E402
import test_live  # noqa: E402
import thread_names  # noqa: E402
from test_requests import ANSWER, REQ, STORED, LiveCase, fence  # noqa: E402

NOTE = owner_requests.FORMAT_NOTE
SHORTCUT = owner_requests.SHORTCUT_NOTE  # #14459
# #12850: one sent question, shared with the ask engine's Rust tests (src/ask/tests/live_state_tests.rs).
WINDOW_ASK = json.loads((Path(__file__).resolve().parent / "fixtures" / "window_ask.json").read_text(encoding="utf-8"))
MARK = "Owner requests, not part of the question"  # survives JSON escaping, unlike the note's newlines


def _names(text: str) -> set[str]:
    """Key names in a comma or semicolon list, parentheticals dropped."""
    return {k.strip() for k in re.split(r"[,;]", re.sub(r"\s*\([^)]*\)", "", text)) if k.strip()}


class NoteTextTests(unittest.TestCase):
    def test_the_example_in_the_note_is_a_valid_request(self) -> None:
        block = re.search(r"^```ta-request\n.*?^```$", NOTE, re.MULTILINE | re.DOTALL)
        self.assertIsNotNone(block, NOTE)
        found = owner_requests.parse("I need one choice before I go on.\n\n" + block.group(0))
        self.assertIsNotNone(found, block.group(0))
        self.assertEqual(found["status"], "open")

    def test_the_kinds_keys_and_caps_the_note_states_are_the_validators(self) -> None:
        kinds = re.search(r"kind \(([^)]*)\)", NOTE).group(1)
        self.assertEqual(tuple(re.split(r", | or ", kinds)), owner_requests.KINDS)
        caps = dict(re.findall(r"(\w+) \(1-(\d+)\)", NOTE))
        self.assertEqual(caps, {"fields": str(owner_requests.MAX_FIELDS), "choices": str(owner_requests.MAX_CHOICES)})
        keys = re.search(r"Keys: (.*?)\. Field keys: (.*?) for choice only\.", NOTE)
        self.assertEqual(_names(keys.group(1)), owner_requests.REQUEST_KEYS)
        self.assertEqual(_names(keys.group(2)), owner_requests.FIELD_KEYS | {"choices"})

    def test_the_note_says_when_where_and_how_often(self) -> None:
        for phrase in ("only when you need the owner's answer to continue", "language ta-request",
                       "one JSON object", "At most one per reply", "the last thing in the reply",
                       "Your turn ends there"):
            self.assertIn(phrase, NOTE)

    def test_the_note_is_at_most_700_characters(self) -> None:
        self.assertLessEqual(len(NOTE), 700)


class NoteSendTests(LiveCase):
    def sent(self) -> list[str]:
        """The questions the fake console was asked, in order."""
        return [json.loads(r["body"])["question"] for r in self.fake.requests if r["method"] == "POST"]

    def test_an_owner_turn_and_an_answer_turn_both_carry_the_note(self) -> None:
        tid, turn_id = self.asked(fence(REQ))
        self.assertEqual(self.sent(), ["plan the fixture review" + SHORTCUT + NOTE + thread_names.NAME_REQUEST])
        status, d = self.answer(tid, turn_id)
        self.assertEqual(status, 200, d)
        self.stream(self.aid, d["turn_id"])
        self.assertEqual(self.sent()[-1], ANSWER + SHORTCUT + NOTE + thread_names.NAME_REQUEST)

    def test_the_sent_question_is_the_one_the_ask_engine_is_tested_with(self) -> None:
        # #12850: the engine takes this added text off before it decides on a task read. A change here also needs
        # the fixture and the Rust copies in src/ask/owner_turns.rs, or web task questions lose the read.
        self.say("Noted.")
        self.stream(self.aid, self.turn(self.aid, WINDOW_ASK["typed"])["turn_id"])
        self.assertEqual(self.sent(), [WINDOW_ASK["sent"]])

    def test_the_note_is_never_stored_or_shown(self) -> None:
        self.say("Noted.")
        d = self.turn(self.aid, "plan the fixture review")
        self.stream(self.aid, d["turn_id"])
        tid = d["thread"]["id"]
        self.assertIn(MARK, self.sent()[0])  # it was sent
        thread = self.thread(tid)
        self.assertEqual(thread["turns"][0]["text"], "plan the fixture review")  # as the owner typed it
        old = test_live.FAKE_TURNS
        test_live.FAKE_TURNS = [{"at": "2026-12-03T07:00:00+00:00", "answer": "earlier answer",
                                 "question": thread_names.ask_text("earlier question")}]  # as the console logs it
        self.addCleanup(setattr, test_live, "FAKE_TURNS", old)
        status, history = self.call(f"/api/assistants/{self.aid}/chat/history")
        self.assertEqual(status, 200, history)
        self.assertEqual([t["question"] for t in history["turns"]], ["earlier question"])
        on_disk = (self.run_dir / self.aid / "threads" / f"{tid}.json").read_text(encoding="utf-8")
        for shown in (json.dumps(d), json.dumps(thread), json.dumps(self.listed()), json.dumps(history), on_disk):
            self.assertNotIn(MARK, shown)

    def test_one_reply_yields_both_the_thread_name_and_the_request(self) -> None:
        tid, turn_id = self.asked(fence(REQ) + "\n\nthread-name: Fixture review")
        asked = self.sent()[0]  # the note first, the naming request last: the name line ends the reply
        self.assertEqual(asked, "plan the fixture review" + SHORTCUT + NOTE + thread_names.NAME_REQUEST)
        self.assertLess(asked.index(MARK), asked.index("Thread naming, not part of the question"))
        self.assertEqual(self.listed()[tid]["name"], "Fixture review")
        self.assertEqual(self.turn_of(tid, turn_id)["request"], STORED)


if __name__ == "__main__":
    unittest.main(verbosity=2)
