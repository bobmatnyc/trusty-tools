"""A thread's project is suggested, never attached; the owner links it (#14797).

Why: inference alone must never attach a thread to a project; only the
owner's accept, change or unlink does, and each link change is recorded.
What: starts ``server.py`` in-process (``test_threads.ChatCase``) and drives
the accept, dismiss, change and unlink routes, then reads the summary, the
whole thread (``project_history``) and the thread files.
Run: ``python3 -m unittest -v test_thread_links`` from this directory.
"""

from __future__ import annotations

import json
import os
import sys
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parent))

from test_threads import ChatCase  # noqa: E402


class LinkTests(ChatCase):
    def act(self, tid: str, action: str) -> tuple[int, Any]:
        return self.call(f"/api/assistants/mock-a/threads/{tid}/project/{action}", {})

    def history(self, tid: str) -> list[dict[str, Any]]:
        status, item = self.call(f"/api/assistants/mock-a/threads/{tid}")
        self.assertEqual(status, 200, item)
        return [{k: row[k] for k in ("from", "to", "actor", "source")} for row in item["project_history"]]

    def root_turn(self, tid: str | None = None) -> dict[str, Any]:
        return self.turn("mock-a", "see this", thread=tid, atts=[self.attach("mock-a", "plan.md", root="0")])["thread"]

    def test_accept_links_the_suggestion_and_adds_one_history_row(self) -> None:
        tid = self.root_turn()["id"]
        status, d = self.act(tid, "accept")
        self.assertEqual((status, d["project"], d["project_source"], d["suggestion"]), (200, "notes", "accepted", None))
        self.assertEqual(self.history(tid), [{"from": "Unsorted", "to": "notes", "actor": "owner", "source": "root"}])
        self.restart()
        self.assertEqual(self.listed()[tid]["project"], "notes")
        self.assertEqual(len(self.history(tid)), 1)
        # #14797: a link moves no file: the thread stays in the run dir, nothing lands under the root
        self.assertTrue((self.run_dir / "mock-a" / "threads" / f"{tid}.json").exists())
        self.assertFalse(any(self.doc.rglob("*")))

    def test_dismiss_keeps_the_thread_unlinked_and_is_not_offered_again(self) -> None:
        self.restart({"mock-a": "Planning"})
        tid = self.turn("mock-a", "hello")["thread"]["id"]
        status, d = self.act(tid, "dismiss")
        self.assertEqual((status, d["project"], d["suggestion"]), (200, "Unsorted", None))
        d = self.root_turn(tid)
        self.assertEqual(d["suggestion"], {"project": "notes", "source": "root"})  # another project is offered
        self.act(tid, "dismiss")
        d = self.root_turn(tid)
        self.assertEqual((d["project"], d["suggestion"]), ("Unsorted", None))  # the dismissed one is not
        self.restart({"mock-a": "Planning"})
        self.assertEqual(self.root_turn(tid)["suggestion"], None)
        self.assertEqual(self.history(tid), [])

    def test_change_and_unlink_each_add_one_history_row(self) -> None:
        tid = self.turn("mock-a", "hello")["thread"]["id"]
        status, d = self.call(f"/api/assistants/mock-a/threads/{tid}/project", {"project": "notes"})
        self.assertEqual((status, d["project"], d["project_source"]), (200, "notes", "manual"))
        status, d = self.act(tid, "unlink")
        self.assertEqual((status, d["project"], d["project_source"]), (200, "Unsorted", "manual"))
        self.assertEqual(self.act(tid, "unlink")[0], 200)  # already unlinked: no change, no row
        self.assertEqual(self.history(tid), [{"from": "Unsorted", "to": "notes", "actor": "owner", "source": "manual"},
                                             {"from": "notes", "to": "Unsorted", "actor": "owner", "source": "unlink"}])
        self.assertIsNone(self.root_turn(tid)["suggestion"])  # the owner's choice stands; nothing is suggested

    def test_unlinking_an_unlinked_thread_keeps_its_suggestion(self) -> None:
        # #14797: an unlink of an Unsorted thread changes nothing; the suggestion and later ones still work
        self.restart({"mock-a": "Planning"})
        tid = self.turn("mock-a", "hello")["thread"]["id"]
        status, d = self.act(tid, "unlink")
        self.assertEqual((status, d["project"], d["project_source"]), (200, "Unsorted", "unsorted"))
        self.assertEqual(d["suggestion"], {"project": "Planning", "source": "assistant-default"})
        self.assertEqual(self.root_turn(tid)["suggestion"], {"project": "notes", "source": "root"})
        self.assertEqual(self.history(tid), [])

    def test_a_suggested_project_is_listed_before_any_thread_uses_it(self) -> None:
        # #14797: the phone takes a suggestion's title from /api/threads ``projects``
        self.restart({"mock-a": "Planning"})
        self.turn("mock-a", "hello")
        status, d = self.call("/api/threads")
        self.assertEqual(status, 200, d)
        self.assertIn("Planning", [p["name"] for p in d["projects"]])

    def test_accept_or_dismiss_without_a_suggestion_is_refused(self) -> None:
        tid = self.turn("mock-a", "hello")["thread"]["id"]
        for action in ("accept", "dismiss"):
            self.assertEqual(self.act(tid, action)[0], 409, action)
        self.assertEqual(self.act("thr_" + "0" * 16, "unlink")[0], 404)
        self.assertEqual(self.history(tid), [])

    def test_a_thread_file_from_before_keeps_its_project_and_gains_no_history(self) -> None:
        folder = self.run_dir / "mock-a" / "threads"
        folder.mkdir(parents=True, exist_ok=True)
        tid = "thr_00000000000000bb"
        old = {"id": tid, "assistant": "mock-a", "name": "Old plan", "name_source": "model",
               "project": "notes", "project_source": "root", "parent": None, "origin": "owner",
               "from_turn": None, "from_part": None, "created": 1.0, "updated": 2.0, "turns": []}
        path = folder / f"{tid}.json"
        path.write_text(json.dumps(old), encoding="utf-8")
        os.utime(path, (1_000_000, 1_000_000))
        on_disk = path.read_bytes()
        self.restart()
        got = self.listed()[tid]
        self.assertEqual((got["project"], got["project_source"], got["suggestion"]), ("notes", "root", None))
        self.assertEqual(self.history(tid), [])
        self.assertEqual(path.read_bytes(), on_disk)
        self.assertEqual(path.stat().st_mtime, 1_000_000)


if __name__ == "__main__":
    import unittest

    unittest.main()
