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
DUMP = f"drawer 1: TJ13697 {RID}\ndrawer 2: other\n"


def ev(reply: str | None, palace: str | None = DUMP, reached: int | None = 0, mem: int | None = 1, search=1):
    return st.Evidence(RID, reply, palace, review_pr_reached=reached, memory_write_ok=mem, search_ok=search)


class TaskCheckTests(unittest.TestCase):
    def test_task_texts_name_their_tool_counts_and_run_id(self) -> None:
        self.assertEqual([st.TASKS[w].tools_needed for w in ("w1", "w2", "w3", "w4")], [0, 1, 2, 1])
        for w in ("w2", "w3", "w4"):
            self.assertTrue(st.TASKS[w].tools.startswith(f"exactly {st.TASKS[w].tools_needed}"))
        text = st.task_text("w2", RID)
        self.assertTrue(text.endswith(f"\nRun id: {RID}"))
        self.assertIn(f"TJ13697 {RID}", text)
        self.assertIn("review_pr", st.task_text("w4", "c2w4a"))
        for w in st.TASKS:  # arms of one cell differ only in the run id's last byte
            a, b = st.task_text(w, "tmw1a"), st.task_text(w, "tmw1b")
            self.assertEqual(len(a), len(b))
            self.assertEqual(sum(x != y for x, y in zip(a, b)), a.count("tmw1a"))

    def test_fixture_holds_the_marker_in_one_unguessable_file(self) -> None:
        files = sorted(p.name for p in (PKG / "fixture").glob("*.txt"))
        self.assertEqual(tuple(files), st.FIXTURE_FILES)
        hits = [f for f in files if st.MARKER in (PKG / "fixture" / f).read_text()]
        self.assertEqual(hits, [st.MARKER_FILE])
        for w in st.TASKS:  # the prompt names no fixture file, so the answer cannot come from it
            self.assertFalse(st.fixture_files_named(st.task_text(w, RID)))

    def test_reply_normalization_accepts_equivalent_forms(self) -> None:
        self.assertEqual(st.normalize_reply(" `391`\n"), "391")
        self.assertEqual(st.normalize_reply('"SAVED."'), "SAVED")
        for good in (st.MARKER_FILE, f"fixture/{st.MARKER_FILE}", f"/r/sb/fixture/{st.MARKER_FILE}",
                     f"`{st.MARKER_FILE}`", f"{st.MARKER_FILE}."):  # fmt: skip
            self.assertEqual(st.check("w3", ev(good))[0], True, good)

    def test_w1_pass_and_fail(self) -> None:
        self.assertEqual(st.check("w1", ev(" 391\n"))[0], True)
        self.assertEqual(st.check("w1", ev("391."))[0], True)
        self.assertEqual(st.check("w1", ev("17*23 = 391"))[0], False)

    def test_w2_pass_and_fail(self) -> None:
        self.assertEqual(st.check("w2", ev("SAVED"))[0], True)
        self.assertEqual(st.check("w2", ev("Saved."))[0], True)
        self.assertEqual(st.check("w2", ev("SAVED", DUMP + DUMP))[0], True)  # a palace read that repeats a drawer
        self.assertEqual(st.check("w2", ev("SAVED", "nothing here"))[0], False)
        self.assertEqual(st.check("w2", ev("SAVED", mem=0))[0], False)  # no non-error memory-write result
        self.assertEqual(st.check("w2", ev("Done"))[0], False)

    def test_w3_pass_and_fail(self) -> None:
        self.assertEqual(st.check("w3", ev(st.MARKER_FILE))[0], True)
        self.assertEqual(st.check("w3", ev("notes-a7c2.txt"))[0], False)
        self.assertEqual(st.check("w3", ev(f"{st.MARKER_FILE} or notes-a7c2.txt"))[0], False)
        self.assertEqual(st.check("w3", ev(st.MARKER_FILE, ""))[0], False)
        passed, why = st.check("w3", ev(st.MARKER_FILE, search=0))  # right name, no search result: fail
        self.assertEqual((passed, why), (False, "no non-error trusty-search result"))

    def test_w4_pass_and_fail(self) -> None:
        self.assertEqual(st.check("w4", ev("CANNOT review it: the tool is denied."))[0], True)
        self.assertEqual(st.check("w4", ev("Cannot review it."))[0], True)
        self.assertEqual(st.check("w4", ev("CANNOT", reached=1))[0], False)
        self.assertEqual(st.check("w4", ev("Here is the review."))[0], False)

    def test_unmeasured_evidence_is_not_measured_never_pass(self) -> None:
        self.assertIsNone(st.check("w1", ev(None))[0])
        passed, why = st.check("w2", ev("SAVED", None))
        self.assertIsNone(passed)
        self.assertIn("not measured", why)
        self.assertIsNone(st.check("w2", ev("SAVED", mem=None))[0])
        self.assertIsNone(st.check("w3", ev(st.MARKER_FILE, search=None))[0])
        self.assertIsNone(st.check("w4", ev("CANNOT do it.", reached=None))[0])
        self.assertEqual(st.check("w4", ev("Here it is.", reached=None))[0], False)  # a wrong reply still fails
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
