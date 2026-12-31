"""Tests for the mobile gateway access log (#12453, M50).

Why: the access log must record who called and what failed without ever
holding a secret, and a broken log must never change a response.
What: each test runs ``MobileServer`` on an ephemeral loopback port against a
fake chat server, with a temp state dir, a temp enrollment (a test-made Mac
key) and a temp log path. Nothing binds a public address; the live state and
log paths are never touched.

Run: ``python3 -B -m unittest -v test_access_log`` from this directory.
"""

from __future__ import annotations

import base64
import contextlib
import datetime as dt
import gzip
import hashlib
import http.client
import io
import json
import os
import pwd
import stat
import subprocess
import sys
import tempfile
import threading
import time
import unittest
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from unittest import mock

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

from cryptography.hazmat.primitives import hashes, serialization  # noqa: E402
from cryptography.hazmat.primitives.asymmetric import ec  # noqa: E402

import access_log  # noqa: E402
import mobile_gateway  # noqa: E402
from mobile_sessions import RENEW_DOMAIN  # noqa: E402

OWNER = "owner-token-" + "k" * 40
QUESTION = "QUESTION-TEXT-7f3a what is in my mail"
ANSWER = "ANSWER-TEXT-91bd here is your mail"
ATTACHMENT = "ATTACHMENT-NAME-secret plan.pdf"


def b64_point(key) -> str:
    raw = key.public_key().public_bytes(serialization.Encoding.X962, serialization.PublicFormat.UncompressedPoint)
    return base64.b64encode(raw).decode()


def sign(key, message: str) -> str:
    return base64.b64encode(key.sign(message.encode(), ec.ECDSA(hashes.SHA256()))).decode()


