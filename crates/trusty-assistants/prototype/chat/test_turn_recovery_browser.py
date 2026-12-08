"""A reload while a turn runs, in headless Chrome (#12985).

Why: a reload mid-turn showed a blank reply with Send enabled until a second
reload, though the server finished and saved the turn.
What: the ``test_stop_browser`` probe server and ``HeldConsole``.
``LiveReloadTests`` sends a live turn, reloads while the console holds the
ask, releases it, then reloads once more after it finished.
``UnstreamedReloadTests`` posts a mock turn the page never streamed, then
reloads: the page must stream it rather than show it blank.
Limits: one width; skipped without Chrome.
Run: ``python3 -m unittest -v test_turn_recovery_browser`` from this directory.
"""

from __future__ import annotations

import sys
import unittest
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parent))

from test_layout import chrome  # noqa: E402
from test_stop_browser import ANSWER, PROBE_HEAD, run_probe  # noqa: E402

LIVE_RELOAD = PROBE_HEAD + r"""
const shown = () => until("the turn to show", () => thread() && replies().length >= 1);
addEventListener("load", () => finish(async () => {
  await ready();
  await sendText("wait for the held answer");
  const end = Date.now() + 15000;
  while (!(await state()).asked) { if (Date.now() > end) throw new Error("the console never got the ask"); await sleep(50); }
  await reload(shown); await sleep(500);
  out.running = snap();
  await fetch("/probe-release");
  await until("the saved reply", () => !$("send").disabled && $("stop-btn").hidden && !D().querySelector(".ev.streaming"), 20000);
  out.finished = snap();
  await reload(shown); await sleep(300);
  out.again = snap();
}));
</script></body></html>"""

UNSTREAMED_RELOAD = PROBE_HEAD + r"""
addEventListener("load", () => finish(async () => {
  await ready();
  const r = await fetch("/api/assistants/mock-a/chat/turn", { method: "POST", headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ text: "never streamed", attachments: [] }) });
  out.posted = r.status;
  await reload(() => until("the turn to show", () => thread() && replies().length >= 1));
  await until("the streamed reply", () => !$("send").disabled && $("stop-btn").hidden && !D().querySelector(".ev.streaming"), 20000);
  out.after = snap();
  const t = await (await fetch("/api/threads?assistant=mock-a")).json();
  out.saved = (await (await fetch("/api/assistants/mock-a/threads/" + t.threads[0].id)).json()).turns.map((x) => x.state);
}));
</script></body></html>"""


@unittest.skipUnless(chrome(), "Chrome is not installed")
class LiveReloadTests(unittest.TestCase):
    got: dict[str, Any]

    @classmethod
    def setUpClass(cls) -> None:
        cls.got, _ = run_probe(LIVE_RELOAD, live=True)

    def test_a_reload_mid_turn_shows_the_turn_running_with_send_disabled(self) -> None:
        self.assertNotIn("error", self.got)
        r = self.got["running"]
        self.assertEqual((r["send_disabled"], r["streaming"], r["replies"], r["stop_hidden"], r["failures"]), (True, 1, 1, False, 0))

    def test_the_saved_reply_shows_when_the_turn_ends_with_no_further_reload(self) -> None:
        self.assertNotIn("error", self.got)
        f = self.got["finished"]
        self.assertIn(ANSWER, f["last"])
        self.assertEqual((f["replies"], f["streaming"], f["send_disabled"], f["activity"], f["failures"]), (1, 0, False, "finished", 0))

    def test_a_reload_after_the_turn_finished_shows_the_saved_reply_at_once(self) -> None:
        a = self.got["again"]
        self.assertIn(ANSWER, a["last"])
        self.assertEqual((a["replies"], a["streaming"], a["send_disabled"], a["stop_hidden"]), (1, 0, False, True))


@unittest.skipUnless(chrome(), "Chrome is not installed")
class UnstreamedReloadTests(unittest.TestCase):
    got: dict[str, Any]

    @classmethod
    def setUpClass(cls) -> None:
        cls.got, _ = run_probe(UNSTREAMED_RELOAD, live=False, delay=0.05)

    def test_a_turn_never_streamed_is_streamed_after_the_reload(self) -> None:
        self.assertNotIn("error", self.got)
        self.assertEqual(self.got["posted"], 200)
        a = self.got["after"]
        self.assertEqual((a["replies"], a["streaming"], a["failures"], a["send_disabled"]), (1, 0, 0, False))
        self.assertIn("Do you want a short summary of it?", a["last"])
        self.assertEqual(self.got["saved"], ["done"])
        self.assertNotIn("thread-name", a["last"])


if __name__ == "__main__":
    unittest.main(verbosity=2)
