"""A chat turn that ran without the owner's write tools says so (#13193).

Why: a browser turn through ta-chat reaches the console on loopback, so the
ask daemon runs it as non-owner and offers no write tool such as
``memory_remember``. The owner must see that nothing could be saved.
What: the console's ask reply carries ``owner``; ``ConsoleBackend.ask``
keeps it on the ``Answer`` (``None`` when absent or not a bool), and
``turn_stream.emit_live`` sends one ``no_write_tools`` event only for
``owner: false``. The page shows a plain note on that event and nothing
otherwise; its check runs the page's script under Node (the
``test_live_parity_client.py`` approach) and is skipped without ``node``.
Run: ``python3 -m unittest -v test_write_tools`` from this directory.
"""

from __future__ import annotations

import json
import shutil
import subprocess
import sys
import tempfile
import threading
import unittest
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parent))

import console_backend  # noqa: E402
from test_live import FAKE_ANSWER, FakeConsole, FakeHandler, LiveCase  # noqa: E402
from test_live_parity_client import REMOVABLE  # noqa: E402
from test_threads_client import HARNESS as BASE_HARNESS  # noqa: E402
from test_threads_client import PAGE  # noqa: E402

ABSENT = object()  # the reply carries no `owner` key, as from an older console
NOTE = "No write tools this turn: nothing could be saved to memory."


class OwnerHandler(FakeHandler):
    """``FakeHandler`` whose ask reply adds ``owner`` unless the server's value is ``ABSENT``."""

    def do_POST(self) -> None:  # noqa: N802
        self._record(self.rfile.read(int(self.headers.get("Content-Length", "0"))))
        body: dict[str, Any] = {"instance": "uat", "answer": FAKE_ANSWER, "files": []}
        if self.server.owner is not ABSENT:  # type: ignore[attr-defined]
            body["owner"] = self.server.owner  # type: ignore[attr-defined]
        self._reply(200, body)


def serve(owner: Any) -> FakeConsole:
    fake = FakeConsole()
    fake.RequestHandlerClass = OwnerHandler
    fake.owner = owner  # type: ignore[attr-defined]
    threading.Thread(target=fake.serve_forever, daemon=True).start()
    return fake


class AskOwnerTests(unittest.TestCase):
    """``ask()`` keeps the reply's ``owner`` and never guesses one."""

    def ask(self, owner: Any) -> Any:
        fake = serve(owner)
        self.addCleanup(fake.server_close)
        self.addCleanup(fake.shutdown)
        return console_backend.ConsoleBackend(port=fake.server_address[1]).ask("q", instance="uat")

    def test_owner_true_and_false_ride_on_the_answer(self) -> None:
        for owner in (True, False):
            with self.subTest(owner=owner):
                got = self.ask(owner)
                self.assertEqual((str(got), got.owner), (FAKE_ANSWER, owner))

    def test_a_missing_or_non_bool_owner_is_none(self) -> None:
        for owner in (ABSENT, "false", 0, None):
            with self.subTest(owner=owner):
                self.assertIsNone(self.ask(owner).owner)


class StreamOwnerTests(LiveCase):
    """``emit_live`` sends ``no_write_tools`` for ``owner: false`` only."""

    def events_for(self, owner: Any) -> list[tuple[str, dict]]:
        self.fake.owner = owner  # type: ignore[attr-defined]
        return self.turn()

    def setUp(self) -> None:
        super().setUp()
        self.fake.RequestHandlerClass = OwnerHandler

    def test_a_non_owner_turn_sends_one_no_write_tools_event_before_done(self) -> None:
        self.assertEqual(self.events_for(False),
                         [("chunk", {"text": FAKE_ANSWER}), ("no_write_tools", {}), ("done", {})])

    def test_an_owner_or_unknown_turn_sends_no_such_event(self) -> None:
        for owner in (True, ABSENT):
            with self.subTest(owner=owner):
                self.assertEqual(self.events_for(owner), [("chunk", {"text": FAKE_ANSWER}), ("done", {})])


STEPS = r"""
  const find = (n, f) => { let hit = null; const w = (x) => { if (!hit && f(x)) hit = x; (x.children || []).forEach(w); }; w(n); return hit; };
  const thread = () => byId.events.children.find((t) => t.dataset.assistant === "uat");
  const lastEv = () => thread().children.filter((n) => /\bev\b/.test(n.className)).pop();
  const fireIf = (es, k, d) => { if (es.l[k]) fire(es, k, d); }; // an unheard event is dropped, as in a browser
  const noteOf = (ev) => { const n = find(ev, (x) => /\bno-write\b/.test(x.className || "")); return n ? n.textContent : null; };
  const bubbleOf = (ev) => find(ev, (x) => x.className === "bubble").textContent;
  // A non-owner turn: the event, then done.
  byId.text.value = "first"; byId.compose.onsubmit({ preventDefault() {} }); await tick();
  const es1 = sources[sources.length - 1];
  fire(es1, "chunk", { text: "Answered." }); fireIf(es1, "no_write_tools", {}); fire(es1, "done", {}); await tick();
  out.non_owner = { note: noteOf(lastEv()), bubble: bubbleOf(lastEv()) };
  // An owner turn, or one from an older console: no event, no note.
  byId.text.value = "second"; byId.compose.onsubmit({ preventDefault() {} }); await tick();
  const es2 = sources[sources.length - 1];
  fire(es2, "chunk", { text: "Saved." }); fire(es2, "done", {}); await tick();
  out.owner = { note: noteOf(lastEv()), bubble: bubbleOf(lastEv()) };
"""


def note_harness() -> str:
    marker = "  console.log(JSON.stringify(out));"
    first = BASE_HARNESS.index("  out.before = ")
    head, tail = BASE_HARNESS[:first], BASE_HARNESS[BASE_HARNESS.index(marker):]
    assert REMOVABLE[0] in head, REMOVABLE[0]
    return head.replace(*REMOVABLE) + STEPS + tail


@unittest.skipUnless(shutil.which("node"), "node is not installed")
class NoWriteNoteClientTests(unittest.TestCase):
    """The page's note: shown on ``no_write_tools``, absent otherwise, never in the reply text."""

    got: dict

    @classmethod
    def setUpClass(cls) -> None:
        with tempfile.TemporaryDirectory() as d:
            script = Path(d) / "harness.js"
            script.write_text(note_harness(), encoding="utf-8")
            run = subprocess.run(["node", str(script), str(PAGE)], capture_output=True, text=True, timeout=60)
        if run.returncode != 0:
            raise AssertionError(run.stderr)
        cls.got = json.loads(run.stdout.strip().splitlines()[-1])

    def test_a_non_owner_turn_shows_the_note_outside_the_reply(self) -> None:
        self.assertEqual(self.got["non_owner"], {"note": NOTE, "bubble": "Answered."})

    def test_an_owner_or_unknown_turn_shows_no_note(self) -> None:
        self.assertEqual(self.got["owner"], {"note": None, "bubble": "Saved."})


if __name__ == "__main__":
    unittest.main()
