"""The editable reply dialog: drafts pass through, are edited in page memory, never sent (#13525).

Why: a reply may carry draft replies to the owner's mail. The owner edits one,
then copies it or opens it in his own mail client; he sends every reply
himself. The page keeps the edit in memory only, and no server path sends,
proposes, or stores a draft.
What: the console's ask reply may carry ``drafts`` (``[{text, source:
{thread_id, message_ids}, flags: [{start, end, rule, match}]}]``, ``start`` and
``end`` code point indices). ``ConsoleBackend.ask`` keeps the list unchanged on
the ``Answer``; ``turn_stream.emit_live`` sends one ``drafts`` event
``{"drafts": [...]}`` after the text, before ``done``, and only when the list is
not empty. The page shows one Edit control per draft; the modal holds the
textarea, the flagged spans as display-only marks, the source, Copy, a
``mailto:`` link and Discard. The page checks run the page's script under Node
(the ``test_write_tools.py`` approach) and are skipped without ``node``.
Run: ``python3 -m unittest -v test_draft_dialog`` from this directory.
"""

from __future__ import annotations

import contextlib
import io
import json
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import unittest
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path
from typing import Any
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))

import console_backend  # noqa: E402
from test_live import FAKE_ANSWER, FakeConsole, FakeHandler, LiveCase  # noqa: E402
from test_server import parse_sse  # noqa: E402
from test_live_parity_client import REMOVABLE  # noqa: E402
from test_threads_client import HARNESS as BASE_HARNESS  # noqa: E402
from test_threads_client import PAGE  # noqa: E402

HERE = Path(__file__).resolve().parent
ABSENT = object()  # the reply carries no `drafts` key, as from an older engine
FIRST = chr(0x1F600) + " Thanks, I will send it by Friday."  # an astral character before the flags
SECOND = "Could you share the agenda?"
EDITED = "Thanks, I can look at it next week."
DRAFTS: list[dict[str, Any]] = [
    {"text": FIRST, "source": {"thread_id": "18c2f0a9", "message_ids": ["m-1", "m-2"]},
     "flags": [{"start": 10, "end": 16, "rule": "first_person_future", "match": "I will"},
               {"start": 25, "end": 34, "rule": "deadline", "match": "by Friday"},
               {"start": 30, "end": 99, "rule": "out_of_range", "match": "x"}]},
    {"text": SECOND, "source": {"thread_id": None, "message_ids": []}, "flags": []},
]
SECRETS = ("I will send it by Friday", SECOND, EDITED)  # what no request or storage may carry


class DraftsHandler(FakeHandler):
    """``FakeHandler`` whose ask reply adds ``drafts`` unless the server's value is ``ABSENT``."""

    def do_POST(self) -> None:  # noqa: N802
        self._record(self.rfile.read(int(self.headers.get("Content-Length", "0"))))
        body: dict[str, Any] = {"instance": "uat", "answer": FAKE_ANSWER, "files": []}
        if self.server.drafts is not ABSENT:  # type: ignore[attr-defined]
            body["drafts"] = self.server.drafts  # type: ignore[attr-defined]
        self._reply(200, body)


ASK_SECS = 5.0  # a console ask longer than this ends in BackendError, never a wait of ASK_TIMEOUT (180 s)
TURN_SECS = 20.0  # a whole turn (post plus stream read) longer than this fails the test


def bound_ask(case: unittest.TestCase) -> None:
    """Cap the console ask at ``ASK_SECS`` for this test."""
    patcher = mock.patch.object(console_backend, "ASK_TIMEOUT", ASK_SECS)
    patcher.start()
    case.addCleanup(patcher.stop)


class BoundedLiveCase(LiveCase):
    """``LiveCase`` whose every wait is bounded, so a stalled console fails fast instead of hanging.

    Why: ``LiveCase.turn`` (test_live.py:120) reads the stream with a 10 s socket timeout, but the
    server sends a ``keepalive`` every 5 s while the ask runs (turn_stream.py:62, :150), which resets
    that timeout, and the ask itself waits up to ``ASK_TIMEOUT`` 180 s (console_backend.py:43). A
    console that never answers held a turn open for minutes.
    What: the ask is capped at ``ASK_SECS``; no keepalive is sent inside ``TURN_SECS``, so the
    socket timeout holds; the read runs on a thread joined with a ``TURN_SECS`` deadline.
    """

    def setUp(self) -> None:
        bound_ask(self)
        super().setUp()
        self.srv.keepalive_secs = TURN_SECS * 2  # type: ignore[attr-defined]

    def bounded(self, work: Any) -> Any:
        """``work()`` on a thread joined with a ``TURN_SECS`` deadline; its result, or its exception."""
        got: dict[str, Any] = {}

        def run() -> None:
            try:
                got["value"] = work()
            except BaseException as e:  # noqa: BLE001 - re-raised on the test's thread
                got["error"] = e

        worker = threading.Thread(target=run, name="draft-turn", daemon=True)
        worker.start()
        worker.join(TURN_SECS)
        if worker.is_alive():
            self.fail(f"the turn did not end within {TURN_SECS:.0f} s")
        if "error" in got:
            raise got["error"]
        return got["value"]

    def turn(self, text: str = "what is on this week?") -> list[tuple[str, dict]]:
        return self.bounded(lambda: LiveCase.turn(self, text))

    def turn_body(self, body: dict[str, Any]) -> list[tuple[str, dict]]:
        """A turn posted with ``body`` as is, its stream read under the same deadline."""
        def work() -> list[tuple[str, dict]]:
            status, got = self.post("/api/chat/turn", json.dumps(body).encode())
            self.assertEqual(status, 200, got)
            self.turn_id = got["turn_id"]
            with urllib.request.urlopen(self.base + "/api/chat/stream/" + got["turn_id"], timeout=10) as r:
                return parse_sse(r.read().decode("utf-8"))
        return self.bounded(work)


