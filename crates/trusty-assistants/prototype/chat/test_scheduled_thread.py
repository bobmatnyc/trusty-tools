"""A scheduled result shows in the thread whose schedule card made its plan (#13112).

Why: the owner asked to see a scheduled run's answer in the thread that asked
for it. The plan records ``origin_thread`` and the console names each scheduled
turn's ``plan``, so the thread read can pick its own runs by id, never by time.
What: ``ScheduledTurnsTests`` calls ``drawer_routes.scheduled_turns`` over a
test-only console: only runs of this thread's plans come back, one plan read and
one turns read, and any console failure is an empty list. ``ThreadReadTests``
opens a thread through the real route and checks the runs ride on the answer and
never reach the thread file. Fixtures are synthetic.
Run: ``python3 -m unittest -v test_scheduled_thread`` from this directory.
"""

from __future__ import annotations

import unittest
from pathlib import Path
from typing import Any, Optional

import drawer_routes
from console_backend import BackendError, ConsoleBackend
from test_threads import ChatCase

TID = "thr_" + "a" * 16
OTHER = "thr_" + "b" * 16


def plan(pid: str, thread: Optional[str]) -> dict[str, Any]:
    p = {"id": pid, "title": "t", "cadence": "hourly at :00", "tz": "UTC", "state": "active", "next_run_local": None}
    if thread is not None:
        p["origin_thread"] = thread
    return p


def run(pid: Optional[str], answer: str, origin: str = "scheduled") -> dict[str, str]:
    t = {"at": "2027-01-05T08:00:00+00:00", "question": f"run plan_{pid}@1", "answer": answer, "origin": origin}
    if pid is not None:
        t["plan"] = pid
    return t


class StubConsole(ConsoleBackend):
    """Test-only console: lists ``uat``; ``plans`` and ``turns`` answer from fixtures and are counted."""

    def __init__(self) -> None:
        super().__init__()
        self.plan_list: list[dict[str, Any]] = []
        self.turn_list: list[dict[str, str]] = []
        self.down: set[str] = set()
        self.calls: list[str] = []

    def list_ids(self) -> list[str]:
        return ["uat"]

    def plans(self, instance: str = "uat") -> dict[str, Any]:
        self.calls.append("plans")
        if "plans" in self.down:
            raise BackendError("console plans: HTTP 503")
        return {"plans": self.plan_list}

    def turns(self, limit: int = 50, instance: str = "uat") -> list[dict[str, str]]:
        self.calls.append("turns")
        if "turns" in self.down:
            raise BackendError("console turns: refused")
        return [dict(t) for t in self.turn_list]


