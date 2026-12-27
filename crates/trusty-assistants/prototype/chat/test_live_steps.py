"""A live turn's model and tool steps reach a stream that asked, and only it (#14098).

Why: the chat clients showed nothing between the send and the answer; the
console now streams the ask daemon's steps to a caller that sends
``X-TA-Progress: 1``.
What: ``StepConsole`` is a fake console. With the header it answers
``application/x-ndjson``: the scripted ``activity`` lines, then, unless the
script cuts the connection, one final ``{"status", "body"}`` line; with
``hold`` it keeps the stream open until the caller hangs up. Without
the header it answers the plain JSON body. ``LiveStepsTests`` checks the
mapping alone, ``BackendStepTests`` the backend against the fake console,
``StreamTests`` the whole stream through the chat server.
Run: ``python3 -B -m unittest -v test_live_steps`` from this directory.
"""

from __future__ import annotations

import http.client
import json
import shutil
import sys
import threading
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any, Optional

sys.path.insert(0, str(Path(__file__).resolve().parent))

import console_backend  # noqa: E402
import live_steps  # noqa: E402
from test_keepalive import read_events  # noqa: E402
from test_stream_reader import page_events  # noqa: E402
from test_threads import ChatCase  # noqa: E402

ANSWER = "STEPS-14098 the answer"
WAIT = 10.0

MODEL_RUN = {"kind": "model", "state": "running", "at_ms": 1}
MODEL_DONE = {"kind": "model", "state": "done", "at_ms": 9, "ms": 8, "text": "SECRET-14098"}
TOOL_RUN = {"kind": "tool", "state": "running", "name": "mcp__gworkspace__gmail_search", "at_ms": 10,
            "args": "SECRET-14098"}
TOOL_DONE = {"kind": "tool", "state": "done", "name": "gmail_search", "at_ms": 30, "ms": 20,
             "result": "SECRET-14098"}
SCRIPT = [MODEL_RUN, MODEL_DONE, TOOL_RUN, TOOL_DONE, MODEL_RUN, MODEL_DONE]


class StepConsole(ThreadingHTTPServer):
    """A console whose ask streams ``steps`` to a caller with the header."""

    daemon_threads = True

    def __init__(self) -> None:
        super().__init__(("127.0.0.1", 0), StepHandler)
        self.steps: list[dict[str, Any]] = list(SCRIPT)
        self.final: Optional[dict[str, Any]] = {"status": 200, "body": {"instance": "uat", "answer": ANSWER,
                                                                         "files": [], "owner": True}}
        self.headers_seen: list[Optional[str]] = []
        self.hold = False  # True: keep the stream open after its lines until the caller hangs up


class StepHandler(BaseHTTPRequestHandler):
    server: StepConsole

    def log_message(self, *_args: Any) -> None:
        pass

    def do_POST(self) -> None:  # noqa: N802
        self.rfile.read(int(self.headers.get("Content-Length", "0")))
        asked = self.headers.get("X-TA-Progress")
        self.server.headers_seen.append(asked)
        if asked != "1":
            data = json.dumps({"instance": "uat", "answer": ANSWER, "files": [], "owner": True}).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)
            return
        lines = [{"activity": step} for step in self.server.steps]
        if self.server.final is not None:
            lines.append(self.server.final)
        data = b"".join(json.dumps(line).encode() + b"\n" for line in lines)
        self.send_response(200)
        self.send_header("Content-Type", "application/x-ndjson")
        if self.server.hold:  # a step still running: no length, no end until the cancel
            self.send_header("Connection", "close")
            self.end_headers()
            self.wfile.write(data)
            self.wfile.flush()
            self.rfile.read(1)  # returns once the caller shuts its socket down
            return
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


class ConsoleCase(ChatCase):
    def setUp(self) -> None:
        self.fake = StepConsole()
        threading.Thread(target=self.fake.serve_forever, daemon=True).start()
        self.addCleanup(self.fake.server_close)
        self.addCleanup(self.fake.shutdown)
        self.backend = console_backend.ConsoleBackend(port=self.fake.server_address[1])
        super().setUp()

    def events(self, progress: bool) -> list[tuple[str, dict[str, Any]]]:
        d = self.turn("uat", "a question with steps")
        conn = http.client.HTTPConnection("127.0.0.1", self.srv.server_address[1], timeout=WAIT)
        self.addCleanup(conn.close)
        conn.request("GET", f"/api/assistants/uat/chat/stream/{d['turn_id']}",
                     headers={"X-TA-Progress": "1"} if progress else {})
        resp = conn.getresponse()
        self.assertEqual(resp.status, 200)
        return [(name, data) for _, name, data in read_events(resp)]


