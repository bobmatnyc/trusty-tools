"""Server-side tests for the brief links drawer and the delegated-tasks panel.

Why: the fifth iteration of MB1796 (#12453) lists the selected assistant's
briefs as links that open a stored brief, keeps briefs per assistant across a
reload, and shows delegated tasks only from a real source.
What: mock-mode server tests. A brief built on one assistant is listed and
viewable there and never under the other; briefs survive a server restart on
the same run directory. The tasks route is unavailable in mock mode; in
console mode it passes the console handoffs answer through (populated, empty,
unavailable) and turns a 404, a bad body or a refused connection into
unavailable. #12865: the plans route is unavailable in mock mode and passes the
console's plan list through, five fields and the next run, in console mode.
The console here is a test-only loopback stub.
Run: ``python3 -m unittest -v test_drawer`` from this directory.
"""

from __future__ import annotations

import json
import sys
import tempfile
import threading
import unittest
import urllib.error
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parent))

import drawer_routes  # noqa: E402
import server  # noqa: E402
from console_backend import ConsoleBackend  # noqa: E402
from test_assistants import A, B, Client, MockCase  # noqa: E402

def get_text(url: str) -> tuple[int, str]:
    try:
        with urllib.request.urlopen(url, timeout=5) as r:
            return r.status, r.read().decode("utf-8")
    except urllib.error.HTTPError as e:
        with e:
            return e.code, e.read().decode("utf-8")


class BriefLinkTests(MockCase):
    def brief_on(self, aid: str) -> dict:
        self.finished_on(aid)
        status, brief = self.call(f"/api/assistants/{aid}/briefs", {"from": "chat"})
        self.assertEqual(status, 200, brief)
        return brief

    def finished_on(self, aid: str) -> None:
        self.stream(aid, self.turn(aid))

    def test_brief_is_listed_and_viewable_under_its_own_assistant_only(self) -> None:
        brief = self.brief_on(A)
        status, listed = self.call(f"/api/assistants/{A}/briefs")
        self.assertEqual(status, 200, listed)
        self.assertEqual([b["id"] for b in listed["briefs"]], [brief["id"]])
        self.assertEqual(listed["briefs"][0]["url"], f"/assistants/{A}/briefs/{brief['id']}")
        status, page = get_text(self.base + listed["briefs"][0]["url"])
        self.assertEqual(status, 200)
        self.assertIn(brief["title"], page)
        self.assertIn("Assembled by a fixed template", page)
        # The other assistant lists nothing and cannot open it, by list, JSON or page.
        self.assertEqual(self.call(f"/api/assistants/{B}/briefs"), (200, {"briefs": []}))
        self.assertEqual(self.call(f"/api/assistants/{B}/briefs/{brief['id']}")[0], 404)
        self.assertEqual(get_text(f"{self.base}/assistants/{B}/briefs/{brief['id']}")[0], 404)
        self.assertEqual(get_text(f"{self.base}/assistants/nope/briefs/{brief['id']}")[0], 404)

    def test_brief_page_shows_stored_text_as_text(self) -> None:
        brief = self.brief_on(A)
        ws = self.srv.assistant(A).workspace
        evil = ws._save_brief("<script>alert(1)</script>", "chat", [("<b>x</b>", "t1")], ["t1"])
        status, page = get_text(f"{self.base}/assistants/{A}/briefs/{evil['id']}")
        self.assertEqual(status, 200)
        self.assertNotIn("<script>alert(1)", page)
        self.assertIn("&lt;script&gt;alert(1)&lt;/script&gt;", page)
        self.assertNotIn("<b>x</b>", page)
        listed = self.call(f"/api/assistants/{A}/briefs")[1]["briefs"]
        self.assertEqual([b["id"] for b in listed], [evil["id"], brief["id"]], "newest first")


