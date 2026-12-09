"""Dashboard list skip (node, no browser): a data refresh rebuilds only the lists whose rows changed.

Before this, every store snapshot rebuilt every list (#12717).

Test: tests/test_dashboard_list_skip.py
"""
import re
import shutil
import unittest

from test_dashboard_input_hold import run
from test_dashboard_progress import PAGES


@unittest.skipUnless(shutil.which("node"), "node not installed")
class TestListSkip(unittest.TestCase):
    def test_unchanged_list_is_not_rebuilt_and_render_guards_every_list(self):
        body = """const s = makeListSkip();
        const r = [s.changed("goals", "k1"), s.changed("goals", "k1"), s.changed("asks", "k1"), s.changed("goals", "k2"), s.changed("goals", "k2")];
        console.log(JSON.stringify(r));"""
        for page in PAGES:
            self.assertEqual(run(page, body, names=("listSkip",)), [True, False, True, True, False])
            src = open(page, encoding="utf-8").read()
            fn = re.search(r"\n  function render\(data\) \{(.*?)\n  \}\n", src, re.S).group(1)
            for name in ("Asks", "Questions", "Sessions", "Worktrees", "Accounts", "Goals"):
                self.assertRegex(fn, r'want\("%s", J\([^\n]*\)\)\) render%s\(\);' % (name.lower(), name))


if __name__ == "__main__":
    unittest.main()
