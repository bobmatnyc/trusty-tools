"""The phone gateway forwards signed writes as the owner, and only those (#14306).

Why: ta-chat refuses a POST that carries no owner token, and the token must not
open any route that belongs to the Mac verifier alone.
What: a paired phone on a live MobileServer. Most tests forward to a fake chat
server that records each request; ``RealChatService`` forwards to the prototype
chat server with its real owner check.
Run: ``python3 -B -m unittest -v test_phone_owner`` from this directory.
"""

import base64
from contextlib import closing
import http.client
import io
import json
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest import mock

import gateway
import test_mobile_gateway as harness

TOKEN = harness.OWNER_TOKEN
CHAT = Path(__file__).resolve().parents[2] / "crates/trusty-assistants/prototype/chat"
BASE = "/api/assistants/demo"
THREAD = BASE + "/threads/thr_0123456789abcdef"
TURN = "turn_0123456789abcdef"
STREAM = f"{BASE}/chat/stream/{TURN}"
WRITES = [
    ("POST", BASE + "/chat/turn"),
    ("POST", f"{BASE}/chat/cancel/{TURN}"),
    ("GET", STREAM),
    ("POST", BASE + "/threads"),
    ("POST", THREAD + "/name"),
    ("POST", THREAD + "/project"),
    ("POST", THREAD + "/delete"),
    ("POST", THREAD + "/feedback"),
    ("POST", BASE + "/chat/attach/bm90ZS50eHQ"),
    ("POST", f"{BASE}/chat/turn/{TURN}/bedrock-result"),
]


class Recording(harness.Upstream):
    """Fake ta-chat: records each request's method, path and owner headers."""

    seen = []

    def reply(self):
        self.rfile.read(int(self.headers.get("Content-Length", "0")))
        Recording.seen.append((self.command, self.path, self.headers.get_all(gateway.OWNER_TOKEN_HEADER)))
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", "2")
        self.end_headers()
        self.wfile.write(b"{}")

    do_GET = do_POST = do_PUT = do_PATCH = do_DELETE = reply


class PhoneCase(harness.GatewayHarness):
    def setUp(self):
        Recording.seen = []
        patcher = mock.patch.object(harness, "Upstream", Recording)
        patcher.start()
        self.addCleanup(patcher.stop)
        super().setUp()
        self.enroll()
        self.session = self.unlock()

    def send(self, method, path, body=b"", headers=None):
        """One request; returns the status and everything the phone received, as text."""
        with closing(http.client.HTTPConnection(*self.server.server_address, timeout=10)) as conn:
            conn.request(method, path, body or None, headers or {})
            reply = conn.getresponse()
            return reply.status, f"{reply.reason}\n{reply.getheaders()}\n" + reply.read().decode("utf-8", "replace")

    def signed(self, method, path, body=None, extra=None):
        if body is None:
            body = b"" if method in ("GET", "HEAD") else b"{}"
        return self.send(method, path, body, {**self.headers(self.session, path, method, body), **(extra or {})})


class ForwardTests(PhoneCase):
    def test_signed_writes_and_the_turn_stream_carry_the_owner_token(self):
        for method, path in WRITES:
            with self.subTest(method=method, path=path):
                Recording.seen.clear()
                status, received = self.signed(method, path, extra={gateway.OWNER_TOKEN_HEADER: "untrusted"})
                self.assertEqual((status, len(Recording.seen)), (200, 1))
                self.assertTrue(Recording.seen[0][2] == [TOKEN], "exactly the file's token is sent")
                self.assertNotIn(TOKEN, received)

    def test_reads_carry_no_owner_token(self):
        for path in ("/api/assistants", "/api/threads", THREAD, BASE + "/projects", STREAM + "x"):
            with self.subTest(path=path):
                Recording.seen.clear()
                self.assertEqual(self.signed("GET", path, extra={gateway.OWNER_TOKEN_HEADER: "untrusted"})[0], 200)
                self.assertEqual([owner for _, _, owner in Recording.seen], [None])

    def test_an_unavailable_chat_service_reveals_no_token(self):
        with gateway.ThreadingHTTPServer(("127.0.0.1", 0), Recording) as unused:
            port = unused.server_port
        with mock.patch.object(self.server.RequestHandlerClass, "upstream_port", port), \
                mock.patch("sys.stderr", io.StringIO()) as errors:
            status, received = self.signed("POST", BASE + "/chat/turn")
        self.assertEqual(status, 502)
        self.assertNotIn(TOKEN, received + errors.getvalue())


ADMIN = [
    "/api/usage", "/pairing",
    *("/api/paired-devices/" + operation for operation in ("status", "invite", "approve", "revoke", "workspace")),
    *("/api/console/assistants/" + leaf for leaf in (
        "settings/profile", "settings/projects", "writer/project", "writer/search-indexes",
        "writer/skills", "writer/sign-ins")),
    # ta-chat's own routes that the phone reaches only through a signed operation, or not at all.
    "/api/docs/roots", "/api/docs/block", "/api/chat/turn", "/api/briefs",
]