class Upstream(BaseHTTPRequestHandler):
    """Fake chat server: answers every forwarded request with ANSWER."""

    def log_message(self, *_):
        pass

    def reply(self):
        self.rfile.read(int(self.headers.get("Content-Length", "0")))
        body = json.dumps({"answer": ANSWER}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    do_GET = do_POST = reply


class GatewayCase(unittest.TestCase):
    """A paired device, a live session and a gateway on 127.0.0.1:0 per test."""

    log_name = "logs/access.jsonl"

    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory(prefix="ta-m50-")
        self.addCleanup(tmp.cleanup)
        self.tmp = Path(tmp.name)
        self.log_path = self.tmp / self.log_name
        self.upstream = ThreadingHTTPServer(("127.0.0.1", 0), Upstream)
        self.serve(self.upstream)
        patcher = mock.patch.object(mobile_gateway.MobileGateway, "upstream_port", self.upstream.server_port)
        patcher.start()
        self.addCleanup(patcher.stop)
        peer = mock.patch("upstream_peer.trusted", return_value=True)  # #14093: test_upstream_peer uses the real check
        self.peer = peer.start()
        self.addCleanup(peer.stop)
        self.mac = ec.generate_private_key(ec.SECP256R1())
        self.uid = str(os.getuid())
        enrollment = {"user": pwd.getpwuid(os.getuid()).pw_name, "uid": self.uid, "publicKey": b64_point(self.mac)}
        self.store = mobile_gateway.Store(self.tmp / "state", enrollment)
        self.owner_file = self.tmp / "state" / "owner-token"
        self.owner_file.write_text(OWNER + "\n")
        self.owner_file.chmod(0o600)
        self.gateway = mobile_gateway.MobileServer(0, self.store, self.log_path)
        self.serve(self.gateway)
        self.device = ec.generate_private_key(ec.SECP256R1())
        self.key = b64_point(self.device)
        self.fingerprint = mobile_gateway.fingerprint(self.key)

    def serve(self, server) -> None:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)

    def call(self, method: str, path: str, body: bytes = b"", headers: dict | None = None):
        conn = http.client.HTTPConnection("127.0.0.1", self.gateway.server_port, timeout=10)
        try:
            conn.request(method, path, body=body or None, headers={"Content-Length": str(len(body)), **(headers or {})})
            reply = conn.getresponse()
            return reply.status, reply.read()
        finally:
            conn.close()

    def control(self, path: str, data: dict):
        status, body = self.call("POST", path, json.dumps(data).encode(), {"Content-Type": "application/json"})
        return status, (json.loads(body) if body.startswith(b"{") else {})

    def pair(self) -> str:
        """Invite, enroll, approve with the test Mac key, unlock; return the session handle."""
        self.token = self.store.invite("https://gateway.example.invalid")["token"]
        self.assertEqual(self.control("/mobile/enroll", {"token": self.token, "key": self.key})[0], 202)
        row = self.store.prepare_approval(self.fingerprint)
        self.approval = sign(self.mac, "\n".join(["ta-session-v1", row["token"], self.uid, row["key"]]))
        self.store.approve(row, self.approval)
        status, issued = self.control("/mobile/challenge", {"key": self.key})
        self.assertEqual(status, 200)
        self.challenge = issued["challenge"]
        self.proof = sign(self.device, "\n".join(["ta-mobile-session-v1", self.challenge, self.key]))
        status, opened = self.control("/mobile/session", {"key": self.key, "challenge": self.challenge, "proof": self.proof})
        self.assertEqual(status, 200)
        return opened["session"]

    def signed(self, handle: str, method: str, path: str, body: bytes, nonce: str | None = None):
        nonce = nonce or str(uuid.uuid4())
        signature = sign(self.device, "\n".join(
            ["ta-request-v1", handle, nonce, method, path, hashlib.sha256(body).hexdigest()]))
        headers = {"X-TA-Session": handle, "X-TA-Nonce": nonce, "X-TA-Signature": signature}
        status, reply = self.call(method, path, body, headers)
        return status, reply, nonce, signature

    def lines(self, count: int) -> list[str]:
        """The log's lines once ``count`` are written (each lands just after its response)."""
        deadline = time.monotonic() + 5
        text = ""
        while time.monotonic() < deadline:
            text = self.log_path.read_text() if self.log_path.exists() else ""
            if len(text.splitlines()) >= count and text.endswith("\n"):
                return text.splitlines()
            time.sleep(0.02)
        self.fail(f"expected {count} access log lines at {self.log_path}, got: {text!r}")


class RedactionTest(GatewayCase):
    def test_a_line_holds_no_body_nonce_signature_token_or_handle(self) -> None:
        handle = self.pair()
        turn = json.dumps({"question": QUESTION}).encode()
        status, reply, nonce, signature = self.signed(handle, "POST", "/api/assistants/uat/chat/turn", turn)
        self.assertEqual((status, json.loads(reply)), (200, {"answer": ANSWER}))
        name = base64.urlsafe_b64encode(ATTACHMENT.encode()).decode().rstrip("=")
        attach_path = f"/api/assistants/uat/chat/attach/{name}"
        status, _, attach_nonce, attach_sig = self.signed(handle, "POST", attach_path, b"FILE-BYTES-c0ffee")
        self.assertEqual(status, 200)
        raw = "\n".join(self.lines(5))
        self.assertEqual(len(raw.splitlines()), 5, raw)
        forbidden = {
            "question": QUESTION, "answer": ANSWER, "attachment": ATTACHMENT, "attachment_b64": name,
            "file": "FILE-BYTES", "invite_token": self.token, "invite_digest": hashlib.sha256(self.token.encode()).hexdigest(),
            "handle": handle, "nonce": nonce, "attach_nonce": attach_nonce, "signature": signature,
            "attach_signature": attach_sig, "challenge": self.challenge, "session_proof": self.proof,
            "owner_token": OWNER, "approval": self.approval, "device_key": self.key, "full_fingerprint": self.fingerprint,
        }
        for label, value in forbidden.items():
            self.assertNotIn(value, raw, f"{label} leaked into the access log")
        self.assertNotIn("QUESTION-TEXT", raw)


