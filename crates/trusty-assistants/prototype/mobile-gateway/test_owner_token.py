"""The gateway adds the owner token to what it forwards to ta-chat (#13070).

Why: ta-chat sends an ask to the console as the owner's only when the
request carries the owner token, and only the gateway holds it.
What: a paired session on the real gateway against a fake chat server that
records each forwarded request's ``X-TA-Owner-Token``; the token file sits in
the gateway's state directory as ``owner-token``.
Run: ``python3 -m unittest -v test_owner_token`` from this directory.
"""

from __future__ import annotations

import json
import os
import secrets
import sys
import tempfile
import unittest
from http.server import BaseHTTPRequestHandler
from pathlib import Path
from unittest import mock

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import gateway  # noqa: E402
import test_access_log  # noqa: E402

TOKEN = secrets.token_hex(32)  # made per run; never a literal
TURN = "/api/assistants/uat/chat/turn"


class Recording(BaseHTTPRequestHandler):
    """Fake chat server: records the owner token header of each request."""

    seen: list = []

    def log_message(self, *_):
        pass

    def reply(self):
        self.rfile.read(int(self.headers.get("Content-Length", "0")))
        Recording.seen.append(self.headers.get_all(gateway.OWNER_TOKEN_HEADER))
        body = b'{"answer": "ok"}'
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    do_GET = do_POST = reply


class OwnerTokenCase(test_access_log.GatewayCase):
    def setUp(self) -> None:
        Recording.seen = []
        patcher = mock.patch.object(test_access_log, "Upstream", Recording)
        patcher.start()
        self.addCleanup(patcher.stop)
        super().setUp()
        self.token_file = self.tmp / "state" / "owner-token"

    def write_token(self, value: str, mode: int) -> None:
        self.token_file.write_text(value + "\n")
        os.chmod(self.token_file, mode)

    def forwarded(self, extra: dict | None = None) -> list:
        handle = self.pair()
        body = json.dumps({"text": "hello"}).encode()
        status, _, _, _ = self.signed(handle, "POST", TURN, body) if not extra else self.signed_with(handle, body, extra)
        self.assertEqual(status, 200)
        self.assertEqual(len(Recording.seen), 1)
        return Recording.seen[0]

    def signed_with(self, handle: str, body: bytes, extra: dict):
        original = self.call
        self.call = lambda m, p, b, h: original(m, p, b, {**h, **extra})
        try:
            return self.signed(handle, "POST", TURN, body)
        finally:
            self.call = original

    def test_the_token_file_is_forwarded_as_the_header(self) -> None:
        self.write_token(TOKEN, 0o600)
        self.assertEqual(self.gateway.owner_token_file, self.token_file)
        self.assertEqual(self.forwarded(), [TOKEN])

    def test_no_token_file_forwards_no_header(self) -> None:
        self.assertIsNone(self.forwarded())

    def test_a_group_or_other_readable_file_forwards_no_header(self) -> None:
        self.write_token(TOKEN, 0o644)
        self.assertIsNone(self.forwarded())

    def test_a_phone_supplied_token_header_is_never_forwarded(self) -> None:
        self.assertIsNone(self.forwarded({gateway.OWNER_TOKEN_HEADER: TOKEN}))

    def test_the_phone_header_is_replaced_by_the_file_token(self) -> None:
        self.write_token(TOKEN, 0o600)
        self.assertEqual(self.forwarded({gateway.OWNER_TOKEN_HEADER: "x" * 64}), [TOKEN])


class ReadTokenTests(unittest.TestCase):
    def test_only_a_usable_file_is_a_token(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "owner-token"
            self.assertIsNone(gateway.owner_token(None))
            self.assertIsNone(gateway.owner_token(path), "missing")
            for value, mode, want in [(TOKEN, 0o600, TOKEN), (TOKEN, 0o400, TOKEN), (TOKEN, 0o640, None),
                                      ("short", 0o600, None), ("a b" * 20, 0o600, None), ("x" * 5000, 0o600, None)]:
                path.write_text(value + "\n")
                os.chmod(path, mode)
                self.assertEqual(gateway.owner_token(path), want, (value[:8], oct(mode)))
                os.chmod(path, 0o600)
            self.assertIsNone(gateway.owner_token(Path(tmp)), "a directory")


if __name__ == "__main__":
    unittest.main()
