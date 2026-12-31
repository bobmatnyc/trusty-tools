"""Native-only verifier. Its parent owns the session through an anonymous pipe."""
import base64
import hashlib
import http.client
import json
import os
import pwd
import re
import secrets
import stat
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import urlencode

# Never create __pycache__ inside the signed app bundle.
sys.dont_write_bytecode = True
# The app starts this script in isolated Python mode.
sys.path.append(str(Path(__file__).resolve().parent))
import marin_speech

from cryptography.exceptions import InvalidSignature
from cryptography.hazmat.primitives import hashes
from cryptography.hazmat.primitives.asymmetric import ec


def public(encoded):
    return ec.EllipticCurvePublicKey.from_encoded_point(ec.SECP256R1(), base64.b64decode(encoded, validate=True))


def verify(key, signature, message):
    key.verify(base64.b64decode(signature, validate=True), message.encode(), ec.ECDSA(hashes.SHA256()))


# #13125: the same sign-in cap and clocks as assistants-app-native/NativeSession/gateway.py;
# test_session_parity.py fails if they differ. The reasoning lives on that copy.
SIGN_IN_CAP = 12 * 60 * 60
SLEEP_CLOCK = time.CLOCK_MONOTONIC_RAW if sys.platform == "darwin" else time.CLOCK_BOOTTIME


def sign_in_clocks():
    """Return (wall seconds, sleep-counting seconds): the two arms of every cap check."""
    return time.time(), time.clock_gettime(SLEEP_CLOCK)


def within_cap(start, now, limit=SIGN_IN_CAP):
    """Why: a wall clock set back defeats a wall-only cap; a clock that stops in sleep defeats
    a monotonic-only one (#13125).
    What: True only while max(wall elapsed, sleep-counting elapsed) < limit, written as two
    comparisons so a NaN on either arm refuses. A clock set forward trips early, which fails safe.
    Test: `test_cap_trips_on_larger_arm_and_refuses_nan`, `test_wall_clock_set_back_still_trips_cap`.
    """
    return now[0] - start[0] < limit and now[1] - start[1] < limit


OWNER_TOKEN_HEADER = "X-TA-Owner-Token"


def owner_token(path):
    """The owner token in ``path``, or None (#13070).

    The file must be a regular file with no group or other permission bit and
    hold 32 to 4096 visible ASCII bytes after trailing whitespace: the same
    rules trusty-console applies. The value is never logged.
    """
    if path is None:
        return None
    try:
        st = os.stat(path)
        if not stat.S_ISREG(st.st_mode) or st.st_mode & 0o077:
            return None
        with open(path, "rb") as f:
            raw = f.read(4097)
    except OSError:
        return None
    token = raw.rstrip(b" \t\r\n\f\v")
    if len(raw) > 4096 or len(token) < 32 or not all(33 <= b <= 126 for b in token):
        return None
    return token.decode("ascii")


BEDROCK_RESULT_HEADERS = ("X-TA-Bedrock-Round", "X-TA-Bedrock-Status")
segment = r"[A-Za-z0-9_.-]+"
upload_route = re.compile(r"/api/assistants/([A-Za-z0-9_-]{1,64})/chat/attach/([A-Za-z0-9_-]{1,340})")
# #14331: the owner may answer or dismiss an assistant's question from the Mac and from a paired phone.
# #14797: and accept, dismiss or unlink a thread's suggested project.
routes = {
    "GET": re.compile(rf"/api/(assistants|threads|assistants/{segment}/(projects|threads/{segment}|chat/stream/{segment}))"),
    "POST": re.compile(rf"/api/assistants/{segment}/(threads|threads/thr_[0-9a-f]{{16}}/(name|project|project/(accept|dismiss|unlink)|delete|feedback|turns/turn_[0-9a-f]{{16}}/request/(answer|dismiss|claim|release|resend))|chat/turn|chat/cancel/turn_[0-9a-f]{{16}}|chat/turn/turn_[0-9a-f]{{16}}/bedrock-result)"),
}


