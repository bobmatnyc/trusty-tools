"""Day separators and local times in the chat (#13112).

Why: a date separator must open each local calendar day ("Today", "Yesterday",
else a short date) and each message must show its local time of day, both read
from the stored turn, so a reload shows the same transcript.
What: ``DayLabelTests`` runs the page's ``day-sep`` block alone under Node with a
fixed zone, locale and "now". ``ReloadTests`` opens a stored thread through the
page script (the ``test_transcript.py`` stand-in DOM) in two separate Node runs,
each a fresh page load, with ``TZ`` fixed, and reads the separators and times.
Skipped when ``node`` is not installed.
Run: ``python3 -m unittest -v test_day_sep`` from this directory.
"""

from __future__ import annotations

import json
import os
import shutil
import subprocess
import tempfile
import unittest
from datetime import datetime, timezone
from pathlib import Path

from test_threads_client import PAGE
from test_transcript import SAVED_THREAD_STEPS, saved_thread_harness

ZONE = "America/New_York"


def epoch(iso: str) -> float:
    """Epoch seconds of a UTC ISO time, the shape this server stores in ``turn.at``."""
    return datetime.fromisoformat(iso).replace(tzinfo=timezone.utc).timestamp()


def run_node(source: str, env_extra: dict[str, str]) -> dict:
    with tempfile.TemporaryDirectory() as d:
        script = Path(d) / "harness.js"
        script.write_text(source, encoding="utf-8")
        env = {**os.environ, "LANG": "en_US.UTF-8", "LC_ALL": "en_US.UTF-8", **env_extra}
        run = subprocess.run(["node", str(script), str(PAGE)], capture_output=True, text=True, timeout=60, env=env)
    if run.returncode != 0:
        raise AssertionError(run.stderr)
    return json.loads(run.stdout.strip().splitlines()[-1])


BLOCK_HARNESS = r"""
const html = require("fs").readFileSync(process.argv[2], "utf8");
const begin = html.indexOf("// #13112 day-sep:begin"), end = html.indexOf("// day-sep:end");
if (begin < 0 || end < begin) throw new Error("day-sep block markers not found");
const api = new Function(html.slice(begin, end) + "; return { atDate, dayKey, dayLabel, timeOf, replyAt };")();
const zone = "America/New_York", locale = "en-US", now = new Date("2026-12-09T15:00:00Z");
const at = (iso) => api.atDate(Date.parse(iso) / 1000);
const label = (iso) => api.dayLabel(at(iso), now, zone, locale);
const out = {
  midnight_key: api.dayKey(at("2026-12-09T05:00:00Z"), zone),
  before_key: api.dayKey(at("2026-12-09T04:59:00Z"), zone),
  midnight: label("2026-12-09T05:00:00Z"),
  before: label("2026-12-09T04:59:00Z"),
  midnight_time: api.timeOf(at("2026-12-09T05:00:00Z"), zone, locale),
  older: label("2026-12-01T15:00:00Z"),
  other_year: label("2025-12-01T15:00:00Z"),
  rfc3339: api.dayKey(api.atDate("2026-12-07T14:00:00Z"), zone),
  bad: [api.atDate(null), api.atDate(""), api.atDate("not a time")],
  reply_at: api.replyAt({ at: 100, worked_ms: 120000 }),
  reply_at_no_ms: api.replyAt({ at: 100 }),
};
console.log(JSON.stringify(out));
"""


@unittest.skipUnless(shutil.which("node"), "node is not installed")
class DayLabelTests(unittest.TestCase):
    """The pure day-grouping and label helpers, in a fixed zone and at a fixed now."""

    @classmethod
    def setUpClass(cls) -> None:
        cls.got = run_node(BLOCK_HARNESS, {})

    def test_a_turn_exactly_at_local_midnight_opens_the_new_day(self) -> None:
        self.assertEqual(self.got["midnight_key"], "2026-12-09")
        self.assertEqual(self.got["before_key"], "2026-12-08")
        self.assertEqual(self.got["midnight"], "Today")
        self.assertEqual(self.got["before"], "Yesterday")
        self.assertEqual(self.got["midnight_time"], "12:00 AM")

    def test_an_older_day_shows_a_short_date_with_the_year_only_for_another_year(self) -> None:
        self.assertEqual(self.got["older"], "Tue, Dec 1")
        self.assertEqual(self.got["other_year"], "Mon, Dec 1, 2025")

    def test_rfc3339_reads_like_epoch_seconds_and_a_missing_time_is_no_date(self) -> None:
        self.assertEqual(self.got["rfc3339"], "2026-12-07")
        self.assertEqual(self.got["bad"], [None, None, None])

    def test_a_reply_time_is_the_send_time_plus_the_time_it_worked(self) -> None:
        self.assertEqual(self.got["reply_at"], 220)
        self.assertEqual(self.got["reply_at_no_ms"], 100)


