"""A live ask's stream stays awake, and a client that leaves never loses the reply (#13419).

Why: a phone drops an SSE connection that is quiet for long, and a live ask
can take 90 s with no byte sent. The ask must also finish and store when the
browser leaves mid-ask (owner ruling: the browser leaving never cancels it).
What: ``SlowConsole`` is a fake console whose ask answers once ``answer`` is
set. ``KeepaliveTests`` holds the ask until the client has read nine keepalive
events and reads the events with their arrival times; the period is scaled down (0.2 s for the real
5 s), so no test waits 90 s. ``DisconnectTests`` closes the stream in the
middle of the ask, then lets the console answer, and reads the stored turn.
Run: ``python3 -m unittest -v test_keepalive`` from this directory.
"""

from __future__ import annotations

import http.client
import json
import sys
import threading
import time
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any, Callable
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))

import console_backend  # noqa: E402
import server  # noqa: E402
from test_threads import ChatCase  # noqa: E402

PERIOD = 0.2  # the scaled keepalive period; the server's default is 5 s
PERIODS = 10  # the ask runs this many periods
ANSWER = "KEEPALIVE-7 from the slow console"
WAIT = 10.0


class SlowConsole(ThreadingHTTPServer):
    """A console whose ask answers once ``answer`` is set."""

    daemon_threads = True

    def __init__(self) -> None:
        super().__init__(("127.0.0.1", 0), SlowHandler)
        self.asked = threading.Event()
        self.answer = threading.Event()
        self.answered = threading.Event()
        self.status = 200  # anything else answers the ask as a console failure


