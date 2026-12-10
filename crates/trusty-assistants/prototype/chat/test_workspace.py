"""Browser-free tests for attachments, clips, briefs and share previews.

Why: the second iteration of MB1796 (#12453) must stay local and keep tool
content off every surface the browser can see.
What: drives the real server in-process (``test_server.ServerCase``) and
checks attachment round-trips, clip provenance, brief contents, and that each
share target answers a preview while no socket opens to a non-loopback
address.

Run: ``python3 -m unittest -v test_server test_workspace`` from this
directory, or ``python3 crates/trusty-assistants/prototype/chat/test_workspace.py``.
"""

from __future__ import annotations

import json
import socket
import sys
import unittest
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path
from typing import Any
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))

import mock_stream  # noqa: E402
import workspace  # noqa: E402
from test_server import ServerCase  # noqa: E402

FULL_REPLY = "".join(mock_stream.text_chunks())
EXCERPT_A = "You have three entries this week."
EXCERPT_B = "I also found one note about the weekly plan."


def tool_strings() -> list[str]:
    out: list[str] = []
    for step in mock_stream.tool_steps():
        out += [step.name, step.result, *step.args.keys(), *step.args.values()]
    return out


class Case(ServerCase):
    def call(self, path: str, body: Any = None, raw: bytes | None = None) -> tuple[int, Any]:
        data = raw if raw is not None else (None if body is None else json.dumps(body).encode())
        req = urllib.request.Request(self.base + path, data=data, headers={"Origin": self.base})  # #13159: the page's Origin
        try:
            with urllib.request.urlopen(req, timeout=5) as r:
                return r.status, json.load(r)
        except urllib.error.HTTPError as e:
            with e:
                return e.code, json.load(e)

    def finished_turn(self) -> str:
        turn_id = self.post_turn()
        self.read_stream(turn_id)
        return turn_id

    def clip(self, turn_id: str, excerpt: str) -> dict[str, Any]:
        status, clip = self.call("/api/clips", {"turn_id": turn_id, "excerpt": excerpt})
        self.assertEqual(status, 200, clip)
        return clip

    def assert_no_tool_content(self, value: Any) -> None:
        text = json.dumps(value)
        for s in tool_strings():
            self.assertNotIn(s, text, f"tool content {s!r} leaked")


class AttachmentTests(Case):
    def test_turn_round_trips_name_and_size(self) -> None:
        data = b"synthetic fixture notes\n" * 40
        status, att = self.call("/api/chat/attach?name=notes.txt", raw=data)
        self.assertEqual(status, 200, att)
        self.assertEqual((att["name"], att["size"]), ("notes.txt", len(data)))
        status, turn = self.call("/api/chat/turn", {"text": "see file", "attachments": [att["id"]]})
        self.assertEqual(status, 200, turn)
        self.assertEqual(turn["attachments"], [att])
        stored = self.srv.workspace.attachment_path(att["id"])
        self.assertEqual(stored.read_bytes(), data)
        self.assertEqual(stored.parent, self.srv.workspace.attach_dir)

    def test_filename_cannot_escape_run_dir(self) -> None:
        name = urllib.parse.quote("../../..\\evil/../.hidden name.txt")
        status, att = self.call(f"/api/chat/attach?name={name}", raw=b"x")
        self.assertEqual(status, 200, att)
        self.assertEqual(att["name"], "hidden name.txt")
        path = self.srv.workspace.attachment_path(att["id"])
        self.assertEqual(path.parent.resolve(), self.srv.workspace.attach_dir.resolve())
        self.assertEqual(workspace.safe_filename("../.."), "file")

    def test_size_cap_and_unknown_attachment_are_refused(self) -> None:
        big = b"\0" * (workspace.MAX_ATTACHMENT_BYTES + 1)
        with self.assertRaises(workspace.WorkspaceError) as cm:
            self.srv.workspace.store_attachment("big.bin", big)
        self.assertEqual(cm.exception.status, 413)
        status, _ = self.call("/api/chat/turn", {"text": "x", "attachments": ["att_nope"]})
        self.assertEqual(status, 400)


