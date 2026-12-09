"""The page's inline schedule parser matches the console page's ``scheduleBlock.js`` (#13112).

Why: ta-chat's ``static/index.html`` has no bundler, so it repeats the parser,
validator, message rule and duplicate match of
``crates/trusty-console/ui-assistants/src/lib/scheduleBlock.js``. A divergence
(an array ``at`` passed on one side and not the other) would let one surface
offer a card the other refuses.
What: under Node, imports ``scheduleBlock.js`` and evaluates the page's inline
schedule section (with the two page helpers it reads), then runs the same
inputs through both: ``parseSchedule`` (``ok``, ``reason``, ``plan``),
``describeRule``, ``mentionsMessages`` and ``findScheduled``. Fixtures are synthetic.
Reads another crate's file: declared in ``scripts/select-test-crates.sh``
``SOURCE_READERS``. Skipped when ``node`` is not installed.
Run: ``python3 -m unittest -v test_schedule_parity`` from this directory.
"""

from __future__ import annotations

import json
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
PAGE = HERE / "static" / "index.html"
MODULE = HERE.parents[2] / "trusty-console" / "ui-assistants" / "src" / "lib" / "scheduleBlock.js"


def fence(block: object) -> str:
    body = block if isinstance(block, str) else json.dumps(block)
    return f"Sure.\n\n```schedule\n{body}\n```"


INSTR = "Check the build"
TEXTS = [
    "no block here",
    fence({"instruction": INSTR, "rule": {"kind": "daily", "at": "08:00"}}),
    fence({"instruction": INSTR, "rule": {"kind": "daily", "at": ["08:00"]}}),
    fence({"instruction": INSTR, "rule": {"kind": "weekly", "weekday": "Friday", "at": "17:00"}, "title": " T "}),
    fence({"instruction": INSTR, "rule": {"kind": "weekly", "weekday": ["mon", "wed"], "at": "17:00"}}),
    fence({"instruction": INSTR, "rule": {"kind": "monthly", "day": 31, "at": "09:00"}}),
    fence({"instruction": INSTR, "rule": {"kind": "monthly", "day": "1", "at": "09:00"}}),
    fence({"instruction": INSTR, "rule": {"kind": "once", "at": "2027-02-29T09:00"}}),
    fence({"instruction": INSTR, "rule": {"kind": "once", "at": "2028-02-29T09:00"}}),
    fence({"instruction": INSTR, "rule": {"kind": "every", "secs": 5400}}),
    fence({"instruction": INSTR, "rule": {"kind": "every", "secs": 90}}),
    fence({"instruction": INSTR, "rule": {"kind": "hourly", "at": "08:00"}}),
    fence({"instruction": INSTR, "rule": {"kind": "hourly"}, "tz": "UTC"}),
    fence({"instruction": "Check mail every weekday", "rule": {"kind": "daily", "at": "08:00"}}),
    fence('{"instruction": '),
    fence({"instruction": INSTR, "rule": {"kind": "hourly"}}) + "\n" + fence({"instruction": INSTR, "rule": {"kind": "hourly"}}),
]
WORDS = ["Reply to Sam", "forwarded notes", "Notify me", "DM the team", "Post an update", "WhatsApp Mom", "SMS me",
         "email Ann", "Postpone the review", "Check the build", "repository status"]
PLANS = [{"id": "p1", "state": "active", "instruction": INSTR, "rule": {"kind": "weekly", "weekday": "fri", "at": "17:00"}},
         {"id": "p2", "state": "paused", "instruction": INSTR, "rule": {"kind": "daily", "at": "08:00"}}]

HARNESS = r"""
const fs = require("fs");
const { pathToFileURL } = require("url");
const [page, mod, texts, words, plans] = process.argv.slice(2);
const html = fs.readFileSync(page, "utf8");
const code = html.slice(html.lastIndexOf("<script>") + 8, html.lastIndexOf("</script>"));
const pick = (re) => { const m = code.match(re); if (!m) throw new Error("not found: " + re); return m[0]; };
// The page's schedule section and the two helpers it reads, evaluated alone.
const section = pick(/const SCHED_RULES[\s\S]*?(?=\n  const schedOf)/);
const helpers = pick(/const FENCE_OPEN = [^\n]*/) + "\n" + pick(/const ownValue = [^\n]*/);
const inline = new Function(helpers + "\n" + section + "\nreturn { parseSchedule, describeRule, mentionsMessages, findScheduled };")();
(async () => {
  const shared = await import(pathToFileURL(mod).href);
  const side = (lib) => ({
    parse: JSON.parse(texts).map((t) => { const s = lib.parseSchedule(t); return s && { ok: s.ok, reason: s.reason ?? null, plan: s.plan ?? null }; }),
    words: JSON.parse(words).map((w) => lib.mentionsMessages(w)),
  });
  const out = { inline: side(inline), shared: side(shared) };
  const describe = (lib) => out.shared.parse.filter((s) => s && s.ok).map((s) => lib.describeRule(s.plan.rule));
  out.inline.describe = describe(inline); out.shared.describe = describe(shared);
  const match = (lib) => out.shared.parse.filter((s) => s && s.ok).map((s) => (lib.findScheduled(JSON.parse(plans), s.plan) || {}).id || null);
  out.inline.match = match(inline); out.shared.match = match(shared);
  console.log(JSON.stringify(out));
})();
"""


@unittest.skipUnless(shutil.which("node"), "node is not installed")
class ParserParityTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        with tempfile.TemporaryDirectory() as d:
            script = Path(d) / "harness.js"
            script.write_text(HARNESS, encoding="utf-8")
            argv = ["node", str(script), str(PAGE), str(MODULE), json.dumps(TEXTS), json.dumps(WORDS), json.dumps(PLANS)]
            done = subprocess.run(argv, capture_output=True, text=True, timeout=30, check=False)
        assert done.returncode == 0, done.stderr
        cls.got = json.loads(done.stdout.strip().splitlines()[-1])

    def test_both_parsers_agree_on_every_input(self) -> None:
        for text, a, b in zip(TEXTS, self.got["inline"]["parse"], self.got["shared"]["parse"]):
            self.assertEqual(a, b, text)

    def test_an_array_time_is_not_understood_on_either_side(self) -> None:
        for side in ("inline", "shared"):
            self.assertEqual(self.got[side]["parse"][2]["ok"], False, side)

    def test_the_plain_words_the_message_rule_and_the_duplicate_match_agree(self) -> None:
        for key in ("describe", "words", "match"):
            self.assertEqual(self.got["inline"][key], self.got["shared"][key], key)
        self.assertEqual(self.got["shared"]["words"], [True] * 8 + [False] * 3)
        self.assertIn("p1", self.got["shared"]["match"])
        self.assertNotIn("p2", self.got["shared"]["match"])


if __name__ == "__main__":
    unittest.main(verbosity=2)
