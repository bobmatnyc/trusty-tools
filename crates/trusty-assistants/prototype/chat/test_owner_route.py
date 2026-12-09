"""Owner asks go to the console's tailnet listener; everything else to loopback (#13070).

Why: the console grants the owner origin only on its tailnet listener and
only with the owner token; ta-chat must send exactly the asks that carry the
valid token there, and nothing else.
What: the chat server against two fake consoles, ``loop`` (the loopback
backend) and ``tail`` (the owner backend). The tailnet address check is
patched to accept the fake's 127.0.0.1 address, since a test cannot bind a
Tailscale CGNAT address; ``TailnetHostTests`` covers the real check.
Run: ``python3 -m unittest -v test_owner_route`` from this directory.
"""

from __future__ import annotations

import http.client
import json
import os
import secrets
import sys
import threading
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))

import console_backend  # noqa: E402
import owner_route  # noqa: E402
from test_threads import ChatCase, parse_sse  # noqa: E402

TOKEN = secrets.token_hex(32)  # made per run; never a literal
WAIT = 5.0
TAIL_IP = str(owner_route.TAILNET_NET[1])  # built at run time, never a literal


class FakeConsole(ThreadingHTTPServer):
    """Records each ask's path and headers; answers it, or holds it when ``hang``."""

    daemon_threads = True

    def __init__(self, hang: bool = False) -> None:
        super().__init__(("127.0.0.1", 0), FakeHandler)
        self.hang = hang
        self.asks: list[dict[str, Any]] = []
        self.asked = threading.Event()
        self.closed = threading.Event()
        self.release = threading.Event()