class BriefPersistenceTests(unittest.TestCase, Client):
    def start(self, run_dir: Path) -> server.ChatServer:
        srv = server.make_server(port=0, delay=0.0, run_dir=run_dir)
        self.base = "http://127.0.0.1:%d" % srv.server_address[1]
        threading.Thread(target=srv.serve_forever, daemon=True).start()
        return srv

    def stop(self, srv: server.ChatServer) -> None:
        srv.shutdown()
        srv.server_close()

    def test_briefs_survive_a_restart_per_assistant(self) -> None:
        with tempfile.TemporaryDirectory() as d:
            srv = self.start(Path(d))
            try:
                self.stream(A, self.turn(A))
                brief = self.call(f"/api/assistants/{A}/briefs", {"from": "chat"})[1]
            finally:
                self.stop(srv)
            srv = self.start(Path(d))
            try:
                listed = self.call(f"/api/assistants/{A}/briefs")[1]["briefs"]
                self.assertEqual([b["id"] for b in listed], [brief["id"]])
                self.assertEqual(self.call(f"/api/assistants/{B}/briefs")[1], {"briefs": []})
                status, page = get_text(f"{self.base}/assistants/{A}/briefs/{brief['id']}")
                self.assertEqual(status, 200)
                self.assertIn(brief["title"], page)
            finally:
                self.stop(srv)


class TasksTests(MockCase):
    def test_mock_mode_tasks_are_unavailable_with_reason(self) -> None:
        for aid in (A, B):
            status, body = self.call(f"/api/assistants/{aid}/tasks")
            self.assertEqual(status, 200, body)
            self.assertEqual(body, {"state": "unavailable", "reason": drawer_routes.MOCK_REASON})
        self.assertEqual(self.call("/api/assistants/nope/tasks")[0], 404)

    def test_mock_mode_plans_are_unavailable(self) -> None:
        status, body = self.call(f"/api/assistants/{A}/plans")
        self.assertEqual(status, 200, body)
        self.assertEqual(body["state"], "unavailable")
        self.assertNotIn("plans", body)


class StubConsole(ThreadingHTTPServer):
    """Test-only loopback console answering the handoffs route with a set status and body."""

    daemon_threads = True

    def __init__(self) -> None:
        super().__init__(("127.0.0.1", 0), StubHandler)
        self.answer: tuple[int, bytes] = (200, b"{}")
        self.requests: list[tuple[str, str | None]] = []


class StubHandler(BaseHTTPRequestHandler):
    server: StubConsole

    def log_message(self, *_args: Any) -> None:
        pass

    def do_GET(self) -> None:  # noqa: N802
        self.server.requests.append((self.path, self.headers.get("Origin")))
        status, data = self.server.answer
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


POPULATED = {
    "state": "ok",
    "tasks": [
        {"key": "k1", "harness": "tm", "at": "2026-12-03T09:00:00Z", "outcome": "dispatched", "title": "Fixture task one"},
        {"key": "k2", "harness": "tc", "at": "2026-12-03T09:05:00Z", "outcome": "failed", "title": "x" * 80},
    ],
    "skipped": 1,
}


class ConsoleStubCase(unittest.TestCase, Client):
    """A prototype server in console mode against a ``StubConsole``."""

    stub: StubConsole | None

    def setUp(self) -> None:
        self.stub = StubConsole()
        threading.Thread(target=self.stub.serve_forever, daemon=True).start()
        backend = ConsoleBackend(port=self.stub.server_address[1])
        self.srv = server.make_server(port=0, delay=0.0, backend=backend)
        self.base = "http://127.0.0.1:%d" % self.srv.server_address[1]
        threading.Thread(target=self.srv.serve_forever, daemon=True).start()

    def tearDown(self) -> None:
        self.srv.shutdown()
        self.srv.server_close()
        self.stop_stub()

    def stop_stub(self) -> None:
        if self.stub is not None:
            self.stub.shutdown()
            self.stub.server_close()
            self.stub = None


