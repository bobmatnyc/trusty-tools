# #14140: offline tests for tc_signer.py. A fake upstream (local HTTP server) stands in for Bedrock; no AWS call.
"""Run: python3 -I -m unittest discover -s scripts/trusty-cloud/signer/tests -v"""
from __future__ import annotations

import binascii
import datetime
import http.client
import http.server
import io
import json
import os
import re
import signal
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from decimal import Decimal

HERE = os.path.dirname(os.path.abspath(__file__))
SIGNER = os.path.join(os.path.dirname(HERE), "tc_signer.py")
UDS_FORWARD = os.path.join(os.path.dirname(HERE), "uds_forward.py")
FAKE_TUNNEL = os.path.join(HERE, "fake_tunnel.py")
sys.path.insert(0, os.path.dirname(HERE))
import tc_signer  # noqa: E402

KEY_ID, SECRET, TOKEN = "ASIAFAKEKEYID0000000", "fake-secret-0123456789abcdef", "fake-session-token-ZZZ999"
ERGO = "/model/us.amazon.ergo-1.0"
PROMPT = "PROMPT-TEXT-must-not-be-logged"
FAIL_FAST_BOUND_S = 1.0          # a request to a killed signer or through a dropped tunnel must fail within this


def utcnow() -> datetime.datetime:
    return datetime.datetime.now(datetime.timezone.utc)


def cred_json(minutes: float = 29, wrap: bool = True, key: str = KEY_ID) -> bytes:
    exp = (utcnow() + datetime.timedelta(minutes=minutes)).strftime("%Y-%m-%dT%H:%M:%SZ")
    inner = {"AccessKeyId": key, "SecretAccessKey": SECRET, "SessionToken": TOKEN, "Expiration": exp}
    return json.dumps({"Credentials": inner, "AssumedRoleUser": {"Arn": "x"}} if wrap else inner).encode()


def frame(headers: dict[str, str], payload: bytes) -> bytes:
    """One AWS event-stream frame with string headers."""
    h = b"".join(bytes([len(k)]) + k.encode() + bytes([7]) + struct.pack(">H", len(v)) + v.encode()
                 for k, v in headers.items())
    prelude = struct.pack(">II", 12 + len(h) + len(payload) + 4, len(h))
    prelude += struct.pack(">I", binascii.crc32(prelude))
    msg = prelude + h + payload
    return msg + struct.pack(">I", binascii.crc32(msg))


def event(kind: str, body: dict) -> bytes:
    return frame({":message-type": "event", ":event-type": kind, ":content-type": "application/json"},
                 json.dumps(body).encode())


USAGE = {"inputTokens": 1000, "outputTokens": 500, "cacheReadInputTokens": 2000, "cacheWriteInputTokens": 400,
         "cacheDetails": [{"ttl": "30m", "inputTokens": 400}], "totalTokens": 3900}
USAGE_COST = Decimal("0.003366")  # 1000*1.10 + 500*3.30 + 2000*0.033 + 400*1.375, per 1M


class FakeBedrock(http.server.ThreadingHTTPServer):
    """Records each request; answers with self.reply = (status, headers, body)."""

    def __init__(self) -> None:
        super().__init__(("127.0.0.1", 0), FakeHandler)
        self.requests: list[tuple[str, dict[str, str], bytes]] = []
        self.reply = (200, {"content-type": "application/json"},
                      json.dumps({"output": {"message": {}}, "usage": USAGE}).encode())
        threading.Thread(target=self.serve_forever, args=(0.05,), daemon=True).start()


