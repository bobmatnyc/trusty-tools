"""Checks the synthetic health example against its README criteria.

Run from this folder: `python3 -m unittest`.
"""

from __future__ import annotations

import re
import sys
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent.parent))

import dashboard_html  # noqa: E402

PAGE = (HERE / "dashboard.html").read_text(encoding="utf-8")


class SyntheticExampleTests(unittest.TestCase):
    def test_page_is_marked_synthetic(self) -> None:
        self.assertIn('<p class="notice">SYNTHETIC - not real data</p>', PAGE)

    def test_exactly_one_missing_and_one_old(self) -> None:
        self.assertIn("9 ok, 1 missing, 1 old.", PAGE)
        self.assertEqual(PAGE.count('class="st st-missing"'), 1)
        self.assertEqual(PAGE.count('class="st st-old"'), 1)

    def test_page_is_safe(self) -> None:
        self.assertEqual(dashboard_html.find_unsafe(PAGE), [])
        self.assertNotRegex(PAGE, re.compile(r"<\s*script|https?://|javascript:", re.I))

    def test_every_data_file_says_synthetic(self) -> None:
        for path in sorted((HERE / "data").iterdir()):
            self.assertIn("SYNTHETIC", path.read_text(encoding="utf-8"), path.name)


if __name__ == "__main__":
    unittest.main()
