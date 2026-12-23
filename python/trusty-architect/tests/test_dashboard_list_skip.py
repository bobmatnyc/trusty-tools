"""Dashboard list skip (node, no browser): a data refresh rebuilds only the lists whose rows changed.

Before this, every store snapshot rebuilt every list (#12717). A refresh holds the lists while a draft is typed; an
expanded row alone does not hold them, and a saved search or filter box is not a draft.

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
        # #12717: listsBusy is the typed-value rule alone; filters carry typed text too and still do not count, and an
        # expanded row with no typed text does not freeze the lists.
        body = FIELDS + """filters.forEach((f) => { f.__typed = f.value; });
        const answer = mk({ tagName: "TEXTAREA", value: "half-typed", row, __typed: "half-typed" });
        const prefilled = mk({ tagName: "TEXTAREA", value: "restored by the page", row });
        const s = makeListSkip(); let built = 0;
        if (!listsBusy(doc(filters, []))) s.build("asks", "k1", false, () => built++);
        console.log(JSON.stringify([listsBusy(doc(filters, [])), built, listsBusy(doc(filters.concat([answer]), [])), listsBusy(doc([], [row])),
          listsBusy(doc([prefilled], []))]));"""
        for page in PAGES:
            self.assertEqual(run(page, body, names=("listSkip",)), [False, 1, True, False, False])

    def test_restored_typed_draft_stays_a_draft_across_a_local_render_and_a_reload(self):
        # #12717: render() and the reload stash rebuild the field empty and write the saved text back; text the
        # viewer typed must still count as a draft afterwards, and text the page wrote must not.
        body = FIELDS + """const field = (id) => mk({ tagName: "TEXTAREA", id });
        const typed = field("note-D01"); typed.value = "half-typed"; typed.__typed = typed.value;
        const paged = field("other-D01"); paged.value = "prefilled by the page";
        const before = [typed, paged];
        /* a local render (render() with no data): capture, rebuild the rows, restore */
        let rebuilt = { "note-D01": field("note-D01"), "other-D01": field("other-D01") };
        restoreDrafts(captureDrafts(before), (id) => rebuilt[id], typedIds(before));
        const afterRender = Object.values(rebuilt);
        const r1 = [rebuilt["note-D01"].value, listsBusy(doc(afterRender, [])), isDraft(rebuilt["other-D01"])];
        /* a stash-and-reload: the payload goes through sessionStorage as JSON, then restoreStashed() writes it back */
        const stash = JSON.parse(JSON.stringify({ drafts: captureDrafts(afterRender), typed: typedIds(afterRender) }));
        rebuilt = { "note-D01": field("note-D01"), "other-D01": field("other-D01") };
        restoreDrafts(stash.drafts, (id) => rebuilt[id], stash.typed);
        const r2 = [rebuilt["note-D01"].value, listsBusy(doc(Object.values(rebuilt), [])), isDraft(rebuilt["other-D01"])];
        console.log(JSON.stringify([r1, r2]));"""
        for page in PAGES:
            self.assertEqual(run(page, body, names=("keepView", "listSkip")),
                             [["half-typed", True, False], ["half-typed", True, False]])
            src = open(page, encoding="utf-8").read()
            fn = re.search(r"\n  function render\(data\) \{(.*?)\n  \}\n", src, re.S).group(1)
            self.assertIn("restoreDrafts(drafts, $, typed);", fn)
            self.assertIn("typed: typedIds(f)", src)                       # __stashDrafts keeps the typed ids
            self.assertIn("restoreDrafts(stashedDrafts, $, stashedTyped);", src)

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
