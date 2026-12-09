"""A long thread scrolls inside its pane, in headless Chrome (#12453, ar-Tf9).

Why: the owner asked for a long thread to scroll inside its message pane, with
the header and the composer in place and a visible scroll indicator, as the
native app does.
What: the ``test_stop_browser`` probe server (mock backend). The probe posts
and streams ``TURNS`` turns into one mock thread, makes ``EXTRA_THREADS``
more threads, reloads the page, then measures it at 1280x800 and 390x844:
the document is no taller or wider than the viewport, ``#events`` overflows
and scrolls while the header and the composer keep their place, and the pane
shows a scroll bar that takes width (``offsetWidth > clientWidth``, the
always-drawn indicator). It then opens the threads view and measures
``#threads-list`` the same way. ``RuleTests`` in ``test_layout`` checks the
declared CSS.
Limits: skipped without Chrome; headless Chrome draws classic scroll bars,
so the overlay-scrollbar case on macOS is covered by the declared rules.
Run: ``python3 -m unittest -v test_pane_scroll_browser`` from this directory.
"""

from __future__ import annotations

import sys
import unittest
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parent))

from test_layout import chrome  # noqa: E402
from test_stop_browser import PROBE_HEAD, run_probe  # noqa: E402

TURNS = 12
EXTRA_THREADS = 40
SIZES = {"desktop": (1280, 800), "phone": (390, 844)}

LONG_THREAD = PROBE_HEAD + r"""
const SIZES = @SIZES@;
const post = async (path, body) => (await fetch(path, { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(body) })).json();
const frame = () => new Promise((r) => W().requestAnimationFrame(() => W().requestAnimationFrame(r)));
async function resize(w, h) {
  const f = document.getElementById("f"); f.style.width = w + "px"; f.style.height = h + "px";
  await until("the frame to take its size", () => W().innerWidth === w && W().innerHeight === h);
  await frame(); await sleep(150);
}
function pane(id) {
  const p = $(id), cs = W().getComputedStyle(p), r = p.getBoundingClientRect();
  return { scroll_h: p.scrollHeight, client_h: p.clientHeight, offset_w: p.offsetWidth, client_w: p.clientWidth,
    overflow_y: cs.overflowY, top: r.top, bottom: r.bottom };
}
function page() {
  const de = D().documentElement;
  return { inner_w: W().innerWidth, inner_h: W().innerHeight, doc_scroll_h: de.scrollHeight, doc_scroll_w: de.scrollWidth,
    body_scroll_h: D().body.scrollHeight, win_scroll_y: W().scrollY };
}
async function measure() {
  const ev = $("events"), before = pane("events");
  const chromeTop = $("chrome").getBoundingClientRect().top, composeBottom = $("compose").getBoundingClientRect().bottom;
  ev.scrollTop = 0; await frame();
  const atTop = ev.scrollTop;
  ev.scrollTop = 300; await frame();
  const moved = ev.scrollTop;
  const after = { chrome_top: $("chrome").getBoundingClientRect().top, compose_bottom: $("compose").getBoundingClientRect().bottom };
  return { page: page(), events: before, at_top: atTop, moved, chrome_top: chromeTop, compose_bottom: composeBottom, after };
}
async function threadsView() {
  $("menu-btn").click();
  await until("the threads list", () => !$("threads-screen").hidden && $("threads-list").querySelectorAll(".trow").length > 20);
  await frame();
  const list = $("threads-list"), got = { page: page(), list: pane("threads-list") };
  list.scrollTop = 200; await frame(); got.moved = list.scrollTop;
  $("threads-back").click(); await frame();
  return got;
}
addEventListener("load", () => finish(async () => {
  await ready();
  let tid = null;
  for (let i = 0; i < @TURNS@; i++) {
    const d = await post("/api/assistants/mock-a/chat/turn", Object.assign({ text: "turn " + i, attachments: [] }, tid ? { thread_id: tid } : {}));
    tid = d.thread.id;
    await (await fetch("/api/assistants/mock-a/chat/stream/" + d.turn_id)).text();
  }
  for (let i = 0; i < @EXTRA@; i++) await post("/api/assistants/mock-a/threads", {});
  // The long thread is the one last used: reopen it so the page draws every turn.
  await post("/api/assistants/mock-a/chat/turn", { text: "last", attachments: [], thread_id: tid }).then((d) => fetch("/api/assistants/mock-a/chat/stream/" + d.turn_id)).then((r) => r.text());
  await reload(() => until("the long thread", () => thread() && replies().length >= @TURNS@));
  out.replies = replies().length;
  for (const [name, [w, h]] of Object.entries(SIZES)) {
    await resize(w, h);
    out[name] = await measure();
    out[name + "_threads"] = await threadsView();
  }
}));
</script></body></html>"""