class SlowHandler(BaseHTTPRequestHandler):
    server: SlowConsole

    def log_message(self, *_args: Any) -> None:
        pass

    def do_POST(self) -> None:  # noqa: N802
        self.rfile.read(int(self.headers.get("Content-Length", "0")))
        self.server.asked.set()
        self.server.answer.wait(WAIT * 3)
        ok = self.server.status == 200
        body = {"instance": "uat", "answer": ANSWER} if ok else {"error": "the assistant could not answer"}
        data = json.dumps(body).encode("utf-8")
        self.send_response(self.server.status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        try:
            self.wfile.write(data)
        except OSError:
            pass  # the chat server closed the ask (a cancel)
        self.server.answered.set()


class SlowCase(ChatCase):
    def setUp(self) -> None:
        self.fake = SlowConsole()
        threading.Thread(target=self.fake.serve_forever, daemon=True).start()
        self.addCleanup(self.fake.server_close)
        self.addCleanup(self.fake.shutdown)
        self.addCleanup(self.fake.answer.set)
        self.backend = console_backend.ConsoleBackend(port=self.fake.server_address[1])
        super().setUp()
        self.srv.keepalive_secs = PERIOD

    def open_stream(self, turn_id: str, progress: bool = False) -> tuple[http.client.HTTPConnection, http.client.HTTPResponse]:
        conn = http.client.HTTPConnection("127.0.0.1", self.srv.server_address[1], timeout=WAIT)
        conn.request("GET", f"/api/assistants/uat/chat/stream/{turn_id}",
                     headers={"X-TA-Progress": "1"} if progress else {})
        resp = conn.getresponse()
        self.assertEqual(resp.status, 200)
        return conn, resp

    def saved(self, tid: str, turn_id: str) -> dict[str, Any]:
        status, item = self.call(f"/api/assistants/uat/threads/{tid}")
        self.assertEqual(status, 200, item)
        return next(t for t in item["turns"] if t["turn_id"] == turn_id)


def read_events(resp: http.client.HTTPResponse,
                on_event: Callable[[list[str]], None] = lambda _names: None) -> list[tuple[float, str, dict[str, Any]]]:
    """Every event up to the end of the stream, each with the monotonic time its ``event:`` line arrived.

    ``on_event`` gets the event names so far after each event.
    """
    events: list[tuple[float, str, dict[str, Any]]] = []
    name, at = "", 0.0
    for raw in iter(resp.readline, b""):
        line = raw.decode("utf-8").rstrip("\n")
        if line.startswith("event: "):
            name, at = line[len("event: "):], time.monotonic()
        elif line.startswith("data: "):
            events.append((at, name, json.loads(line[len("data: "):])))
            on_event([e[1] for e in events])
    return events


class KeepaliveTests(SlowCase):
    def test_opt_in_lifecycle_never_implies_a_tool_or_model(self) -> None:
        d = self.turn("uat", "slow question")
        conn, resp = self.open_stream(d["turn_id"], progress=True)
        self.addCleanup(conn.close)
        events = read_events(resp, lambda names: self.fake.answer.set() if "progress" in names else None)
        self.assertEqual([data for _, name, data in events if name == "progress"],
                         [{"state": s} for s in ("dispatched", "reply_received", "saved")])
        self.assertFalse(any(name in ("tool", "inference") for _, name, _ in events))

    def test_failed_ask_never_claims_saved(self) -> None:
        self.fake.status = 503
        self.fake.answer.set()
        d = self.turn("uat", "failure")
        conn, resp = self.open_stream(d["turn_id"], progress=True)
        self.addCleanup(conn.close)
        events = read_events(resp)
        self.assertEqual([data for _, name, data in events if name == "progress"], [{"state": "dispatched"}])
        self.assertIn("failure", [name for _, name, _ in events])

    def test_a_long_ask_sends_an_event_every_period_then_chunk_and_done(self) -> None:
        d = self.turn("uat", "a slow question")
        tid, turn_id = d["thread"]["id"], d["turn_id"]
        conn, resp = self.open_stream(turn_id)
        self.addCleanup(conn.close)
        self.assertTrue(self.fake.asked.wait(WAIT), "the console never got the ask")
        started = time.monotonic()

        def answer_after_enough(names: list[str]) -> None:
            # #13419: the ask ends on events received, not wall time, so a slow runner cannot cut it short.
            # A stream with no keepalive leaves the console waiting until its WAIT * 3 cap, then fails below.
            if names.count("keepalive") >= PERIODS - 1:
                self.fake.answer.set()

        events = read_events(resp, answer_after_enough)
        names = [e[1] for e in events]
        self.assertEqual(names[-2:], ["chunk", "done"], names)
        before = names[:names.index("chunk")]
        # AC1 scaled: a 90 s ask with a 10 s longest gap is the same ratio as ten periods here.
        self.assertGreater(len(before), 8, f"events before chunk: {names}")
        self.assertEqual(set(before), {"keepalive"}, names)
        times = [started] + [e[0] for e in events]
        gaps = [b - a for a, b in zip(times, times[1:])]
        self.assertLess(max(gaps), 3 * PERIOD, f"longest gap {max(gaps):.3f} s of {gaps}")
        # The store ran before the chunk went out.
        self.assertEqual(events[names.index("chunk")][2]["text"], ANSWER)
        self.assertEqual(self.saved(tid, turn_id)["state"], "done")


class DisconnectTests(SlowCase):
    def leave_mid_ask(self) -> tuple[str, str]:
        """Start a turn's stream, wait for the ask, then close the client; answers ``(thread id, turn id)``."""
        d = self.turn("uat", "a question the browser leaves")
        tid, turn_id = d["thread"]["id"], d["turn_id"]
        conn, resp = self.open_stream(turn_id)
        self.assertTrue(self.fake.asked.wait(WAIT), "the console never got the ask")
        resp.close()  # the browser leaves at 3 s of a 6 s ask, scaled
        conn.close()
        time.sleep(PERIOD * 5)  # keepalive writes into the closed socket fail meanwhile
        self.assertFalse(self.fake.answered.is_set())
        return tid, turn_id

    def settled(self, tid: str, turn_id: str) -> dict[str, Any]:
        """The stored turn once it leaves ``open``, or as it stands at the deadline."""
        deadline = time.monotonic() + WAIT
        while self.saved(tid, turn_id)["state"] == "open" and time.monotonic() < deadline:
            time.sleep(0.05)
        return self.saved(tid, turn_id)

    def test_a_client_that_leaves_mid_ask_still_gets_a_stored_done_turn(self) -> None:
        tid, turn_id = self.leave_mid_ask()
        self.fake.answer.set()
        self.assertTrue(self.fake.answered.wait(WAIT), "the console ask was cancelled, not answered")
        turn = self.settled(tid, turn_id)
        self.assertEqual(turn["state"], "done", turn)
        status, item = self.call(f"/api/assistants/uat/threads/{tid}")
        self.assertEqual(status, 200, item)
        self.assertIn(ANSWER, json.dumps(item["turns"]), item)

    def test_a_keepalive_write_that_fails_with_any_socket_error_still_stores_done(self) -> None:
        # #13419 review: not only BrokenPipe/ConnectionReset; any OSError on a write must not skip the store.
        for error in (ConnectionAbortedError, TimeoutError):
            with self.subTest(error=error.__name__):
                self.fake.asked.clear()
                self.fake.answer.clear()
                self.fake.answered.clear()
                failed = threading.Event()
                real = server.ChatHandler._send_event

                def send(handler: Any, event: str, data: dict[str, Any], error: type = error) -> None:
                    if event == "keepalive":
                        failed.set()
                        raise error("the client socket failed")
                    real(handler, event, data)

                d = self.turn("uat", "a question whose keepalive write fails")
                tid, turn_id = d["thread"]["id"], d["turn_id"]
                with mock.patch.object(server.ChatHandler, "_send_event", send):
                    conn, resp = self.open_stream(turn_id)
                    self.addCleanup(conn.close)
                    self.assertTrue(failed.wait(WAIT), "no keepalive write was tried")
                    self.fake.answer.set()
                    self.assertTrue(self.fake.answered.wait(WAIT), "the console ask was not answered")
                    turn = self.settled(tid, turn_id)
                self.assertEqual(turn["state"], "done", turn)

    def test_a_failed_ask_after_the_client_left_is_stored_failed(self) -> None:
        tid, turn_id = self.leave_mid_ask()
        self.fake.status = 500
        self.fake.answer.set()
        self.assertTrue(self.fake.answered.wait(WAIT), "the console ask was not answered")
        turn = self.settled(tid, turn_id)
        self.assertEqual(turn["state"], "failed", turn)

    def test_a_cancelled_ask_after_the_client_left_is_stored_interrupted(self) -> None:
        tid, turn_id = self.leave_mid_ask()
        status, body = self.call(f"/api/assistants/uat/chat/cancel/{turn_id}", {})
        self.assertEqual(status, 200, body)
        turn = self.settled(tid, turn_id)
        self.assertEqual(turn["state"], "interrupted", turn)


if __name__ == "__main__":
    unittest.main(verbosity=2)
