"""Run with python3 -m unittest test_mobile_gateway from this directory."""

import base64
from contextlib import closing
import hashlib
import http.client
import io
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import pwd
import sqlite3
import tempfile
import threading
import time
import unittest
from unittest.mock import patch, MagicMock
import uuid

from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec
from cryptography.exceptions import InvalidSignature

from gateway import SIGN_IN_CAP
from mobile_gateway import MobileGateway, MobileServer, Store, fingerprint
from mobile_sessions import OPEN_DOMAIN, RENEW_DOMAIN


OWNER_TOKEN = uuid.uuid4().hex + uuid.uuid4().hex  # made per run; never a literal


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
            if self.server.release.wait(5):
                # #13125: a stream that outlived a retire still receives this.
                self.wfile.write(b"event: done\n\n")
            return
        self.send_header("Content-Type", "application/json")
        self.end_headers()
        self.wfile.write(b'{"threads":[]}')


class FakeClock:
    """Test-only (wall, sleep-counting) clock pair for Sessions.clock."""

    def __init__(self, wall=1_800_000_000.0, awake=1000.0):
        self.wall, self.awake, self.error = wall, awake, None

    def advance(self, seconds):
        self.wall += seconds
        self.awake += seconds

    def __call__(self):
        if self.error:
            raise self.error
        return self.wall, self.awake


class GatewayHarness(unittest.TestCase):
    """A live MobileServer over a fake TA upstream; holds no tests of its own."""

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
        # #14306: a signed phone write is refused without a usable owner token.
        self.owner_file = Path(folder.name) / "owner-token"
        self.owner_file.write_text(OWNER_TOKEN + "\n")
        self.owner_file.chmod(0o600)
        # #14093: this fake upstream runs in the test process; test_upstream_peer uses the real check.
        peer = patch("upstream_peer.trusted", return_value=True)
        peer.start()
        self.addCleanup(peer.stop)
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