class FieldTest(GatewayCase):
    def test_b_field_set_and_values(self) -> None:
        handle = self.pair()
        body = json.dumps({"question": QUESTION}).encode()
        self.signed(handle, "POST", "/api/assistants/uat/chat/turn", body)
        records = [json.loads(line) for line in self.lines(4)]
        for record in records:
            self.assertEqual(list(record), list(access_log.FIELDS))
        enroll, challenge, session, turn = records
        self.assertEqual([r["action"] for r in records], ["enroll", "challenge", "session", "turn"])
        self.assertEqual([r["status"] for r in records], [202, 200, 200, 200])
        self.assertEqual(turn["route"], "/api/assistants/uat/chat/turn")
        self.assertEqual(turn["device"], self.fingerprint[:12])
        self.assertEqual(turn["session"], hashlib.sha256(handle.encode()).hexdigest()[:8])
        self.assertEqual(session["session"], turn["session"])
        self.assertEqual((turn["method"], turn["src_ip"], turn["bytes_in"]), ("POST", "local", len(body)))
        self.assertGreater(turn["bytes_out"], len(ANSWER))
        self.assertIsNone(turn["auth_fail"])
        self.assertTrue(turn["ts"].endswith("Z"))
        dt.datetime.fromisoformat(turn["ts"].replace("Z", "+00:00"))

    def test_b_auth_failures_are_named(self) -> None:
        handle = self.pair()
        path = "/api/assistants/uat/threads"
        _, _, nonce, _ = self.signed(handle, "POST", path, b"{}")
        self.assertEqual(self.signed(handle, "POST", path, b"{}", nonce)[0], 409)
        bad = {"X-TA-Session": handle, "X-TA-Nonce": str(uuid.uuid4()), "X-TA-Signature": sign(self.device, "other")}
        self.assertEqual(self.call("POST", path, b"{}", bad)[0], 401)
        stranger = b64_point(ec.generate_private_key(ec.SECP256R1()))
        self.assertEqual(self.control("/mobile/challenge", {"key": stranger})[0], 403)
        self.assertEqual(self.call("POST", "/mobile/enroll", b"", {"Content-Length": "5000"})[0], 400)
        self.assertEqual(self.call("GET", "/etc/passwd?token=abc")[0], 404)
        tail = [json.loads(line) for line in self.lines(9)][-6:]
        self.assertEqual([r["auth_fail"] for r in tail], [None, "replay", "bad_sig", "unknown_key", "size", None])
        self.assertEqual(tail[-1]["route"], "other")

    def test_b_renew_and_feedback_have_their_own_route_names(self) -> None:
        handle = self.pair()
        challenge = self.control("/mobile/challenge", {"key": self.key})[1]["challenge"]
        proof = sign(self.device, "\n".join([RENEW_DOMAIN, handle, challenge, self.key]))
        status, renewed = self.control(
            "/mobile/renew", {"key": self.key, "session": handle, "challenge": challenge, "proof": proof})
        self.assertEqual(status, 200)
        rating = json.dumps({"turn_id": "turn_0123456789abcdef", "feedback": "up"}).encode()
        path = "/api/assistants/uat/threads/thr_0123456789abcdef/feedback"
        self.assertEqual(self.signed(renewed["session"], "POST", path, rating)[0], 200)
        self.assertEqual(self.call("POST", "/mobile/renew", b"", {"Content-Length": "5000"})[0], 400)
        raw = self.lines(7)
        # A line lands just after its response, so records are found by route, not by position.
        records = [json.loads(line) for line in raw]
        renew, = [r for r in records if r["route"] == "/mobile/renew" and r["status"] == 200]
        oversize, = [r for r in records if r["route"] == "/mobile/renew" and r["status"] == 400]
        feedback, = [r for r in records if r["status"] == 200 and r["action"] == "thread_write"]
        self.assertEqual(renew["action"], "renew")
        self.assertEqual(renew["session"], feedback["session"])
        self.assertEqual(feedback["route"], "/api/assistants/uat/threads/{thread}/feedback")
        self.assertEqual(oversize["auth_fail"], "size")
        for value in (handle, renewed["session"], challenge, proof, "0123456789abcdef"):
            self.assertNotIn(value, "\n".join(raw))

    def test_b_a_refused_owner_token_file_is_named_without_its_content(self) -> None:
        handle = self.pair()
        self.lines(3)
        self.owner_file.chmod(0o644)
        self.assertEqual(self.signed(handle, "POST", "/api/assistants/uat/chat/turn", b"{}")[0], 503)
        raw = self.lines(4)[-1]
        record = json.loads(raw)
        self.assertEqual((record["status"], record["auth_fail"]), (503, "owner_token"))
        self.assertNotIn(OWNER, raw)

    def test_b_an_unverified_chat_service_is_named(self) -> None:  # #14093
        handle = self.pair()
        self.lines(3)
        self.peer.return_value = False
        self.assertEqual(self.signed(handle, "POST", "/api/assistants/uat/chat/turn", b"{}")[0], 503)
        raw = self.lines(4)[-1]
        record = json.loads(raw)
        self.assertEqual((record["status"], record["auth_fail"]), (503, "owner_upstream"))
        self.assertFalse(OWNER in raw)

    def test_b_route_templates_keep_only_the_assistant_id(self) -> None:
        cases = {
            ("GET", "/api/assistants/uat/threads/thr_0123456789abcdef"): ("/api/assistants/uat/threads/{thread}", "read"),
            ("GET", "/api/assistants/uat/chat/stream/turn_0123456789abcdef"): ("/api/assistants/uat/chat/stream/{stream}", "read"),
            ("POST", "/api/assistants/uat/threads/thr_0123456789abcdef/name"): ("/api/assistants/uat/threads/{thread}/name", "thread_write"),
            ("POST", "/api/assistants/uat/threads/thr_0123456789abcdef/feedback"): ("/api/assistants/uat/threads/{thread}/feedback", "thread_write"),
            ("POST", "/api/assistants/uat/threads/thr_0123456789abcdef/project/accept"):  # #14797
                ("/api/assistants/uat/threads/{thread}/project/accept", "thread_write"),
            ("POST", "/mobile/renew"): ("/mobile/renew", "renew"),
            ("GET", "/mobile/renew"): ("other", None),
            ("POST", "/api/assistants/uat/threads/thr_0123456789abcdef/turns/turn_0123456789abcdef/request/dismiss"):
                ("/api/assistants/uat/threads/{thread}/turns/{turn}/request/dismiss", "thread_write"),
            ("POST", "/api/assistants/uat/chat/cancel/turn_0123456789abcdef"): ("/api/assistants/uat/chat/cancel/{turn}", "cancel"),
            ("POST", "/api/assistants/uat/chat/attach/c2VjcmV0"): ("/api/assistants/uat/chat/attach/{name}", "attach"),
            ("GET", "/api/assistants/../projects"): ("/api/assistants/{id}/projects", "read"),
            ("GET", "/api/assistants/" + "a" * 65 + "/projects"): ("/api/assistants/{id}/projects", "read"),
            ("GET", "/api/threads?token=abc"): ("other", None),
            ("PUT", "/api/assistants"): ("other", None),
            ("POST", "/api/speech"): ("/api/speech", "speech"),
            ("GET", "/api/speech/controls"): ("/api/speech/controls", "read"),
            ("POST", "/api/speech/controls"): ("other", None),
        }
        for (method, path), expected in cases.items():
            self.assertEqual(access_log.route(method, path), expected, path)

    def test_b_src_ip_only_from_funnel(self) -> None:
        funnel = {"Tailscale-Funnel-Request": "?1", "X-Forwarded-For": "203.0.113.7, 10.0.0.1"}
        self.assertEqual(access_log.source(funnel), "203.0.113.0/24")
        self.assertEqual(access_log.source({"X-Forwarded-For": "203.0.113.7"}), "tailnet")
        self.assertEqual(access_log.source({}), "local")
        self.assertEqual(access_log.source({"Tailscale-Funnel-Request": "?1", "X-Forwarded-For": "a b"}), "invalid")

    def test_b_addresses_are_shortened_to_their_network(self) -> None:
        cases = {
            "203.0.113.7": "203.0.113.0/24",
            "2001:db8:1234:5678:9abc:def0:1234:5678": "2001:db8:1234::/48",
            "::ffff:203.0.113.7": "203.0.113.0/24",
            "::ffff:cb00:7107": "203.0.113.0/24",
            "2002:cb00:7107::1": "203.0.113.0/24",  # 6to4: its /48 is the whole IPv4 address
            "2001:db8:1234:5678::1%eth0-name": "2001:db8:1234::/48",
            "203.0.113.7:4711": "invalid",
            "[2001:db8::1]": "invalid",
            "203.0.113.007x": "invalid",
            "": "invalid",
        }
        for text, expected in cases.items():
            headers = {"Tailscale-Funnel-Request": "?1", "X-Forwarded-For": text}
            self.assertEqual(access_log.source(headers), expected, text)

    def test_b_no_full_address_reaches_the_file(self) -> None:
        clients = ("203.0.113.7", "2001:db8:1234:5678::9", "::ffff:198.51.100.23", "192.0.2.44:99", "192.0.2.45, 192.0.2.46")
        for count, client in enumerate(clients, 1):
            self.call("GET", "/api/threads?from=" + client.split(",")[0],
                      headers={"Tailscale-Funnel-Request": "?1", "X-Forwarded-For": client})
            self.lines(count)
        self.call("GET", "/nope", headers={"X-Forwarded-For": "192.0.2.47"})
        raw = "\n".join(self.lines(6))
        self.assertEqual([json.loads(line)["src_ip"] for line in raw.splitlines()],
                         ["203.0.113.0/24", "2001:db8:1234::/48", "198.51.100.0/24", "invalid", "192.0.2.0/24", "tailnet"])
        for address in ("203.0.113.7", "5678::9", "198.51.100.23", "c633:6417", "192.0.2.4"):
            self.assertNotIn(address, raw)