class FakeHandler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    server: FakeBedrock

    def log_message(self, *args: object) -> None:
        return

    def do_POST(self) -> None:
        body = self.rfile.read(int(self.headers["content-length"]))
        self.server.requests.append((self.path, {k.lower(): v for k, v in self.headers.items()}, body))
        status, headers, data = self.server.reply
        self.send_response(status)
        for k, v in headers.items():
            self.send_header(k, v)
        self.send_header("content-length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


def body(max_tokens: int = 1000) -> bytes:
    return json.dumps({"messages": [{"role": "user", "content": [{"text": PROMPT}]}],
                       "inferenceConfig": {"maxTokens": max_tokens}}).encode()


class SignerCase(unittest.TestCase):
    """An in-process signer in front of a fake upstream."""

    def make(self, budget: str = "3.00", deadline_s: float = 60) -> None:
        self.upstream = FakeBedrock()
        self.out = io.StringIO()
        creds = tc_signer.read_credentials(cred_json(), utcnow())
        self.signer = tc_signer.Signer(creds, port=0, budget=Decimal(budget), deadline_s=deadline_s,
                                       upstream=("http", "127.0.0.1", self.upstream.server_address[1]), out=self.out)
        self.signer.start()
        self.addCleanup(self.upstream.server_close)
        self.addCleanup(self.upstream.shutdown)
        self.addCleanup(self.signer.close, "test")

    def post(self, path: str, data: bytes, port: int = 0) -> tuple[int, dict[str, str], bytes]:
        conn = http.client.HTTPConnection("127.0.0.1", port or self.signer.port, timeout=5)
        conn.request("POST", path, data, {"content-type": "application/json",
                                          "authorization": "AWS4-HMAC-SHA256 Credential=dummy/20261223/us-east-1/"
                                                           "bedrock/aws4_request, SignedHeaders=host, Signature=0"})
        resp = conn.getresponse()
        out = resp.status, {k.lower(): v for k, v in resp.getheaders()}, resp.read()
        conn.close()
        return out

    def records(self) -> list[dict]:
        return [json.loads(line) for line in self.out.getvalue().splitlines()]

    def calls(self) -> list[dict]:
        return [r for r in self.records() if r.get("event") == "call"]


class ProxyTests(SignerCase):
    def test_should_refuse_403_and_log_when_path_is_not_ergo(self) -> None:
        self.make()
        for path in ("/model/us.anthropic.claude-sonnet-5-5/converse", f"{ERGO}/invoke", "/model/x/../ergo"):
            status, _, data = self.post(path, body())
            self.assertEqual(status, 403, data)
            self.assertIn(b"TC-SIGNER-MODEL-NOT-ALLOWED", data)
        self.assertEqual(self.upstream.requests, [])
        self.assertEqual(sum(r.get("event") == "path_refused" for r in self.records()), 3)

    def test_should_refuse_with_clear_error_and_no_upstream_call_when_call_could_pass_budget(self) -> None:
        self.make(budget="0.01")
        status, headers, data = self.post(f"{ERGO}/converse", body(max_tokens=10_000))
        self.assertEqual(status, 400, data)
        self.assertEqual(headers["x-amzn-errortype"], "TcSignerRefusal")
        msg = json.loads(data)["message"]
        self.assertIn("TC-SIGNER-BUDGET-EXHAUSTED", msg)
        self.assertIn("0.01 USD budget", msg)
        self.assertEqual(self.upstream.requests, [], "a refused call must not reach upstream")

    def test_should_stop_signing_when_spend_reaches_budget(self) -> None:
        self.make(budget="0.01")
        statuses = [self.post(f"{ERGO}/converse", body())[0] for _ in range(10)]
        self.assertIn(400, statuses)
        accepted = statuses.index(400)
        self.assertGreater(accepted, 0)
        self.assertEqual(len(self.upstream.requests), accepted)
        self.assertLessEqual(self.signer.budget.spent, Decimal("0.01"))
        self.assertTrue(all(s == 400 for s in statuses[accepted:]))

    def test_should_refuse_every_call_and_end_wait_when_deadline_passed(self) -> None:
        self.make(deadline_s=0.3)
        self.assertEqual(self.signer.wait(), "deadline")
        status, _, data = self.post(f"{ERGO}/converse", body())
        self.assertEqual(status, 400)
        self.assertIn(b"TC-SIGNER-DEADLINE-PASSED", data)
        self.assertEqual(self.upstream.requests, [])

    def test_should_price_ergo_unary_usage_with_cache_fields(self) -> None:
        self.make()
        status, _, _ = self.post(f"{ERGO}/converse", body())
        self.assertEqual(status, 200)
        [call] = self.calls()
        self.assertEqual(Decimal(call["cost_usd"]), USAGE_COST)
        self.assertFalse(call["cost_is_worst_case"])
        self.assertEqual((call["input_tokens"], call["output_tokens"], call["cache_read_tokens"],
                          call["cache_write_tokens"]), (1000, 500, 2000, 400))
        self.assertEqual(Decimal(call["budget_left_usd"]), Decimal("3.00") - USAGE_COST)
        for key in ("time", "model", "latency_ms", "refused"):
            self.assertIn(key, call)

    def test_should_pass_stream_unchanged_and_price_metadata_usage(self) -> None:
        self.make()
        frames = (event("messageStart", {"role": "assistant"})
                  + event("contentBlockDelta", {"contentBlockIndex": 0, "delta": {"text": "ok"}})
                  + event("messageStop", {"stopReason": "end_turn"})
                  + event("metadata", {"usage": USAGE, "metrics": {"latencyMs": 5}}))
        self.upstream.reply = (200, {"content-type": "application/vnd.amazon.eventstream"}, frames)
        status, _, data = self.post(f"{ERGO}/converse-stream", body())
        self.assertEqual(status, 200)
        self.assertEqual(data, frames)
        [call] = self.calls()
        self.assertEqual(Decimal(call["cost_usd"]), USAGE_COST)

    def test_should_charge_worst_case_when_usage_has_unknown_field(self) -> None:
        self.make()
        self.upstream.reply = (200, {}, json.dumps({"usage": {**USAGE, "newField": 7}}).encode())
        self.post(f"{ERGO}/converse", body())
        [call] = self.calls()
        self.assertTrue(call["cost_is_worst_case"])
        self.assertEqual(call["refused"], "usage_unknown_field")
        self.assertEqual(Decimal(call["cost_usd"]), tc_signer.worst_case(body(), json.loads(body())))

    def test_should_sign_upstream_and_keep_secrets_out_of_log_and_error_reply(self) -> None:
        self.make()
        self.post(f"{ERGO}/converse", body())
        self.upstream.reply = (403, {"x-amzn-errortype": "AccessDeniedException"},
                               json.dumps({"message": f"bad token {TOKEN} for 123456789012"}).encode())
        status, _, data = self.post(f"{ERGO}/converse", body())
        self.assertEqual(status, 403)
        self.signer.close("test")
        path, headers, _ = self.upstream.requests[0]
        self.assertEqual(path, f"{ERGO}/converse")
        self.assertTrue(headers["authorization"].startswith(f"AWS4-HMAC-SHA256 Credential={KEY_ID}/"))
        self.assertEqual(headers["x-amz-security-token"], TOKEN)
        log = self.out.getvalue()
        for secret in (KEY_ID, SECRET, TOKEN, PROMPT):
            self.assertNotIn(secret, log)
        self.assertNotIn(TOKEN.encode(), data)
        self.assertNotIn(b"123456789012", data)


class CredentialTests(unittest.TestCase):
    def refused(self, raw: bytes) -> str:
        with self.assertRaises(SystemExit) as ctx:
            tc_signer.read_credentials(raw, utcnow())
        text = str(ctx.exception.code)
        for secret in (KEY_ID, SECRET, TOKEN):
            self.assertNotIn(secret, text)
        return text

    def test_should_refuse_expired_or_incomplete_credentials(self) -> None:
        self.assertIn("expired", self.refused(cred_json(minutes=-1)))
        self.assertIn("needs", self.refused(json.dumps({"AccessKeyId": KEY_ID}).encode()))
        self.assertIn("not JSON", self.refused(b"AWS_SECRET_ACCESS_KEY=x"))

    def test_should_accept_assume_role_output_and_bare_credentials(self) -> None:
        for wrap in (True, False):
            creds = tc_signer.read_credentials(cred_json(wrap=wrap), utcnow())
            self.assertEqual(creds.secrets(), (KEY_ID, SECRET, TOKEN))
            self.assertNotIn(SECRET, repr(creds))


class ProcessTests(unittest.TestCase):
    """The CLI as a process: credentials on stdin, the deadline exit, and a kill."""

    def spawn(self, *args: str) -> tuple[subprocess.Popen, str, int]:
        log = os.path.join(tempfile.mkdtemp(), "signer.jsonl")
        proc = subprocess.Popen([sys.executable, "-I", SIGNER, "--port", "0", "--log", log, *args],
                                stdin=subprocess.PIPE, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
        self.addCleanup(proc.stderr.close)
        self.addCleanup(lambda: proc.poll() is None and proc.kill())
        proc.stdin.write(cred_json())
        proc.stdin.close()
        end = time.monotonic() + 5
        while time.monotonic() < end:
            if os.path.exists(log) and os.path.getsize(log):
                with open(log, encoding="utf-8") as f:
                    return proc, log, json.loads(f.readline())["port"]
            time.sleep(0.02)
        self.fail(f"signer did not start: {proc.stderr.read() if proc.poll() is not None else 'running'}")

    def test_should_fail_fast_with_connection_refused_after_signer_is_killed(self) -> None:
        proc, _, port = self.spawn()
        proc.send_signal(signal.SIGKILL)
        proc.wait(timeout=5)
        start = time.monotonic()
        conn = http.client.HTTPConnection("127.0.0.1", port, timeout=FAIL_FAST_BOUND_S)
        with self.assertRaises(ConnectionRefusedError):
            conn.request("POST", f"{ERGO}/converse", body())
        self.assertLess(time.monotonic() - start, FAIL_FAST_BOUND_S)

    def test_should_exit_with_code_3_and_log_stop_at_deadline(self) -> None:
        proc, log, _ = self.spawn("--deadline-min", "0.01")
        self.assertEqual(proc.wait(timeout=tc_signer.STOP_GRACE + 5), tc_signer.EXIT_DEADLINE)
        with open(log, encoding="utf-8") as f:
            text = f.read()
        self.assertEqual(json.loads(text.splitlines()[-1])["reason"], "deadline")
        for secret in (KEY_ID, SECRET, TOKEN):
            self.assertNotIn(secret, text)

    def test_should_refuse_to_start_on_an_expired_credential_from_stdin(self) -> None:
        proc = subprocess.run([sys.executable, "-I", SIGNER, "--port", "0"], input=cred_json(minutes=-5),
                              capture_output=True, timeout=10)
        self.assertNotEqual(proc.returncode, 0)
        self.assertIn(b"already expired", proc.stderr)
        self.assertNotIn(SECRET.encode(), proc.stderr + proc.stdout)


class DriverTests(SignerCase):
    """#14692: one connection of the driver, held for its life; its end, whatever the cause, ends the signer."""

    def hold(self, port: int = 0) -> tuple[int, http.client.HTTPConnection]:
        conn = http.client.HTTPConnection("127.0.0.1", port or self.signer.port, timeout=5)
        self.addCleanup(conn.close)
        conn.request("GET", "/tc-run/driver")
        reply = conn.getresponse()
        reply.read()
        return reply.status, conn

    def run_to_the_end(self) -> threading.Thread:
        """What `main` does: wait, then close for the reason that `wait` gives."""
        done = threading.Thread(target=lambda: self.signer.close(self.signer.wait()), daemon=True)
        done.start()
        return done

    def test_should_end_with_the_reason_driver_gone_when_the_connection_closes(self) -> None:
        self.make()
        done = self.run_to_the_end()
        status, conn = self.hold()
        self.assertEqual(status, 200)
        self.assertEqual(self.post(f"{ERGO}/converse", body())[0], 200)
        done.join(0.5)
        self.assertTrue(done.is_alive(), "the driver lives, and the signer ended")
        conn.sock.close()
        done.join(5)
        self.assertFalse(done.is_alive(), "nobody holds the signer, and it lives on")
        self.assertEqual([(r["event"], r["reason"]) for r in self.records()[-2:]],
                         [("ending", "driver_gone"), ("stop", "driver_gone")])

    def test_should_admit_no_call_on_an_open_connection_once_the_driver_is_gone(self) -> None:
        """The port is closed then; a connection from before still reaches its thread, and must reach no model."""
        self.make()
        done = self.run_to_the_end()
        _, held = self.hold()
        early = http.client.HTTPConnection("127.0.0.1", self.signer.port, timeout=5)
        self.addCleanup(early.close)
        early.request("POST", f"{ERGO}/converse", body())
        self.assertEqual(early.getresponse().read() and len(self.upstream.requests), 1)
        held.sock.close()
        done.join(5)
        early.request("POST", f"{ERGO}/converse", body())
        reply = early.getresponse()
        self.assertEqual((reply.status, b"TC-SIGNER-SIGNER-STOPPED" in reply.read(), len(self.upstream.requests)), (400, True, 1))

    def test_should_refuse_a_second_holder_and_live_on_when_it_leaves(self) -> None:
        self.make()
        done = self.run_to_the_end()
        self.assertEqual(self.hold()[0], 200)
        status, second = self.hold()
        self.assertEqual(status, 409)
        second.close()
        done.join(0.5)
        self.assertTrue(done.is_alive(), "a stranger ended the signer")
        self.assertEqual([r["refused"] for r in self.records() if r["event"] == "refused"], ["driver_held"])

    def test_should_give_the_place_to_nobody_once_the_run_is_over(self) -> None:
        self.make()
        self.signer.budget.stop("driver_gone")
        self.assertEqual(self.hold()[0], 400)

    def test_should_end_when_the_place_was_given_and_the_reply_could_not_be_sent(self) -> None:
        """An error arm: a holder that is gone before it gets its answer must not count as a living driver."""
        self.make()
        done = self.run_to_the_end()
        real = tc_signer.Handler._reply
        self.addCleanup(setattr, tc_signer.Handler, "_reply", real)

        def broken(*_args: object) -> None:
            raise BrokenPipeError
        tc_signer.Handler._reply = broken
        with self.assertRaises((OSError, http.client.HTTPException)):
            self.hold()
        done.join(5)
        self.assertEqual((self.signer.driver, done.is_alive()), (True, False), "the place is taken, and the signer lives on")

    def test_should_end_when_the_connection_is_reset_and_not_closed(self) -> None:
        """An error arm: the read then raises, and does not say `end`."""
        self.make()
        done = self.run_to_the_end()
        _, conn = self.hold()
        conn.sock.setsockopt(socket.SOL_SOCKET, socket.SO_LINGER, struct.pack("ii", 1, 0))
        conn.sock.close()
        done.join(5)
        self.assertFalse(done.is_alive(), "the driver is gone, and the signer lives on")

    def test_should_keep_the_first_of_two_reasons(self) -> None:
        self.make()
        self.signer.end("driver_gone")
        self.signer.end("signal")
        self.assertEqual(self.signer.wait(), "driver_gone")

    def test_should_not_take_an_idle_driver_for_a_gone_one(self) -> None:
        """No bytes for longer than the client timeout: a driver that is slow, stopped or on a sleeping Mac."""
        self.make()
        done = self.run_to_the_end()
        real, tc_signer.Handler.timeout = tc_signer.Handler.timeout, 0.2
        self.addCleanup(setattr, tc_signer.Handler, "timeout", real)
        self.assertEqual(self.hold()[0], 200)
        done.join(1)
        self.assertTrue(done.is_alive())

    def test_should_keep_the_first_reason_when_a_signal_comes_later(self) -> None:
        log = os.path.join(tempfile.mkdtemp(), "signer.jsonl")
        proc = subprocess.Popen([sys.executable, "-I", SIGNER, "--port", "0", "--log", log], stdin=subprocess.PIPE,
                                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        self.addCleanup(lambda: proc.poll() is None and proc.kill())
        proc.stdin.write(cred_json())
        proc.stdin.close()
        rows = lambda: [json.loads(x) for x in open(log, encoding="utf-8")] if os.path.exists(log) else []  # noqa: E731
        end = time.monotonic() + 10
        while not rows() and time.monotonic() < end:
            time.sleep(0.02)
        _, conn = self.hold(rows()[0]["port"])
        conn.sock.close()
        while proc.poll() is None and len(rows()) < 2 and time.monotonic() < end:
            time.sleep(0.01)
        proc.poll() is None and proc.send_signal(signal.SIGTERM)
        self.assertEqual(proc.wait(timeout=8), 0)
        self.assertEqual(rows()[-1]["reason"], "driver_gone")


class TunnelTests(SignerCase):
    """client -> uds_forward.py (container loopback) -> unix socket (fake ssh -R) -> signer. Killing the fake
    tunnel is a tunnel drop."""

    def spawn(self, *cmd: str) -> subprocess.Popen:
        proc = subprocess.Popen([sys.executable, "-I", *cmd], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        self.addCleanup(proc.stdout.close)
        self.addCleanup(lambda: proc.poll() is None and proc.kill())
        return proc

    def test_should_fail_fast_then_refuse_when_tunnel_drops(self) -> None:
        self.make()
        sock = os.path.join(tempfile.mkdtemp(), "signer.sock")
        tunnel = self.spawn(FAKE_TUNNEL, sock, str(self.signer.port))
        self.assertEqual(tunnel.stdout.readline().strip(), b"ready")
        forward = self.spawn(UDS_FORWARD, "--socket", sock, "--port", "0")
        port = json.loads(forward.stdout.readline())["port"]
        self.assertEqual(self.post(f"{ERGO}/converse", body(), port=port)[0], 200)

        tunnel.send_signal(signal.SIGKILL)
        tunnel.wait(timeout=5)
        start = time.monotonic()
        with self.assertRaises((ConnectionError, http.client.HTTPException)):
            self.post(f"{ERGO}/converse", body(), port=port)
        self.assertLess(time.monotonic() - start, FAIL_FAST_BOUND_S)
        self.assertEqual(forward.wait(timeout=FAIL_FAST_BOUND_S), 4)
        self.assertEqual(json.loads(forward.stdout.readline())["event"], "tunnel_down")

        start = time.monotonic()
        with self.assertRaises(ConnectionRefusedError):
            self.post(f"{ERGO}/converse", body(), port=port)
        self.assertLess(time.monotonic() - start, FAIL_FAST_BOUND_S)
        self.assertEqual(len(self.upstream.requests), 1, "nothing after the drop reaches upstream")

    def test_should_leave_when_the_socket_file_is_gone_also_with_an_open_connection(self) -> None:
        """An acceptance criterion of #14692: the tunnel's end removes the file. An open connection would keep the ssh alive, so it is cut too."""
        self.make()
        sock = os.path.join(tempfile.mkdtemp(), "signer.sock")
        tunnel = self.spawn(FAKE_TUNNEL, sock, str(self.signer.port))
        self.assertEqual(tunnel.stdout.readline().strip(), b"ready")
        forward = self.spawn(UDS_FORWARD, "--socket", sock, "--port", "0")
        port = json.loads(forward.stdout.readline())["port"]
        with socket.create_connection(("127.0.0.1", port), timeout=5) as client:
            client.sendall(b"POST ")
            time.sleep(0.5)
            self.assertIsNone(forward.poll(), "the file is there")
            os.unlink(sock)
            self.assertEqual(forward.wait(timeout=2), 4)
            self.assertEqual(client.recv(1), b"")
        self.assertEqual(json.loads(forward.stdout.readline()), {"event": "tunnel_down", "error": "the socket file is gone"})



class SilentSocket:
    """A unix-socket listener that accepts and never answers: the node's sshd holding a dead -R listener."""

    def __init__(self, path: str, drip: float = 0.0, drips: int = 0) -> None:
        self.path, self.drip, self.drips, self.accepted = path, drip, drips, 0
        self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.sock.bind(path)
        self.sock.listen(8)
        self.held: list[socket.socket] = []
        threading.Thread(target=self._serve, daemon=True).start()

    def _serve(self) -> None:
        while True:
            try:
                conn, _ = self.sock.accept()
            except OSError:
                return
            self.accepted += 1
            self.held.append(conn)
            if self.drips:
                threading.Thread(target=self._drip, args=(conn,), daemon=True).start()

    def _drip(self, conn: socket.socket) -> None:
        """Answer one byte every `drip` s, then a final line: slow, never idle."""
        conn.recv(65536)
        for _ in range(self.drips):
            time.sleep(self.drip)
            conn.sendall(b"x")
        conn.sendall(b"done\n")
        conn.close()

    def close(self) -> None:
        self.sock.close()
        for c in self.held:
            c.close()


class IdleTimeoutTests(unittest.TestCase):
    """uds_forward.py --idle-timeout: the client timeout of a non-streaming call, with no tcode change (#14140)."""

    IDLE = 0.5

    def forward(self, sock: str) -> tuple[subprocess.Popen, int]:
        proc = subprocess.Popen([sys.executable, "-I", UDS_FORWARD, "--socket", sock, "--port", "0",
                                 "--idle-timeout", str(self.IDLE)], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        self.addCleanup(proc.wait)
        self.addCleanup(proc.stdout.close)
        self.addCleanup(lambda: proc.poll() is None and proc.kill())
        return proc, json.loads(proc.stdout.readline())["port"]

    def test_should_cut_a_silent_call_after_the_idle_timeout_and_exit_5(self) -> None:
        sock = os.path.join(tempfile.mkdtemp(), "signer.sock")
        silent = SilentSocket(sock)
        self.addCleanup(silent.close)
        proc, port = self.forward(sock)
        start = time.monotonic()
        conn = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
        with self.assertRaises((ConnectionError, http.client.HTTPException)):
            conn.request("POST", f"{ERGO}/converse", body())
            conn.getresponse()
        took = time.monotonic() - start
        self.assertGreaterEqual(took, self.IDLE * 0.9)
        self.assertLess(took, self.IDLE + FAIL_FAST_BOUND_S + 1.0)
        self.assertEqual(proc.wait(timeout=2), 5)
        lines = [json.loads(x) for x in proc.stdout.read().splitlines()]
        self.assertEqual(lines[-1]["event"], "idle_timeout")
        with self.assertRaises(ConnectionRefusedError):
            socket.create_connection(("127.0.0.1", port), timeout=1)
        self.assertEqual(silent.accepted, 1, "no further connection reaches the dead tunnel")

    def test_should_keep_a_slow_reply_that_is_never_idle(self) -> None:
        sock = os.path.join(tempfile.mkdtemp(), "signer.sock")
        slow = SilentSocket(sock, drip=self.IDLE * 0.5, drips=5)   # 1.25 s total, never 0.5 s silent
        self.addCleanup(slow.close)
        proc, port = self.forward(sock)
        client = socket.create_connection(("127.0.0.1", port), timeout=5)
        client.sendall(b"request")
        got = b""
        while chunk := client.recv(65536):
            got += chunk
        client.close()
        self.assertEqual(got, b"xxxxxdone\n")
        self.assertIsNone(proc.poll(), "an active connection must not stop the forwarder")



FAKE_BEDROCK = os.path.join(os.path.dirname(HERE), "fake_bedrock.py")


class FakeUpstreamTests(unittest.TestCase):
    """#14140: --upstream is loopback only, and the committed fake Bedrock answers what the signer forwards."""

    def test_should_accept_only_a_loopback_upstream(self) -> None:
        for url, want in (("http://127.0.0.1:8790", ("http", "127.0.0.1", 8790)),
                          ("http://[::1]:8790", ("http", "::1", 8790)),
                          ("http://localhost:8790/", ("http", "localhost", 8790)),
                          ("https://127.0.0.1:8790", ("https", "127.0.0.1", 8790))):
            with self.subTest(url=url):
                self.assertEqual(tc_signer.parse_upstream(url), want)
        for url in ("http://10.0.0.5:8790", "https://bedrock-runtime.us-east-1.amazonaws.com",
                    "https://example.com:443", "http://127.0.0.2:8790", "http://127.0.0.1.nip.io:8790",
                    "ftp://127.0.0.1:8790", "http://127.0.0.1:8790/model", "http://u@127.0.0.1:8790",
                    "http://127.0.0.1:8790?x=1", "127.0.0.1:8790", "http://0.0.0.0:8790"):
            with self.subTest(url=url), self.assertRaises(SystemExit):
                tc_signer.parse_upstream(url)
        creds = tc_signer.read_credentials(cred_json(), utcnow())
        with self.assertRaises(SystemExit):        # the constructor holds the same rule
            tc_signer.Signer(creds, port=0, upstream=("https", "example.com", None), out=io.StringIO())

    def spawn_fake(self, *args: str) -> tuple[subprocess.Popen, int]:
        proc = subprocess.Popen([sys.executable, "-I", FAKE_BEDROCK, "--port", "0", *args],
                                stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        self.addCleanup(lambda: proc.poll() is None and proc.kill())
        self.addCleanup(proc.stdout.close)
        first = json.loads(proc.stdout.readline())
        self.assertEqual(first["event"], "start")
        return proc, first["port"]

    def spawn_signer(self, *args: str) -> tuple[str, dict]:
        log = os.path.join(tempfile.mkdtemp(), "signer.jsonl")
        creds = subprocess.run([sys.executable, "-I", FAKE_BEDROCK, "--print-credentials"], capture_output=True,
                               timeout=10, check=True).stdout
        proc = subprocess.Popen([sys.executable, "-I", SIGNER, "--port", "0", "--log", log, *args],
                                stdin=subprocess.PIPE, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        self.addCleanup(lambda: proc.poll() is None and proc.kill())
        proc.stdin.write(creds)
        proc.stdin.close()
        end = time.monotonic() + 5
        while time.monotonic() < end:
            if os.path.exists(log) and os.path.getsize(log):
                with open(log, encoding="utf-8") as f:
                    return log, json.loads(f.readline())
            time.sleep(0.02)
        self.fail("signer did not start")

    def post(self, port: int, op: str, max_tokens: int = 1000) -> tuple[int, bytes]:
        conn = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
        try:
            conn.request("POST", f"{ERGO}/{op}", body(max_tokens), {"content-type": "application/json"})
            resp = conn.getresponse()
            return resp.status, resp.read()
        finally:
            conn.close()

    def calls(self, log: str) -> list[dict]:
        with open(log, encoding="utf-8") as f:
            return [r for r in map(json.loads, f) if r.get("event") == "call"]

    def test_should_price_converse_and_stream_from_the_fake_bedrock_and_mark_the_start_line_fake(self) -> None:
        _, fake_port = self.spawn_fake("--output-tokens", "300")
        log, start = self.spawn_signer("--upstream", f"http://127.0.0.1:{fake_port}")
        self.assertIs(start["upstream_fake"], True)
        self.assertEqual(start["upstream"], f"http://127.0.0.1:{fake_port}")
        for op in ("converse", "converse-stream"):
            status, data = self.post(start["port"], op)
            self.assertEqual(status, 200, data)
        calls = self.calls(log)
        self.assertEqual([c["op"] for c in calls], ["converse", "converse-stream"])
        for call in calls:
            self.assertEqual(call["refused"], "", call)
            self.assertIs(call["cost_is_worst_case"], False, call)
            self.assertEqual(call["output_tokens"], 300)
            self.assertGreater(call["input_tokens"], 0)
            want = tc_signer.cost_of({"input": call["input_tokens"], "output": 300})
            self.assertEqual(Decimal(call["cost_usd"]), want)

    def test_should_refuse_on_budget_with_the_fake_upstream_and_send_nothing(self) -> None:
        fake, fake_port = self.spawn_fake()
        log, start = self.spawn_signer("--upstream", f"http://127.0.0.1:{fake_port}", "--budget", "0.01")
        status, data = self.post(start["port"], "converse", max_tokens=10_000)
        self.assertEqual(status, 400)
        self.assertIn(b"TC-SIGNER-BUDGET-EXHAUSTED", data)
        self.assertEqual(self.calls(log), [])

    def test_should_mark_the_real_bedrock_upstream_as_not_fake(self) -> None:
        _, start = self.spawn_signer()
        self.assertIs(start["upstream_fake"], False)
        self.assertEqual(start["upstream"], "https://bedrock-runtime.us-east-1.amazonaws.com")

    def test_should_refuse_to_start_with_a_non_loopback_upstream(self) -> None:
        proc = subprocess.run([sys.executable, "-I", SIGNER, "--port", "0", "--upstream",
                               "https://bedrock-runtime.us-west-2.amazonaws.com"], input=cred_json(),
                              capture_output=True, timeout=10)
        self.assertNotEqual(proc.returncode, 0)
        self.assertIn(b"loopback", proc.stderr)



def profile_json(key: str = "AKIAFAKEKEYID0000000", token: bool = False) -> bytes:
    """A fake `aws configure export-credentials --format process` reply; no real credential is read (#14140)."""
    out = {"Version": 1, "AccessKeyId": key, "SecretAccessKey": SECRET}
    if token:
        out["SessionToken"] = TOKEN
    return json.dumps(out).encode()


class ProfileCredentialTests(unittest.TestCase):
    """#14140: the signer signs with a profile credential (no expiry); its own deadline is the limit."""

    def test_should_accept_a_credential_with_no_expiry_and_keep_its_own_30_minute_deadline(self) -> None:
        for raw in (profile_json(), profile_json("ASIAFAKEKEYID0000000", token=True),
                    cred_json(minutes=600)):
            with self.subTest(raw=raw[:40]):
                creds = tc_signer.read_credentials(raw, utcnow())
                signer = tc_signer.Signer(creds, port=0, out=io.StringIO())
                self.addCleanup(signer.server.server_close)
                left = signer.deadline - time.monotonic()
                self.assertGreater(left, 29.9 * 60)
                self.assertLessEqual(left, 30 * 60)

    def test_should_sign_without_a_session_token_when_the_credential_has_none(self) -> None:
        upstream = FakeBedrock()
        self.addCleanup(upstream.server_close)
        self.addCleanup(upstream.shutdown)
        out = io.StringIO()
        signer = tc_signer.Signer(tc_signer.read_credentials(profile_json(), utcnow()), port=0, out=out,
                                  upstream=("http", "127.0.0.1", upstream.server_address[1]))
        signer.start()
        self.addCleanup(signer.close, "test")
        conn = http.client.HTTPConnection("127.0.0.1", signer.port, timeout=5)
        conn.request("POST", f"{ERGO}/converse", body(), {"content-type": "application/json"})
        self.assertEqual(conn.getresponse().status, 200)
        conn.close()
        _, headers, _ = upstream.requests[0]
        self.assertTrue(headers["authorization"].startswith("AWS4-HMAC-SHA256 Credential=AKIAFAKEKEYID0000000/"))
        self.assertIn("/us-east-1/bedrock/aws4_request", headers["authorization"])
        self.assertNotIn("x-amz-security-token", headers)
        for secret in ("AKIAFAKEKEYID0000000", SECRET):
            self.assertNotIn(secret, out.getvalue())

    def test_should_refuse_a_budget_above_3_usd_and_a_deadline_above_30_minutes(self) -> None:
        creds = tc_signer.read_credentials(profile_json(), utcnow())
        with self.assertRaises(SystemExit):
            tc_signer.Signer(creds, port=0, budget=Decimal("3.01"), out=io.StringIO())
        with self.assertRaises(SystemExit):
            tc_signer.Signer(creds, port=0, deadline_s=30 * 60 + 1, out=io.StringIO())

    def test_should_refuse_to_start_in_a_region_other_than_us_east_1(self) -> None:
        creds = tc_signer.read_credentials(profile_json(), utcnow())
        for region in ("us-west-2", "eu-west-1"):
            with self.subTest(region=region), self.assertRaises(SystemExit) as ctx:
                tc_signer.Signer(creds, port=0, region=region, out=io.StringIO())
            self.assertIn("us-east-1", str(ctx.exception.code))


class ScopeRefusalTests(SignerCase):
    """#14140: the profile may allow more, so the signer is the limit. One test per refusal; none goes upstream."""

    def send(self, method: str, path: str, auth: str | None = None) -> tuple[int, bytes]:
        conn = http.client.HTTPConnection("127.0.0.1", self.signer.port, timeout=5)
        headers = {"content-type": "application/json"}
        if auth:
            headers["authorization"] = auth
        conn.request(method, path, body(), headers)
        resp = conn.getresponse()
        out = resp.status, resp.read()
        conn.close()
        return out

    @staticmethod
    def scope(region: str, service: str) -> str:
        return (f"AWS4-HMAC-SHA256 Credential=tc-dummy/20261223/{region}/{service}/aws4_request, "
                "SignedHeaders=host, Signature=0")

    def assert_refused(self, status: int, data: bytes, want_status: int, mark: str) -> None:
        self.assertEqual(status, want_status, data)
        self.assertIn(mark.encode(), data)
        self.assertEqual(self.upstream.requests, [], "a refused call must not reach upstream")

    def test_should_refuse_another_model(self) -> None:
        self.make()
        for model in ("us.anthropic.claude-sonnet-5-5", "amazon.ergo-1.0", "us.amazon.ergo-1.1"):
            with self.subTest(model=model):
                self.assert_refused(*self.send("POST", f"/model/{model}/converse"), 403,
                                    "TC-SIGNER-MODEL-NOT-ALLOWED")

    def test_should_refuse_another_path(self) -> None:
        self.make()
        for path in (f"{ERGO}/invoke", f"{ERGO}/invoke-with-response-stream", "/foundation-models",
                     "/guardrail/g1/version/1/apply", f"{ERGO}/converse?x=1", f"//model{ERGO}/converse"):
            with self.subTest(path=path):
                self.assert_refused(*self.send("POST", path), 403, "TC-SIGNER-MODEL-NOT-ALLOWED")

    def test_should_refuse_another_method(self) -> None:
        self.make()
        for method in ("GET", "PUT", "DELETE"):
            with self.subTest(method=method):
                self.assert_refused(*self.send(method, f"{ERGO}/converse"), 403, "TC-SIGNER-MODEL-NOT-ALLOWED")

    def test_should_refuse_a_call_scoped_to_another_region(self) -> None:
        self.make()
        self.assert_refused(*self.send("POST", f"{ERGO}/converse", self.scope("us-west-2", "bedrock")), 400,
                            "TC-SIGNER-WRONG-REGION")

    def test_should_refuse_a_call_scoped_to_another_service(self) -> None:
        self.make()
        for service in ("s3", "iam", "sts", "bedrock-agent"):
            with self.subTest(service=service):
                self.assert_refused(*self.send("POST", f"{ERGO}/converse", self.scope("us-east-1", service)),
                                    400, "TC-SIGNER-WRONG-SERVICE")

    def raw(self, data: bytes) -> bytes:
        """Send raw bytes on one connection; everything the signer writes back until it closes."""
        with socket.create_connection(("127.0.0.1", self.signer.port), timeout=5) as conn:
            conn.sendall(data)
            out = b""
            while chunk := conn.recv(65536):
                out += chunk
        return out

    @staticmethod
    def request(method: str, target: str, host: str | None = None) -> bytes:
        payload = body()
        head = (f"{method} {target} HTTP/1.1\r\nHost: {host or '127.0.0.1'}\r\n"
                f"content-type: application/json\r\ncontent-length: {len(payload)}\r\n\r\n")
        return head.encode() + payload

    def test_should_refuse_every_scope_bypass_and_send_none_upstream(self) -> None:
        """#14140: path tricks, a Host override, another method and a pipelined second call; none is signed."""
        self.make()
        m = "us.amazon.ergo-1.0"
        rows = [  # (method, request target, host override, status)
            ("POST", f"/model/other/../{m}/converse", None, 403),
            ("POST", f"/x/../model/{m}/converse", None, 403),
            ("POST", f"/model/{m}%2Fconverse", None, 403),
            ("POST", f"/model/us%2Eamazon.ergo-1.0/converse", None, 403),
            ("POST", f"/model/{m}x/converse", None, 403),
            ("POST", f"/model/{m.upper()}/converse", None, 403),
            ("POST", f"/MODEL/{m}/CONVERSE", None, 403),
            ("POST", f"//model/{m}/converse", None, 403),
            ("POST", f"/model//{m}/converse", None, 403),
            ("POST", f"/model/{m}/converse?x=1", None, 403),
            ("POST", f"/model/{m}/converse#x", None, 403),
            ("POST", f"http://bedrock-runtime.us-west-2.amazonaws.com/model/{m}/converse", None, 403),
            ("POST", f"/model/{m}/converse", "bedrock-runtime.us-east-1.amazonaws.com", 400),
            ("GET", f"/model/{m}/converse", None, 403),
        ]
        for method, target, host, status in rows:
            with self.subTest(method=method, target=target, host=host):
                reply = self.raw(self.request(method, target, host))
                self.assertTrue(reply.startswith(f"HTTP/1.1 {status} ".encode()), reply[:200])
                self.assertIn(b"TC-SIGNER-", reply)
                self.assertEqual(self.upstream.requests, [], "a refused call must not reach upstream")
        with self.subTest("pipelined second call"):
            reply = self.raw(self.request("POST", f"{ERGO}/converse") + self.request("POST", "/model/other/converse"))
            statuses = re.findall(rb"HTTP/1\.1 (\d{3}) ", reply)       # the 403 follows the 200's body directly
            self.assertEqual(statuses, [b"200", b"403"], reply[:400])
            self.assertIn(b"TC-SIGNER-MODEL-NOT-ALLOWED", reply)
            self.assertEqual([p for p, _, _ in self.upstream.requests], [f"{ERGO}/converse"],
                             "the fake sees exactly one call: the valid one")


if __name__ == "__main__":
    unittest.main()