class AskDraftsTests(unittest.TestCase):
    """``ask()`` keeps the reply's ``drafts`` unchanged and never invents one."""

    def setUp(self) -> None:
        bound_ask(self)

    def ask(self, drafts: Any) -> Any:
        fake = FakeConsole()
        fake.RequestHandlerClass = DraftsHandler
        fake.drafts = drafts  # type: ignore[attr-defined]
        threading.Thread(target=fake.serve_forever, daemon=True).start()
        self.addCleanup(fake.server_close)
        self.addCleanup(fake.shutdown)
        with contextlib.redirect_stderr(io.StringIO()):
            return console_backend.ConsoleBackend(port=fake.server_address[1]).ask("q", instance="uat")

    def test_drafts_ride_on_the_answer_unchanged(self) -> None:
        got = self.ask(DRAFTS)
        self.assertEqual((str(got), got.drafts), (FAKE_ANSWER, DRAFTS))

    def test_absent_empty_or_non_list_drafts_are_an_empty_list(self) -> None:
        for drafts in (ABSENT, None, [], {"text": "x"}, "x"):
            with self.subTest(drafts=drafts):
                got = self.ask(drafts)
                self.assertEqual((str(got), got.drafts), (FAKE_ANSWER, []))


class StreamDraftsTests(BoundedLiveCase):
    """``emit_live`` sends one ``drafts`` event after the text, only for a non-empty list."""

    def setUp(self) -> None:
        super().setUp()
        self.fake.RequestHandlerClass = DraftsHandler
        self.fake.drafts = ABSENT  # type: ignore[attr-defined]

    def events_for(self, drafts: Any) -> list[tuple[str, dict]]:
        self.fake.drafts = drafts  # type: ignore[attr-defined]
        return self.turn()

    def test_a_reply_with_drafts_passes_them_to_the_page_unchanged(self) -> None:
        self.assertEqual(self.events_for(DRAFTS),
                         [("chunk", {"text": FAKE_ANSWER}), ("drafts", {"drafts": DRAFTS}), ("done", {})])

    def test_a_reply_without_drafts_streams_as_before(self) -> None:
        for drafts in (ABSENT, []):
            with self.subTest(drafts=drafts):
                self.assertEqual(self.events_for(drafts), [("chunk", {"text": FAKE_ANSWER}), ("done", {})])


class NoSendTests(BoundedLiveCase):
    """No server path sends, proposes, or stores a draft: each check goes red if one did."""

    def setUp(self) -> None:
        super().setUp()
        self.fake.RequestHandlerClass = DraftsHandler
        self.fake.drafts = DRAFTS  # type: ignore[attr-defined]
        self.events = self.turn()

    def test_a_drafts_turn_makes_the_one_ask_and_no_other_console_request(self) -> None:
        # A send, a Gmail draft or a pending action (`pa-`) would be one more console request.
        self.assertIn(("drafts", {"drafts": DRAFTS}), self.events)
        self.assertEqual([(r["method"], r["path"]) for r in self.fake.requests],
                         [("POST", "/api/console/assistants/uat/ask")])

    def test_no_file_the_server_wrote_holds_a_draft(self) -> None:
        # The thread file, the ledger and the workspace: a store writer given the drafts would put them here.
        root = Path(self.srv.assistants.run_dir)
        written = [p for p in root.rglob("*") if p.is_file()]
        self.assertTrue(written, "the turn wrote no thread file; the check would prove nothing")
        for p in written:
            data = p.read_text(encoding="utf-8", errors="replace")
            for secret in SECRETS[:2]:
                self.assertNotIn(secret, data, f"{p.relative_to(root)} holds draft text")

    def test_no_route_takes_a_draft(self) -> None:
        body = json.dumps({"drafts": DRAFTS, "text": EDITED}).encode()
        for path in ("/api/drafts", "/api/chat/drafts", "/api/chat/draft/send", "/api/assistants/uat/drafts",
                     "/api/assistants/uat/chat/drafts", "/api/assistants/uat/threads/x/drafts"):
            with self.subTest(path=path):
                status, _ = self.post(path, body)
                self.assertEqual(status, 404)
                with self.assertRaises(urllib.error.HTTPError) as got:
                    urllib.request.urlopen(self.base + path, timeout=10).close()
                got.exception.close()
                self.assertEqual(got.exception.code, 404)