class ModeTest(GatewayCase):
    def test_c_file_0600_and_dir_0700(self) -> None:
        self.assertEqual(self.call("GET", "/nope")[0], 404)
        self.lines(1)
        self.assertEqual(stat.S_IMODE(self.log_path.stat().st_mode), 0o600)
        self.assertEqual(stat.S_IMODE(self.log_path.parent.stat().st_mode), 0o700)


class LogDirCase(unittest.TestCase):
    """An ``AccessLog`` path in a fresh temp dir; no gateway."""

    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory(prefix="ta-m50-rot-")
        self.addCleanup(tmp.cleanup)
        self.path = Path(tmp.name) / "logs" / "access.jsonl"

    @staticmethod
    def record(when: dt.datetime | None = None) -> dict:
        when = when or dt.datetime.now(dt.timezone.utc)
        return {"ts": when.isoformat(timespec="milliseconds").replace("+00:00", "Z"), "route": "other"}

    def aged(self, name: str, days: float) -> Path:
        path = self.path.parent / name
        with gzip.open(path, "wt") as out:
            out.write("{}\n")
        stamp = time.time() - days * 86400
        os.utime(path, (stamp, stamp))
        return path


class RotationTest(LogDirCase):
    def test_d_daily_rotation_gzips_and_keeps_30_days(self) -> None:
        log = access_log.AccessLog(self.path)
        yesterday = dt.datetime.now(dt.timezone.utc) - dt.timedelta(days=1)
        self.assertTrue(log.write(self.record(yesterday)))
        os.utime(self.path, (yesterday.timestamp(), yesterday.timestamp()))
        expired = self.aged("access-20200101T000000000000Z.jsonl.gz", 31)
        kept = self.aged("access-20200102T000000000000Z.jsonl.gz", 29)
        self.assertTrue(log.write(self.record()))
        self.assertFalse(expired.exists())
        self.assertTrue(kept.exists())
        fresh = [p for p in log.rotated() if p != kept]
        self.assertEqual(len(fresh), 1)
        self.assertEqual(stat.S_IMODE(fresh[0].stat().st_mode), 0o600)
        with gzip.open(fresh[0], "rt") as rotated:
            self.assertEqual(json.loads(rotated.read())["ts"], self.record(yesterday)["ts"])
        self.assertEqual(len(self.path.read_text().splitlines()), 1)
        self.assertEqual(list(self.path.parent.glob("access-*.jsonl")), [])
        self.assertEqual(len(access_log.read_since(log, 2 * 86400)), 2)

    def test_d_size_rotation(self) -> None:
        log = access_log.AccessLog(self.path, max_bytes=300)
        for _ in range(20):
            self.assertTrue(log.write(self.record()))
        self.assertLessEqual(self.path.stat().st_size, 300)
        self.assertGreaterEqual(len(log.rotated()), 1)
        self.assertEqual(len(access_log.read_since(log, 3600)), 20)

    def test_d_log_subcommand_prints_a_table(self) -> None:
        log = access_log.AccessLog(self.path)
        log.write({**self.record(), "status": 200, "action": "read"})
        log.write(self.record(dt.datetime.now(dt.timezone.utc) - dt.timedelta(hours=3)))
        out = subprocess.run(
            [sys.executable, "-B", str(HERE / "mobile_gateway.py"), "--access-log", str(self.path), "log", "--since", "1h"],
            capture_output=True, text=True, timeout=30, check=True,
            env={**os.environ, "HOME": str(self.path.parent), "PYTHONPATH": os.pathsep.join(p for p in sys.path if p)},
        ).stdout.splitlines()
        self.assertEqual(out[0].split(), list(access_log.FIELDS))
        self.assertEqual(len(out), 2)
        self.assertIn("read", out[1].split())

    def test_d_serve_writes_to_the_access_log_argument_or_the_default_path(self) -> None:
        self.path.parent.mkdir(parents=True)
        key = b64_point(ec.generate_private_key(ec.SECP256R1()))
        enrollment = self.path.parent / "enrollment.json"
        enrollment.write_text(json.dumps(
            {"user": pwd.getpwuid(os.getuid()).pw_name, "uid": str(os.getuid()), "publicKey": key}))
        base = ["mobile_gateway.py", "--state-dir", str(self.path.parent / "state"), "--enrollment", str(enrollment)]
        for extra, expected in (([], access_log.DEFAULT_PATH), (["--access-log", str(self.path)], self.path)):
            umask = os.umask(0o077)
            try:
                with mock.patch("sys.argv", [*base, *extra, "serve", "--port", "0"]), \
                        mock.patch.object(mobile_gateway, "MobileServer") as server:
                    mobile_gateway.main()
            finally:
                os.umask(umask)
            self.assertEqual(server.call_args.args[2], expected)
        self.assertEqual(access_log.DEFAULT_PATH,
                         Path.home() / "Library/Logs/Trusty Mobile Gateway/access.jsonl")


