"""A POST with no ``Origin`` needs the owner token; the browser's same-origin POST does not (#13159).

Why: a local process sent ``POST .../chat/turn`` and ``.../threads/<id>/delete``
with no ``Origin`` and no token, and both ran. An absent ``Origin`` is no
same-origin proof, so only the owner token (the mobile gateway adds it) may
admit such a request.
What: the mock-mode chat server with a token file. Each write route is tried
with no Origin and no token, a wrong token, a repeated token, the valid token,
and the page's own Origin with no token; a missing or unusable token file
refuses every no-Origin POST.
Run: ``python3 -m unittest -v test_owner_token_guard`` from this directory.
"""

from __future__ import annotations

import http.client
import json
import os
import secrets
import sys
import tempfile
import threading
import unittest
from pathlib import Path
from typing import Any, Optional

sys.path.insert(0, str(Path(__file__).resolve().parent))

import owner_route  # noqa: E402
import server  # noqa: E402

TOKEN = secrets.token_hex(32)  # made per run; never a literal
AID = "mock-a"


class GuardCase(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory(prefix="ta-guard-")
        self.addCleanup(self.tmp.cleanup)
        self.token_file = Path(self.tmp.name) / "owner-token"
        self.token_file.write_text(TOKEN + "\n")
        os.chmod(self.token_file, 0o600)
        self.srv = server.make_server(port=0, delay=0.0, run_dir=Path(self.tmp.name) / "state")
        self.srv.owner_route = owner_route.OwnerRoute(self.token_file)
        self.port = self.srv.server_address[1]
        threading.Thread(target=self.srv.serve_forever, daemon=True).start()
        self.addCleanup(self.srv.server_close)
        self.addCleanup(self.srv.shutdown)

    def post(self, path: str, body: Any, origin: Optional[str] = None,
             tokens: tuple[str, ...] = ()) -> tuple[int, Any]:
        """POST ``body`` as JSON; ``Origin`` only when given, one header per token."""
        data = json.dumps(body).encode()
        conn = http.client.HTTPConnection("127.0.0.1", self.port, timeout=10)
        try:
            conn.putrequest("POST", path)
            conn.putheader("Content-Type", "application/json")
            conn.putheader("Content-Length", str(len(data)))
            if origin is not None:
                conn.putheader("Origin", origin)
            for token in tokens:
                conn.putheader(owner_route.OWNER_TOKEN_HEADER, token)
            conn.endheaders(data)
            resp = conn.getresponse()
            return resp.status, json.loads(resp.read() or b"{}")
        finally:
            conn.close()

    def page(self) -> str:
        return f"http://127.0.0.1:{self.port}"

    def new_thread(self) -> str:
        status, d = self.post(f"/api/assistants/{AID}/threads", {}, origin=self.page())
        self.assertEqual(status, 200, d)
        return d["id"]

    def thread_ids(self) -> set[str]:
        conn = http.client.HTTPConnection("127.0.0.1", self.port, timeout=10)
        try:
            conn.request("GET", f"/api/threads?assistant={AID}")
            return {t["id"] for t in json.loads(conn.getresponse().read())["threads"]}
        finally:
            conn.close()


REFUSED = {"no Origin, no token": (), "wrong token": ("f" * 64,), "short token": (TOKEN[:-1],),
           "repeated token": (TOKEN, TOKEN)}


class TurnRouteTests(GuardCase):
    path = f"/api/assistants/{AID}/chat/turn"

    def test_a_no_origin_turn_needs_the_valid_owner_token(self) -> None:
        for case, tokens in REFUSED.items():
            with self.subTest(case):
                status, d = self.post(self.path, {"text": "hi"}, tokens=tokens)
                self.assertEqual((status, d), (403, {"error": "owner_required"}))
                self.assertNotIn(TOKEN, json.dumps(d))
        with self.subTest("valid token"):
            status, d = self.post(self.path, {"text": "hi"}, tokens=(TOKEN,))
            self.assertEqual(status, 200, d)
            self.assertIn("turn_id", d)
        with self.subTest("browser Origin, no token"):
            status, d = self.post(self.path, {"text": "hi"}, origin=self.page())
            self.assertEqual(status, 200, d)
            self.assertIn("turn_id", d)
        with self.subTest("foreign Origin, valid token"):
            status, d = self.post(self.path, {"text": "hi"}, origin="http://evil.example.com", tokens=(TOKEN,))
            self.assertEqual(status, 403, d)

    def test_a_missing_or_unusable_token_file_refuses_every_no_origin_turn(self) -> None:
        loose = Path(self.tmp.name) / "loose-token"
        loose.write_text(TOKEN + "\n")
        os.chmod(loose, 0o644)  # group/other bits: read_token refuses it
        link = Path(self.tmp.name) / "linked-token"  # #14092: a symlink to the valid file is refused
        link.symlink_to(self.token_file)
        for case, path in {"no token file configured": None, "file absent": Path(self.tmp.name) / "absent",
                           "group-readable file": loose, "symlink to the valid file": link}.items():
            with self.subTest(case):
                self.srv.owner_route = owner_route.OwnerRoute(path)
                status, d = self.post(self.path, {"text": "hi"}, tokens=(TOKEN,))
                self.assertEqual(status, 403, d)
                status, d = self.post(self.path, {"text": "hi"})
                self.assertEqual(status, 403, d)


class ThreadDeleteTests(GuardCase):
    def test_a_no_origin_thread_delete_needs_the_valid_owner_token(self) -> None:
        tid = self.new_thread()
        path = f"/api/assistants/{AID}/threads/{tid}/delete"
        for case, tokens in REFUSED.items():
            with self.subTest(case):
                status, d = self.post(path, {}, tokens=tokens)
                self.assertEqual(status, 403, d)
                self.assertIn(tid, self.thread_ids())  # nothing changed
        with self.subTest("valid token"):
            status, d = self.post(path, {}, tokens=(TOKEN,))
            self.assertEqual(status, 200, d)
            self.assertNotIn(tid, self.thread_ids())
        with self.subTest("browser Origin, no token"):
            other = self.new_thread()
            status, d = self.post(f"/api/assistants/{AID}/threads/{other}/delete", {}, origin=self.page())
            self.assertEqual(status, 200, d)
            self.assertNotIn(other, self.thread_ids())


class EveryWriteRouteTests(GuardCase):
    def test_every_post_route_refuses_no_origin_and_no_token(self) -> None:
        tid = self.new_thread()
        turn = "turn_" + "0" * 16
        routes = ["/api/chat/turn", "/api/chat/attach?name=a.txt", "/api/clips", "/api/briefs",
                  "/api/briefs/b1/share", f"/api/chat/turn/{turn}/bedrock-result", f"/api/chat/cancel/{turn}",
                  "/api/threads", f"/api/threads/{tid}/delete", f"/api/threads/{tid}/name",
                  f"/api/threads/{tid}/project", f"/api/threads/{tid}/turns/{turn}/request/answer",
                  f"/api/threads/{tid}/turns/{turn}/request/dismiss", "/api/plans", "/api/no-such-route"]
        paths = [f"/api/assistants/{AID}" + r[4:] for r in routes] + routes
        paths += ["/api/docs/create", "/api/docs/block", "/api/docs/append", "/api/docs/undo", "/api/docs/ask"]
        for path in paths:
            with self.subTest(path):
                status, d = self.post(path, {"text": "hi"})
                self.assertEqual(status, 403, d)
        self.assertIn(tid, self.thread_ids())


if __name__ == "__main__":
    unittest.main()