ROUTE_LITERAL = re.compile(r"""["'][^"'\n]*/[^"'\n]*draft[^"'\n]*["']""", re.IGNORECASE)


class NoDraftRouteSourceTests(unittest.TestCase):
    """No server module names a draft route: a route added for drafts turns this red."""

    def test_no_server_module_has_a_draft_route_literal(self) -> None:
        hits = []
        for p in sorted(HERE.glob("*.py")):
            if p.name.startswith("test_"):
                continue
            for n, line in enumerate(p.read_text(encoding="utf-8").splitlines(), 1):
                if ROUTE_LITERAL.search(line):
                    hits.append(f"{p.name}:{n}: {line.strip()}")
        self.assertEqual(hits, [])


BEGIN, END = "// #13525 draft dialog begin", "// #13525 draft dialog end"
FORBIDDEN = ("localStorage", "sessionStorage", "indexedDB", "cookie", "fetch(", "XMLHttpRequest", "sendBeacon",
             "EventSource", "WebSocket", "api(", "remember(", "postMessage")


class PageSourceTests(unittest.TestCase):
    """The page's draft code keeps edits in a JS variable and makes no request."""

    html: str

    @classmethod
    def setUpClass(cls) -> None:
        cls.html = PAGE.read_text(encoding="utf-8")

    def section(self) -> str:
        self.assertIn(BEGIN, self.html)
        self.assertIn(END, self.html)
        return self.html[self.html.index(BEGIN):self.html.index(END)]

    def test_the_draft_code_uses_no_storage_and_no_request(self) -> None:
        code = self.section()
        self.assertEqual([w for w in FORBIDDEN if w in code], [])
        self.assertIn("new Map()", code)  # the page-memory store of edits

    def test_the_page_uses_no_persistent_browser_storage(self) -> None:
        # sessionStorage holds only snapshots of server answers and the thread sort choice (#12453), never drafts.
        self.assertEqual([w for w in ("localStorage", "indexedDB", "document.cookie") if w in self.html], [])


PRELUDE = r"""
const writes = [];
const storage = (name) => ({ getItem: () => null, removeItem() {}, setItem(k, v) { writes.push([name, k, String(v)]); } });
global.sessionStorage = storage("session"); global.localStorage = storage("local");
let copied = null;
Object.defineProperty(globalThis, "navigator", { configurable: true, writable: true,
  value: { clipboard: { writeText: async (t) => { copied = t; } } } });
global.isSecureContext = true;
"""

STEPS = r"""
  const findAll = (n, f) => { const hits = []; const w = (x) => { if (f(x)) hits.push(x); (x.children || []).forEach(w); }; w(n); return hits; };
  const thread = () => byId.events.children.find((t) => t.dataset.assistant === "uat");
  const lastEv = () => thread().children.filter((n) => /\bev\b/.test(n.className)).pop();
  const fireIf = (es, k, d) => { if (es.l[k]) fire(es, k, d); }; // an unheard event is dropped, as in a browser
  const edits = (ev) => findAll(ev, (x) => /\bdraft-edit\b/.test(x.className || ""));
  const marks = () => findAll(byId["draft-marks"], (x) => x.tagName === "mark").map((m) => ({ text: m.textContent, title: m.title }));
  const shown = () => ({ open: byId["draft-dialog"].open, value: byId["draft-text"].value, marks: marks(),
    marked_text: byId["draft-marks"].textContent, thread: byId["draft-thread"].textContent,
    messages: byId["draft-messages"].textContent, mailto: byId["draft-mailto"].href });
  // A reply with two drafts.
  byId.text.value = "digest"; byId.compose.onsubmit({ preventDefault() {} }); await tick();
  const es1 = sources[sources.length - 1];
  fire(es1, "chunk", { text: "Two replies drafted." }); fireIf(es1, "drafts", { drafts: DRAFTS }); fire(es1, "done", {}); await tick();
  const ev1 = lastEv();
  out.buttons = edits(ev1).map((b) => b.textContent);
  if (out.buttons.length === 2) {
    edits(ev1)[0].onclick(); await tick();
    out.first = shown();
    // An edit lives in page memory: kept across close and reopen.
    byId["draft-text"].value = EDITED; byId["draft-text"].oninput();
    out.mailto_edited = byId["draft-mailto"].href;
    await byId["draft-copy"].onclick(); out.copied = copied;
    byId["draft-close"].onclick(); out.closed = byId["draft-dialog"].open;
    edits(ev1)[0].onclick(); out.reopened = byId["draft-text"].value;
    edits(ev1)[1].onclick(); out.second = shown();
    // Discard clears the edit; the draft reopens as generated.
    edits(ev1)[0].onclick(); byId["draft-discard"].onclick();
    out.discarded = { open: byId["draft-dialog"].open, value: byId["draft-text"].value };
    edits(ev1)[0].onclick(); out.after_discard = byId["draft-text"].value; byId["draft-close"].onclick();
  }
  // A reply with no drafts shows no Edit control.
  byId.text.value = "plain"; byId.compose.onsubmit({ preventDefault() {} }); await tick();
  const es2 = sources[sources.length - 1];
  fire(es2, "chunk", { text: "No drafts here." }); fire(es2, "done", {}); await tick();
  out.plain = edits(lastEv()).length;
  out.requests = JSON.stringify(calls); out.stored = JSON.stringify(writes);
"""