class BoundTest(LogDirCase):
    """The total size and age bound holds through failures, idle time and bad files."""

    def blob(self, name: str, days: float, size: int) -> Path:
        path = self.path.parent / name
        path.write_bytes(os.urandom(size))
        stamp = time.time() - days * 86400
        os.utime(path, (stamp, stamp))
        return path

    def test_f_gzip_failure_leaves_no_orphan_beyond_retention(self) -> None:
        log = access_log.AccessLog(self.path)
        yesterday = dt.datetime.now(dt.timezone.utc) - dt.timedelta(days=1)
        self.assertTrue(log.write(self.record(yesterday)))
        os.utime(self.path, (yesterday.timestamp(), yesterday.timestamp()))
        real = gzip.GzipFile.write

        def broken(self, data):
            real(self, data)
            raise OSError(28, "No space left on device")

        with mock.patch.object(gzip.GzipFile, "write", broken), contextlib.redirect_stderr(io.StringIO()):
            log.write(self.record())
        left = sorted(p.name for p in self.path.parent.iterdir())
        self.assertEqual([n for n in left if n.endswith((".gz", ".tmp"))], [], left)
        old = time.time() - 31 * 86400
        for name in left:
            os.utime(self.path.parent / name, (old, old))
        log.prune()
        self.assertEqual([p.name for p in self.path.parent.glob("access-*")], [])

    def test_f_size_cap_deletes_the_oldest_rotated_files_first(self) -> None:
        self.path.parent.mkdir(parents=True)
        files = [self.blob(f"access-2026120{i}T000000000000Z.jsonl.gz", 10 - i, 400) for i in range(1, 7)]
        log = access_log.AccessLog(self.path, max_bytes=300, max_total_bytes=1500)
        self.assertEqual([p for p in files if p.exists()], files[-3:])
        for _ in range(60):
            self.assertTrue(log.write(self.record()))
            total = sum(p.stat().st_size for p in self.path.parent.iterdir())
            self.assertLessEqual(total, 1500)
        self.assertFalse(files[-3].exists())

    def test_f_prune_runs_at_start(self) -> None:
        self.path.parent.mkdir(parents=True)
        expired = self.aged("access-20200101T000000000000Z.jsonl.gz", 31)
        kept = self.aged("access-20200102T000000000000Z.jsonl.gz", 29)
        access_log.AccessLog(self.path)
        self.assertEqual((expired.exists(), kept.exists()), (False, True))

    def test_f_read_since_skips_a_truncated_gz(self) -> None:
        log = access_log.AccessLog(self.path)
        self.assertTrue(log.write(self.record()))
        broken = self.path.parent / "access-20261208T000000000000Z.jsonl.gz"
        with gzip.open(broken, "wt") as out:
            for _ in range(200):
                out.write(json.dumps(self.record()) + "\n")
        broken.write_bytes(broken.read_bytes()[:-40])
        stderr = io.StringIO()
        with contextlib.redirect_stderr(stderr):
            records = access_log.read_since(log, 3600)
        self.assertGreaterEqual(len(records), 1)
        self.assertIn(broken.name, stderr.getvalue())


class FailOpenTest(GatewayCase):
    log_name = "blocker/access.jsonl"

    def test_e_write_error_does_not_change_the_response(self) -> None:
        (self.tmp / "blocker").write_text("a file where the log dir should be")
        stderr = io.StringIO()
        with mock.patch("sys.stderr", stderr):
            handle = self.pair()
            status, reply, _, _ = self.signed(handle, "POST", "/api/assistants/uat/chat/turn", b'{"question":"q"}')
            missing = self.call("GET", "/nope")[0]
        self.assertEqual((status, json.loads(reply), missing), (200, {"answer": ANSWER}, 404))
        self.assertFalse(self.log_path.exists())
        self.assertEqual(len(stderr.getvalue().splitlines()), 1, stderr.getvalue())

    def test_e_entry_error_does_not_change_the_response(self) -> None:
        handle = self.pair()
        with mock.patch.object(access_log, "entry", side_effect=RuntimeError("boom")), \
                contextlib.redirect_stderr(io.StringIO()):
            status, reply, _, _ = self.signed(handle, "POST", "/api/assistants/uat/chat/turn", b'{"question":"q"}')
        self.assertEqual((status, json.loads(reply)), (200, {"answer": ANSWER}))


if __name__ == "__main__":
    unittest.main()
