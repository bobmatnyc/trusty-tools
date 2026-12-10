"""Exercise native-session verification with test-only keys and a fake TA upstream."""
import base64
import hashlib
import http.client
import json
import tempfile
from pathlib import Path
from types import SimpleNamespace
import threading
import unittest
import uuid
from unittest.mock import patch

from cryptography.hazmat.primitives import hashes
from cryptography.hazmat.primitives.asymmetric import ec
from http.server import ThreadingHTTPServer

from gateway import Gateway, administer_device, local_console_port, workspace_target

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

    def test_valid_request_only_forwarded_once(self):
        path = "/api/assistants"
        headers = self.headers("GET", path)
        self.assertEqual(self.request("GET", path, headers), 200)
        self.assertEqual(self.request("GET", path, headers), 409)
        self.upstream.return_value.request.assert_called_once()

    def test_config_methods_reach_only_the_verified_local_console(self):
        self.server.owner_admin = True
        with patch("gateway.local_console_port", return_value=12345):
            for method, tail, payload in (
                ("GET", "writer/project", b""), ("GET", "writer/search-indexes", b""),
                ("GET", "writer/skills", b""), ("GET", "writer/sign-ins", b""),
                ("GET", "settings/profile", b""),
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
                    self.assertEqual(sent.kwargs["headers"].get("Origin"), headers.get("Origin"))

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
                                   ("POST", f"threads/{tid}/delete", b"{}")]:
            path = "/api/assistants/assistant/" + tail
            self.upstream.return_value.getresponse.return_value.read1.side_effect = [b"{}", b""]
            self.assertEqual(self.request(method, path, {}, body), 401)
            self.assertEqual(self.request(method, path, self.headers(method, path, body), body), 200)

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
                                ("approve", b'{"id":"--help"}'), ("workspace", b'{}'),
                                ("workspace", b'{"id":"' + b'1' * 64 + b'","enabled":"false"}')]:
            with self.subTest(operation=operation), self.assertRaises(ValueError):
                administer_device(operation, body)

    def test_unsigned_and_changed_content_refused(self):
        path = "/api/assistants/assistant/chat/turn"
        self.assertEqual(self.request("POST", path, {}), 401)
        self.assertEqual(self.request("POST", path, self.headers("POST", path, b"a"), b"b"), 401)
        self.assertEqual(self.request("GET", "/api/threads", self.headers("GET", "/api/assistants")), 401)
        self.upstream.assert_not_called()


if __name__ == "__main__":
    unittest.main()
