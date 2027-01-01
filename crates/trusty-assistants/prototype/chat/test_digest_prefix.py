"""The ``/digest `` prefix asks the console for a digest turn (#13525).

Why: a digest turn runs with no send, draft-creating or handoff tool; the page
must be able to ask for one, and every other ask must stay as it was.
What: a message that starts with ``/digest `` goes to ``POST /api/chat/turn``
with the prefix stripped and ``kind: "digest"``; the server accepts only
``"digest"`` (any other ``kind`` is 400 with no console call), keeps it on the
turn, and ``ConsoleBackend.ask`` sends it as the ask body's ``kind``. A message
without the prefix sends no ``kind``. The engine side of "no send tool on a
digest turn" is ``digest_kind_tests::an_owner_digest_turn_has_no_send_tool_even_with_send_email_granted``
(Rust); here the page and server paths add no such call. Every network wait is
bounded (``BoundedLiveCase``). The page check runs the page's script under
Node and is skipped without ``node``.
Run: ``python3 -m unittest -v test_digest_prefix`` from this directory.
"""

from __future__ import annotations

import json
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parent))

import console_backend  # noqa: E402
import thread_names  # noqa: E402
from test_draft_dialog import BoundedLiveCase, bound_ask  # noqa: E402
from test_threads_client import HARNESS as BASE_HARNESS  # noqa: E402
from test_threads_client import PAGE  # noqa: E402

ASK = "summarize the launch thread"
CUT_TOOLS = ("send_email", "gmail_draft", "propose_handoff")


class DigestTurnTests(BoundedLiveCase):
    """The server keeps a turn's ``kind`` and forwards it; a bad ``kind`` never reaches the console."""

    def asks(self) -> list[dict[str, Any]]:
        return [json.loads(r["body"]) for r in self.fake.requests if r["method"] == "POST"]

    def turn_with(self, body: dict[str, Any]) -> list[tuple[str, dict]]:
        return self.turn_body(body)

    def test_a_digest_turn_reaches_the_console_with_kind_digest(self) -> None:
        self.turn_with({"text": ASK, "kind": "digest"})
        asks = self.asks()
        self.assertEqual(len(asks), 1)
        self.assertEqual((asks[0].get("kind"), asks[0]["question"]), ("digest", thread_names.ask_text(ASK, shortcuts=False)))

    def test_a_turn_without_kind_sends_no_kind(self) -> None:
        self.turn_with({"text": ASK})
        asks = self.asks()
        self.assertEqual(len(asks), 1)
        self.assertNotIn("kind", asks[0])

    def test_any_other_kind_is_400_and_the_console_is_never_called(self) -> None:
        for kind in ("brief", "ask", "", "DIGEST", None, 1, ["digest"]):
            with self.subTest(kind=kind):
                status, got = self.post("/api/chat/turn", json.dumps({"text": ASK, "kind": kind}).encode())
                self.assertEqual(status, 400, got)
        self.assertEqual(self.fake.requests, [])

    def test_the_digest_path_adds_no_send_draft_or_handoff_call(self) -> None:
        # Engine side: digest_kind_tests::an_owner_digest_turn_has_no_send_tool_even_with_send_email_granted (Rust).
        events = self.turn_with({"text": ASK, "kind": "digest"})
        self.assertEqual([(r["method"], r["path"]) for r in self.fake.requests],
                         [("POST", "/api/console/assistants/uat/ask")])
        sent = json.dumps(self.asks()) + json.dumps(events)
        self.assertEqual([t for t in CUT_TOOLS if t in sent], [])


class AskKindTests(unittest.TestCase):
    """``ask()`` refuses a ``kind`` the console would refuse, before any request."""

    def setUp(self) -> None:
        bound_ask(self)

    def test_a_kind_other_than_digest_is_refused_without_a_request(self) -> None:
        backend = console_backend.ConsoleBackend(port=9)  # discard port: a request would fail differently
        with self.assertRaisesRegex(console_backend.BackendError, "kind"):
            backend.ask("q", instance="uat", kind="brief")


STEPS = r"""
  const turns = () => calls.filter((c) => /chat\/turn$/.test(c.url)).map((c) => c.body);
  const say = async (t) => { byId.text.value = t; byId.compose.onsubmit({ preventDefault() {} }); await tick();
    await fire(sources[sources.length - 1], "done", {}); await tick(); };
  await say("/digest " + ASK);
  await say("hello there");
  await say("/digestive biscuits");
  out.turns = turns().map((b) => ({ text: b.text, kind: b.kind === undefined ? null : b.kind, has_kind: "kind" in b }));
  out.inputs = turns().map((b) => b.input === undefined ? null : b.input);
"""


def prefix_harness() -> str:
    marker = "  console.log(JSON.stringify(out));"
    first = BASE_HARNESS.index("  out.before = ")
    head, tail = BASE_HARNESS[:first], BASE_HARNESS[BASE_HARNESS.index(marker):]
    head = head.replace("const out = {};", f"const ASK = {json.dumps(ASK)};\nconst out = {{}};")
    return head + STEPS + tail


@unittest.skipUnless(shutil.which("node"), "node is not installed")
class DigestPrefixClientTests(unittest.TestCase):
    """The page strips ``/digest `` and sends ``kind: "digest"``; any other message sends no kind."""

    got: dict

    @classmethod
    def setUpClass(cls) -> None:
        with tempfile.TemporaryDirectory() as d:
            script = Path(d) / "harness.js"
            script.write_text(prefix_harness(), encoding="utf-8")
            run = subprocess.run(["node", str(script), str(PAGE)], capture_output=True, text=True, timeout=60)
        if run.returncode != 0:
            raise AssertionError(run.stderr)
        cls.got = json.loads(run.stdout.strip().splitlines()[-1])

    def test_a_digest_message_is_sent_stripped_with_kind_digest(self) -> None:
        self.assertEqual(self.got["turns"][0], {"text": ASK, "kind": "digest", "has_kind": True})

    def test_other_messages_send_no_kind_and_keep_their_text(self) -> None:
        self.assertEqual(self.got["turns"][1:], [{"text": "hello there", "kind": None, "has_kind": False},
                                                 {"text": "/digestive biscuits", "kind": None, "has_kind": False}])

    def test_every_turn_of_the_page_is_marked_typed(self) -> None:
        # #14811: the page has no microphone; an unmarked turn would ask for Touch ID on a typed yes.
        self.assertEqual(self.got["inputs"], ["typed", "typed", "typed"])

    def test_the_composer_help_names_the_prefix(self) -> None:
        html = PAGE.read_text(encoding="utf-8")
        tag = html[html.index('<textarea id="text"'):]
        self.assertIn("/digest ", tag[:tag.index(">")])


if __name__ == "__main__":
    unittest.main()