class Gateway(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def authenticate(self, body):
        nonce = self.headers.get("X-TA-Nonce", "")
        if not re.fullmatch(r"[0-9A-Fa-f-]{36}", nonce):
            return 401
        msg = "\n".join(["ta-request-v1", self.server.challenge, nonce, self.command,
                         self.path, hashlib.sha256(body).hexdigest()])
        verify(self.server.key, self.headers.get("X-TA-Signature", ""), msg)
        with self.server.nonce_lock:
            if nonce in self.server.used:
                return 409
            self.server.used.add(nonce)
        return 200

    upstream_port = 47617
    speech_limit = 1024 * 1024

    def speak(self, body):
        return marin_speech.serve(self, body)

    def may_deliver(self):
        return True

    def forward(self):
        if self.command == "GET" and self.path == "/pairing" and getattr(self.server, "phone_grant", None):
            data = json.dumps(self.server.phone_grant).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Cache-Control", "no-store")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)
            return
        upload = upload_route.fullmatch(self.path) if self.command == "POST" else None
        speech = self.command == "POST" and self.path == "/api/speech"
        prepare = self.command == "POST" and self.path == "/api/speech/prepare"
        if not prepare and not speech and not upload and not routes[self.command].fullmatch(self.path):
            return self.send_error(404)
        try:
            length = int(self.headers.get("Content-Length", "0"))
            limit = self.speech_limit if speech else (5 * 1024 * 1024 if upload else 1024 * 1024)
            if speech and length > limit:
                return marin_speech.response(self, 413, "The reply exceeds the speech request limit.")
            if speech and (length < 0 or self.headers.get("Transfer-Encoding")):
                return marin_speech.response(self, 400, "Send speech text with a fixed content length.")
            if not 0 <= length <= limit or self.headers.get("Transfer-Encoding"):
                return self.send_error(400)
            body = self.rfile.read(length)
            status = self.authenticate(body)
            if status != 200:
                # #14217: with a well-formed nonce, a returned 401 means the session is not valid.
                if speech and status == 401 and re.fullmatch(r"[0-9A-Fa-f-]{36}", self.headers.get("X-TA-Nonce", "")):
                    marin_speech.log_end("session_ended", 401)
                return self.send_error(status)
        except (TypeError, ValueError, InvalidSignature):
            return self.send_error(401)

        if prepare:
            if body != b"{}":
                return self.send_error(400)
            try:
                self.server.prepared_voice.prepare()
            except OSError:
                return self.send_error(503)
            self.send_response(204)
            self.end_headers()
            return

        if speech:
            return self.speak(body)

        path = self.path
        if upload:
            assistant, encoded = upload.groups()
            try:
                raw = base64.urlsafe_b64decode(encoded + "=" * (-len(encoded) % 4))
                name = raw.decode("utf-8")
                if (not name or "/" in name or "\\" in name or any(ord(c) < 32 or 127 <= ord(c) <= 159 for c in name)
                        or base64.urlsafe_b64encode(raw).decode().rstrip("=") != encoded):
                    return self.send_error(400, "Invalid attachment name")
            except ValueError:
                return self.send_error(400, "Invalid attachment name")
            path = f"/api/assistants/{assistant}/chat/attach?" + urlencode({"name": name})

        upstream = http.client.HTTPConnection("127.0.0.1", self.upstream_port, timeout=300)
        started = False
        try:
            headers = {"Content-Type": "application/octet-stream" if upload else "application/json", "Accept": self.headers.get("Accept", "*/*")}
            if self.command == "GET" and "/chat/stream/" in self.path and self.headers.get("X-TA-Progress") == "1":
                headers["X-TA-Progress"] = "1"
            if self.path.endswith("/bedrock-result"):  # the device turn's result: its round and AWS status
                for name in BEDROCK_RESULT_HEADERS:
                    if self.headers.get(name) is not None:
                        headers[name] = self.headers[name]
            # #13070: the owner token, so ta-chat sends this request's ask as the owner's.
            token = owner_token(getattr(self.server, "owner_token_file", None))
            if token is not None:
                headers[OWNER_TOKEN_HEADER] = token
            upstream.request(self.command, path, body=body or None, headers=headers)
            reply = upstream.getresponse()
            self.send_response(reply.status)
            self.send_header("Content-Type", reply.getheader("Content-Type", "application/json"))
            self.send_header("Cache-Control", "no-store")
            self.end_headers()
            started = True
            while chunk := reply.read1(65536):
                if not self.may_deliver():
                    break
                self.wfile.write(chunk)
                self.wfile.flush()
        except (OSError, http.client.HTTPException):
            if not started:
                self.send_error(502, "TA is unavailable")
        finally:
            upstream.close()

    do_GET = do_POST = forward


def main():
    phone = len(sys.argv) == 3 and sys.argv[1] == "--phone-enrollment"
    enrollment = Path(sys.argv[2]) if phone else Path(__file__).with_name("enrollment.json")
    enrolled = json.loads(enrollment.read_text())
    if enrolled["uid"] != str(os.getuid()) or pwd.getpwuid(os.getuid()).pw_name != enrolled["user"]:
        raise SystemExit("Enrollment belongs to a different Mac account")
    challenge = secrets.token_hex(32)
    print(challenge, flush=True)
    grant = json.loads(sys.stdin.buffer.readline(4096))
    verify(public(enrolled["publicKey"]), grant["proof"], "\n".join([
        "ta-session-v1", challenge, enrolled["uid"], grant["key"]]))
    with ThreadingHTTPServer(("127.0.0.1", 0), Gateway) as server:
        server.prepared_voice = marin_speech.PreparedVoice()
        server.key = public(grant["key"])
        if phone:
            server.phone_grant = {"key": grant["key"], "challenge": challenge, "identity": enrolled["publicKey"]}
        server.challenge = challenge
        server.used = set()
        server.nonce_lock = threading.Lock()
        worker = threading.Thread(target=server.serve_forever, daemon=True)
        worker.start()
        print(server.server_port, flush=True)
        # EOF, on lock or app exit, ends the verifier and invalidates the grant.
        sys.stdin.buffer.read(1)
        server.shutdown()


if __name__ == "__main__":
    main()
