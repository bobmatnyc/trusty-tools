"""A turn's cancel: ``POST <prefix>/chat/cancel/<turn_id>`` (#12453 I7).

Why: ``ta tui``'s Ctrl-C must stop a live ask, not only stop reading its
stream. The live ask blocks the stream's handler thread inside one console
HTTP call, so only closing that connection stops it; the console then drops
its daemon stream and the daemon cancels at its next turn boundary.
What: ``LiveCancelTests`` runs the chat server against ``HangingConsole``, a
fake console whose ask never answers and records when its connection is
closed. ``BeforeStartTests`` cancels a turn that was never streamed.
Run: ``python3 -m unittest -v test_cancel`` from this directory.
"""

from __future__ import annotations

import sys
import threading
import unittest
import urllib.error
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parent))

import console_backend  # noqa: E402
from test_threads import ChatCase  # noqa: E402

WAIT = 5.0


class HangingConsole(ThreadingHTTPServer):
    """A console whose ask never answers; ``closed`` is set once the caller hangs up."""

    daemon_threads = True

    def __init__(self) -> None:
        super().__init__(("127.0.0.1", 0), HangingHandler)
        self.asked = threading.Event()
        self.closed = threading.Event()
        self.release = threading.Event()  # lets a held handler end at teardown


class HangingHandler(BaseHTTPRequestHandler):
    server: HangingConsole

    def log_message(self, *_args: Any) -> None:
        pass

    def do_POST(self) -> None:  # noqa: N802
        self.rfile.read(int(self.headers.get("Content-Length", "0")))
        self.connection.settimeout(0.1)
        self.server.asked.set()
        while not self.server.release.is_set():
            try:
                if self.connection.recv(1) == b"":  # EOF: the chat server closed the ask
                    self.server.closed.set()
                    return
            except TimeoutError:
                continue
            except OSError:
                self.server.closed.set()
                return


class LiveCase(ChatCase):
    def setUp(self) -> None:
        self.fake = HangingConsole()
        threading.Thread(target=self.fake.serve_forever, daemon=True).start()
        self.addCleanup(self.fake.server_close)
        self.addCleanup(self.fake.shutdown)
        self.addCleanup(self.fake.release.set)
        self.backend = console_backend.ConsoleBackend(port=self.fake.server_address[1])
        super().setUp()

    def saved(self, aid: str, tid: str, turn_id: str) -> dict[str, Any]:
        status, item = self.call(f"/api/assistants/{aid}/threads/{tid}")
        self.assertEqual(status, 200, item)
        return next(t for t in item["turns"] if t["turn_id"] == turn_id)


class LiveCancelTests(LiveCase):
    def test_cancel_closes_the_console_ask_and_saves_the_turn_interrupted(self) -> None:
        d = self.turn("uat", "a long question")
        tid, turn_id = d["thread"]["id"], d["turn_id"]
        events: list[bytes] = []
        reader = threading.Thread(
            target=lambda: events.append(
                urllib.request.urlopen(f"{self.base}/api/assistants/uat/chat/stream/{turn_id}", timeout=WAIT * 2).read()
            ),
            daemon=True,
        )
        reader.start()
        self.assertTrue(self.fake.asked.wait(WAIT), "the console never got the ask")
        status, body = self.call(f"/api/assistants/uat/chat/cancel/{turn_id}", {})
        self.assertEqual(status, 200, body)
        self.assertTrue(self.fake.closed.wait(WAIT), "the console ask stayed open after the cancel")
        self.assertEqual(body["state"], "interrupted", body)
        reader.join(WAIT)
        self.assertEqual(self.saved("uat", tid, turn_id)["state"], "interrupted")

    def test_a_cancelled_ask_whose_save_fails_ends_in_a_failure_event(self) -> None:
        # #12453 I7: a failed `interrupted` save is reported, never dropped.
        d = self.turn("uat", "a long question")
        turn_id = d["turn_id"]
        folder = self.run_dir / "uat" / "threads"
        events: list[list[tuple[str, dict]]] = []
        reader = threading.Thread(target=lambda: events.append(self.stream("uat", turn_id)), daemon=True)
        reader.start()
        self.assertTrue(self.fake.asked.wait(WAIT), "the console never got the ask")
        folder.chmod(0o500)  # the `interrupted` write fails with PermissionError
        self.addCleanup(folder.chmod, 0o700)
        status, body = self.call(f"/api/assistants/uat/chat/cancel/{turn_id}", {})
        self.assertEqual(status, 200, body)
        reader.join(WAIT * 2)
        self.assertEqual(len(events), 1, "the stream never ended")
        names = [e[0] for e in events[0]]
        self.assertIn("failure", names, events[0])
        self.assertIn("not saved", [e[1] for e in events[0] if e[0] == "failure"][0]["error"])
        self.assertEqual(names[-1], "done")


class BeforeStartTests(LiveCase):
    def test_cancel_before_the_stream_closes_the_turn_and_the_stream_is_gone(self) -> None:
        d = self.turn("uat", "never streamed")
        tid, turn_id = d["thread"]["id"], d["turn_id"]
        status, body = self.call(f"/api/assistants/uat/chat/cancel/{turn_id}", {})
        self.assertEqual(status, 200, body)
        self.assertEqual(body["state"], "interrupted", body)
        self.assertEqual(self.saved("uat", tid, turn_id)["state"], "interrupted")
        self.assertNotIn("open", [t["state"] for t in self.saved_turns("uat", tid)])
        with self.assertRaises(urllib.error.HTTPError) as late:
            urllib.request.urlopen(f"{self.base}/api/assistants/uat/chat/stream/{turn_id}", timeout=WAIT)
        late.exception.close()
        self.assertEqual(late.exception.code, 410)
        self.assertFalse(self.fake.asked.is_set(), "a cancelled turn must never reach the console")

    def test_cancel_of_an_unknown_turn_is_404(self) -> None:
        status, body = self.call("/api/assistants/uat/chat/cancel/turn_nope", {})
        self.assertEqual(status, 404, body)

    def saved_turns(self, aid: str, tid: str) -> list[dict[str, Any]]:
        status, item = self.call(f"/api/assistants/{aid}/threads/{tid}")
        self.assertEqual(status, 200, item)
        return item["turns"]


if __name__ == "__main__":
    unittest.main(verbosity=2)