class FakeHandler(BaseHTTPRequestHandler):
    server: FakeConsole

    def log_message(self, *_args: Any) -> None:
        pass

    def do_POST(self) -> None:  # noqa: N802
        self.rfile.read(int(self.headers.get("Content-Length", "0")))
        self.server.asks.append({"path": self.path, "host": self.headers.get("Host"),
                                 "origin": self.headers.get("Origin"),
                                 "token": self.headers.get_all(owner_route.OWNER_TOKEN_HEADER)})
        self.server.asked.set()
        if self.server.hang:
            self.connection.settimeout(0.1)
            while not self.server.release.is_set():
                try:
                    if self.connection.recv(1) == b"":
                        self.server.closed.set()
                        return
                except TimeoutError:
                    continue
                except OSError:
                    self.server.closed.set()
                    return
            return
        body = json.dumps({"answer": "ok", "files": []}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


class RouteCase(ChatCase):
    tail_hangs = False

    def serve(self, fake: FakeConsole) -> FakeConsole:
        threading.Thread(target=fake.serve_forever, daemon=True).start()
        self.addCleanup(fake.server_close)
        self.addCleanup(fake.shutdown)
        self.addCleanup(fake.release.set)
        return fake

    def setUp(self) -> None:
        patcher = mock.patch.object(owner_route, "check_tailnet_host", lambda host: host)
        patcher.start()
        self.addCleanup(patcher.stop)
        self.loop = self.serve(FakeConsole())
        self.tail = self.serve(FakeConsole(hang=self.tail_hangs))
        self.backend = console_backend.ConsoleBackend(port=self.loop.server_address[1])
        super().setUp()
        self.token_file = Path(self.tmp.name) / "owner-token"
        self.token_file.write_text(TOKEN + "\n")
        os.chmod(self.token_file, 0o600)
        self.srv.owner_route = owner_route.OwnerRoute(self.token_file, ("127.0.0.1", self.tail.server_address[1]))

    def stream_with(self, turn_id: str, tokens: list[str]) -> list[tuple[str, dict]]:
        """Stream ``turn_id`` sending each of ``tokens`` as an owner token header."""
        conn = http.client.HTTPConnection("127.0.0.1", self.srv.server_address[1], timeout=10)
        try:
            conn.putrequest("GET", f"/api/assistants/uat/chat/stream/{turn_id}")
            for token in tokens:
                conn.putheader(owner_route.OWNER_TOKEN_HEADER, token)
            conn.endheaders()
            return parse_sse(conn.getresponse().read().decode())
        finally:
            conn.close()


class RoutingTests(RouteCase):
    def ask_with(self, tokens: list[str]) -> list[tuple[str, dict]]:
        return self.stream_with(self.turn("uat", "send the mail")["turn_id"], tokens)

    def test_a_valid_token_goes_to_the_tailnet_console_with_the_token(self) -> None:
        events = self.ask_with([TOKEN])
        self.assertIn("chunk", [e[0] for e in events], events)
        self.assertEqual(self.loop.asks, [])
        self.assertEqual(len(self.tail.asks), 1)
        port = self.tail.server_address[1]
        ask = self.tail.asks[0]
        self.assertEqual((ask["host"], ask["origin"], ask["token"]),
                         (f"127.0.0.1:{port}", f"http://127.0.0.1:{port}", [TOKEN]))
        self.assertTrue(ask["path"].endswith("/uat/ask"), ask)

    def test_every_other_ask_stays_on_loopback_without_a_token(self) -> None:
        cases = {"no token": [], "wrong token": ["f" * 64], "short token": [TOKEN[:-1]],
                 "repeated header": [TOKEN, TOKEN]}
        for name, tokens in cases.items():
            self.ask_with(tokens)
            self.assertEqual(self.tail.asks, [], name)
            self.assertIsNone(self.loop.asks[-1]["token"], name)
        self.assertEqual(len(self.loop.asks), len(cases))

    def test_an_unusable_token_file_keeps_the_ask_on_loopback(self) -> None:
        os.chmod(self.token_file, 0o644)
        self.ask_with([TOKEN])
        self.token_file.unlink()
        self.ask_with([TOKEN])
        self.assertEqual(self.tail.asks, [])
        self.assertEqual(len(self.loop.asks), 2)

    def test_no_tailnet_ip_keeps_the_owner_ask_on_loopback(self) -> None:
        self.srv.owner_route = owner_route.OwnerRoute(self.token_file, None, detect=lambda: None)
        self.ask_with([TOKEN])
        self.assertEqual(self.tail.asks, [])
        self.assertEqual(len(self.loop.asks), 1)

    def test_the_default_route_has_no_token_file(self) -> None:
        self.srv.owner_route = owner_route.OwnerRoute(None)
        self.ask_with([TOKEN])
        self.assertEqual(self.tail.asks, [])
        self.assertEqual(len(self.loop.asks), 1)


class TailnetCancelTests(RouteCase):
    tail_hangs = True

    def test_cancel_closes_the_owner_ask_on_the_tailnet_console(self) -> None:
        turn_id = self.turn("uat", "a long question")["turn_id"]
        reader = threading.Thread(target=self.stream_with, args=(turn_id, [TOKEN]), daemon=True)
        reader.start()
        self.assertTrue(self.tail.asked.wait(WAIT), "the tailnet console never got the ask")
        status, body = self.call(f"/api/assistants/uat/chat/cancel/{turn_id}", {})
        self.assertEqual(status, 200, body)
        self.assertTrue(self.tail.closed.wait(WAIT), "the tailnet ask stayed open after the cancel")
        self.assertEqual(body["state"], "interrupted", body)
        reader.join(WAIT)
        self.assertEqual(self.loop.asks, [])


class RouteUnitTests(unittest.TestCase):
    def test_a_cancel_before_the_pick_reaches_the_chosen_backend(self) -> None:
        loop, tail = mock.Mock(), mock.Mock()
        route = owner_route.OwnerRoute(None)
        route.cancel("turn_1")
        headers = mock.Mock(get_all=lambda _name: [])
        self.assertIs(route.pick(headers, loop, "turn_1"), loop)
        loop.cancel.assert_called_once_with("turn_1")
        route.release("turn_1")
        route._tailnet = tail  # noqa: SLF001
        route.cancel("turn_2")
        route.release("turn_2")  # a stream that never picked forgets the pending cancel
        route.pick(headers, loop, "turn_2")
        self.assertEqual(loop.cancel.call_count, 1)


class TailnetHostTests(unittest.TestCase):
    def test_only_a_tailnet_ipv4_and_a_token_file_make_an_owner_backend(self) -> None:
        self.assertEqual(owner_route.check_tailnet_host(TAIL_IP), TAIL_IP)
        for bad in ("127.0.0.1", "10.0.0.1", "100.128.0.1", "example.invalid", "::1"):
            with self.assertRaises(ValueError, msg=bad):
                owner_route.check_tailnet_host(bad)
        with self.assertRaises(console_backend.BackendError):
            console_backend.ConsoleBackend(7788, tailnet_host=TAIL_IP)
        with self.assertRaises(console_backend.BackendError):
            console_backend.ConsoleBackend(7788, owner_token_file=Path("/nonexistent"))
        backend = console_backend.ConsoleBackend(7788, tailnet_host=TAIL_IP, owner_token_file=Path("/x"))
        self.assertEqual(backend.origin, f"http://{TAIL_IP}:7788")
        self.assertEqual(owner_route.parse_owner_console(f"{TAIL_IP}:7788"), (TAIL_IP, 7788))
        self.assertIsNone(owner_route.parse_owner_console("auto"))
        for bad in ("127.0.0.1:7788", TAIL_IP, f"{TAIL_IP}:0"):
            with self.assertRaises(ValueError, msg=bad):
                owner_route.parse_owner_console(bad)

    def test_an_owner_backend_with_no_usable_token_sends_nothing(self) -> None:
        backend = console_backend.ConsoleBackend(7788, tailnet_host=TAIL_IP, owner_token_file=Path("/nonexistent"))
        with self.assertRaisesRegex(console_backend.BackendError, "owner token unavailable"):
            backend.ask("q")


if __name__ == "__main__":
    unittest.main()
