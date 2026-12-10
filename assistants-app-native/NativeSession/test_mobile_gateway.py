"""Run with python3 -m unittest test_mobile_gateway from this directory."""

import base64
from contextlib import closing
import hashlib
import http.client
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import pwd
import tempfile
import threading
import time
import unittest
from unittest.mock import patch, MagicMock
import uuid

from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec
from cryptography.exceptions import InvalidSignature

from mobile_gateway import MobileGateway, MobileServer, Store, fingerprint


def encode(key):
    raw = key.public_key().public_bytes(serialization.Encoding.X962, serialization.PublicFormat.UncompressedPoint)
    return base64.b64encode(raw).decode()


def sign(key, text):
    return base64.b64encode(key.sign(text.encode(), ec.ECDSA(hashes.SHA256()))).decode()


class Upstream(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        self.send_response(200)
        if "/stream/" in self.path:
            self.send_header("Content-Type", "text/event-stream")
            self.end_headers()
            self.wfile.write(b"event: connected\n\n")
            self.wfile.flush()
            self.server.release.wait(5)
            return
        self.send_header("Content-Type", "application/json")
        self.end_headers()
        self.wfile.write(b'{"threads":[]}')


class MobilePairing(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.owner, self.phone, self.other = [ec.generate_private_key(ec.SECP256R1()) for _ in range(3)]
        self.key = encode(self.phone)
        enroll = {
            "uid": str(os.getuid()),
            "user": pwd.getpwuid(os.getuid()).pw_name,
            "publicKey": encode(self.owner),
        }
        self.store = Store(Path(folder.name), enroll)
        self.backend = ThreadingHTTPServer(("127.0.0.1", 0), Upstream)
        self.backend.release = threading.Event()
        self.serve(self.backend)
        self.launch()

    def launch(self):
        self.server = MobileServer(0, self.store)

        class LocalHandler(MobileGateway):
            upstream_port = self.backend.server_port

        self.server.RequestHandlerClass = LocalHandler
        self.serve(self.server)

    def serve(self, server):
        threading.Thread(target=server.serve_forever, kwargs={"poll_interval": 0.04}, daemon=True).start()
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)

    def request(self, method, path, body=None, headers=None):
        with closing(http.client.HTTPConnection(*self.server.server_address, timeout=4)) as conn:
            conn.request(method, path, None if body is None else json.dumps(body).encode(), headers or {})
            reply = conn.getresponse()
            data = reply.read()
            return reply.status, json.loads(data) if reply.getheader(
                "Content-Type"
            ) == "application/json" else None

    def enroll(self):
        token = self.store.invite("https://example.test:8443")["token"]
        payload = {"key": self.key, "token": token}
        self.assertEqual(self.request("POST", "/mobile/enroll", payload)[0], 202)
        self.assertEqual(self.request("POST", "/mobile/enroll", dict(payload, key=encode(self.other)))[0], 403)
        self.assertEqual(self.request("POST", "/mobile/challenge", {"key": self.key})[0], 403)
        row = self.store.prepare_approval(self.store.pending()[0]["id"])
        proof_text = "\n".join(["ta-session-v1", row["token"], str(os.getuid()), self.key])
        with self.assertRaises(InvalidSignature):
            self.store.approve(row, sign(self.other, proof_text))
        self.store.approve(row, sign(self.owner, proof_text))
        self.assertEqual(self.store.pending(), [])
        self.assertEqual(self.request("POST", "/mobile/enroll", payload), (200, {"identity": encode(self.owner)}))
        return payload

    def unlock(self):
        code, data = self.request("POST", "/mobile/challenge", {"key": self.key})
        self.assertEqual(code, 200)
        challenge = data["challenge"]
        proof = sign(self.phone, "\n".join(["ta-mobile-session-v1", challenge, self.key]))
        payload = dict(key=self.key, challenge=challenge, proof=proof)
        code, data = self.request("POST", "/mobile/session", payload)
        self.assertEqual(code, 200)
        self.assertEqual(self.request("POST", "/mobile/session", payload)[0], 403)
        return data["session"]

    def headers(self, session, path, method="GET", body=b""):
        nonce = str(uuid.uuid4())
        proof = sign(
            self.phone,
            "\n".join(["ta-request-v1", session, nonce, method, path, hashlib.sha256(body).hexdigest()]),
        )
        return {"X-TA-Session": session, "X-TA-Nonce": nonce, "X-TA-Signature": proof}

    def test_runner_warmup_requires_current_signed_session(self):
        path = "/api/assistants/izzie/runner/warm"
        with patch("mobile_gateway.warm_runner", return_value=True) as warm:
            self.assertEqual(self.request("POST", path)[0], 401)
            warm.assert_not_called()
            self.enroll()
            session = self.unlock()
            headers = self.headers(session, path, "POST")
            self.assertEqual(self.request("POST", path, headers=headers), (200, {"ready": True}))
            self.assertEqual(self.request("POST", path, headers=headers)[0], 409)
            warm.assert_called_once_with("izzie")

    def test_persistent_pairing_session_and_revocation(self):
        self.assertEqual(self.request("GET", "/api/threads")[0], 401)
        payload = self.enroll()
        session = self.unlock()
        headers = self.headers(session, "/api/threads")
        self.assertEqual(self.request("GET", "/api/threads", headers=headers), (200, {"threads": []}))
        self.assertEqual(self.request("GET", "/api/threads", headers=headers)[0], 409)
        self.server.shutdown()
        self.launch()
        self.assertEqual(
            self.request("GET", "/api/threads", headers=self.headers(session, "/api/threads"))[0], 401
        )
        fresh = self.unlock()
        self.assertEqual(self.request("GET", "/api/threads", headers=self.headers(fresh, "/api/threads"))[0], 200)
        self.assertTrue(self.store.revoke(fingerprint(self.key)))
        self.assertEqual(self.request("GET", "/api/threads", headers=self.headers(fresh, "/api/threads"))[0], 401)
        self.assertEqual(self.request("POST", "/mobile/enroll", payload)[0], 403)
        self.assertEqual(self.request("POST", "/mobile/challenge", {"key": self.key})[0], 403)

    def test_revoke_disconnects_open_reply_stream(self):
        self.enroll()
        session = self.unlock()
        path = "/api/assistants/assistant/chat/stream/test"
        with closing(http.client.HTTPConnection(*self.server.server_address, timeout=2)) as conn:
            conn.request("GET", path, headers=self.headers(session, path))
            response = conn.getresponse()
            self.assertEqual(response.readline(), b"event: connected\n")
            self.assertEqual(response.readline(), b"\n")
            try:
                self.store.revoke(fingerprint(self.key))
                self.assertEqual(response.read(), b"")
            finally:
                self.backend.release.set()

    def test_speech_requires_signed_current_session_and_stops_on_revocation(self):
        self.enroll()
        session = self.unlock()
        path = "/api/speech"
        body = json.dumps({"text": "Read the reply."}).encode()
        self.assertEqual(self.request("POST", path, {"text": "a"})[0], 401)
        closed = threading.Event()

        def start_worker(channel):
            worker = channel.dup()

            def render():
                with worker, worker.makefile("rb") as incoming:
                    if json.loads(incoming.readline()) != {"text": "Read the reply."}:
                        return
                    worker.sendall(b'{"audio":"AAA="}\n')
                    if not incoming.read(1):
                        closed.set()

            threading.Thread(target=render, daemon=True).start()
            return MagicMock()

        with patch("marin_speech.start_worker", side_effect=start_worker) as start:
            invalid = self.headers(session, path, "POST", b"other")
            self.assertEqual(self.request("POST", path, {"text": "a"}, invalid)[0], 401)
            with closing(http.client.HTTPConnection(*self.server.server_address, timeout=2)) as conn:
                too_long = b"x" * (65536 + 1)
                conn.request("POST", path, too_long, self.headers(session, path, "POST", too_long))
                self.assertEqual(conn.getresponse().status, 413)
            start.assert_not_called()
            proof = self.headers(session, path, "POST", body)
            with closing(http.client.HTTPConnection(*self.server.server_address, timeout=2)) as conn:
                conn.request("POST", path, body, proof)
                reply = conn.getresponse()
                self.assertEqual((reply.status, reply.getheader("Content-Type")), (200, "application/x-ndjson"))
                self.assertEqual(json.loads(reply.readline()), {"audio": "AAA="})
                self.assertTrue(self.store.revoke(fingerprint(self.key)))
                self.assertEqual(reply.read(), b"")
                self.assertTrue(closed.wait(2))
            self.assertEqual(self.request("POST", path, {"text": "Read the reply."}, proof)[0], 401)
            start.assert_called_once()

    def test_workspace_capability_is_off_by_default_and_independent_of_chat(self):
        self.enroll()
        session = self.unlock()
        device = fingerprint(self.key)
        self.assertFalse(self.store.devices()[0]["workspace"])
        path = "/api/workspace/roots"
        signed = lambda: self.headers(session, path, "POST", b"{}")
        self.assertEqual(self.request("POST", path, {}, signed())[0], 403)
        self.store.set_workspace(device, True)
        self.assertTrue(self.store.devices()[0]["workspace"])
        self.assertEqual(self.request("POST", path, {}, signed())[0], 200)
        self.store.set_workspace(device, False)
        self.assertEqual(self.request("POST", path, {}, signed())[0], 403)
        self.assertEqual(
            self.request("GET", "/api/threads", headers=self.headers(session, "/api/threads"))[0], 200
        )
        self.assertEqual(
            self.request("GET", "/api/docs/roots", headers=self.headers(session, "/api/docs/roots"))[0], 404
        )

    def test_pairing_admin_absent_for_approved_remote_phone(self):
        self.enroll()
        session = self.unlock()
        for operation in ("status", "invite", "approve", "revoke", "workspace"):
            path = "/api/paired-devices/" + operation
            self.assertEqual(self.request("POST", path, {}, self.headers(session, path, "POST", b"{}"))[0], 404)

    def test_workspace_grant_does_not_authorize_owner_configuration(self):
        self.enroll()
        session = self.unlock()
        self.store.set_workspace(self.store.devices()[0]["id"], True)
        for method, path in (("GET", "/api/console/assistants/settings/profile"),
                             ("PATCH", "/api/console/assistants/settings/profile"),
                             ("PUT", "/api/console/assistants/writer/project")):
            with self.subTest(method=method, path=path):
                fields = {} if method != "GET" else None
                payload = b"{}" if fields is not None else b""
                headers = self.headers(session, path, method, payload)
                self.assertEqual(self.request(method, path, fields, headers)[0], 404)

    def test_signed_speech_prepare_is_one_shot_per_request(self):
        self.enroll()
        session = self.unlock()
        path = "/api/speech/prepare"
        headers = self.headers(session, path, "POST")
        with patch.object(self.server.prepared_voice, "prepare") as prepare:
            self.assertEqual(self.request("POST", path, headers=headers)[0], 204)
            self.assertEqual(self.request("POST", path, headers=headers)[0], 409)
            prepare.assert_called_once()

    def test_expiry_and_unavailable_private_endpoints(self):
        token = self.store.invite("https://example.test")["token"]
        with self.store.db() as db:
            db.execute("UPDATE invites SET expires=0")
        self.assertEqual(self.request("POST", "/mobile/enroll", dict(key=self.key, token=token))[0], 403)
        self.assertEqual(self.request("GET", "/pairing")[0], 404)
        self.assertEqual(self.request("POST", "/api/speech/prepare")[0], 401)
        self.assertEqual(self.request("POST", "/api/speech/prepare", {})[0], 400)
        self.enroll()
        session = self.unlock()
        with self.server.sessions.lock:
            self.server.sessions.sessions[session]["expires"] = time.monotonic() - 1
        self.assertEqual(
            self.request("GET", "/api/threads", headers=self.headers(session, "/api/threads"))[0], 401
        )


if __name__ == "__main__":
    unittest.main()
