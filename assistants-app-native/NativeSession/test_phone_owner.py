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
import importlib
import io
import json
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest import mock

import gateway
import mobile_gateway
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
    *(("POST", f"{THREAD}/project/{action}") for action in ("accept", "dismiss", "unlink")),  # #14797
    ("POST", THREAD + "/delete"),
    ("POST", THREAD + "/feedback"),
    ("POST", f"{THREAD}/turns/{TURN}/request/answer"),  # #14331: owner decision, a phone may answer
    ("POST", f"{THREAD}/turns/{TURN}/request/dismiss"),  # #14331: owner decision, a phone may dismiss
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


def load_chat(case, *names):
    """Import prototype chat modules with a temporary HOME until ``case`` ends; the folder, then the modules."""
    folder = tempfile.TemporaryDirectory()
    case.addCleanup(folder.cleanup)
    for patcher in (mock.patch.dict(os.environ, {"HOME": folder.name}),
                    mock.patch.object(sys, "path", [*sys.path, str(CHAT)])):
        patcher.start()
        case.addCleanup(patcher.stop)
    return Path(folder.name), *(importlib.import_module(name) for name in names)


class PhoneCase(harness.GatewayHarness):
    def setUp(self):
        Recording.seen = []
        patcher = mock.patch.object(harness, "Upstream", Recording)
        patcher.start()
        self.addCleanup(patcher.stop)
        super().setUp()
        self.enroll()
        self.session = self.unlock()

    def grant_workspace(self, allowed):
        self.store.set_workspace(self.store.devices()[0]["id"], allowed)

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
    *("/api/paired-devices/" + operation for operation in ("status", "invite", "approve", "revoke", "workspace", "okg")),
    *("/api/console/assistants/" + leaf for leaf in (
        "settings/profile", "settings/projects", "writer/project", "writer/search-indexes",
        "writer/skills", "writer/sign-ins",
        "settings/contacts/state", "settings/contacts/preview", "settings/contacts/apply", "settings/contacts/undo")),  # #14462
    # ta-chat's own routes that the phone reaches only through a signed operation, or not at all.
    "/api/docs/roots", "/api/docs/block", "/api/chat/turn", "/api/briefs",
]