def steps_of(events: list[tuple[str, dict[str, Any]]]) -> list[tuple[str, dict[str, Any]]]:
    return [(name, data) for name, data in events if name in ("inference", "tool")]


class LiveStepsTests(unittest.TestCase):
    def test_a_step_keeps_only_kind_state_a_plain_name_and_ms(self) -> None:
        steps = live_steps.LiveSteps()
        self.assertEqual(steps.receive(TOOL_RUN), [("tool", {"state": "running", "name": "gmail_search"})])
        self.assertEqual(steps.receive(MODEL_DONE), [("inference", {"state": "done", "ms": 8})])
        for bad in ({"kind": "secret", "state": "done"}, {"kind": "tool", "state": "half"}, "text", None):
            self.assertEqual(steps.receive(bad), [], bad)
        self.assertEqual(live_steps.safe_name("/private/x"), "tool")
        self.assertEqual(live_steps.safe_name("mcp__metro-north__get_train_alerts"), "get_train_alerts")
        self.assertEqual(live_steps.safe_name(7), "tool")

    def test_settle_ends_each_open_step_once(self) -> None:
        steps = live_steps.LiveSteps()
        steps.receive(MODEL_RUN)
        steps.receive(MODEL_DONE)
        steps.receive(TOOL_RUN)
        self.assertEqual(steps.settle("failed"), [("tool", {"state": "failed", "name": "gmail_search"})])
        self.assertEqual(steps.settle("done"), [])


class BackendStepTests(ConsoleCase):
    def test_with_a_sink_the_steps_arrive_then_the_answer(self) -> None:
        got: list[Any] = []
        answer = self.backend.ask("q", key="k1", on_activity=got.append)
        self.assertEqual(str(answer), ANSWER)
        self.assertIs(answer.owner, True)
        self.assertEqual(got, SCRIPT)
        self.assertEqual(self.fake.headers_seen, ["1"])

    def test_without_a_sink_the_request_has_no_header(self) -> None:
        self.assertEqual(str(self.backend.ask("q")), ANSWER)
        self.assertEqual(self.fake.headers_seen, [None])

    def test_a_stream_cut_before_its_final_line_is_a_failure(self) -> None:
        self.fake.final = None
        with self.assertRaisesRegex(console_backend.BackendError, "ended without a reply"):
            self.backend.ask("q", on_activity=lambda _a: None)

    def test_a_final_line_with_a_failure_status_is_the_console_failure(self) -> None:
        self.fake.final = {"status": 502, "body": {"error": "the assistant could not answer", "kind": "ask"}}
        with self.assertRaises(console_backend.ConsoleStatus) as raised:
            self.backend.ask("q", on_activity=lambda _a: None)
        self.assertEqual(raised.exception.status, 502)


