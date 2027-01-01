"""Exercise native-session verification with test-only keys and a fake TA upstream."""
import base64
import hashlib
import http.client
import io
import json
import math
import os
import pwd
import tempfile
from pathlib import Path
from types import SimpleNamespace
import threading
import time
import unittest
import uuid
from unittest.mock import patch

from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec
from http.server import ThreadingHTTPServer

import gateway
from gateway import (CONTACTS_LIMIT, SIGN_IN_CAP, Gateway, administer_device, hold, local_console_port, sign_in_clocks,
                     within_cap, workspace_target)

Client = http.client.HTTPConnection


class SessionRequests(unittest.TestCase):
    def setUp(self):
        self.key = ec.generate_private_key(ec.SECP256R1())
        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Gateway)
        self.server.key = self.key.public_key()
        self.server.challenge = uuid.uuid4().hex
        self.server.used = set()
        self.server.nonce_lock = threading.Lock()
        thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        thread.start()
        self.addCleanup(self.server.server_close)
        self.addCleanup(self.server.shutdown)
        stub = patch("gateway.http.client.HTTPConnection")
        self.upstream = stub.start()
        self.addCleanup(stub.stop)
        peer = patch("upstream_peer.trusted", return_value=True)  # #14093: test_upstream_peer uses the real check
        peer.start()
        self.addCleanup(peer.stop)
        reply = self.upstream.return_value.getresponse.return_value
        reply.status = 200
        reply.getheader.return_value = "application/json"
        reply.read1.side_effect = [b"{}", b""]

    def headers(self, method, path, body=b""):
        nonce = str(uuid.uuid4())
        text = "\n".join(["ta-request-v1", self.server.challenge, nonce, method, path, hashlib.sha256(body).hexdigest()])
        signature = self.key.sign(text.encode(), ec.ECDSA(hashes.SHA256()))
        return {"X-TA-Nonce": nonce, "X-TA-Signature": base64.b64encode(signature).decode()}

    def request(self, method, path, headers, body=b""):
        conn = Client(*self.server.server_address, timeout=3)
        try:
            conn.request(method, path, body=body, headers=headers)
            response = conn.getresponse()
            response.read()
            return response.status
        finally:
            conn.close()

    def test_usage_requires_local_signed_owner(self):
        path = "/api/usage"
        body = b'{"zone":"America/New_York"}'
        self.assertEqual(self.request("POST", path, self.headers("POST", path, body), body), 404)
        self.server.owner_admin = True
        self.assertEqual(self.request("POST", path, self.headers("POST", path, body), body), 200)
        args = self.upstream.return_value.request.call_args
        self.assertEqual(args.args, ("GET", "/api/usage?zone=America%2FNew_York"))
        self.assertNotIn("X-TA-Owner-Token", args.kwargs["headers"])

    def test_signed_mac_delete_uses_only_local_owner_proof(self):
        path = "/api/assistants/demo/threads/thr_1234567890abcdef/delete"
        with tempfile.TemporaryDirectory() as temp:
            proof = Path(temp) / "test"
            proof.write_text("a" * 40)
            proof.chmod(0o600)
            self.server.mac_owner_file = proof
            for owner in (False, True):
                self.server.owner_admin = owner
                headers = self.headers("POST", path, b"{}")
                headers["X-TA-Owner-Token"] = "untrusted"
                self.upstream.return_value.getresponse.return_value.read1.side_effect = [b"{}", b""]
                self.assertEqual(self.request("POST", path, headers, b"{}"), 200)
                sent = self.upstream.return_value.request.call_args.kwargs["headers"]
                self.assertEqual(sent.get("X-TA-Owner-Token"), "a" * 40 if owner else None)

    def test_refused_owner_token_file_forwards_without_header(self):
        # See #12453: each refusal in owner_token() still forwards, with no owner header.
        path = "/api/assistants/demo/threads/thr_1234567890abcdef/delete"
        self.server.owner_admin = True
        # #14092: "missing" is never created; "symlink" and "foreign_uid" are set up below.
        cases = (("group_other_bits", b"a" * 40, 0o644), ("directory", None, 0o700),
                 ("31_bytes", b"a" * 31, 0o600), ("4097_bytes", b"a" * 4097, 0o600),
                 ("outside_33_126", b"a" * 20 + b"\x7f" + b"a" * 20, 0o600),
                 ("empty", b"", 0o600), ("missing", None, None), ("fifo", None, 0o600),
                 ("symlink", None, None), ("foreign_uid", b"a" * 40, 0o600))
        if os.geteuid() != 0:  # root reads a 0o000 file, so this arm needs a normal user
            cases += (("permission_error", b"a" * 40, 0o000),)
        with tempfile.TemporaryDirectory() as temp:
            valid = Path(temp) / "valid"
            valid.write_bytes(b"a" * 40)
            valid.chmod(0o600)
            for name, content, mode in cases:
                with self.subTest(case=name):
                    proof = Path(temp) / name
                    if name == "symlink":
                        proof.symlink_to(valid)
                    elif name == "fifo":
                        os.mkfifo(proof, mode)
                    elif content is None and mode is not None:
                        proof.mkdir()
                    elif content is not None:
                        proof.write_bytes(content)
                    if mode is not None and name != "fifo":
                        proof.chmod(mode)
                    self.server.mac_owner_file = proof
                    self.upstream.return_value.request.reset_mock()
                    self.upstream.return_value.getresponse.return_value.read1.side_effect = [b"{}", b""]
                    # Seam: the real fstat st_uid is compared with a patched effective uid (no root needed).
                    uid = valid.stat().st_uid + 1 if name == "foreign_uid" else os.geteuid()
                    with patch("gateway.os.geteuid", return_value=uid):
                        status = self.request("POST", path, self.headers("POST", path, b"{}"), b"{}")
                    self.assertEqual(status, 200)
                    sent = self.upstream.return_value.request.call_args.kwargs["headers"]
                    # A failure names the case only, never the header value.
                    self.assertFalse("X-TA-Owner-Token" in sent, f"{name}: an owner header was sent")

    def test_unsigned_post_with_valid_owner_file_is_refused(self):
        # See #12453: a valid token file never stands in for a signature.
        path = "/api/assistants/demo/threads/thr_1234567890abcdef/delete"
        self.server.owner_admin = True
        with tempfile.TemporaryDirectory() as temp:
            proof = Path(temp) / "owner-token"
            proof.write_text("a" * 40)
            proof.chmod(0o600)
            self.server.mac_owner_file = proof
            self.assertEqual(self.request("POST", path, {}, b"{}"), 401)
            self.upstream.assert_not_called()

    def test_signed_mac_stream_proof_stays_on_exact_chat_route(self):
        with tempfile.TemporaryDirectory() as temp:
            proof = Path(temp) / "test"
            proof.write_text("a" * 40)
            proof.chmod(0o600)
            self.server.mac_owner_file = proof
            stream = "/api/assistants/cto-assistant/chat/stream/turn_1234567890abcdef"
            for path, owner in [(stream, True), (stream, False), (stream + "x", True), ("/api/threads", True)]:
                self.server.owner_admin = owner
                headers = self.headers("GET", path)
                headers["X-TA-Owner-Token"] = "untrusted"
                self.upstream.return_value.getresponse.return_value.read1.side_effect = [b"{}", b""]
                self.assertEqual(self.request("GET", path, headers), 200)
                sent = self.upstream.return_value.request.call_args.kwargs["headers"]
                self.assertEqual(sent.get("X-TA-Owner-Token"), "a" * 40 if owner and path == stream else None)

    def test_valid_request_only_forwarded_once(self):
        path = "/api/assistants"
        headers = self.headers("GET", path)
        self.assertEqual(self.request("GET", path, headers), 200)
        self.assertEqual(self.request("GET", path, headers), 409)
        self.upstream.return_value.request.assert_called_once()

    def test_a_spoken_turn_body_and_the_features_list_pass_unchanged(self):
        # #14811: the gateway forwards both directions byte for byte.
        path = "/api/assistants/assistant/chat/turn"
        body = b'{"text": "yes",  "spoken": true}'
        self.assertEqual(self.request("POST", path, self.headers("POST", path, body), body), 200)
        self.assertEqual(self.upstream.return_value.request.call_args.kwargs["body"], body)
        listed = b'{"assistants":[{"id":"izzie","features":["spoken_turn_v1","later"]}]}'
        self.upstream.return_value.getresponse.return_value.read1.side_effect = [listed, b""]
        conn = Client(*self.server.server_address, timeout=3)
        self.addCleanup(conn.close)
        conn.request("GET", "/api/assistants", headers=self.headers("GET", "/api/assistants"))
        self.assertEqual(conn.getresponse().read(), listed)

    def test_config_methods_reach_only_the_verified_local_console(self):
        self.server.owner_admin = True
        with patch("gateway.local_console_port", return_value=12345):
            for method, tail, payload in (
                ("GET", "writer/project", b""), ("GET", "writer/search-indexes", b""),
                ("GET", "writer/skills", b""), ("GET", "writer/sign-ins", b""),
                ("GET", "settings/profile", b""), ("GET", "settings/projects", b""),
                ("POST", "settings/projects", b'{"id":"demo"}'),
                ("PATCH", "settings/projects", b'{"id":"demo","action":"link","assistant":"writer","revision":"v1"}'),
                ("PUT", "writer/project", b'{"project_dir":"/tmp/test"}'),
                ("PATCH", "settings/profile", b'{"name":"Test"}'),
            ):
                with self.subTest(method=method, tail=tail):
                    path = "/api/console/assistants/" + tail
                    headers = self.headers(method, path, payload)
                    if method != "GET":
                        headers["Origin"] = "http://127.0.0.1:12345"
                    self.upstream.return_value.getresponse.return_value.read1.side_effect = [b"{}", b""]
                    self.assertEqual(self.request(method, path, headers, payload), 200)
                    self.assertEqual(self.upstream.call_args.args, ("127.0.0.1", 12345))
                    sent = self.upstream.return_value.request.call_args
                    self.assertEqual(sent.args, (method, path))
                    self.assertEqual(sent.kwargs["body"], payload or None)
                    self.assertEqual(sent.kwargs["headers"].get("Origin"), "http://127.0.0.1:12345")

    def test_remote_grant_cannot_read_config_and_owner_writes_require_origin(self):
        path = "/api/console/assistants/settings/profile"
        payload = b'{"name":"Test"}'
        with patch("gateway.local_console_port", return_value=12345):
            self.assertEqual(self.request("GET", path, self.headers("GET", path)), 404)
            self.server.owner_admin = True
            self.assertEqual(self.request("GET", path, {}), 401)
            for origin in (None, "https://example.test", "http://127.0.0.1:12346"):
                headers = self.headers("PATCH", path, payload)
                if origin:
                    headers["Origin"] = origin
                self.assertEqual(self.request("PATCH", path, headers, payload), 403)
            self.assertEqual(self.request("PATCH", "/api/secrets/set", {}, payload), 404)
            self.assertEqual(self.request("POST", path, {}, payload), 404)
            self.upstream.assert_not_called()

    def test_contacts_reach_only_the_local_console_from_the_owner_on_this_mac(self):
        """#14462: a paired phone's grant, an unsigned call, another origin and other paths are refused."""
        base = "/api/console/assistants/settings/contacts/"
        body = b'{"contacts":[]}' + b" " * (CONTACTS_LIMIT - 15)
        origin = "http://127.0.0.1:12345"

        def call(path, content=body, method="POST", **more):
            headers = dict(self.headers(method, path, content), **{"Origin": origin, **more})
            return self.request(method, path, {k: v for k, v in headers.items() if v}, content)

        with patch("gateway.local_console_port", return_value=12345):
            for verb in ("state", "preview", "apply", "undo"):
                self.assertEqual(call(base + verb, b"{}"), 404, "not the owner's own session")
            self.server.owner_admin = True
            self.assertEqual(self.request("POST", base + "preview", {"Origin": origin}, b"{}"), 401)
            for other in (None, "https://example.test", "http://127.0.0.1:12346"):
                self.assertEqual(call(base + "apply", b"{}", Origin=other), 403)
            for tail in ("", "preview/", "delete", "apply/x", "../projects"):
                self.assertEqual(call(base + tail, b"{}"), 404, tail)
            for method in ("GET", "PUT", "PATCH"):
                self.assertEqual(call(base + "preview", b"", method), 404, method)
            self.upstream.assert_not_called()
            for verb in ("state", "preview", "apply", "undo"):
                self.upstream.return_value.getresponse.return_value.read1.side_effect = [b"{}", b""]
                self.assertEqual(call(base + verb), 200, "8 MiB")
                sent = self.upstream.return_value.request.call_args
                self.assertEqual((sent.args, sent.kwargs["body"]), (("POST", base + verb), body))
                self.assertEqual(sent.kwargs["headers"]["Origin"], origin)
                self.assertNotIn("X-TA-Owner-Token", sent.kwargs["headers"])
                self.assertEqual(self.upstream.call_args.args, ("127.0.0.1", 12345))

    def test_a_too_large_list_of_contacts_is_refused_unread(self):
        self.server.owner_admin = True
        for tail, length in (("settings/contacts/preview", CONTACTS_LIMIT + 1), ("settings/projects", 65537)):
            headers = {"Content-Length": str(length)}
            self.assertEqual(self.request("POST", "/api/console/assistants/" + tail, headers), 413, tail)
        self.upstream.assert_not_called()

    def test_contacts_from_another_address_are_refused(self):
        handler = Gateway.__new__(Gateway)
        handler.command = "POST"
        handler.path = "/api/console/assistants/settings/contacts/preview"
        handler.client_address = ("192.0.2.100", 1111)
        handler.server = self.server
        self.server.owner_admin = True
        with patch.object(handler, "send_error") as refused:
            handler.forward()
            refused.assert_called_once_with(404)

    def test_configuration_routes_exclude_remote_and_arbitrary_writes(self):
        for method, tail in [("GET", "settings/projects"), ("POST", "settings/projects"),
                             ("PATCH", "settings/projects"), ("PATCH", "writer/hooks"), ("GET", "writer/hooks"), ("GET", "writer/memory"),
                             ("POST", "writer/media/share"), ("PATCH", "writer/connectors")]:
            path = "/api/console/assistants/" + tail
            self.assertEqual(self.request(method, path, self.headers(method, path)), 404)
        self.server.owner_admin = True
        for tail in ["writer/hooks", "writer/memory", "writer/channels", "writer/connectors/new"]:
            path = "/api/console/assistants/" + tail
            self.assertEqual(self.request("PUT", path, self.headers("PUT", path)), 404)
        self.upstream.assert_not_called()

    def test_hooks_are_local_only(self):
        self.server.owner_admin = True
        path = "/api/console/assistants/writer/hooks"
        for method in ("GET", "PATCH"):
            self.assertEqual(self.request(method, path, self.headers(method, path)), 404)
        self.upstream.assert_not_called()

    def test_unavailable_settings_do_not_reach_console_even_for_owner(self):
        self.server.owner_admin = True
        for route in ("instructions", "instructions/suggest", "channels", "connectors",
                      "assistant-skills", "media/share"):
            path = "/api/console/assistants/writer/" + route
            for method in ("GET", "POST", "PUT", "PATCH"):
                with self.subTest(route=route, method=method):
                    self.assertEqual(self.request(method, path, self.headers(method, path)), 404)
        self.upstream.assert_not_called()

    def test_owner_reads_memory_list_and_one_drawer_from_the_console(self):
        # #14672: the two memory reads reach the verified local console unchanged, as GETs without a body.
        self.server.owner_admin = True
        with patch("gateway.local_console_port", return_value=12345):
            for tail in ("writer/memory", "writer/memory/7b0c1f2e-0000-4000-8000-000000000001",
                         "writer/memory/7B0C1F2E-0000-4000-8000-00000000000A"):
                with self.subTest(tail=tail):
                    path = "/api/console/assistants/" + tail
                    self.upstream.return_value.getresponse.return_value.read1.side_effect = [b"{}", b""]
                    self.assertEqual(self.request("GET", path, self.headers("GET", path)), 200)
                    self.assertEqual(self.upstream.call_args.args, ("127.0.0.1", 12345))
                    sent = self.upstream.return_value.request.call_args
                    self.assertEqual(sent.args, ("GET", path))
                    self.assertIsNone(sent.kwargs["body"])
                    self.assertEqual(sent.kwargs["headers"].get("Origin"), "http://127.0.0.1:12345")
                    self.assertNotIn("X-TA-Owner-Token", sent.kwargs["headers"])

    def test_every_other_memory_verb_stays_denied(self):
        # #14672: no write, no other shape of drawer ID, no query and no nested path reaches the console.
        drawer = "7b0c1f2e-0000-4000-8000-000000000001"
        self.server.owner_admin = True
        with patch("gateway.local_console_port", return_value=12345):
            for tail in ("memory", "memory/" + drawer):
                path = "/api/console/assistants/writer/" + tail
                for method in ("POST", "PUT", "PATCH"):
                    with self.subTest(method=method, tail=tail):
                        headers = self.headers(method, path, b"{}")
                        headers["Origin"] = "http://127.0.0.1:12345"
                        self.assertEqual(self.request(method, path, headers, b"{}"), 404)
            for tail in ("writer/memory/", "writer/memory/" + drawer + "/content", "writer/memory/" + drawer + "/",
                         "writer/memory/not-a-drawer", "writer/memory/" + drawer[:-1], "writer/memory/" + drawer + "0",
                         "writer/memory/7b0c1f2e000040008000000000000001", "writer/memory?limit=1",
                         "writer/memory/search", "writer/memory/../project", "settings/memory", "writer/memories"):
                with self.subTest(tail=tail):
                    path = "/api/console/assistants/" + tail
                    self.assertEqual(self.request("GET", path, self.headers("GET", path)), 404)
        self.upstream.assert_not_called()

    def test_memory_reads_need_the_local_signed_owner(self):
        # #14672: like every console route, a session without the owner flag reads no memory.
        for tail in ("writer/memory", "writer/memory/7b0c1f2e-0000-4000-8000-000000000001"):
            path = "/api/console/assistants/" + tail
            self.assertEqual(self.request("GET", path, self.headers("GET", path)), 404)
        self.upstream.assert_not_called()

    def test_console_discovery_requires_advertised_ipv4_loopback(self):
        reply = self.upstream.return_value.getresponse.return_value
        for description in ("console http://localhost:7788/other", "console http://example.test:7788",
                            "console http://127.0.0.1:90000", "mock"):
            reply.read.return_value = json.dumps({"backend": description}).encode()
            with self.assertRaises(ValueError):
                local_console_port(47617)
        reply.read.return_value = b'{"backend":"console http://127.0.0.1:7788"}'
        self.assertEqual(local_console_port(47617), 7788)

    def test_progress_opt_in_reaches_stream_endpoint(self):
        path = "/api/assistants/assistant/chat/stream/turn_0123456789abcdef"
        headers = self.headers("GET", path)
        headers["X-TA-Progress"] = "1"
        self.assertEqual(self.request("GET", path, headers), 200)
        forwarded = self.upstream.return_value.request.call_args.kwargs["headers"]
        self.assertEqual(forwarded["X-TA-Progress"], "1")
        self.assertNotIn("X-TA-Signature", forwarded)

    def test_thread_actions_require_signed_target_and_payload(self):
        tid = "thr_0123456789abcdef"
        for method, tail, body in [("GET", "projects", b""), ("POST", f"threads/{tid}/project", b'{"project":"notes"}'),
                                   ("POST", f"threads/{tid}/feedback", b'{"turn_id":"turn_1","feedback":"up"}'),
                                   ("POST", f"threads/{tid}/delete", b"{}"),
                                   # #14797: the owner accepts, dismisses or removes a thread's project
                                   *(("POST", f"threads/{tid}/project/{action}", b"{}") for action in ("accept", "dismiss", "unlink"))]:
            path = "/api/assistants/assistant/" + tail
            self.upstream.return_value.getresponse.return_value.read1.side_effect = [b"{}", b""]
            self.assertEqual(self.request(method, path, {}, body), 401)
            self.assertEqual(self.request(method, path, self.headers(method, path, body), body), 200)

    def test_paths_near_a_project_action_stay_refused(self):
        # See #14797: only the three project actions are forwarded, spelled exactly.
        base = "/api/assistants/izzie/threads/thr_0123456789abcdef/project/"
        self.server.owner_admin = True
        for path in (base + "acceptx", base + "accept/x", base + "remove", base, base + "accept?x=1", base + "%61ccept",
                     base.replace("thr_0123456789abcdef", "..") + "accept"):
            with self.subTest(path=path):
                self.assertEqual(self.request("POST", path, self.headers("POST", path, b"{}"), b"{}"), 404)
        self.upstream.return_value.request.assert_not_called()

    def test_a_question_is_answered_or_dismissed_by_a_signed_post_only(self):
        # See #14331: the same signature, owner token and body cap as the other thread posts.
        turn = "/api/assistants/izzie/threads/thr_0123456789abcdef/turns/turn_0123456789abcdef/request/"
        with tempfile.TemporaryDirectory() as temp:
            proof = Path(temp) / "test"
            proof.write_text("a" * 40)
            proof.chmod(0o600)
            self.server.mac_owner_file = proof
            # See #14459: a shortcut's result, at its largest, passes unchanged through the same rule.
            result = '{"id":"run","values":{"result":"unknown","output":"%s"}}' % ("\U0001f9ea" * 4000)
            for path, body in ((turn + "answer", b'{"id":"pick","values":{"slot":"pm"}}'), (turn + "answer", result.encode()), (turn + "dismiss", b'{"id":"pick"}')):
                self.upstream.return_value.request.reset_mock()
                self.upstream.return_value.getresponse.return_value.read1.side_effect = [b"{}", b""]
                self.server.owner_admin = True
                self.assertEqual(self.request("POST", path, {}, body), 401)
                self.assertEqual(self.request("POST", path, self.headers("POST", path, body), b"{}"), 401, "changed body")
                large = dict(self.headers("POST", path), **{"Content-Length": str(1024 * 1024 + 1)})
                self.assertEqual(self.request("POST", path, large), 400)
                self.assertEqual(self.request("GET", path, self.headers("GET", path)), 404)
                self.upstream.return_value.request.assert_not_called()
                self.assertEqual(self.request("POST", path, self.headers("POST", path, body), body), 200)
                sent = self.upstream.return_value.request.call_args
                self.assertEqual((sent.args, sent.kwargs["body"]), (("POST", path), body))
                self.assertEqual(sent.kwargs["headers"].get("X-TA-Owner-Token"), "a" * 40)

    def test_paths_near_a_questions_answer_stay_refused(self):
        turn = "/api/assistants/izzie/threads/thr_0123456789abcdef/turns/turn_0123456789abcdef/request/"
        near = [turn + "answer/x", turn + "answer?x=1", turn + "reopen", turn, turn + "%61nswer", turn + "../name",
                turn.replace("turn_0123456789abcdef", "") + "answer", turn.replace("turn_0123456789abcdef", "..") + "answer",
                turn.replace("thr_0123456789abcdef", "") + "answer", turn.replace("thr_0123456789abcdef", "..") + "answer",
                turn.replace("/request/", "%2Frequest%2F") + "answer", turn.replace("cdef/request", "cde/request") + "answer",
                turn.replace("cdef/request", "CDEF/request") + "answer", turn.replace("izzie", "a%2Fb") + "answer",
                turn.replace("/api/assistants/izzie", "/api") + "answer"]
        self.server.owner_admin = True
        for path in near:
            with self.subTest(path=path):
                self.assertEqual(self.request("POST", path, self.headers("POST", path, b"{}"), b"{}"), 404)
        self.upstream.assert_not_called()

    def test_cancel_is_signed_for_one_specific_turn(self):
        path = "/api/assistants/assistant/chat/cancel/turn_0123456789abcdef"
        signed = self.headers("POST", path, b"{}")
        self.assertEqual(self.request("POST", path, {}, b"{}"), 401)
        self.assertEqual(self.request("POST", path[:-1] + "1", signed, b"{}"), 401)
        self.assertEqual(self.request("POST", path, signed, b"{}"), 200)
        self.upstream.return_value.request.assert_called_once()

    def test_upload_forwards_signed_filename_and_exact_bytes(self):
        name = "Capture #1 & café.png"
        encoded = base64.urlsafe_b64encode(name.encode()).decode().rstrip("=")
        path = "/api/assistants/izzie/chat/attach/" + encoded
        body = b"\x89PNG" + b"x" * (1024 * 1024)
        self.assertEqual(self.request("POST", path, self.headers("POST", path, body), body), 200)
        self.upstream.return_value.request.assert_called_once_with(
            "POST", "/api/assistants/izzie/chat/attach?name=Capture+%231+%26+caf%C3%A9.png",
            body=body, headers={"Content-Type": "application/octet-stream", "Accept": "*/*"})

    def test_upload_rejects_mismatch_and_invalid_name(self):
        prefix = "/api/assistants/izzie/chat/attach/"
        path = prefix + "YS5wbmc"  # a.png
        self.assertEqual(self.request("POST", prefix + "Yi5wbmc", self.headers("POST", path, b"A"), b"A"), 401)
        self.assertEqual(self.request("POST", path, self.headers("POST", path, b"A"), b"B"), 401)
        unsafe = prefix + "YS9i"  # a/b
        self.assertEqual(self.request("POST", unsafe, self.headers("POST", unsafe, b"A"), b"A"), 400)
        self.upstream.assert_not_called()

    def test_workspace_targets_reuse_existing_scoped_routes(self):
        self.assertEqual(workspace_target("files",b'{"root":"1","path":"links & notes"}'),
                         ("GET","/api/docs/list?root=1&path=links+%26+notes",None))
        payload = b'{"root":"1","path":"note.md","index":0,"file_hash":"original","block_hash":"block","text":"Updated"}'
        self.assertEqual(workspace_target("save",payload),("POST","/api/docs/block",payload))
        self.assertEqual(workspace_target("attachment",b'{"assistant":"assistant","id":"att_0123456789abcdef"}'),
                         ("GET","/api/assistants/assistant/chat/attachments/att_0123456789abcdef",None))
        with self.assertRaises(ValueError):
            workspace_target("produced",b'{"assistant":"assistant","name":"folder/name","thread":"thr_0123456789abcdef"}')

    def test_pairing_admin_requires_signed_owner_loopback_session(self):
        path = "/api/paired-devices/status"
        body = b"{}"

        def post():
            return self.request("POST", path, self.headers("POST", path, body), body)

        with patch("gateway.administer_device", return_value={"devices": [], "pending": []}) as admin:
            self.assertEqual(post(), 404)
            self.server.owner_admin = True
            self.assertEqual(self.request("POST", path, {}, body), 401)
            self.assertEqual(self.request("POST", path, self.headers("POST", path, b"other"), body), 401)
            self.assertEqual(post(), 200)
            admin.assert_called_once_with("status", body)
            headers = self.headers("POST", path, body)
            self.assertEqual(self.request("POST", path, headers, body), 200)
            self.assertEqual(self.request("POST", path, headers, body), 409)
        self.upstream.assert_not_called()

    def test_device_admin_only_accepts_expected_control_commands(self):
        device = "a" * 64
        with tempfile.TemporaryDirectory() as tmp, patch("gateway.Path.home", return_value=Path(tmp)), \
                patch("gateway.subprocess.run") as call:
            folder = Path(tmp) / "Library/Application Support/Trusty Mobile Gateway/runtime"
            folder.mkdir(parents=True)
            (folder / "mobile_gateway.py").touch()
            (folder / "origin.txt").write_text("https://example.test")
            for op, fields, args, output, result in (
                ("status", {}, ["status"], {"devices": [], "pending": [{"id": device, "fingerprint": device, "key": "test"}]},
                 {"devices": [], "pending": [{"id": device, "fingerprint": device}]}),
                ("invite", {}, ["invite", "--origin", "https://example.test"], {"url": "stub", "expires": 42, "token": "stub"}, {"url": "stub", "expires": 42}),
                ("approve", {"id": device}, ["approve", device], {"approved": device}, {}),
                ("revoke", {"id": device}, ["revoke", device], {"revoked": True}, {}),
                ("workspace", {"id": device, "enabled": False}, ["workspace", device, "off"], {"workspace": False}, {}),
            ):
                with self.subTest(op=op):
                    call.return_value = SimpleNamespace(stdout=json.dumps(output))
                    self.assertEqual(administer_device(op, json.dumps(fields)), result)
                    self.assertEqual(call.call_args.args[0][3:], args)

    def test_off_host_address_cannot_reach_owner_admin(self):
        handler = Gateway.__new__(Gateway)
        handler.command = "POST"
        handler.path = "/api/paired-devices/status"
        handler.client_address = ("192.0.2.100", 1111)
        handler.server = self.server
        self.server.owner_admin = True
        with patch.object(handler, "send_error") as refused, patch("gateway.administer_device") as admin:
            handler.forward()
            refused.assert_called_once_with(404)
            admin.assert_not_called()

    def test_pairing_request_schema_rejects_unrecognized_options(self):
        for operation, body in [("status", b'{"cmd":"invite"}'), ("invite", b'{"origin":"https://wrong.invalid"}'),
                                ("approve", b'{"id":"--help"}'), ("workspace", b'{}'), ("okg", b'{}'),
                                ("okg", b'{"id":"' + b'1' * 64 + b'","assistant":"writer","enabled":1}'),
                                ("workspace", b'{"id":"' + b'1' * 64 + b'","enabled":"false"}')]:
            with self.subTest(operation=operation), self.assertRaises(ValueError):
                administer_device(operation, body)

    def test_unsigned_and_changed_content_refused(self):
        path = "/api/assistants/assistant/chat/turn"
        self.assertEqual(self.request("POST", path, {}), 401)
        self.assertEqual(self.request("POST", path, self.headers("POST", path, b"a"), b"b"), 401)
        self.assertEqual(self.request("GET", "/api/threads", self.headers("GET", "/api/assistants")), 401)
        self.upstream.assert_not_called()