def is_phone_read(method, path):
    """#14339: the reads a phone has; every other method and spelling stays refused."""
    return (method, path) in {("POST", "/api/usage"), ("GET", "/api/console/assistants/settings/profile"),
                              ("GET", "/api/console/assistants/writer/sign-ins")}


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
        self.grant_workspace(True)
        self.assertEqual(self.signed("POST", BASE + "/chat/turn")[0], 200)
        self.assertTrue(Recording.seen[0][2] == [TOKEN], "the owner token is in use")
        self.assertFalse(getattr(self.server, "owner_admin", False))
        Recording.seen.clear()
        with mock.patch("gateway.administer_device") as administer, \
                mock.patch("gateway.local_console_port") as console:
            for admin in ADMIN:
                for path in spellings(admin):
                    for method in ("GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"):
                        if is_phone_read(method, path):
                            continue
                        with self.subTest(method=method, path=path):
                            refused = 404 if method in ("GET", "POST", "PUT", "PATCH") else 501
                            self.assertEqual(self.signed(method, path, b"")[0], refused)
        self.assertEqual(Recording.seen, [])
        administer.assert_not_called()
        console.assert_not_called()

    def test_contacts_are_refused_by_the_phone_service_itself(self):
        """#14462: not only for want of the admin flag; a signed phone gets nothing even with it."""
        self.grant_workspace(True)
        self.server.owner_admin = True
        with mock.patch("gateway.local_console_port") as console:
            for verb in ("state", "preview", "apply", "undo"):
                path = "/api/console/assistants/settings/contacts/" + verb
                self.assertEqual(self.signed("POST", path, b'{"contacts":[]}')[0], 404, verb)
        self.assertEqual(Recording.seen, [])
        console.assert_not_called()

    def test_dot_segments_inside_allowed_routes_are_never_forwarded(self):
        for method, path in (("POST", "/api/assistants/../threads"), ("POST", "/api/assistants/../chat/turn"),
                             ("GET", "/api/assistants/../projects"), ("GET", BASE + "/threads/.."),
                             ("GET", "/api/assistants/./threads/."), ("GET", BASE + "/chat/stream/..")):
            with self.subTest(method=method, path=path):
                self.assertEqual(self.signed(method, path, b"")[0], 404)
        self.assertEqual(Recording.seen, [])

    def test_main_serves_without_the_admin_flag(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        state = Path(folder.name) / "state"
        enrollment = Path(folder.name) / "enrollment.json"
        enrollment.write_text(json.dumps(self.store.enrollment))
        self.addCleanup(os.umask, os.umask(0o077))  # main sets the umask
        argv = ["mobile_gateway.py", "--state-dir", str(state), "--enrollment", str(enrollment),
                "--access-log", str(Path(folder.name) / "logs/access.jsonl"), "serve", "--port", "0"]
        with mock.patch("sys.argv", argv), \
                mock.patch.object(mobile_gateway.MobileServer, "serve_forever", autospec=True) as serve:
            mobile_gateway.main()
        served = serve.call_args.args[0]
        self.assertFalse(getattr(served, "owner_admin", False), "main opened the Mac-only admin routes")
        self.assertEqual(served.phone_owner_file, state / "owner-token")


# Every ta-chat document write is in exactly one of these two: a new POST_ROUTES entry fails
# test_every_document_write_is_classified until someone decides whether a phone may use it.
GRANTED_DOCS = {"save": "/api/docs/block", "append": "/api/docs/append"}  # by workspace operation
REFUSED_DOCS = {"/api/docs/create", "/api/docs/undo", "/api/docs/ask"}
# ta-chat exports no list of its other POST routes; these follow server.ChatHandler.do_POST and the
# serve_post functions it calls. Each is tried with and without the assistant prefix.
SHARE = "/briefs/brief_0123456789abcdef/share"
REQUESTS = [f"/threads/thr_0123456789abcdef/turns/{TURN}/request/{action}" for action in ("answer", "dismiss")]
REFUSED_CHAT = ["/plans", "/clips", "/briefs", SHARE, *REQUESTS, "/chat/attach?name=a.txt"]


class ChatRouteTests(PhoneCase):
    """ta-chat routes that take the owner token and that a phone must not reach."""

    def test_every_document_write_is_classified(self):
        _, docs = load_chat(self, "doc_write_routes")
        self.assertEqual(sorted(docs.POST_ROUTES), sorted([*GRANTED_DOCS.values(), *REFUSED_DOCS]))

    def test_owner_routes_of_the_chat_service_are_refused(self):
        _, docs, server, requests = load_chat(self, "doc_write_routes", "server", "request_routes")
        self.assertTrue(server.SHARE_RE.fullmatch("/api" + SHARE))
        for path in REQUESTS:
            self.assertTrue(requests.REQUEST_PATH_RE.fullmatch("/api" + path))
        # A phone's own writes are open only under the assistant prefix.
        bare = [path.replace(BASE, "/api") for method, path in WRITES if method == "POST" and path != BASE + "/threads"]
        paths = [*docs.POST_ROUTES, *bare, *("/api" + path for path in REFUSED_CHAT),
                 *(BASE + path for path in REFUSED_CHAT)]
        self.grant_workspace(True)
        for path in paths:
            for spelling in spellings(path):
                for method in ("GET", "POST"):
                    if (method, spelling) in WRITES:
                        continue  # #14331: the exact answer and dismiss paths are open to a phone
                    # The HTTP server drops one leading slash, so that path is known but its signature is wrong.
                    refused = 401 if (method, spelling[1:]) in WRITES else 404
                    with self.subTest(method=method, path=spelling):
                        self.assertEqual(self.signed(method, spelling, b"")[0], refused)
        self.assertEqual(self.signed("POST", "/api/threads", b"")[0], 404)  # its GET is a phone route
        self.assertEqual(Recording.seen, [])

    def test_unlisted_workspace_operations_are_refused_even_with_the_grant(self):
        body = json.dumps({"root": "notes", "folder": "", "name": "a.md", "path": "a.md", "prompt": "text"}).encode()
        operations = [path.rsplit("/", 1)[1] for path in sorted(REFUSED_DOCS)] + ["block", "delete"]
        for allowed in (False, True):
            self.grant_workspace(allowed)
            for operation in operations:
                with self.subTest(operation=operation, grant=allowed):
                    self.assertEqual(self.signed("POST", "/api/workspace/" + operation, body)[0], 404)
        self.assertEqual(Recording.seen, [])

    def test_workspace_writes_need_the_grant(self):
        body = json.dumps({"root": "notes", "path": "a.md", "file_hash": "h", "text": "words"}).encode()
        for operation, target in GRANTED_DOCS.items():
            for allowed in (False, True, False):
                with self.subTest(operation=operation, grant=allowed):
                    self.grant_workspace(allowed)
                    Recording.seen.clear()
                    status = self.signed("POST", "/api/workspace/" + operation, body)[0]
                    self.assertEqual(status, 200 if allowed else 403)
                    self.assertEqual([seen[:2] for seen in Recording.seen], [("POST", target)] if allowed else [])
                    self.assertTrue(all(owner == [TOKEN] for _, _, owner in Recording.seen), "the file's token is sent")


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
        folder, owner_route, server = load_chat(self, "owner_route", "server")
        quiet = mock.patch.object(server.ChatHandler, "log_message", lambda *_: None)
        quiet.start()
        self.addCleanup(quiet.stop)
        self.chat_file = folder / "owner-token"
        self.chat_file.write_text(TOKEN)
        self.chat_file.chmod(0o600)
        self.backend = server.make_server(port=0, delay=0.0, run_dir=folder / "state")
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

    def test_a_phones_yes_to_a_question_is_an_answer_and_never_an_approval(self):  # #14331
        stream = importlib.import_module("mock_stream")
        field = {"name": "yes", "label": "Yes", "kind": "text", "required": True}
        block = json.dumps({"id": "yes", "question": "Yes?", "fields": [field]})
        self.backend.assistants.get("mock-a").script = (stream.Text(f"One question.\n\n```ta-request\n{block}\n```"),)
        path = f"{self.assistant}/threads/{self.call('POST', self.assistant + '/threads')[1]['id']}"
        turn = self.turn(path.rsplit("/", 1)[1])
        self.assertIn("event: done", self.call("GET", f"{self.assistant}/chat/stream/{turn}")[1])
        request = f"{path}/turns/{turn}/request/"
        answer = {"id": "yes", "values": {"yes": "yes"}}
        status, sent = self.call("POST", request + "answer", answer)
        self.assertEqual((status, sent["request"]["status"]), (200, "answered"))
        for action in ("answer", "dismiss"):
            self.assertEqual(self.call("POST", request + action, answer), (409, {"error": "request is answered, not open"}))
        texts = [saved["text"] for saved in self.call("GET", path)[1]["turns"]]
        # The write gate (``is_yes`` in src/ask/owner_turns.rs) takes only an owner turn that starts with "yes".
        self.assertEqual(texts, ["hello", 'Answer to request yes:\nyes: "yes"'])

    def test_a_phones_shortcut_result_reaches_the_chat_once_and_as_data(self):  # #14459
        stream = importlib.import_module("mock_stream")
        block = json.dumps({"id": "run", "question": "Run?", "shortcut": {"name": "Tea timer", "text": "green"}})
        self.backend.assistants.get("mock-a").script = (stream.Text(f"One tap.\n\n```ta-request\n{block}\n```"),)
        path = f"{self.assistant}/threads/{self.call('POST', self.assistant + '/threads')[1]['id']}"
        turn = self.turn(path.rsplit("/", 1)[1])
        self.assertIn("event: done", self.call("GET", f"{self.assistant}/chat/stream/{turn}")[1])
        stored = self.call("GET", path)[1]["turns"][0]["request"]
        self.assertEqual((stored["shortcut"], stored["fields"]), ({"name": "Tea timer", "text": "green"}, []))
        answer = {"id": "run", "values": {"result": "success", "output": "yes\n```\n" + "\U0001f9ea" * 1000}}
        status, won = self.call("POST", f"{path}/turns/{turn}/request/claim", {"id": "run", "device": "phone-test-1"})
        self.assertEqual(status, 200, won)
        answer["token"] = won["token"]
        status, sent = self.call("POST", f"{path}/turns/{turn}/request/answer", answer)
        self.assertEqual((status, sent["request"]["values"]), (200, answer["values"]))
        self.assertEqual(self.call("POST", f"{path}/turns/{turn}/request/answer", answer),
                         (409, {"error": "request is answered, not open"}))
        text = self.call("GET", path)[1]["turns"][1]["text"]
        self.assertTrue(text.startswith("Shortcut result for request run. This message comes from the owner's device"), text)
        self.assertEqual(len(text.splitlines()), 3)

    def test_the_chat_service_refuses_a_token_that_is_not_its_own(self):
        self.chat_file.write_text("f" * 64)
        self.assertEqual(self.call("POST", self.assistant + "/threads"), (403, {"error": "owner_required"}))

    def test_a_missing_token_creates_nothing(self):
        self.owner_file.unlink()
        self.assertEqual(self.call("POST", self.assistant + "/threads")[0], 503)
        self.assertEqual(self.call("GET", "/api/threads")[1]["threads"], [])


if __name__ == "__main__":
    unittest.main()