class MobilePairing(GatewayHarness):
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

    def speech_log(self, status):
        """Send one signed speech request; return what the gateway wrote to stderr."""
        self.enroll()
        path, text = "/api/speech", {"text": "Private words."}
        headers = self.headers(self.unlock(), path, "POST", json.dumps(text).encode())
        with patch("sys.stderr", io.StringIO()) as errors, patch("marin_speech.start_worker") as start:
            self.assertEqual(self.request("POST", path, text, headers)[0], status)
        start.assert_not_called()
        return errors.getvalue()

    def test_busy_speech_slots_log_one_line(self):
        for _ in range(2):
            self.server.speech_slots.acquire()
        self.assertEqual(self.speech_log(429),
                         "speech ended: reason=busy status=429 ms=0 characters=0 frames=0 audio_bytes=0\n")

    def test_ended_session_speech_logs_one_line(self):
        with patch.object(MobileGateway, "may_deliver", return_value=False):
            self.assertEqual(self.speech_log(401),
                             "speech ended: reason=session_ended status=401 ms=0 characters=0 frames=0 audio_bytes=0\n")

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
        for operation in ("status", "invite", "approve", "revoke", "workspace", "okg"):
            path = "/api/paired-devices/" + operation
            self.assertEqual(self.request("POST", path, {}, self.headers(session, path, "POST", b"{}"))[0], 404)

    def test_workspace_grant_does_not_authorize_owner_configuration(self):
        self.enroll()
        session = self.unlock()
        self.store.set_workspace(self.store.devices()[0]["id"], True)
        for method, path in (("GET", "/api/console/assistants/settings/projects"),
                             ("POST", "/api/console/assistants/settings/projects"),
                             ("PATCH", "/api/console/assistants/settings/projects"),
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

    def test_speech_controls_need_a_signed_current_session(self):
        path = "/api/speech/controls"
        known = {"pace": [0.8, 1.2], "pause_ms": [0, 1000], "tone": ["today", "warm", "calm", "cheerful", "serious"]}
        self.assertEqual(self.request("GET", path), (401, None))
        self.enroll()
        session = self.unlock()
        self.assertEqual(self.request("GET", path, headers={"X-TA-Session": session}), (401, None))
        elsewhere = self.headers(session, "/api/threads")
        self.assertEqual(self.request("GET", path, headers=elsewhere), (401, None))
        headers = self.headers(session, path)
        with patch("marin_speech.start_worker") as start:
            self.assertEqual(self.request("GET", path, headers=headers), (200, known))
            start.assert_not_called()
        self.assertEqual(self.request("GET", path, headers=headers), (409, None))
        self.assertEqual(self.request("GET", path, {}, self.headers(session, path, body=b"{}")), (400, None))
        for method in ("POST", "PUT", "PATCH"):
            self.assertEqual(self.request(method, path, headers=self.headers(session, path, method)), (404, None))
        self.assertTrue(self.store.revoke(fingerprint(self.key)))
        self.assertEqual(self.request("GET", path, headers=self.headers(session, path)), (401, None))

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


class SpokenPassThrough(GatewayHarness):
    """#14811: the phone server forwards the marker and the features list byte for byte."""

    def test_a_spoken_turn_body_and_the_features_list_pass_unchanged(self):
        seen, listed = [], b'{"assistants":[{"id":"izzie","features":["spoken_turn_v1","later"]}]}'

        def answer(handler, data):
            handler.send_response(200)
            handler.send_header("Content-Type", "application/json")
            handler.end_headers()
            handler.wfile.write(data)

        class Recording(Upstream):
            def do_GET(handler):
                answer(handler, listed)

            def do_POST(handler):
                seen.append(handler.rfile.read(int(handler.headers["Content-Length"])))
                answer(handler, b"{}")

        self.backend.RequestHandlerClass = Recording
        self.enroll()
        session = self.unlock()
        path = "/api/assistants/assistant/chat/turn"
        payload = {"text": "yes", "spoken": True}
        body = json.dumps(payload).encode()
        self.assertEqual(self.request("POST", path, payload, self.headers(session, path, "POST", body))[0], 200)
        self.assertEqual(seen, [body])
        with closing(http.client.HTTPConnection(*self.server.server_address, timeout=4)) as conn:
            conn.request("GET", "/api/assistants", headers=self.headers(session, "/api/assistants"))
            self.assertEqual(conn.getresponse().read(), listed)


class SignInCap(GatewayHarness):
    """#13125 Part B: the 12 h cap, renew, retire and the per-phone session limit."""

    def setUp(self):
        super().setUp()
        self.clock = FakeClock()
        self.server.sessions.clock = self.clock
        self.enroll()

    def challenge(self):
        code, data = self.request("POST", "/mobile/challenge", {"key": self.key})
        self.assertEqual(code, 200)
        return data["challenge"]

    def renew(self, old, domain=RENEW_DOMAIN, route="/mobile/renew", challenge=None):
        challenge = challenge or self.challenge()
        fields = [domain, old, challenge, self.key] if domain == RENEW_DOMAIN else [domain, challenge, self.key]
        payload = dict(key=self.key, session=old, challenge=challenge, proof=sign(self.phone, "\n".join(fields)))
        code, data = self.request("POST", route, payload)
        return code, (data or {}).get("session")

    def threads(self, session):
        return self.request("GET", "/api/threads", headers=self.headers(session, "/api/threads"))[0]

    def stream(self, session):
        path = "/api/assistants/assistant/chat/stream/test"
        conn = http.client.HTTPConnection(*self.server.server_address, timeout=2)
        self.addCleanup(conn.close)
        self.addCleanup(self.backend.release.set)
        conn.request("GET", path, headers=self.headers(session, path))
        response = conn.getresponse()
        self.assertEqual(response.readline(), b"event: connected\n")
        self.assertEqual(response.readline(), b"\n")
        return response

    def test_open_stamps_sign_in_server_side(self):
        challenge = self.challenge()
        proof = sign(self.phone, "\n".join([OPEN_DOMAIN, challenge, self.key]))
        payload = dict(key=self.key, challenge=challenge, proof=proof, signed_in_at="0")
        code, data = self.request("POST", "/mobile/session", payload)
        self.assertEqual(code, 200)
        row = self.server.sessions.sessions[data["session"]]
        self.assertEqual(row["signed_in_at"], (self.clock.wall, self.clock.awake))

    def test_open_clock_failure_answers_503_and_spends_nothing(self):
        challenge = self.challenge()
        proof = sign(self.phone, "\n".join([OPEN_DOMAIN, challenge, self.key]))
        payload = dict(key=self.key, challenge=challenge, proof=proof)
        self.clock.error = OSError("clock unavailable")
        self.assertEqual(self.request("POST", "/mobile/session", payload)[0], 503)
        self.assertIn(challenge, self.server.sessions.challenges)
        self.assertEqual(self.server.sessions.sessions, {})
        self.clock.error = None
        self.assertEqual(self.request("POST", "/mobile/session", payload)[0], 200)

    def test_renew_at_cap_minus_one_minute_still_dies_at_cap(self):
        first = self.unlock()
        self.clock.advance(SIGN_IN_CAP - 60)
        code, renewed = self.renew(first)
        self.assertEqual(code, 200)
        rows = self.server.sessions.sessions
        self.assertEqual(rows[renewed]["signed_in_at"], rows[first]["signed_in_at"])
        self.assertEqual(self.threads(renewed), 200)
        self.clock.advance(60)
        self.assertEqual(self.threads(renewed), 401)
        self.assertEqual(self.renew(renewed)[0], 401)

    def test_expired_session_speech_logs_one_line_and_other_routes_none(self):
        session, path, text = self.unlock(), "/api/speech", {"text": "Private words."}
        body = json.dumps(text).encode()
        self.clock.advance(SIGN_IN_CAP)
        with patch("sys.stderr", io.StringIO()) as errors:
            self.assertEqual(self.threads(session), 401)
            malformed = dict(self.headers(session, path, "POST", body), **{"X-TA-Nonce": "bad"})
            self.assertEqual(self.request("POST", path, text, malformed)[0], 401)
            self.assertEqual(errors.getvalue(), "")
            self.assertEqual(self.request("POST", path, text, self.headers(session, path, "POST", body))[0], 401)
        self.assertEqual(errors.getvalue(),
                         "speech ended: reason=session_ended status=401 ms=0 characters=0 frames=0 audio_bytes=0\n")

    def test_speech_controls_are_refused_after_the_session_ended(self):
        session, path = self.unlock(), "/api/speech/controls"
        self.assertEqual(self.request("GET", path, headers=self.headers(session, path))[0], 200)
        self.clock.advance(SIGN_IN_CAP)
        self.assertEqual(self.request("GET", path, headers=self.headers(session, path)), (401, None))

    def test_wall_clock_set_back_still_trips_cap(self):
        session = self.unlock()
        self.clock.awake += SIGN_IN_CAP - 1
        self.clock.wall += SIGN_IN_CAP - 1 - 3600
        self.assertEqual(self.threads(session), 200)
        self.clock.advance(1)
        self.assertEqual(self.threads(session), 401)
        # A clock set forward trips early; that fails safe.
        forward = self.unlock()
        self.clock.wall += SIGN_IN_CAP
        self.assertEqual(self.threads(forward), 401)

    def test_open_and_renew_proofs_are_not_interchangeable(self):
        session = self.unlock()
        challenge = self.challenge()
        self.assertEqual(self.renew(session, OPEN_DOMAIN, challenge=challenge)[0], 403)
        self.assertEqual(self.renew(session, RENEW_DOMAIN, "/mobile/session", challenge=challenge)[0], 403)
        # A renew proof over one handle does not renew another.
        proof = sign(self.phone, "\n".join([RENEW_DOMAIN, session, challenge, self.key]))
        replayed = dict(key=self.key, session="0" * 64, challenge=challenge, proof=proof)
        self.assertEqual(self.request("POST", "/mobile/renew", replayed)[0], 403)
        self.assertEqual(self.renew(session, challenge=challenge)[0], 200)

    def test_renew_refused_for_retired_capped_or_revoked_handle(self):
        first = self.unlock()
        code, second = self.renew(first)
        self.assertEqual(code, 200)
        self.assertEqual(self.renew(first)[0], 401)
        self.assertEqual(self.threads(first), 401)
        self.clock.advance(SIGN_IN_CAP)
        self.assertEqual(self.renew(second)[0], 401)
        fresh = self.unlock()
        challenge = self.challenge()
        self.assertTrue(self.store.revoke(fingerprint(self.key)))
        self.assertEqual(self.renew(fresh, challenge=challenge)[0], 403)
        self.assertEqual(self.threads(fresh), 401)

    def test_stream_survives_retire_but_dies_at_cap(self):
        first = self.unlock()
        response = self.stream(first)
        code, second = self.renew(first)
        self.assertEqual(code, 200)
        time.sleep(0.3)
        self.backend.release.set()
        self.assertEqual(response.read(), b"event: done\n\n")
        self.backend.release.clear()
        response = self.stream(second)
        self.assertEqual(self.renew(second)[0], 200)
        self.clock.advance(SIGN_IN_CAP)
        self.assertEqual(response.read(), b"")

    def test_revocation_shuts_retired_handle_stream(self):
        first = self.unlock()
        response = self.stream(first)
        self.assertEqual(self.renew(first)[0], 200)
        self.assertTrue(self.store.revoke(fingerprint(self.key)))
        self.assertEqual(response.read(), b"")

    def test_kept_alive_connection_reusing_retired_handle_gets_401(self):
        # The production handler speaks HTTP/1.0; HTTP/1.1 here holds the socket open.
        self.server.RequestHandlerClass = type(
            "KeepAlive", (self.server.RequestHandlerClass,), {"protocol_version": "HTTP/1.1"})
        session = self.unlock()
        path = "/api/assistants/izzie/runner/warm"
        with patch("mobile_gateway.warm_runner", return_value=True), closing(
                http.client.HTTPConnection(*self.server.server_address, timeout=2)) as conn:
            conn.request("POST", path, headers=self.headers(session, path, "POST"))
            first = conn.getresponse()
            self.assertEqual((first.status, first.read()), (200, b'{"ready": true}'))
            kept = conn.sock
            self.assertIsNotNone(kept)
            self.assertEqual(self.renew(session)[0], 200)
            conn.request("POST", path, headers=self.headers(session, path, "POST"))
            self.assertIs(conn.sock, kept)
            self.assertEqual(conn.getresponse().status, 401)

    def test_third_session_evicts_oldest_and_renew_is_never_refused(self):
        sessions = self.server.sessions
        first = self.unlock()
        second = self.renew(first)[1]
        response = self.stream(second)
        third = self.renew(second)[1]
        self.assertEqual(set(sessions.sessions), {second, third})
        self.assertTrue(sessions.sessions[second]["retired"])
        with sessions.lock:
            self.assertTrue(sessions.stream_alive(second))
        fourth = self.renew(third)[1]
        self.assertEqual(set(sessions.sessions), {third, fourth})
        self.assertEqual(response.read(), b"")
        for n in range(64):
            sessions.sessions[f"{n:064x}"] = dict(
                key="other", grant="other", expires=time.monotonic() + 60, nonces=set(),
                signed_in_at=self.clock(), retired=False, serial=next(sessions.serial))
        code, fifth = self.renew(fourth)
        self.assertEqual(code, 200)
        self.assertEqual(self.threads(fifth), 200)
        challenge = self.challenge()
        proof = sign(self.phone, "\n".join([OPEN_DOMAIN, challenge, self.key]))
        code, _ = self.request("POST", "/mobile/session", dict(key=self.key, challenge=challenge, proof=proof))
        self.assertEqual(code, 429)
        self.assertEqual(self.threads(fifth), 200)

    def test_running_turn_leaves_sign_in_and_expiry_stamps(self):
        session = self.unlock()
        row = self.server.sessions.sessions[session]
        before = (row["signed_in_at"], row["expires"], row["retired"])
        response = self.stream(session)
        time.sleep(0.2)
        self.backend.release.set()
        self.assertEqual(response.read(), b"event: done\n\n")
        self.assertEqual((row["signed_in_at"], row["expires"], row["retired"]), before)

    def test_failed_stream_check_shuts_stream_and_server_keeps_serving(self):
        session = self.unlock()
        response = self.stream(session)
        with patch.object(self.store, "grant", side_effect=sqlite3.OperationalError("locked")):
            self.assertEqual(response.read(), b"")
        self.assertEqual(self.threads(session), 200)

    def test_cap_clock_failure_refuses_request_and_stream(self):
        session = self.unlock()
        response = self.stream(session)
        self.clock.error = OSError("clock unavailable")
        self.assertEqual(response.read(), b"")
        self.assertEqual(self.threads(session), 401)
        self.assertEqual(self.renew(session)[0], 401)


if __name__ == "__main__":
    unittest.main()
