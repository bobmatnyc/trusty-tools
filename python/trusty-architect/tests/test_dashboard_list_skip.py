"""Dashboard list skip (node, no browser): a data refresh rebuilds only the lists whose rows changed.

Before this, every store snapshot rebuilt every list (#12717). A refresh holds the lists while a row is expanded or a
draft is typed; a saved search or filter box is not a draft.

Test: tests/test_dashboard_list_skip.py
"""
import re
import shutil
import unittest

from test_dashboard_input_hold import run
from test_dashboard_progress import PAGES

FIELDS = """
const mk = (o) => Object.assign({ tagName: "INPUT", type: "text", id: "", value: "", readOnly: false,
  classList: { contains: (c) => (o.cls || []).indexOf(c) >= 0 }, getClientRects: () => [1],
  closest: (s) => (s === "form" ? o.form || null : s === "details[open]" ? o.row || null : null) }, o);
const row = { open: true, _key: "item:D01", getClientRects: () => [1], parentElement: null };
const doc = (fields, rows) => ({ querySelectorAll: (s) => (s.indexOf("details") >= 0 ? rows : fields) });
const filters = [mk({ type: "search", cls: ["pf-input"], value: "decisions" }), mk({ id: "pj-find", value: "acme" })];
"""


@unittest.skipUnless(shutil.which("node"), "node not installed")
class TestListSkip(unittest.TestCase):
    def test_unchanged_list_is_not_rebuilt_and_render_guards_every_list(self):
        body = """const s = makeListSkip(), f = () => {};
        const r = [s.build("goals", "k1", false, f), s.build("goals", "k1", false, f), s.build("asks", "k1", false, f),
                   s.build("goals", "k2", false, f), s.build("goals", "k2", false, f), s.build("goals", "k2", true, f)];
        console.log(JSON.stringify(r));"""
        for page in PAGES:
            self.assertEqual(run(page, body, names=("listSkip",)), [True, False, True, True, False, True])
            src = open(page, encoding="utf-8").read()
            fn = re.search(r"\n  function render\(data\) \{(.*?)\n  \}\n", src, re.S).group(1)
            for name in ("Asks", "Questions", "Sessions", "Worktrees", "Accounts", "Goals"):
                self.assertRegex(fn, r'want\("%s", J\([^\n]*\), render%s\);' % (name.lower(), name))

    def test_filled_filter_box_is_not_a_draft_and_lists_still_rebuild(self):
        # #12717: listsBusy reads the typed-value rule; filters carry typed text too and still do not count.
        body = FIELDS + """filters.forEach((f) => { f.__typed = f.value; });
        const answer = mk({ tagName: "TEXTAREA", value: "half-typed", row, __typed: "half-typed" });
        const prefilled = mk({ tagName: "TEXTAREA", value: "restored by the page", row });
        const s = makeListSkip(); let built = 0;
        if (!listsBusy(doc(filters, []))) s.build("asks", "k1", false, () => built++);
        console.log(JSON.stringify([listsBusy(doc(filters, [])), built, listsBusy(doc(filters.concat([answer]), [])), listsBusy(doc([], [row])),
          listsBusy(doc([prefilled], []))]));"""
        for page in PAGES:
            self.assertEqual(run(page, body, names=("listSkip",)), [False, 1, True, True, False])

    def test_a_build_that_threw_runs_again_on_the_same_data(self):
        body = """const s = makeListSkip(); let calls = 0, fail = true;
        const f = () => { calls++; if (fail) throw new Error("boom"); };
        try { s.build("goals", "k1", false, f); } catch (_) {}
        fail = false;
        const again = s.build("goals", "k1", false, f), third = s.build("goals", "k1", false, f);
        console.log(JSON.stringify([calls, again, third]));"""
        for page in PAGES:
            self.assertEqual(run(page, body, names=("listSkip",)), [2, True, False])


if __name__ == "__main__":
    unittest.main()