class StreamTests(ConsoleCase):
    def test_a_progress_stream_sends_each_step_in_order_before_the_reply(self) -> None:
        events = self.events(progress=True)
        self.assertEqual(steps_of(events), [
            ("inference", {"state": "running"}), ("inference", {"state": "done", "ms": 8}),
            ("tool", {"state": "running", "name": "gmail_search"}),
            ("tool", {"state": "done", "name": "gmail_search", "ms": 20}),
            ("inference", {"state": "running"}), ("inference", {"state": "done", "ms": 8}),
        ])
        names = [name for name, _ in events]
        self.assertLess(names.index("tool"), names.index("chunk"))
        self.assertEqual(names[-1], "done")
        self.assertNotIn("SECRET-14098", json.dumps(events))
        self.assertEqual(self.fake.headers_seen, ["1"])

    def test_a_stream_without_the_header_gets_no_step_and_asks_plainly(self) -> None:
        events = self.events(progress=False)
        self.assertEqual(steps_of(events), [])
        self.assertEqual([n for n, _ in events if n not in ("keepalive",)], ["chunk", "done"])
        self.assertEqual(self.fake.headers_seen, [None])

    def test_a_stream_that_only_accepts_event_stream_is_unchanged(self) -> None:
        d = self.turn("uat", "a question from a plain event-stream client")
        conn = http.client.HTTPConnection("127.0.0.1", self.srv.server_address[1], timeout=WAIT)
        self.addCleanup(conn.close)
        conn.request("GET", f"/api/assistants/uat/chat/stream/{d['turn_id']}", headers={"Accept": "text/event-stream"})
        events = [(name, data) for _, name, data in read_events(conn.getresponse())]
        self.assertEqual([event for event in events if event[0] != "keepalive"], [("chunk", {"text": ANSWER}), ("done", {})])
        self.assertEqual(self.fake.headers_seen, [None])

    @unittest.skipUnless(shutil.which("node"), "node is not installed")
    def test_the_page_stream_gets_the_steps_from_its_progress_header(self) -> None:
        d = self.turn("uat", "a question from the page")
        events = page_events(f"http://127.0.0.1:{self.srv.server_address[1]}/api/assistants/uat/chat/stream/{d['turn_id']}")
        self.assertEqual([name for name, _ in steps_of(events)], ["inference", "inference", "tool", "tool", "inference", "inference"])
        self.assertEqual(self.fake.headers_seen, ["1"])

    def test_a_failed_ask_settles_the_open_step_before_the_failure(self) -> None:
        self.fake.steps = [MODEL_RUN]
        self.fake.final = {"status": 502, "body": {"error": "the assistant could not answer", "kind": "ask"}}
        events = self.events(progress=True)
        self.assertEqual(steps_of(events), [("inference", {"state": "running"}), ("inference", {"state": "ended"})])
        names = [name for name, _ in events]
        self.assertLess(max(i for i, n in enumerate(names) if n == "inference"), names.index("failure"))

    def test_a_lost_console_settles_the_open_tool_step(self) -> None:
        self.fake.steps = [MODEL_RUN, MODEL_DONE, TOOL_RUN]
        self.fake.final = None  # the console connection ends mid-step
        events = self.events(progress=True)
        self.assertEqual(steps_of(events)[-1], ("tool", {"state": "ended", "name": "gmail_search"}))
        self.assertIn("failure", [name for name, _ in events])

    def test_a_stopped_turn_settles_the_open_tool_step_before_its_interrupted_settle(self) -> None:
        self.fake.steps, self.fake.final, self.fake.hold = [MODEL_RUN, MODEL_DONE, TOOL_RUN], None, True
        d = self.turn("uat", "a question to stop")
        tid, turn_id = d["thread"]["id"], d["turn_id"]
        cancelled: list[tuple[int, Any]] = []

        def stop_on_tool(names: list[str]) -> None:
            if "tool" in names and not cancelled:  # the step is on the page; now the stop
                cancelled.append(self.call(f"/api/assistants/uat/chat/cancel/{turn_id}", {}))

        conn = http.client.HTTPConnection("127.0.0.1", self.srv.server_address[1], timeout=WAIT)
        self.addCleanup(conn.close)
        conn.request("GET", f"/api/assistants/uat/chat/stream/{turn_id}", headers={"X-TA-Progress": "1"})
        events = [(name, data) for _, name, data in read_events(conn.getresponse(), stop_on_tool)]
        self.assertEqual(cancelled[0][0], 200, cancelled)
        ended = ("tool", {"state": "ended", "name": "gmail_search"})
        self.assertEqual(steps_of(events)[-1], ended)
        names = [name for name, _ in events]
        self.assertNotIn("failure", names)
        self.assertLess(events.index(ended), names.index("done"))
        self.assertEqual(self.saved_state(tid, turn_id), "interrupted")

    def saved_state(self, tid: str, turn_id: str) -> str:
        status, thread = self.call(f"/api/assistants/uat/threads/{tid}")
        self.assertEqual(status, 200, thread)
        return next(t for t in thread["turns"] if t["turn_id"] == turn_id)["state"]


if __name__ == "__main__":
    unittest.main(verbosity=2)