# Two turns on Sat Dec 7 2024 in New York (the second one's reply ends after midnight),
# one exactly at local midnight on Sun Dec 8 2024, and one sent now.
T1, T2, T3 = epoch("2024-12-07T14:00:00"), epoch("2024-12-08T04:59:00"), epoch("2024-12-08T05:00:00")

RELOAD_STEPS = r"""
  listBody = { threads: [{ id: "thr_s", assistant: "uat", name: "Saved", project: "notes", parent: null, updated: 1, turn_count: 4 }], assistants: ["uat"] };
  const turn = (id, q, at, ms) => ({ turn_id: id, text: q, attachments: [], reply: "Done.", viz: null, state: "done", at,
    work: [], result: "Done.", worked_ms: ms, files: [] });
  threadBody = { id: "thr_s", assistant: "uat", name: "Saved", project: "notes", project_source: "root", parent: null,
    turns: [turn("turn_1", "one", T1, 4000), turn("turn_2", "two", T2, 120000), turn("turn_3", "three", T3, 4000),
      turn("turn_4", "four", Date.now() / 1000, 0)] };
  byId["menu-btn"].onclick(); await tick();
  const find = (n, f) => { let hit = null; const w = (x) => { if (!hit && f(x)) hit = x; (x.children || []).forEach(w); }; w(n); return hit; };
  find(byId["threads-list"], (x) => x.dataset && x.dataset.threadId === "thr_s").onclick(); await tick();
  const thread = byId.events.children.find((t) => t.dataset.assistant === "uat");
  const part = (e, cls) => find(e, (x) => x.className === cls);
  out.rows = thread.children.map((e) => /\bday-sep\b/.test(e.className) ? "sep:" + e.textContent + "|" + e.attrs.role
    : /\bowner\b/.test(e.className) ? "owner:" + (part(e, "own-time") || { textContent: "-" }).textContent
    : "reply:" + (part(e, "act-time") || { textContent: "-" }).textContent);
  out.now_time = new Date().toLocaleTimeString([], { hour: "numeric", minute: "2-digit" });
""".replace("T1", str(T1)).replace("T2", str(T2)).replace("T3", str(T3))


@unittest.skipUnless(shutil.which("node"), "node is not installed")
class ReloadTests(unittest.TestCase):
    """A stored thread renders its separators and times from the thread JSON alone, the same on every load."""

    @classmethod
    def setUpClass(cls) -> None:
        source = saved_thread_harness().replace(SAVED_THREAD_STEPS, RELOAD_STEPS)
        assert RELOAD_STEPS in source
        cls.loads = [run_node(source, {"TZ": ZONE}) for _ in range(2)]

    def test_each_local_day_opens_with_a_separator_and_each_message_shows_its_time(self) -> None:
        now = self.loads[0]["now_time"]
        self.assertEqual(self.loads[0]["rows"], [
            "sep:Sat, Dec 7, 2024|separator", "owner:9:00 AM", "reply:9:00 AM",
            "owner:11:59 PM", "reply:12:01 AM",  # the reply ends after midnight and stays under its message's day
            "sep:Sun, Dec 8, 2024|separator", "owner:12:00 AM", "reply:12:00 AM",
            "sep:Today|separator", "owner:" + now, "reply:" + now,
        ])

    def test_a_reload_renders_the_same_transcript(self) -> None:
        self.assertEqual(self.loads[0]["rows"], self.loads[1]["rows"])


if __name__ == "__main__":
    unittest.main(verbosity=2)
