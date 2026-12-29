"""The owner token goes only to our own ta-chat, whoever holds the port (#14093).

What: real listener processes on their own ports. A stand-in records every byte
it receives; the same recorder at ta-chat's script path, and the prototype chat
server itself, are the good servers. No assertion message prints the token.
Run: ``python3 -B -m unittest -v test_upstream_peer`` from this directory.
"""

from contextlib import closing
import http.client
from http.server import ThreadingHTTPServer
import io
import json
import os
from pathlib import Path
import re
import socket
import subprocess
import sys
import tempfile
import threading
from types import SimpleNamespace
import unittest
from unittest import mock
import uuid

from cryptography.hazmat.primitives.asymmetric import ec

import gateway
import test_gateway
import test_mobile_gateway as harness
import upstream_peer

TRUSTED = upstream_peer.trusted  # the harness replaces it for every other test
Client = http.client.HTTPConnection
TOKEN = harness.OWNER_TOKEN
SERVER = Path(__file__).resolve().parents[2] / "crates/trusty-assistants/prototype/chat/server.py"
TURN = "/api/assistants/demo/chat/turn"
STREAM = "/api/assistants/demo/chat/stream/turn_0123456789abcdef"
RECORDER = """
import json, sys
from http.server import BaseHTTPRequestHandler, HTTPServer
class Record(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass
    def reply(self):
        body = self.rfile.read(int(self.headers.get("Content-Length", "0"))).decode()
        with open(sys.argv[1], "a") as out:
            out.write(json.dumps([self.client_address[1], self.requestline + str(self.headers) + body]) + "\\n")
        self.send_response(200)
        self.send_header("Content-Length", "2")
        self.end_headers()
        self.wfile.write(b"{}")
    do_GET = do_POST = reply
server = HTTPServer(("127.0.0.1", 0), Record)
print(server.server_port, flush=True)
server.serve_forever()
"""


class PeerCase(unittest.TestCase):
    def setUp(self):
        super().setUp()
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.tmp = Path(folder.name).resolve()
        self.record = self.tmp / "record.jsonl"
        self.errors = io.StringIO()
        for patcher in (mock.patch.object(upstream_peer, "trusted", TRUSTED), mock.patch.object(upstream_peer, "_last_pid", None),
                        mock.patch("sys.stderr", self.errors)):
            patcher.start()
            self.addCleanup(patcher.stop)

    def spawn(self, *command):
        """Start one listener; the port it prints first."""
        process = subprocess.Popen([sys.executable, "-B", *map(str, command)], stdout=subprocess.PIPE, text=True,
                                   env={"HOME": str(self.tmp), "PATH": "/usr/bin:/bin"})
        self.addCleanup(process.stdout.close)
        self.addCleanup(process.wait, 10)
        self.addCleanup(process.kill)
        return int(re.search(r"\d{4,5}", process.stdout.readline())[0])

    def recorder(self, *folders):
        script = self.tmp.joinpath(*folders, "server.py")
        script.parent.mkdir(parents=True, exist_ok=True)
        script.write_text(RECORDER)
        return self.spawn(script, self.record)

    def stand_in(self):
        return self.recorder("other")

    def ta_chat(self):
        return self.recorder("src root", *upstream_peer.SCRIPT[:-1])

    def received(self):
        return [json.loads(line) for line in self.record.read_text().splitlines()] if self.record.exists() else []

    def assert_no_token(self, text):
        self.assertFalse(TOKEN in text, "the owner token leaked")


class PeerTests(PeerCase):
    def check(self, port):
        with closing(socket.create_connection(("127.0.0.1", port), timeout=5)) as sock:
            return upstream_peer.trusted(sock)

    def test_ta_chat_is_trusted_and_its_process_is_remembered(self):
        port = self.ta_chat()
        self.assertTrue(self.check(port))
        with mock.patch.object(upstream_peer, "_pids", side_effect=AssertionError("scanned again")), \
                mock.patch.object(upstream_peer, "HINT_WAIT", 5):
            self.assertTrue(self.check(port))
        self.assertEqual(self.errors.getvalue(), "")

    def test_a_restarted_ta_chat_is_found_again(self):
        self.assertTrue(self.check(self.ta_chat()))
        self.assertTrue(self.check(self.ta_chat()))

    def test_every_other_peer_and_every_failure_is_refused(self):
        good, bad = self.ta_chat(), self.stand_in()
        fail = {"side_effect": OSError(TOKEN)}  # a failure's own text must not reach the log
        other_user = SimpleNamespace(**{**vars(os), "geteuid": lambda: os.geteuid() + 1})
        cases = {
            "another program": (bad, "other_program", {}),
            "another user": (good, "no_process_of_this_user", {"os": {"new": other_user}}),
            "no arguments": (good, "check_failed", {"_arguments": fail}),
            "no process list": (good, "check_failed", {"_pids": fail}),
            "a changed kernel structure": (good, "no_process_of_this_user", {"SOCKET_FDINFO_SIZE": {"new": 800}}),
        }
        for name, (port, reason, changes) in cases.items():
            with self.subTest(case=name), mock.patch.object(upstream_peer, "WAIT", 0.3), \
                    mock.patch.object(upstream_peer, "_last_pid", None):
                self.errors.seek(0)
                self.errors.truncate()
                patchers = [mock.patch.object(upstream_peer, target, **how) for target, how in changes.items()]
                for patcher in patchers:
                    patcher.start()
                try:
                    self.assertFalse(self.check(port))
                finally:
                    for patcher in patchers:
                        patcher.stop()
                self.assertTrue(self.errors.getvalue() == f"owner token withheld: reason={reason}\n", name)

    def test_a_listener_that_never_accepts_is_refused(self):
        with closing(socket.create_server(("127.0.0.1", 0))) as listener, mock.patch.object(upstream_peer, "WAIT", 0.1):
            self.assertFalse(self.check(listener.getsockname()[1]))

    def test_only_the_script_argument_names_ta_chat(self):
        script = "/Users/x/Library/Application Support/trusty-assistants/src-root/crates/trusty-assistants/prototype/chat/server.py"
        for arguments, want in (
            (["python3", script, "--port", "1"], True), (["python3", "-B", script], True),
            (["python3", "/tmp/other.py", script], False), (["python3", "-c", "code", script], False),
            (["python3", "prototype/chat/server.py"], False), (["python3", script + "x"], False),
            ([script], False), ([], False),
        ):
            with self.subTest(arguments=arguments):
                self.assertEqual(upstream_peer._runs_ta_chat(arguments), want)

    def test_a_checked_connection_is_never_reopened(self):
        port = self.ta_chat()
        with closing(Client("127.0.0.1", port, timeout=5)) as upstream:
            self.assertTrue(gateway.Gateway.verified(None, upstream))
            upstream.close()
            with self.assertRaises(http.client.NotConnected):
                upstream.request("GET", "/", headers={gateway.OWNER_TOKEN_HEADER: TOKEN})
        self.assertEqual(self.received(), [])