def probe() -> str:
    sizes = "{" + ", ".join(f'"{k}": [{w}, {h}]' for k, (w, h) in SIZES.items()) + "}"
    return (LONG_THREAD.replace("@SIZES@", sizes).replace("@TURNS@", str(TURNS))
            .replace("@EXTRA@", str(EXTRA_THREADS)))


@unittest.skipUnless(chrome(), "Chrome is not installed")
class LongThreadTests(unittest.TestCase):
    got: dict[str, Any]

    @classmethod
    def setUpClass(cls) -> None:
        cls.got, _ = run_probe(probe(), live=False, delay=0.0)

    def test_the_probe_drew_the_long_thread(self) -> None:
        self.assertNotIn("error", self.got)
        self.assertGreaterEqual(self.got["replies"], TURNS)

    def test_the_page_never_scrolls_and_the_pane_does(self) -> None:
        for name, (w, h) in SIZES.items():
            with self.subTest(size=name):
                m = self.got[name]
                self.assertEqual((m["page"]["inner_w"], m["page"]["inner_h"]), (w, h))
                self.assertLessEqual(m["page"]["doc_scroll_h"], h, m)
                self.assertLessEqual(m["page"]["doc_scroll_w"], w, m)  # no horizontal page scroll
                self.assertEqual(m["page"]["win_scroll_y"], 0)
                ev = m["events"]
                self.assertEqual(ev["overflow_y"], "auto")
                self.assertGreater(ev["scroll_h"], ev["client_h"], m)
                self.assertLessEqual(ev["bottom"], h)
                self.assertGreater(m["moved"], m["at_top"])

    def test_the_header_and_composer_stay_while_the_pane_scrolls(self) -> None:
        for name, (_w, h) in SIZES.items():
            with self.subTest(size=name):
                m = self.got[name]
                self.assertEqual(m["chrome_top"], 0)
                self.assertEqual(m["after"]["chrome_top"], 0)
                self.assertLessEqual(m["compose_bottom"], h + 0.5)
                self.assertAlmostEqual(m["after"]["compose_bottom"], m["compose_bottom"], places=1)

    def test_the_pane_draws_a_scroll_indicator(self) -> None:
        for name in SIZES:
            with self.subTest(size=name):
                ev = self.got[name]["events"]
                self.assertGreater(ev["offset_w"], ev["client_w"], "no scroll bar drawn beside the messages")

    def test_the_threads_view_scrolls_in_its_own_pane(self) -> None:
        for name, (w, h) in SIZES.items():
            with self.subTest(size=name):
                t = self.got[name + "_threads"]
                self.assertLessEqual(t["page"]["doc_scroll_h"], h, t)
                self.assertLessEqual(t["page"]["doc_scroll_w"], w, t)
                lst = t["list"]
                self.assertEqual(lst["overflow_y"], "auto")
                self.assertGreater(lst["scroll_h"], lst["client_h"], t)
                self.assertLessEqual(lst["bottom"], h + 0.5)
                self.assertGreater(t["moved"], 0)
                self.assertGreater(lst["offset_w"], lst["client_w"], "no scroll bar drawn beside the thread list")


if __name__ == "__main__":
    unittest.main(verbosity=2)
