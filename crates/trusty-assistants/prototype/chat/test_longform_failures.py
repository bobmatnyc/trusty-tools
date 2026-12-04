"""Long-form writing when a save half-fails (#12602 review round).

Why: a document write that lands must answer 200 even when the undo history
cannot be saved, and a failed create must not leave an empty ``.md`` behind.
What: ``UndoStateTests`` makes the assistant's state dir read-only and drives
``/api/docs/block``, ``/api/docs/append`` and ``/api/docs/undo``: the file
changes, the answer is 200 with ``undo_unavailable``, the connection stays up.
A failed document write pushes no undo entry. ``CreateFailureTests`` fails
``os.write`` with ``ENOSPC`` during ``/api/docs/create``: an error answer and
no file left.
Run: ``python3 -m unittest -v test_longform_failures`` from this directory.
"""

from __future__ import annotations

import errno
import http.client
import os
import sys
import unittest
from pathlib import Path
from typing import Any
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))

import doc_store  # noqa: E402
import doc_write_routes  # noqa: E402
import md_blocks  # noqa: E402
from test_longform import DOC, RouteCase  # noqa: E402


class FailureCase(RouteCase):
    def setUp(self) -> None:
        super().setUp()
        self.locked: list[Path] = []

    def tearDown(self) -> None:
        for d in self.locked:
            os.chmod(d, 0o700)
        super().tearDown()

    def state_dir(self) -> Path:
        return doc_write_routes.store(self.srv).state_dir

    def lock_state(self) -> None:
        """Make the state dir and every folder in it read-only (restored in ``tearDown``)."""
        top = self.state_dir()
        top.mkdir(parents=True, exist_ok=True)
        dirs = [top, *(p for p in top.rglob("*") if p.is_dir())]
        for d in reversed(dirs):
            os.chmod(d, 0o500)
            self.locked.append(d)

    def call(self, path: str, body: dict[str, Any]) -> tuple[int, Any]:
        """``req``, with a dropped connection reported as a test failure."""
        try:
            return self.req("POST", path, body)
        except (http.client.HTTPException, ConnectionError) as e:
            self.fail(f"connection dropped on {path}: {e!r}")

    def unavailable(self, status: int, body: Any) -> None:
        self.assertEqual(status, 200, body)
        self.assertIs(body.get("undo_unavailable"), True, body)
        self.assertTrue(body.get("undo_reason"), body)
        self.assertIn("blocks", body, "the answer still carries the saved document")


class UndoStateTests(FailureCase):
    def test_a_block_write_lands_and_answers_undo_unavailable_when_state_is_read_only(self) -> None:
        loaded = self.blocks()
        self.lock_state()
        b = loaded["blocks"][3]
        status, body = self.call("/api/docs/block", {"root": "0", "path": "notes/plan.md", "file_hash": loaded["file_hash"],
                                                     "block_hash": b["hash"], "index": 3, "text": "Kept anyway."})
        target = md_blocks.split(DOC)[3]
        self.assertEqual(self.doc.read_bytes(), DOC[:target.start] + b"Kept anyway." + DOC[target.end:])
        self.unavailable(status, body)

    def test_an_append_lands_and_answers_undo_unavailable_when_state_is_read_only(self) -> None:
        loaded = self.blocks()
        self.lock_state()
        status, body = self.call("/api/docs/append", {"root": "0", "path": "notes/plan.md",
                                                      "file_hash": loaded["file_hash"], "text": "Closing line."})
        self.assertEqual(self.doc.read_bytes(), DOC + b"\nClosing line.\n")
        self.unavailable(status, body)

    def test_an_undo_lands_and_answers_undo_unavailable_when_state_is_read_only(self) -> None:
        status, body = self.put_block(self.blocks(), 1, "First, edited.")
        self.assertEqual(status, 200, body)
        self.assertNotIn("undo_unavailable", body)
        self.lock_state()
        status, body = self.call("/api/docs/undo", {"root": "0", "path": "notes/plan.md"})
        self.assertEqual(self.doc.read_bytes(), DOC)
        self.unavailable(status, body)

    def test_a_failed_document_write_pushes_no_undo_entry(self) -> None:
        loaded = self.blocks()
        failed = doc_store.DocRootError(500, "save failed: notes/plan.md")
        with mock.patch.object(doc_store, "atomic_save", side_effect=failed):
            status, body = self.put_block(loaded, 1, "never saved")
        self.assertEqual(status, 500, body)
        self.assertEqual(self.doc.read_bytes(), DOC)
        self.assertEqual(doc_write_routes.store(self.srv)._stack("0", "notes/plan.md"), [])
        status, body = self.call("/api/docs/undo", {"root": "0", "path": "notes/plan.md"})
        self.assertEqual(status, 409, body)


class CreateFailureTests(FailureCase):
    def test_a_failed_stub_write_leaves_no_file_and_answers_an_error(self) -> None:
        before = sorted(os.listdir(self.doc.parent))
        full = OSError(errno.ENOSPC, "No space left on device")
        with mock.patch.object(doc_store.os, "write", side_effect=full):
            status, body = self.call("/api/docs/create", {"root": "0", "folder": "notes", "name": "draft.md"})
        self.assertGreaterEqual(status, 500, body)
        self.assertIn("error", body)
        self.assertEqual(sorted(os.listdir(self.doc.parent)), before, "no empty or partial draft.md is left")


if __name__ == "__main__":
    unittest.main()