class GatewayTests:
    """The same cases for both places that send the token; ``send`` makes one signed request."""

    refused = None

    def test_our_server_gets_the_token_on_the_checked_connection(self):
        self.use(self.ta_chat())
        checked = []

        def watch(sock):
            checked.append(sock.getsockname()[1])
            return TRUSTED(sock)

        with mock.patch.object(upstream_peer, "trusted", watch):
            for method, path in (("POST", TURN), ("GET", STREAM)):
                self.assertEqual(self.send(method, path), 200)
        received = self.received()
        self.assertEqual([port for port, _ in received], checked)
        self.assertEqual([text.count(TOKEN) for _, text in received], [1, 1])

    def test_a_stand_in_on_the_port_never_sees_the_token(self):
        self.use(self.stand_in())
        for method, path in (("POST", TURN), ("GET", STREAM)):
            self.assertEqual(self.send(method, path), self.refused)
        self.assert_refused("other_program")

    def test_a_failing_check_sends_no_token(self):
        self.use(self.ta_chat())
        with mock.patch.object(upstream_peer, "_refusal", side_effect=RuntimeError(TOKEN)):
            for method, path in (("POST", TURN), ("GET", STREAM)):
                self.assertEqual(self.send(method, path), self.refused)
        self.assert_refused("check_failed")

    def assert_refused(self, reason):
        received = self.received()
        self.assertEqual(len(received), 0 if self.refused == 503 else 2)
        for _, text in received:
            self.assert_no_token(text)
            self.assertFalse(gateway.OWNER_TOKEN_HEADER.lower() in text.lower(), "an owner header was sent")
        self.assert_no_token(self.errors.getvalue())
        self.assertEqual(self.errors.getvalue().count(f"reason={reason}\n"), 2)

    def test_the_prototype_chat_server_accepts_the_write(self):
        owner = self.tmp / "chat-token"
        owner.write_text(TOKEN)
        owner.chmod(0o600)
        self.use(self.spawn(SERVER, "--port", "0", "--run-dir", self.tmp / "state", "--owner-token-file", owner))
        self.assertEqual(self.send("POST", "/api/assistants/mock-a/threads"), 200)


class PhoneTests(GatewayTests, PeerCase, harness.GatewayHarness):
    refused = 503

    def setUp(self):
        super().setUp()
        # PeerCase runs the harness first, so the real check is back in place here.
        self.enroll()
        self.session = self.unlock()

    def use(self, port):
        self.server.RequestHandlerClass.upstream_port = port

    def send(self, method, path):
        body = b"{}" if method == "POST" else b""
        with closing(Client(*self.server.server_address, timeout=10)) as conn:
            conn.request(method, path, body or None, self.headers(self.session, path, method, body))
            reply = conn.getresponse()
            self.assert_no_token(reply.reason + str(reply.getheaders()) + reply.read().decode())
            return reply.status


class MacTests(GatewayTests, PeerCase):
    refused = 200  # forwarded, without the header

    headers = test_gateway.SessionRequests.headers
    request = test_gateway.SessionRequests.request

    def setUp(self):
        super().setUp()
        self.key = ec.generate_private_key(ec.SECP256R1())
        self.server = ThreadingHTTPServer(("127.0.0.1", 0), gateway.Gateway)
        self.server.key, self.server.challenge = self.key.public_key(), uuid.uuid4().hex
        self.server.used, self.server.nonce_lock = set(), threading.Lock()
        self.server.owner_admin = True
        self.server.mac_owner_file = self.tmp / "owner-token"
        self.server.mac_owner_file.write_text(TOKEN)
        self.server.mac_owner_file.chmod(0o600)
        threading.Thread(target=self.server.serve_forever, kwargs={"poll_interval": 0.04}, daemon=True).start()
        self.addCleanup(self.server.server_close)
        self.addCleanup(self.server.shutdown)

    def use(self, port):
        # The Mac's place names the live port itself; every connection goes to the test's port instead.
        patcher = mock.patch("gateway.http.client.HTTPConnection", lambda host, _port, timeout: Client(host, port, timeout=timeout))
        patcher.start()
        self.addCleanup(patcher.stop)

    def send(self, method, path):
        body = b"{}" if method == "POST" else b""
        return self.request(method, path, self.headers(method, path, body), body)


if __name__ == "__main__":
    unittest.main()