class VerifierDeadline(unittest.TestCase):
    """#13125: the Mac verifier stops at the sign-in cap plus a margin, stdin open or not."""

    def pipe(self):
        read, write = os.pipe()
        reader = os.fdopen(read, "rb")
        self.addCleanup(reader.close)
        self.addCleanup(os.close, write)
        return reader, write

    def test_cap_trips_on_larger_arm_and_refuses_nan(self):
        start = (1000.0, 50.0)
        self.assertTrue(within_cap(start, (1000.0 + SIGN_IN_CAP - 1, 50.0 + SIGN_IN_CAP - 1)))
        self.assertFalse(within_cap(start, (1000.0 - 3600, 50.0 + SIGN_IN_CAP)))
        self.assertFalse(within_cap(start, (1000.0 + SIGN_IN_CAP, 50.0)))
        self.assertFalse(within_cap(start, (math.nan, 50.0)))
        self.assertFalse(within_cap(start, (1000.0, math.nan)))

    def test_hold_returns_on_eof(self):
        reader, write = self.pipe()
        os.write(write, b"x")
        self.assertEqual(hold(reader, sign_in_clocks(), 5, tick=0.01), "eof")

    def test_hold_deadline_counts_sleep_arm(self):
        reader, _ = self.pipe()
        later = iter([(0.0, 10.0), (-3600.0, 101.0)])
        self.assertEqual(hold(reader, (0.0, 0.0), 100, clocks=lambda: next(later), tick=0.01), "deadline")

    def test_verifier_main_exits_at_deadline_with_stdin_open(self):
        owner, phone = (ec.generate_private_key(ec.SECP256R1()) for _ in range(2))

        def encode(key):
            raw = key.public_key().public_bytes(serialization.Encoding.X962,
                                                serialization.PublicFormat.UncompressedPoint)
            return base64.b64encode(raw).decode()

        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        enrollment = Path(folder.name) / "phone.json"
        enrollment.write_text(json.dumps({"uid": str(os.getuid()), "user": pwd.getpwuid(os.getuid()).pw_name,
                                          "publicKey": encode(owner)}))
        reader, write = self.pipe()
        printed = io.StringIO()
        argv = ["gateway.py", "--phone-enrollment", str(enrollment)]
        with patch("sys.argv", argv), patch("sys.stdin", SimpleNamespace(buffer=reader)), \
                patch("sys.stdout", printed), patch("gateway.SIGN_IN_CAP", 0.2), \
                patch("gateway.VERIFIER_MARGIN", 0.1):
            worker = threading.Thread(target=gateway.main, daemon=True)
            worker.start()
            for _ in range(200):
                if printed.getvalue().endswith("\n"):
                    break
                time.sleep(0.01)
            challenge = printed.getvalue().strip()
            text = "\n".join(["ta-session-v1", challenge, str(os.getuid()), encode(phone)])
            proof = base64.b64encode(owner.sign(text.encode(), ec.ECDSA(hashes.SHA256()))).decode()
            os.write(write, json.dumps({"key": encode(phone), "proof": proof}).encode() + b"\n")
            worker.join(3)
            self.assertFalse(worker.is_alive(), "verifier still serving with stdin open")
        self.assertEqual(len(printed.getvalue().split()), 2)


if __name__ == "__main__":
    unittest.main()