class ClipBriefTests(Case):
    def test_clip_keeps_source_turn_id(self) -> None:
        turn_id = self.finished_turn()
        clip = self.clip(turn_id, "  You have three\n entries this week.  ")
        self.assertEqual((clip["turn_id"], clip["excerpt"]), (turn_id, EXCERPT_A))
        status, listed = self.call("/api/clips")
        self.assertEqual((status, listed["clips"]), (200, [clip]))

    def test_clip_refuses_text_not_in_reply(self) -> None:
        turn_id = self.finished_turn()
        for excerpt in tool_strings() + ["not in the reply"]:
            status, _ = self.call("/api/clips", {"turn_id": turn_id, "excerpt": excerpt})
            self.assertEqual(status, 400, excerpt)
        status, _ = self.call("/api/clips", {"turn_id": "turn_missing", "excerpt": "Sure."})
        self.assertEqual(status, 404)
        unstreamed = self.post_turn()
        status, _ = self.call("/api/clips", {"turn_id": unstreamed, "excerpt": "Sure."})
        self.assertEqual(status, 409)

    def test_brief_from_two_clips_contains_both(self) -> None:
        a = self.clip(self.finished_turn(), EXCERPT_A)
        b = self.clip(self.finished_turn(), EXCERPT_B)
        status, brief = self.call("/api/briefs", {"clip_ids": [a["id"], b["id"]]})
        self.assertEqual(status, 200, brief)
        for clip in (a, b):
            self.assertIn(clip["excerpt"], brief["body"])
            self.assertIn(clip["turn_id"], brief["body"])
        self.assertEqual(brief["refs"], [a["id"], b["id"]])
        self.assert_no_tool_content([a, b, brief])

    def test_brief_from_chat_uses_streamed_turns(self) -> None:
        status, _ = self.call("/api/briefs", {"from": "chat"})
        self.assertEqual(status, 409)
        turn_id = self.finished_turn()
        status, brief = self.call("/api/briefs", {"from": "chat"})
        self.assertEqual(status, 200, brief)
        self.assertIn(" ".join(FULL_REPLY.split()), brief["body"])
        self.assertEqual(brief["refs"], [turn_id])
        self.assert_no_tool_content(brief)


class ShareTests(Case):
    def test_each_target_previews_without_network(self) -> None:
        a = self.clip(self.finished_turn(), EXCERPT_A)
        _, brief = self.call("/api/briefs", {"clip_ids": [a["id"]]})
        blocked: list[Any] = []
        real_connect = socket.socket.connect
        real_create = socket.create_connection

        def is_loopback(address: Any) -> bool:
            return isinstance(address, tuple) and address[0] in ("127.0.0.1", "::1")

        def guard_connect(sock: socket.socket, address: Any) -> Any:
            if not is_loopback(address):
                blocked.append(address)
                raise AssertionError(f"outbound connect to {address!r}")
            return real_connect(sock, address)

        def guard_create(address: Any, *args: Any, **kwargs: Any) -> Any:
            if not is_loopback(address):
                blocked.append(address)
                raise AssertionError(f"outbound connection to {address!r}")
            return real_create(address, *args, **kwargs)

        previews = {}
        with mock.patch.object(socket.socket, "connect", guard_connect), mock.patch.object(
            socket, "create_connection", guard_create
        ):
            for target in ("slack", "gdocs", "notion"):
                status, previews[target] = self.call(
                    f"/api/briefs/{brief['id']}/share", {"target": target}
                )
                self.assertEqual(status, 200, previews[target])
                previews[target + "_direct"] = workspace.share_preview(brief, target)
            # The guard itself must be able to fail: a non-loopback target trips it.
            with self.assertRaises(AssertionError):
                socket.create_connection(("192.0.2.1", 443), timeout=1)
        self.assertEqual(blocked, [("192.0.2.1", 443)])
        for target in ("slack", "gdocs", "notion"):
            p = previews[target]
            self.assertEqual(p, previews[target + "_direct"])
            self.assertEqual((p["label"], p["sent"], p["target"]), ("Preview — not sent", False, target))
            self.assertEqual(p["title"], brief["title"])
            self.assertIn(EXCERPT_A, p["body"])
            self.assertTrue(p["destination"])
        self.assert_no_tool_content(previews)

    def test_copy_text_is_title_and_body_without_tool_content(self) -> None:
        a = self.clip(self.finished_turn(), EXCERPT_A)
        b = self.clip(self.finished_turn(), EXCERPT_B)
        _, brief = self.call("/api/briefs", {"clip_ids": [a["id"], b["id"]]})
        expected_head = {"slack": f"*{brief['title']}*", "gdocs": brief["title"], "notion": f"# {brief['title']}"}
        for target, head in expected_head.items():
            status, p = self.call(f"/api/briefs/{brief['id']}/share", {"target": target})
            self.assertEqual(status, 200, p)
            self.assertEqual(p["copy_text"].splitlines()[0], head, target)
            self.assertTrue(p["copy_text"].endswith(p["body"]), target)
            for excerpt in (EXCERPT_A, EXCERPT_B):
                self.assertIn(excerpt, p["copy_text"])
            self.assert_no_tool_content(p)

    def test_unknown_target_and_brief_are_refused(self) -> None:
        a = self.clip(self.finished_turn(), EXCERPT_A)
        _, brief = self.call("/api/briefs", {"clip_ids": [a["id"]]})
        status, _ = self.call(f"/api/briefs/{brief['id']}/share", {"target": "email"})
        self.assertEqual(status, 400)
        status, _ = self.call("/api/briefs/brief_missing/share", {"target": "slack"})
        self.assertEqual(status, 404)


if __name__ == "__main__":
    unittest.main(verbosity=2)