def spellings(path):
    """``path`` and the ways a client may disguise it."""
    leaf = path.removeprefix("/api/").lstrip("/")
    return [
        path, "/" + path, path.replace("/", "//"), path + "/", path + "?x=1", path + ";x", path + "%00",
        "/api%2F" + leaf, path.replace("/", "%2F"), "/api/" + leaf.replace("/", "%2f") + "%2f",
        "/api/./" + leaf, "/api/assistants/../" + leaf, "/api/assistants/demo/../../" + leaf,
        "/api/assistants/%2e%2e/" + leaf, "/api/assistants/..%2F" + leaf, "/api/assistants//" + leaf,
        "/api/assistants/demo/threads/../../../" + leaf, "/api\\" + leaf, "/API/" + leaf,
        "http://127.0.0.1" + path,
    ]


class AdminTests(PhoneCase):
    def test_every_admin_route_is_refused_while_the_token_is_in_use(self):
        self.store.set_workspace(self.store.devices()[0]["id"], True)
        self.assertEqual(self.signed("POST", BASE + "/chat/turn")[0], 200)
        self.assertTrue(Recording.seen[0][2] == [TOKEN], "the owner token is in use")
        self.assertFalse(getattr(self.server, "owner_admin", False))
        Recording.seen.clear()
        with mock.patch("gateway.administer_device") as administer, \
                mock.patch("gateway.local_console_port") as console:
            for admin in ADMIN:
                for path in spellings(admin):
                    for method in ("GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"):
                        with self.subTest(method=method, path=path):
                            refused = 404 if method in ("GET", "POST", "PUT", "PATCH") else 501
                            self.assertEqual(self.signed(method, path, b"")[0], refused)
        self.assertEqual(Recording.seen, [])
        administer.assert_not_called()
        console.assert_not_called()

    def test_dot_segments_inside_allowed_routes_are_never_forwarded(self):
        for method, path in (("POST", "/api/assistants/../threads"), ("POST", "/api/assistants/../chat/turn"),
                             ("GET", "/api/assistants/../projects"), ("GET", BASE + "/threads/.."),
                             ("GET", "/api/assistants/./threads/."), ("GET", BASE + "/chat/stream/..")):
            with self.subTest(method=method, path=path):
                self.assertEqual(self.signed(method, path, b"")[0], 404)
        self.assertEqual(Recording.seen, [])


class RefusedRequestTests(PhoneCase):
    def test_no_valid_session_or_signature_forwards_nothing(self):
        for method, path in WRITES:
            body = b"" if method == "GET" else b"{}"
            good = self.headers(self.session, path, method, body)
            cases = {
                "no headers": {},
                "owner header only": {gateway.OWNER_TOKEN_HEADER: TOKEN},
                "no signature": {k: v for k, v in good.items() if k != "X-TA-Signature"},
                "unknown session": {**good, "X-TA-Session": "0" * 64},
                "malformed session": {**good, "X-TA-Session": "x"},
                "signature of another path": {**good, "X-TA-Signature": self.headers(
                    self.session, "/api/threads", method, body)["X-TA-Signature"]},
                "signature of another body": self.headers(self.session, path, method, b"other"),
            }
            for name, headers in cases.items():
                with self.subTest(method=method, path=path, case=name):
                    self.assertEqual(self.send(method, path, body, headers)[0], 401)
        self.assertEqual(Recording.seen, [])

    def test_a_replayed_or_revoked_request_forwards_nothing_more(self):
        path = BASE + "/chat/turn"
        headers = self.headers(self.session, path, "POST", b"{}")
        self.assertEqual(self.send("POST", path, b"{}", headers)[0], 200)
        self.assertEqual(self.send("POST", path, b"{}", headers)[0], 409)
        self.assertTrue(self.store.revoke(self.store.devices()[0]["id"]))
        self.assertEqual(self.signed("POST", path)[0], 401)
        self.assertEqual(len(Recording.seen), 1)


