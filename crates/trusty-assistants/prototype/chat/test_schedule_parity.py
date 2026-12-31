"""The page's inline schedule parser matches the console page's ``scheduleBlock.js`` (#13112).

Why: ta-chat's ``static/index.html`` has no bundler, so it repeats the parser,
validator, message rule and duplicate match of
``crates/trusty-console/ui-assistants/src/lib/scheduleBlock.js``. A divergence
(an array ``at`` passed on one side and not the other) would let one surface
offer a card the other refuses.
What: under Node, imports ``scheduleBlock.js`` and evaluates the page's inline
schedule section (with the two page helpers it reads), then runs the same
inputs through both: ``parseSchedule`` (``ok``, ``reason``, ``plan``),
``describeRule``, ``mentionsMessages``, ``findScheduled``, ``scheduledStatus`` and ``stripSchedule`` (#13175). Fixtures are synthetic.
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
    # #14325: known, unknown, offset, abbreviated, blank, null, non-text and over-long zones.
    *(fence({"instruction": INSTR, "rule": {"kind": "daily", "at": "08:00"}, "tz": tz})
      for tz in ("UTC", " Europe/London ", "Mars/Base", "+05:00", "Etc/GMT+5", "EST", "utc", "", None, 5, "Z" * 80)),
    # #12800: a check: valid, default label, unknown key, null, no account, blank label, no label.
    *(fence({"instruction": INSTR, "rule": {"kind": "every", "secs": 900}, "check": check})
      for check in ({"source": "email", "account": " work ", "selection": ["News", "INBOX"]},
                    {"source": "email", "account": "work"}, {"source": "email", "account": "work", "tools": ["x"]}, None,
                    {"source": "email"}, {"source": "email", "account": "work", "selection": [" "]},
                    {"source": "email", "account": "work", "selection": []})),
    fence({"instruction": INSTR, "rule": {"kind": "every", "secs": 900}}),
    fence({"instruction": "Check mail every weekday", "rule": {"kind": "daily", "at": "08:00"}}),
    fence('{"instruction": '),
    fence({"instruction": INSTR, "rule": {"kind": "hourly"}}) + "\n" + fence({"instruction": INSTR, "rule": {"kind": "hourly"}}),
    # #13175: stripSchedule shapes: unclosed, block only, mid-text, CRLF, indented, another language, a name line.
    "Sure.\n\n```schedule\n{\"instruction\": \"x\"\n\nmore",
    "```schedule\n{}\n```\n\n",
    "Before.\n\n```schedule\n{}\n```\n\nAfter.\n",
    "Sure.\r\n```schedule\r\n{}\r\n```\r\n",
    "Sure.\n   ```schedule\n{}\n   ```\n    ```schedule\nkept",
    "Sure.\n\n```js\n{}\n```\n\n",
    "Sure.\n\n```schedule\n{}\n```\n\nthread-name: Morning mail",
]
# See #13112: positives first, then negatives; "reply with ..." and "reply only ..." are answer formats.
POSITIVE = ["Reply to Sam", "replying to the vendor", "forwarded notes", "Notify me", "DM the team",
            "Post an update to the team", "post the summary in #general", "WhatsApp Mom", "SMS me", "email Ann",
            "Send the report", "Message the team", "Slack the channel", "check my mail", "Text Alex"]
NEGATIVE = ["Reply with the word OK", "reply only with yes", "Answer briefly; replies stay short",
            "Post-mortem of the outage", "Postpone the review", "Check the build", "repository status"]
WORDS = POSITIVE + NEGATIVE
DAILY = {"kind": "daily", "at": "08:00"}
PLANS = [{"id": "p1", "state": "active", "instruction": INSTR, "rule": {"kind": "weekly", "weekday": "fri", "at": "17:00"}, "tz": "UTC"},
         {"id": "p2", "state": "paused", "instruction": INSTR, "rule": DAILY, "tz": "UTC"},
         {"id": "p3", "state": "deleted", "instruction": INSTR, "rule": {"kind": "monthly", "day": 31, "at": "09:00"}, "tz": "UTC"},
         {"id": "p4", "state": "complete", "instruction": INSTR, "rule": {"kind": "every", "secs": 5400}, "tz": "UTC"},
         {"id": "p5", "state": "active", "instruction": INSTR, "rule": {"kind": "every", "secs": 900}, "tz": "UTC",
          "check": {"source": "email", "account": "work", "selection": ["INBOX", "News"]}}]
# What each surface says for a held plan (#13112): one per state, a run time in its zone, a bad zone, no slot.
FOUND = [{"id": "a", "state": "active"}, {"id": "b", "state": "paused"},
         {"id": "c", "state": "complete", "tz": "America/New_York", "last_slot": "2027-01-05T14:00:00Z"},
         {"id": "d", "state": "complete", "tz": "Mars/Base", "last_slot": "2027-01-05T14:00:00Z"},
         {"id": "e", "state": "complete"}, {"id": "f", "state": "missed"}, {"id": "g", "state": "parked"}]

HARNESS = r"""
const fs = require("fs");
const { pathToFileURL } = require("url");
const [page, mod, texts, words, plans, found] = process.argv.slice(2);
const html = fs.readFileSync(page, "utf8");
const code = html.slice(html.lastIndexOf("<script>") + 8, html.lastIndexOf("</script>"));
const pick = (re) => { const m = code.match(re); if (!m) throw new Error("not found: " + re); return m[0]; };
// The page's schedule section and the two helpers it reads, evaluated alone.
const section = pick(/const SCHED_RULES[\s\S]*?(?=\n  const schedOf)/);
const helpers = pick(/const FENCE_OPEN = [^\n]*/) + "\n" + pick(/const ownValue = [^\n]*/);
const inline = new Function(helpers + "\n" + section + "\nreturn { parseSchedule, describeCheck, CHECK_ONLY: SCHED_CHECK_ONLY, describeRule, mentionsMessages, findScheduled, findElsewhere, scheduledStatus, stripSchedule };")();
(async () => {
  const shared = await import(pathToFileURL(mod).href);
  const side = (lib) => ({
    parse: JSON.parse(texts).map((t) => { const s = lib.parseSchedule(t); return s && { ok: s.ok, reason: s.reason ?? null, plan: s.plan ?? null }; }),
    words: JSON.parse(words).map((w) => lib.mentionsMessages(w)),
    strip: JSON.parse(texts).map((t) => lib.stripSchedule(t)), // #13175
  });
  const out = { inline: side(inline), shared: side(shared) };
  const describe = (lib) => out.shared.parse.filter((s) => s && s.ok).map((s) => lib.describeRule(s.plan.rule));
  out.inline.describe = describe(inline); out.shared.describe = describe(shared);
  const check = (lib) => [lib.CHECK_ONLY, ...out.shared.parse.filter((s) => s && s.ok && s.plan.check).map((s) => lib.describeCheck(s.plan.check))]; // #12800
  out.inline.check = check(inline); out.shared.check = check(shared);
  const hit = (lib, find, zone) => out.shared.parse.filter((s) => s && s.ok).map((s) => (lib[find](JSON.parse(plans), s.plan, s.plan.tz || zone) || {}).id || null);
  const match = (lib) => hit(lib, "findScheduled", "Etc/UTC"); // #14325: the plans are in UTC, under its other name
  for (const [side, lib] of [["inline", inline], ["shared", shared]]) {
    out[side].elsewhere = [hit(lib, "findScheduled", "America/New_York"), hit(lib, "findElsewhere", "America/New_York"), hit(lib, "findElsewhere", "UTC")];
    out[side].where = [...JSON.parse(found), { id: "h", state: "active", tz: "UTC" }].map((f) => lib.scheduledStatus(f, true));
  }
  out.inline.match = match(inline); out.shared.match = match(shared);
  const status = (lib) => JSON.parse(found).map((f) => lib.scheduledStatus(f));
  out.inline.status = status(inline); out.shared.status = status(shared);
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
            argv = ["node", str(script), str(PAGE), str(MODULE), json.dumps(TEXTS), json.dumps(WORDS), json.dumps(PLANS),
                    json.dumps(FOUND)]
            done = subprocess.run(argv, capture_output=True, text=True, timeout=30, check=False)
        assert done.returncode == 0, done.stderr
        cls.got = json.loads(done.stdout.strip().splitlines()[-1])

    def test_both_parsers_agree_on_every_input(self) -> None:
        for text, a, b in zip(TEXTS, self.got["inline"]["parse"], self.got["shared"]["parse"]):
            self.assertEqual(a, b, text)

    # See #13175: both copies of stripSchedule draw the same text, and the strip covers each block shape.
    def test_both_strips_agree_on_every_input(self) -> None:
        for text, a, b in zip(TEXTS, self.got["inline"]["strip"], self.got["shared"]["strip"]):
            self.assertEqual(a, b, text)
        strip = dict(zip(TEXTS, self.got["shared"]["strip"]))
        self.assertEqual(strip["no block here"], "no block here")
        self.assertEqual(strip[TEXTS[1]], "Sure.")
        self.assertEqual([strip[t] for t in TEXTS[-7:]], ["Sure.", "", "Before.\n\n\nAfter.", "Sure.\r",
                                                         "Sure.\n    ```schedule\nkept", TEXTS[-2],
                                                         "Sure.\n\n\nthread-name: Morning mail"])

    # See #14325: a zone is kept or refused by name on both sides, and a plan in another zone is no duplicate.
    def test_a_named_zone_is_kept_or_refused_on_both_sides(self) -> None:
        def of(tz: object) -> int:
            return TEXTS.index(fence({"instruction": INSTR, "rule": DAILY, "tz": tz}))
        for side in ("inline", "shared"):
            parse = self.got[side]["parse"]
            self.assertEqual([(parse[of(tz)]["plan"] or {}).get("tz") for tz in ("UTC", " Europe/London ")],
                             ["UTC", "Europe/London"], side)
            for tz in ("Mars/Base", "+05:00", "Etc/GMT+5", "EST", "utc"):
                self.assertIn(f'"{tz}" cannot be used', parse[of(tz)]["reason"], side)
            for tz in ("", None, 5):
                self.assertEqual(parse[of(tz)]["reason"], "Schedule not understood; no task was proposed.", side)
            daily = [s["plan"].get("tz") if s["plan"]["rule"] == DAILY else "other" for s in parse if s and s["ok"]]
            held = dict(zip(daily, self.got[side]["match"]))
            self.assertEqual((held[None], held["UTC"], held["Europe/London"]), ("p2", "p2", None), side)

    # See #14325: a plan in another zone never holds the block; a block with no zone names it, and its zone.
    def test_a_plan_in_another_zone_is_found_and_named_alike(self) -> None:
        for side in ("inline", "shared"):
            matched, elsewhere, at_home = self.got[side]["elsewhere"]
            blocks = [s["plan"] for s in self.got[side]["parse"] if s and s["ok"]]
            free = [i for i, b in enumerate(blocks) if "tz" not in b]
            self.assertEqual({matched[i] for i in free}, {None}, side)
            self.assertTrue({"p1", "p2", "p4"} <= {elsewhere[i] for i in free}, side)
            self.assertEqual({elsewhere[i] for i in range(len(blocks)) if i not in free}, {None}, side)
            self.assertEqual(set(at_home), {None}, side)
            self.assertEqual(self.got[side]["where"][2], "Ran on 2027-01-05 09:00 in America/New_York (plan c)", side)
            self.assertEqual(self.got[side]["where"][-1], "Already scheduled in UTC (plan h)", side)
        for key in ("elsewhere", "where"):
            self.assertEqual(self.got["inline"][key], self.got["shared"][key], key)

    # See #12800: a check is read whole or not at all, and only a plan with the same check holds it.
    def test_a_check_is_kept_whole_or_refused_on_both_sides(self) -> None:
        at = next(i for i, t in enumerate(TEXTS) if '"check"' in t)
        for side in ("inline", "shared"):
            got = self.got[side]["parse"][at:at + 8]
            self.assertEqual([s["ok"] for s in got], [True, True, False, False, False, False, False, True], side)
            self.assertEqual(got[0]["plan"]["check"], {"source": "email", "account": "work", "selection": ["News", "INBOX"]})
            self.assertEqual(got[1]["plan"]["check"]["selection"], ["INBOX"])
            plans = [s["plan"] for s in self.got[side]["parse"] if s and s["ok"]]
            held = [m for p, m in zip(plans, self.got[side]["match"]) if p["rule"] == {"kind": "every", "secs": 900}]
            self.assertEqual(held, ["p5", None, None], side)
            self.assertEqual(self.got[side]["check"][1:], ["Looks for new email in account work, labels News, INBOX",
                                                          "Looks for new email in account work, label INBOX"], side)
        self.assertEqual(self.got["inline"]["check"], self.got["shared"]["check"])

    def test_an_array_time_is_not_understood_on_either_side(self) -> None:
        for side in ("inline", "shared"):
            self.assertEqual(self.got[side]["parse"][2]["ok"], False, side)

    def test_the_plain_words_the_message_rule_and_the_duplicate_match_agree(self) -> None:
        for key in ("describe", "words", "match", "status"):
            self.assertEqual(self.got["inline"][key], self.got["shared"][key], key)

    # See #13112: the drafts note is for mail or messages to someone, never for an answer format.
    def test_the_message_rule_marks_messages_and_not_answer_formats(self) -> None:
        for side in ("inline", "shared"):
            got = dict(zip(WORDS, self.got[side]["words"]))
            self.assertEqual([w for w in POSITIVE if not got[w]], [], side)
            self.assertEqual([w for w in NEGATIVE if got[w]], [], side)

    # See #13112: a plan in any state but deleted holds its block, and the card says which.
    def test_any_plan_but_a_deleted_one_holds_the_block(self) -> None:
        for side in ("inline", "shared"):
            self.assertTrue({"p1", "p2", "p4"} <= set(self.got[side]["match"]), side)
            self.assertNotIn("p3", self.got[side]["match"], side)
            self.assertEqual(self.got[side]["status"], [
                "Already scheduled (plan a)", "Already scheduled, paused (plan b)", "Ran on 2027-01-05 09:00 (plan c)",
                "Ran on 2027-01-05 14:00 UTC (plan d)", "Already ran (plan e)", "Missed its run time (plan f)",
                "Already exists, parked (plan g)"], side)


if __name__ == "__main__":
    unittest.main(verbosity=2)