class ScheduledTurnsTests(unittest.TestCase):
    def setUp(self) -> None:
        self.console = StubConsole()
        self.console.plan_list = [plan("a1", TID), plan("b2", OTHER), plan("c3", None)]
        self.console.turn_list = [run("a1", "mine"), run("b2", "another thread's"), run("c3", "unlinked"),
                                  run(None, "no plan id"), run("a1", "an ordinary ask", origin="owner")]

    def test_only_runs_of_this_threads_plans_show(self) -> None:
        got = drawer_routes.scheduled_turns(self.console, "uat", TID)
        self.assertEqual(got, [{"at": "2027-01-05T08:00:00+00:00", "answer": "mine", "plan": "a1"}])
        self.assertEqual(self.console.calls, ["plans", "turns"])

    def test_a_routine_check_keeps_its_name_and_failure(self) -> None:  # #12800
        check = {"title": "New post", "failed": True}
        self.console.turn_list = [{**run("a1", "This check failed: x"), "check": check}]
        # The real client reads the console's answer; a malformed ``check`` is dropped, the run stays.
        self.console.turn_list.append({**run("a1", "x"), "check": {"title": 5, "failed": True}})
        client = ConsoleBackend()
        client._call = lambda *_args: {"turns": self.console.turn_list}  # type: ignore[method-assign]
        self.console.turns = lambda limit, instance: ConsoleBackend.turns(client, limit, instance)  # type: ignore[method-assign]
        got = drawer_routes.scheduled_turns(self.console, "uat", TID)
        self.assertEqual([t.get("check") for t in got], [check, None])

    def test_another_threads_plan_shows_only_there(self) -> None:
        got = drawer_routes.scheduled_turns(self.console, "uat", OTHER)
        self.assertEqual([t["answer"] for t in got], ["another thread's"])

    def test_a_thread_with_no_plan_reads_no_turns(self) -> None:
        self.assertEqual(drawer_routes.scheduled_turns(self.console, "uat", "thr_" + "c" * 16), [])
        self.assertEqual(self.console.calls, ["plans"])

    def test_an_answer_of_the_architect_shows_only_in_its_thread(self) -> None:  # #14492
        turns = [{"at": "2027-01-05T09:00:00+00:00", "question": "q", "answer": a, "origin": "architect", **k}
                 for a, k in (("for me", {"thread_key": TID}), ("for another", {"thread_key": OTHER}), ("no chat", {}))]
        client = ConsoleBackend()  # the real client keeps the thread key of these turns only
        client._call = lambda *_args: {"turns": [*turns, {**run(None, "x", origin="owner"), "thread_key": TID}]}  # type: ignore[method-assign]
        self.console.turns = lambda limit, instance: ConsoleBackend.turns(client, limit, instance)  # type: ignore[method-assign]
        want = {"at": "2027-01-05T09:00:00+00:00", "answer": "for me", "architect": True}
        self.assertEqual(drawer_routes.scheduled_turns(self.console, "uat", TID, True), [want])
        self.console.plan_list = []
        self.assertEqual(drawer_routes.scheduled_turns(self.console, "uat", TID, True), [want])

    def test_the_receipt_marks_are_the_ones_ta_writes(self) -> None:  # #14492
        source = Path(__file__).resolve().parents[2] / "src/ask/architect_messages.rs"
        text = source.read_text(encoding="utf-8")
        for name, mark in zip(("SENT_MARK", "EARLIER_MARK"), drawer_routes.SENT_MARKS, strict=True):
            self.assertIn(f'pub const {name}: &str = "{mark}";', text)
            self.assertTrue(drawer_routes.asked_architect([{"reply": f"ok\n\n{mark}a1):"}]))
        self.assertFalse(drawer_routes.asked_architect([{"reply": "Not sent to the Architect: x"}, {"reply": None}]))

    def test_a_console_failure_shows_no_scheduled_turns(self) -> None:
        for down in ("plans", "turns"):
            self.console.down = {down}
            self.assertEqual(drawer_routes.scheduled_turns(self.console, "uat", TID), [], down)
        self.console.down = set()
        self.console.plan_list = [{"id": "a1"}]  # not a plan list the drawer accepts
        self.assertEqual(drawer_routes.scheduled_turns(self.console, "uat", TID), [])
        self.assertEqual(drawer_routes.scheduled_turns(None, "uat", TID), [])


class ThreadReadTests(ChatCase):
    backend = None

    def setUp(self) -> None:
        self.backend = StubConsole()
        super().setUp()

    def test_the_thread_read_carries_its_runs_and_stores_none(self) -> None:
        status, thread = self.call("/api/assistants/uat/threads", {})
        self.assertEqual(status, 200, thread)
        tid = thread["id"]
        self.backend.plan_list = [plan("a1", tid), plan("b2", OTHER)]
        self.backend.turn_list = [run("a1", "SCHEDULED-ANSWER-A1"), run("b2", "SCHEDULED-ANSWER-B2")]
        status, full = self.call(f"/api/assistants/uat/threads/{tid}")
        self.assertEqual(status, 200, full)
        self.assertEqual([t["answer"] for t in full["scheduled"]], ["SCHEDULED-ANSWER-A1"])
        self.assertEqual(full["turns"], [])
        stored = "".join(p.read_text(encoding="utf-8") for p in self.run_dir.rglob("*") if p.is_file())
        self.assertNotIn("SCHEDULED-ANSWER", stored)
        self.backend.down = {"turns"}
        status, full = self.call(f"/api/assistants/uat/threads/{tid}")
        self.assertEqual((status, full["scheduled"]), (200, []))
        self.assertNotIn("error", full)


if __name__ == "__main__":
    unittest.main(verbosity=2)