class TokenFileTests(PhoneCase):
    def test_unusable_token_file_refuses_the_write(self):
        valid = self.owner_file.with_name("valid-token")
        valid.write_text(TOKEN)
        valid.chmod(0o600)
        folder = self.owner_file.with_name("folder")
        folder.mkdir()
        cases = {
            "missing": lambda path: None,
            "group readable": lambda path: (path.write_text(TOKEN), path.chmod(0o640)),
            "world readable": lambda path: (path.write_text(TOKEN), path.chmod(0o604)),
            "symlink to a valid file": lambda path: path.symlink_to(valid),
            "symlink to a folder": lambda path: path.symlink_to(folder),
            "fifo": lambda path: os.mkfifo(path, 0o600),
            "empty": lambda path: (path.write_text(""), path.chmod(0o600)),
            "too short": lambda path: (path.write_text(TOKEN[:31]), path.chmod(0o600)),
            "wrong owner": lambda path: (path.write_text(TOKEN), path.chmod(0o600)),
        }
        if os.geteuid() != 0:  # root reads a mode 0 file, so this case needs a normal user
            cases["unreadable"] = lambda path: (path.write_text(TOKEN), path.chmod(0))
        uid = os.geteuid()
        for name, make in cases.items():
            self.owner_file.unlink(missing_ok=True)
            make(self.owner_file)
            # The real fstat uid is compared with a patched effective uid, so no root is needed.
            with mock.patch("gateway.os.geteuid", return_value=uid + (name == "wrong owner")), \
                    mock.patch("sys.stderr", io.StringIO()) as errors:
                for method, path in WRITES:
                    with self.subTest(case=name, method=method, path=path):
                        status, received = self.signed(method, path)
                        self.assertEqual(status, 503)
                        self.assertIn("Owner token unavailable", received)
                        self.assertNotIn(TOKEN, received)
            self.assertNotIn(TOKEN, errors.getvalue())
        self.assertEqual(Recording.seen, [])
        self.assertEqual(self.signed("GET", "/api/threads")[0], 200)  # a read needs no token


class RealChatService(PhoneCase):
    """The phone gateway in front of the prototype chat server and its real owner check."""

    assistant = "/api/assistants/mock-a"

    def setUp(self):
        super().setUp()
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        home = mock.patch.dict(os.environ, {"HOME": folder.name})
        home.start()
        self.addCleanup(home.stop)
        path = mock.patch.object(sys, "path", [*sys.path, str(CHAT)])
        path.start()
        self.addCleanup(path.stop)
        import owner_route
        import server
        quiet = mock.patch.object(server.ChatHandler, "log_message", lambda *_: None)
        quiet.start()
        self.addCleanup(quiet.stop)
        self.chat_file = Path(folder.name) / "owner-token"
        self.chat_file.write_text(TOKEN)
        self.chat_file.chmod(0o600)
        self.backend = server.make_server(port=0, delay=0.0, run_dir=Path(folder.name) / "state")
        self.backend.owner_route = owner_route.OwnerRoute(self.chat_file)
        self.serve(self.backend)
        self.launch()
        self.session = self.unlock()

    def call(self, method, path, fields=None, body=None):
        if body is None:
            body = b"" if method == "GET" else json.dumps(fields or {}).encode()
        status, received = self.signed(method, path, body)
        text = received.split("\n", 2)[2]
        return status, json.loads(text) if text.startswith("{") else text

    def turn(self, thread, **fields):
        fields = {"text": "hello", "thread_id": thread, **fields}
        status, turn = self.call("POST", self.assistant + "/chat/turn", fields)
        self.assertEqual(status, 200, turn)
        return turn["turn_id"]

    def test_phone_writes_pass_the_owner_check_and_a_rating_is_stored(self):
        status, thread = self.call("POST", self.assistant + "/threads")
        self.assertEqual(status, 200, thread)
        path = f"{self.assistant}/threads/{thread['id']}"
        name = base64.urlsafe_b64encode(b"note.txt").decode().rstrip("=")
        status, attached = self.call("POST", f"{self.assistant}/chat/attach/{name}", body=b"file bytes")
        self.assertEqual((status, attached["name"]), (200, "note.txt"))

        turn = self.turn(thread["id"], attachments=[attached["id"]])
        status, events = self.call("GET", f"{self.assistant}/chat/stream/{turn}")
        self.assertEqual(status, 200)
        self.assertIn("event: done", events)

        rating = {"turn_id": turn, "feedback": "up"}
        self.assertEqual(self.call("POST", path + "/feedback", rating)[0], 200)
        self.assertEqual(self.call("GET", path)[1]["turns"][0]["feedback"], "up")

        self.assertEqual(self.call("POST", path + "/name", {"name": "Renamed"})[0], 200)
        stopped = self.turn(thread["id"])
        status, state = self.call("POST", f"{self.assistant}/chat/cancel/{stopped}")
        self.assertEqual((status, state["state"]), (200, "interrupted"))
        self.assertEqual(self.call("GET", path)[1]["name"], "Renamed")
        self.assertEqual(self.call("POST", path + "/delete")[0], 200)
        self.assertEqual(self.call("GET", path)[0], 404)

    def test_the_chat_service_refuses_a_token_that_is_not_its_own(self):
        self.chat_file.write_text("f" * 64)
        self.assertEqual(self.call("POST", self.assistant + "/threads"), (403, {"error": "owner_required"}))

    def test_a_missing_token_creates_nothing(self):
        self.owner_file.unlink()
        self.assertEqual(self.call("POST", self.assistant + "/threads")[0], 503)
        self.assertEqual(self.call("GET", "/api/threads")[1]["threads"], [])


if __name__ == "__main__":
    unittest.main()