class ConsoleTasksTests(ConsoleStubCase):
    def tasks(self, status: int, body: Any) -> dict:
        self.stub.answer = (status, body if isinstance(body, bytes) else json.dumps(body).encode())
        got_status, got = self.call("/api/assistants/uat/tasks")
        self.assertEqual(got_status, 200, got)
        return got

    def test_populated_list_passes_through_with_titles_cut_to_60(self) -> None:
        got = self.tasks(200, POPULATED)
        self.assertEqual(got["state"], "ok")
        self.assertEqual(got["skipped"], 1)
        self.assertEqual(got["tasks"][0], POPULATED["tasks"][0])
        self.assertEqual(got["tasks"][1]["title"], "x" * 60)
        origin = f"http://127.0.0.1:{self.stub.server_address[1]}"
        self.assertEqual(self.stub.requests[-1], ("/api/console/assistants/uat/handoffs", origin))

    def test_verified_empty_and_unavailable_pass_through(self) -> None:
        self.assertEqual(self.tasks(200, {"state": "ok", "tasks": []}), {"state": "ok", "source": "console", "tasks": []})
        self.assertEqual(
            self.tasks(200, {"state": "unavailable", "reason": "no handoff ledger"}),
            {"state": "unavailable", "reason": "no handoff ledger", "source": "console"},
        )

    def test_incomplete_record_passes_through(self) -> None:
        got = self.tasks(200, {"state": "incomplete", "skipped": 4, "reason": "only malformed lines"})
        self.assertEqual(got, {"state": "incomplete", "source": "console", "skipped": 4, "reason": "only malformed lines"})
        self.assertEqual(self.tasks(200, {"state": "incomplete"})["state"], "unavailable", "no count, no label")

    def test_404_bad_bodies_and_refused_connection_are_unavailable(self) -> None:
        self.assertEqual(self.tasks(404, {"error": "not found"}), {"state": "unavailable", "reason": "console has no handoffs route"})
        for bad in (b"not json", {"state": "ok"}, {"state": "ok", "tasks": [{"title": "t"}]}, {"tasks": []}):
            got = self.tasks(200, bad)
            self.assertEqual(got["state"], "unavailable", bad)
            self.assertNotIn("tasks", got)
        self.stop_stub()
        got = self.call("/api/assistants/uat/tasks")[1]
        self.assertEqual(got["state"], "unavailable")
        self.assertIn("console handoffs:", got["reason"])


PLAN = {
    "id": "a1b2c3d4e5f6", "assistant": "uat", "title": "Monthly report " + "y" * 80, "instruction": "Write it",
    "rule": {"kind": "monthly", "day": 1, "at": "09:00"}, "tz": "America/New_York", "state": "active",
    "next_run": "2027-01-01T14:00:00Z", "next_run_local": "2027-01-01T09:00:00-05:00",
    "cadence": "monthly on day 1 at 09:00", "monitor": False, "misses": 0,
}


class ConsolePlansTests(ConsoleStubCase):
    """#12865: the drawer's plan list is served from the console's plan route."""

    def plans(self, status: int, body: Any) -> dict:
        self.stub.answer = (status, body if isinstance(body, bytes) else json.dumps(body).encode())
        got_status, got = self.call("/api/assistants/uat/plans")
        self.assertEqual(got_status, 200, got)
        return got

    def test_plan_list_passes_the_five_fields_and_the_next_run(self) -> None:
        got = self.plans(200, {"plans": [PLAN, {**PLAN, "id": "b", "next_run_local": None, "state": "paused"}]})
        self.assertEqual(got["state"], "ok")
        self.assertEqual(got["source"], "console")
        self.assertEqual(got["plans"][0], {"id": "a1b2c3d4e5f6", "title": PLAN["title"][:60], "cadence": PLAN["cadence"],
                                           "tz": "America/New_York", "state": "active",
                                           "next_run_local": "2027-01-01T09:00:00-05:00",
                                           # #13112: the schedule card's duplicate check reads these two.
                                           "instruction": "Write it", "rule": PLAN["rule"]})
        self.assertEqual((got["plans"][1]["state"], got["plans"][1]["next_run_local"]), ("paused", None))
        origin = f"http://127.0.0.1:{self.stub.server_address[1]}"
        self.assertEqual(self.stub.requests[-1], ("/api/console/assistants/uat/plans", origin))
        self.assertEqual(self.plans(200, {"plans": []}), {"state": "ok", "source": "console", "plans": []})

    def test_no_ta_bad_bodies_and_refused_connection_are_unavailable(self) -> None:
        got = self.plans(503, {"error": "the ta binary was not found beside the console or on PATH", "kind": "ta_missing"})
        self.assertEqual(got["state"], "unavailable")
        self.assertIn("ta_missing", got["reason"])
        for bad in (b"not json", {"plans": "x"}, {"plans": [{"title": "t"}]}, {"plans": [{**PLAN, "next_run_local": 3}]}):
            got = self.plans(200, bad)
            self.assertEqual(got["state"], "unavailable", bad)
            self.assertNotIn("plans", got)
        self.stop_stub()
        got = self.call("/api/assistants/uat/plans")[1]
        self.assertEqual(got["state"], "unavailable")
        self.assertIn("console plans:", got["reason"])


if __name__ == "__main__":
    unittest.main(verbosity=2)