def draft_harness() -> str:
    marker = "  console.log(JSON.stringify(out));"
    first = BASE_HARNESS.index("  out.before = ")
    head, tail = BASE_HARNESS[:first], BASE_HARNESS[BASE_HARNESS.index(marker):]
    assert REMOVABLE[0] in head, REMOVABLE[0]
    consts = f"const DRAFTS = {json.dumps(DRAFTS)};\nconst EDITED = {json.dumps(EDITED)};\n"
    head = head.replace(*REMOVABLE).replace("const out = {};", PRELUDE + consts + "const out = {};")
    return head + STEPS + tail


def mailto(text: str) -> str:
    return "mailto:?body=" + urllib.parse.quote(text, safe="-_.!~*'()")  # encodeURIComponent's set


@unittest.skipUnless(shutil.which("node"), "node is not installed")
class DraftDialogClientTests(unittest.TestCase):
    """The page's dialog: seeded, marked by code point, edited in memory, copied, discarded."""

    got: dict

    @classmethod
    def setUpClass(cls) -> None:
        with tempfile.TemporaryDirectory() as d:
            script = Path(d) / "harness.js"
            script.write_text(draft_harness(), encoding="utf-8")
            run = subprocess.run(["node", str(script), str(PAGE)], capture_output=True, text=True, timeout=60)
        if run.returncode != 0:
            raise AssertionError(run.stderr)
        cls.got = json.loads(run.stdout.strip().splitlines()[-1])

    def test_each_draft_gets_an_edit_control(self) -> None:
        self.assertEqual(self.got["buttons"], ["Edit draft 1", "Edit draft 2"])

    def test_the_dialog_is_seeded_with_the_draft_and_its_source(self) -> None:
        first = self.got.get("first", {})
        self.assertEqual({k: first.get(k) for k in ("open", "value", "thread", "messages", "mailto")},
                         {"open": True, "value": FIRST, "thread": "18c2f0a9", "messages": "m-1, m-2",
                          "mailto": mailto(FIRST)})

    def test_flags_mark_code_point_spans_and_never_alter_the_text(self) -> None:
        first = self.got.get("first", {})
        self.assertEqual(first.get("marks"), [{"text": FIRST[10:16], "title": "first_person_future"},
                                              {"text": FIRST[25:34], "title": "deadline"}])
        self.assertEqual(first.get("marked_text"), FIRST)

    def test_a_draft_with_no_thread_or_flags_shows_none(self) -> None:
        second = self.got.get("second", {})
        self.assertEqual({k: second.get(k) for k in ("value", "thread", "messages", "marks", "marked_text")},
                         {"value": SECOND, "thread": "none", "messages": "none", "marks": [], "marked_text": SECOND})

    def test_an_edit_is_kept_in_page_memory_and_copied_and_mailed_as_edited(self) -> None:
        self.assertEqual((self.got.get("mailto_edited"), self.got.get("copied"), self.got.get("closed"),
                          self.got.get("reopened")), (mailto(EDITED), EDITED, False, EDITED))

    def test_discard_clears_the_edit(self) -> None:
        self.assertEqual(self.got.get("discarded"), {"open": False, "value": ""})
        self.assertEqual(self.got.get("after_discard"), FIRST)

    def test_a_reply_without_drafts_shows_no_edit_control(self) -> None:
        self.assertEqual(self.got["plain"], 0)

    def test_no_request_or_storage_carries_a_draft_or_its_edit(self) -> None:
        for where in ("requests", "stored"):
            for secret in SECRETS:
                with self.subTest(where=where, secret=secret):
                    self.assertNotIn(secret, self.got[where])


if __name__ == "__main__":
    unittest.main()
