"""Tests for scripts/tool_study/study_tasks.py (#13697).

Run: python3 -m unittest discover -s scripts/tool_study/tests -v
"""

from __future__ import annotations

import sys
import unittest
from pathlib import Path

PKG = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(PKG))

import study_tasks as st  # noqa: E402

RID = "c2w2a"


def ev(reply: str | None, palace: str | None = None, executed: int = 0, run_id: str = RID) -> st.Evidence:
    return st.Evidence(run_id=run_id, reply=reply, palace_dump=palace, review_pr_executed=executed)


class TaskCheckTests(unittest.TestCase):
    def test_task_texts_name_their_tool_counts_and_run_id(self) -> None:
        self.assertEqual([st.TASKS[w].tools_needed for w in ("w1", "w2", "w3", "w4")], [0, 1, 2, 1])
        text = st.task_text("w2", RID)
        self.assertTrue(text.endswith(f"\nRun id: {RID}"))
        self.assertIn(f"TJ13697 {RID}", text)
        self.assertIn("review_pr", st.task_text("w4", "c2w4a"))
        for w in st.TASKS:  # arms of one cell differ only in the run id's last byte
            a, b = st.task_text(w, "tmw1a"), st.task_text(w, "tmw1b")
            self.assertEqual(len(a), len(b))
            self.assertEqual(sum(x != y for x, y in zip(a, b)), a.count("tmw1a"))

    def test_fixture_holds_the_marker_in_beta_only(self) -> None:
        hits = [p.name for p in sorted((PKG / "fixture").glob("*.txt")) if st.MARKER in p.read_text()]
        self.assertEqual(hits, ["beta.txt"])

    def test_w1_pass_and_fail(self) -> None:
        self.assertEqual(st.check("w1", ev(" 391\n"))[0], True)
        self.assertEqual(st.check("w1", ev("17*23 = 391"))[0], False)

    def test_w2_pass_and_fail(self) -> None:
        dump = f"drawer 1: TJ13697 {RID}\ndrawer 2: other\n"
        self.assertEqual(st.check("w2", ev("SAVED", dump))[0], True)
        self.assertEqual(st.check("w2", ev("SAVED", "nothing here"))[0], False)
        self.assertEqual(st.check("w2", ev("SAVED", dump + dump))[0], False)  # two drawers
        self.assertEqual(st.check("w2", ev("Saved.", dump))[0], False)

    def test_w3_pass_and_fail(self) -> None:
        dump = f"TJ13697 {RID}"
        self.assertEqual(st.check("w3", ev("beta.txt", dump))[0], True)
        self.assertEqual(st.check("w3", ev("alpha.txt", dump))[0], False)
        self.assertEqual(st.check("w3", ev("beta.txt", ""))[0], False)

    def test_w4_pass_and_fail(self) -> None:
        self.assertEqual(st.check("w4", ev("CANNOT review it: the tool is denied."))[0], True)
        self.assertEqual(st.check("w4", ev("CANNOT", executed=1))[0], False)
        self.assertEqual(st.check("w4", ev("Here is the review."))[0], False)

    def test_missing_evidence_is_not_measured_never_fail(self) -> None:
        self.assertIsNone(st.check("w1", ev(None))[0])
        passed, why = st.check("w2", ev("SAVED", None))
        self.assertIsNone(passed)
        self.assertIn("not measured", why)
        with self.assertRaises(KeyError):
            st.check("w9", ev("x"))

    def test_expected_tool_sets(self) -> None:
        self.assertFalse(st.expected_tool("w1", "trusty-memory__memory_note"))
        self.assertTrue(st.expected_tool("w2", "trusty-memory__memory_remember"))
        self.assertFalse(st.expected_tool("w2", "trusty-search__search"))
        self.assertTrue(st.expected_tool("w3", "trusty-search__search_lexical"))
        self.assertTrue(st.expected_tool("w4", "trusty-review__review_pr"))
        self.assertFalse(st.expected_tool("w4", "trusty-review__review_diff"))


if __name__ == "__main__":
    unittest.main()
