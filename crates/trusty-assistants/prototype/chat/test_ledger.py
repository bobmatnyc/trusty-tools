"""Tests for the delegated-tasks fallback that reads an assistant's handoff ledger.

Why: the console route ``GET /api/console/assistants/<id>/handoffs`` exists
only in PR #12556, so on a stack without it the panel reads the assistant's
own ``<assistants dir>/<id>/stores/handoffs.jsonl`` read-only (MB1796, #12453).
What: console-mode server tests. The stub console answers the handoffs route
400 (what the stack's console answers today) or 200. The ledger rules mirror
the #12556 route: intent and done paired by key, newest first; dispatch states
only; a malformed line is counted in ``skipped`` and only-malformed lines are
``incomplete``; a cap with ``truncated``; a missing file is unavailable (``no handoff ledger``, as the route) and an empty file an empty list. A
200 from the console always wins, and the body names its ``source``. The
ledger is never written.
Run: ``python3 -m pytest -q test_ledger.py`` from this directory.
"""

from __future__ import annotations

import json
import os
import sys
import tempfile
import threading
import unittest
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parent))

import drawer_routes  # noqa: E402
import handoff_ledger  # noqa: E402
import server  # noqa: E402
from console_backend import ConsoleBackend  # noqa: E402
from test_assistants import A, Client, MockCase  # noqa: E402
from test_drawer import POPULATED, StubConsole  # noqa: E402

server.ChatHandler.log_message = lambda *_args: None
NO_ROUTE = (400, b"reserved service key")


def intent(key: str, task: str, target: str = "tm", at: str = "2026-12-03T09:00:00Z") -> dict[str, Any]:
    return {"kind": "intent", "v": 1, "key": key, "at": at, "target": target, "task": task}


def done(key: str, outcome: str) -> dict[str, Any]:
    result: dict[str, Any] = {"outcome": outcome}
    if outcome == "dispatched":
        result["handle"] = "h-" + key
    else:
        result["error"] = "fixture"
    return {"kind": "done", "v": 1, "key": key, "at": "2026-12-03T09:01:00Z", "result": result}


class LedgerCase(unittest.TestCase, Client):
    """A console-mode server whose assistants dir is a temp dir holding ``uat``'s home."""

    def setUp(self) -> None:
        self.stub = StubConsole()
        self.stub.answer = NO_ROUTE
        threading.Thread(target=self.stub.serve_forever, daemon=True).start()
        self.tmp = tempfile.TemporaryDirectory(prefix="ta-ledger-")
        self.dir = Path(self.tmp.name)
        self.stores = self.dir / "uat" / "stores"
        self.stores.mkdir(parents=True)
        backend = ConsoleBackend(port=self.stub.server_address[1])
        self.srv = server.make_server(port=0, delay=0.0, backend=backend)
        self.srv.assistants_dir = self.dir
        self.base = "http://127.0.0.1:%d" % self.srv.server_address[1]
        threading.Thread(target=self.srv.serve_forever, daemon=True).start()

    def tearDown(self) -> None:
        self.srv.shutdown()
        self.srv.server_close()
        self.stub.shutdown()
        self.stub.server_close()
        self.tmp.cleanup()

    def write(self, lines: list[Any]) -> Path:
        path = self.stores / "handoffs.jsonl"
        text = "".join((ln if isinstance(ln, str) else json.dumps(ln)) + "\n" for ln in lines)
        path.write_text(text, encoding="utf-8")
        return path

    def tasks(self) -> dict[str, Any]:
        status, body = self.call("/api/assistants/uat/tasks")
        self.assertEqual(status, 200, body)
        return body


