"""DNS-rebinding guard on every GET route of the chat prototype (#12453).

Why: a GET needs no ``Origin``, so a page on an attacker domain that rebinds
to 127.0.0.1 could read the page, chat history, clips and briefs unless the
server refuses a ``Host`` that does not name it.
What: one test per route class sends each GET with an evil ``Host`` and
expects 403 with no data, then with the loopback ``Host`` and expects the
normal answer. Covers the unprefixed and per-assistant forms.
Run: ``python3 -m unittest -v test_get_host`` from this directory.
"""

from __future__ import annotations

import http.client
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from test_assistants import A, MockCase  # noqa: E402
from test_server import parse_sse, tailnet  # noqa: E402

EVIL = ("evil.example.com", "evil.example.com:{port}", tailnet("box"), "localhost:{other}", "")


class GetHostTests(MockCase):
    def raw(self, path: str, host: str | None) -> tuple[int, bytes, str]:
        """GET with ``Host`` exactly as given (None: no ``Host`` header)."""
        conn = http.client.HTTPConnection("127.0.0.1", self.port, timeout=10)
        try:
            conn.putrequest("GET", path, skip_host=True)
            if host is not None:
                conn.putheader("Host", host)
            conn.endheaders()
            r = conn.getresponse()
            return r.status, r.read(), r.headers.get("Content-Type", "")
        finally:
            conn.close()

    @property
    def port(self) -> int:
        return self.srv.server_address[1]

    def assert_guarded(self, path: str, marker: bytes = b"") -> bytes:
        """Every evil ``Host`` is 403 with no data; the loopback ``Host`` is 200."""
        for template in (*EVIL, None):
            host = None if template is None else template.format(port=self.port, other=self.port + 1)
            status, body, ctype = self.raw(path, host)
            self.assertEqual(status, 403, (path, host, body[:200]))
            self.assertTrue(ctype.startswith("text/plain"), (path, host, ctype))
            self.assertLess(len(body), 100, (path, host))
            if marker:
                self.assertNotIn(marker, body, (path, host))
        status, body, _ = self.raw(path, f"127.0.0.1:{self.port}")
        self.assertEqual(status, 200, (path, body[:200]))
        if marker:
            self.assertIn(marker, body, path)
        return body

    def test_page(self) -> None:
        for path in ("/", "/index.html"):
            self.assert_guarded(path, b'id="compose"')

    def test_design_assets(self) -> None:
        self.assert_guarded("/design/tokens.css")

    def test_assistants_list(self) -> None:
        self.assert_guarded("/api/assistants", A.encode())

    def test_history(self) -> None:
        for path in ("/api/chat/history", f"/api/assistants/{A}/chat/history"):
            self.assert_guarded(path, b'"turns"')

    def test_clips(self) -> None:
        turn = self.finished(A)
        status, _ = self.call(f"/api/assistants/{A}/clips", {"turn_id": turn, "excerpt": "three entries"})
        self.assertEqual(status, 200)
        for path in ("/api/clips", f"/api/assistants/{A}/clips"):
            self.assert_guarded(path, b"three entries")

    def test_stream(self) -> None:
        for prefix in ("/api", f"/api/assistants/{A}"):
            turn = self.turn(A)
            body = self.assert_guarded(f"{prefix}/chat/stream/{turn}", b"event: done")
            self.assertEqual(parse_sse(body.decode("utf-8"))[-1], ("done", {}))

    def test_briefs_and_tasks(self) -> None:
        self.finished(A)
        status, brief = self.call(f"/api/assistants/{A}/briefs", {"from": "chat"})
        self.assertEqual(status, 200, brief)
        title = brief["title"].encode()
        for prefix in ("/api", f"/api/assistants/{A}"):
            self.assert_guarded(f"{prefix}/briefs", brief["id"].encode())
            self.assert_guarded(f"{prefix}/briefs/{brief['id']}", title)
            self.assert_guarded(f"{prefix}/tasks")

    def test_brief_page(self) -> None:
        self.finished(A)
        brief = self.call(f"/api/assistants/{A}/briefs", {"from": "chat"})[1]
        self.assert_guarded(f"/assistants/{A}/briefs/{brief['id']}", brief["title"].encode())

    def test_allow_origin_host_passes_and_unknown_path_is_refused_first(self) -> None:
        self.srv.allow_origins = ("https://" + tailnet("box"),)
        self.assertEqual(self.raw("/api/assistants", tailnet("box"))[0], 200)
        self.assertEqual(self.raw("/api/assistants", tailnet("other"))[0], 403)
        self.assertEqual(self.raw("/no/such/route", "evil.example.com")[0], 403)
        self.assertEqual(self.raw("/no/such/route", f"localhost:{self.port}")[0], 404)


if __name__ == "__main__":
    unittest.main(verbosity=2)

    def test_docs_page_and_doc_routes(self) -> None:
        """#12602 routes: the ``/docs`` page and ``/api/docs/*`` GETs refuse a foreign Host."""
        self.assert_guarded("/docs")
        for path in ("/api/docs/roots", "/api/docs/recent", "/api/docs/list", "/api/docs/blocks", "/api/docs/read"):
            for host in ("evil.example.com", f"evil.example.com:{self.port}", None):
                status, body, _ = self.raw(path, host)
                self.assertEqual(status, 403, (path, host, body[:200]))
