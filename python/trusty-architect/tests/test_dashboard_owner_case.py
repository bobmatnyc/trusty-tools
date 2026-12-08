"""Projects view owner groups ignore letter case (#11966): `Travel-BTA` and `travel-bta` are one GitHub owner. Runs the
page's ownerGroups under node; skipped when node is absent. The shipped copy is held byte-equal to this page by the
drift check."""
import json
import os
import re
import shutil
import subprocess
import unittest

SUB = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
PAGES = [os.path.join(SUB, "templates", "dashboard", "index.html")]

BODY = """
const P = (id, owner, extra) => Object.assign({ id: id, label: owner ? owner + "/" + id : id, owner: owner }, extra || {});
const ps = [P("a", "Travel-BTA"), P("b", "travel-bta"), P("c", "Travel-BTA"), P("d", "TRAVEL-bta"), P("e", "travel-bta"),
            P("f", "acme"), P("g", "Acme-Two"), P("h", null), P("i", "Other", { no_github_url: true })];
console.log(JSON.stringify(ownerGroups(ps).map((g) => [g.key, g.name, g.list.map((p) => p.id)])));"""


def owner_block(src):
    """`const name = ...` through the end of `function ownerGroups`: the grouping code and the helpers it reads."""
    return re.search(r"\n(  const name = \(p\).*?\n  function ownerGroups\(ps\) \{.*?\n  \}\n)", src, re.S).group(1)


@unittest.skipUnless(shutil.which("node"), "node not installed")
class TestDashboardOwnerCase(unittest.TestCase):
    def test_owners_differing_only_by_case_form_one_group_and_distinct_owners_stay_apart(self):
        for page in PAGES:
            with self.subTest(page=os.path.relpath(page, SUB)):
                src = open(page, encoding="utf-8").read()
                r = subprocess.run(["node", "-e", owner_block(src) + BODY], capture_output=True, text=True, timeout=30)
                self.assertEqual(r.returncode, 0, r.stderr)
                self.assertEqual(json.loads(r.stdout), [
                    ["acme", "acme", ["f"]],
                    ["acme-two", "Acme-Two", ["g"]],
                    # one group of 5: key lowercased (nav id "o-travel-bta"), name = first spelling seen
                    ["travel-bta", "Travel-BTA", ["a", "b", "c", "d", "e"]],
                    ["~none", "No owner", ["h", "i"]],   # no owner and no GitHub URL stay last
                ])


if __name__ == "__main__":
    unittest.main()