class LedgerFallbackTests(LedgerCase):
    def test_pairs_intent_and_done_by_key_newest_first_and_never_writes(self) -> None:
        path = self.write([
            intent("k1", "Draft the weekly report " + "x" * 80, "tm"),
            intent("k2", "Fix the build", "tc", "2026-12-03T09:05:00Z"),
            done("k1", "dispatched"),
            done("k2", "failed"),
            intent("k3", "Abandoned task"),
            intent("k4", "In flight"),
        ])
        before = (path.read_bytes(), os.stat(path).st_mtime_ns, sorted(os.listdir(self.stores)))
        got = self.tasks()
        self.assertEqual(got["source"], "ledger")
        self.assertEqual(got["state"], "ok")
        self.assertEqual((got["skipped"], got["truncated"]), (0, False))
        self.assertEqual(
            [(t["key"], t["harness"], t["outcome"]) for t in got["tasks"]],
            [("k4", "tm", "pending"), ("k3", "tm", "outcome_unknown"), ("k2", "tc", "failed"), ("k1", "tm", "dispatched")],
        )
        self.assertEqual(got["tasks"][3]["title"], ("Draft the weekly report " + "x" * 80)[:60])
        self.assertEqual(got["tasks"][2]["at"], "2026-12-03T09:05:00Z")
        self.assertEqual(before, (path.read_bytes(), os.stat(path).st_mtime_ns, sorted(os.listdir(self.stores))))

    def test_unknown_outcome_is_skipped_and_reads_outcome_unknown(self) -> None:
        self.write([intent("k1", "Ask tm"), done("k1", "running"), intent("k2", "Other"), done("k2", "dispatched")])
        got = self.tasks()
        self.assertEqual(got["skipped"], 1)
        by_key = {t["key"]: t["outcome"] for t in got["tasks"]}
        self.assertEqual(by_key, {"k1": "outcome_unknown", "k2": "dispatched"})
        for t in got["tasks"]:
            self.assertIn(t["outcome"], drawer_routes.OUTCOMES)

    def test_malformed_lines_are_counted_and_only_malformed_is_incomplete(self) -> None:
        bad = ["not json", json.dumps({**intent("kv", "v2"), "v": 2}), json.dumps({"kind": "intent", "key": "x"}), "[1, 2]"]
        self.write([intent("k1", "Good one"), *bad, done("k1", "dispatched")])
        got = self.tasks()
        self.assertEqual((got["state"], got["skipped"]), ("ok", 4))
        self.assertEqual([t["key"] for t in got["tasks"]], ["k1"])
        self.write(bad)
        got = self.tasks()
        self.assertEqual(got["state"], "incomplete")
        self.assertEqual((got["skipped"], got["source"]), (4, "ledger"))
        self.assertNotIn("tasks", got)

    def test_cap_keeps_the_newest_tasks_and_says_truncated(self) -> None:
        n = drawer_routes.MAX_TASKS + 5
        self.write([x for i in range(n) for x in (intent(f"k{i}", f"task {i}"), done(f"k{i}", "dispatched"))])
        got = self.tasks()
        self.assertEqual(len(got["tasks"]), drawer_routes.MAX_TASKS)
        self.assertTrue(got["truncated"])
        self.assertEqual(got["tasks"][0]["key"], f"k{n - 1}")

    def test_byte_window_drops_the_head_and_says_truncated(self) -> None:
        path = self.write([intent("old", "old task"), done("old", "dispatched"), intent("new", "new task"), done("new", "failed")])
        tail = len(json.dumps(intent("new", "new task")) + "\n" + json.dumps(done("new", "failed")) + "\n")
        listed = handoff_ledger.read_ledger(path, window=tail)
        assert listed is not None
        self.assertEqual([t["key"] for t in listed["tasks"]], ["new"])
        self.assertEqual((listed["skipped"], listed["truncated"]), (0, True))

    def test_missing_file_is_unavailable_and_missing_home_is_unavailable(self) -> None:
        got = self.tasks()
        self.assertEqual(got, {"state": "unavailable", "source": "ledger", "reason": "no handoff ledger"})
        self.assertFalse((self.stores / "handoffs.jsonl").exists(), "the read creates no ledger")
        self.srv.assistants_dir = self.dir / "elsewhere"
        got = self.tasks()
        self.assertEqual(got["state"], "unavailable")
        self.assertNotIn("tasks", got)

    def test_existing_empty_file_is_an_ok_empty_list(self) -> None:
        (self.stores / "handoffs.jsonl").write_bytes(b"")
        got = self.tasks()
        self.assertEqual(got, {"state": "ok", "source": "ledger", "tasks": [], "skipped": 0, "truncated": False})

    def test_console_route_answering_200_takes_precedence(self) -> None:
        self.write([intent("ledger-only", "From the ledger"), done("ledger-only", "dispatched")])
        self.stub.answer = (200, json.dumps(POPULATED).encode())
        got = self.tasks()
        self.assertEqual(got["source"], "console")
        self.assertEqual([t["key"] for t in got["tasks"]], ["k1", "k2"])
        self.stub.answer = NO_ROUTE
        self.assertEqual(self.tasks()["source"], "ledger")


class MockLedgerTests(MockCase):
    def test_mock_mode_stays_unavailable_with_an_assistants_dir(self) -> None:
        with tempfile.TemporaryDirectory() as d:
            (Path(d) / A / "stores").mkdir(parents=True)
            self.srv.assistants_dir = Path(d)
            body = self.call(f"/api/assistants/{A}/tasks")[1]
        self.assertEqual(body, {"state": "unavailable", "reason": drawer_routes.MOCK_REASON})


if __name__ == "__main__":
    unittest.main(verbosity=2)
