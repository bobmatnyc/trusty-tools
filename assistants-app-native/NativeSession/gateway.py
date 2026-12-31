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
import subprocess
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import quote, urlencode

# Never create __pycache__ inside the signed app bundle.
sys.dont_write_bytecode = True
# The app starts this script in isolated Python mode.
sys.path.append(str(Path(__file__).resolve().parent))
import marin_speech
import marin_usage
import upstream_peer

from cryptography.exceptions import InvalidSignature
from cryptography.hazmat.primitives import hashes
from cryptography.hazmat.primitives.asymmetric import ec


OWNER_TOKEN_HEADER = "X-TA-Owner-Token"


def owner_token(path):
    """The owner token in ``path``, or None (#13070).

    Why: a symlink or another user's file must not stand in for the owner's
    token, and a stat-then-open pair lets the file change between the check
    and the read (#14092).
    What: opens ``path`` once with ``O_NOFOLLOW`` and ``O_NONBLOCK``, then
    checks the open descriptor with ``fstat``: a regular file owned by
    ``os.geteuid()`` with no group or other permission bit, holding 32 to 4096
    visible ASCII bytes after trailing whitespace (trusty-console's rules).
    Any refusal or ``OSError`` is None: the Mac verifier then forwards with no
    owner header, the phone server refuses the request (#14306). No fallback
    source; the value is never logged.
    Test: ``test_gateway.SessionRequests.test_refused_owner_token_file_forwards_without_header``,
    ``test_phone_owner.TokenFileTests.test_unusable_token_file_refuses_the_write``.
    """
    if path is None:
        return None
    # #14092: one O_NOFOLLOW open, then fstat on that descriptor (no TOCTOU, no symlink).
    flags = os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | getattr(os, "O_CLOEXEC", 0)
    try:
        fd = os.open(path, flags)
    except OSError:
        return None
    try:
        st = os.fstat(fd)
        if not stat.S_ISREG(st.st_mode) or st.st_mode & 0o077 or st.st_uid != os.geteuid():
            return None
        raw = b""
        while len(raw) <= 4096:
            chunk = os.read(fd, 4097 - len(raw))
            if not chunk:
                break
            raw += chunk
    except OSError:
        return None
    finally:
        os.close(fd)
    token = raw.rstrip(b" \t\r\n\f\v")
    if len(raw) > 4096 or len(token) < 32 or not all(33 <= b <= 126 for b in token):
        return None
    return token.decode("ascii")


def public(encoded):
    return ec.EllipticCurvePublicKey.from_encoded_point(ec.SECP256R1(), base64.b64decode(encoded, validate=True))


def verify(key, signature, message):
    key.verify(base64.b64decode(signature, validate=True), message.encode(), ec.ECDSA(hashes.SHA256()))


# #13125: the hard cap from the last Face ID or sign-in. Renew and grace never reset it.
SIGN_IN_CAP = 12 * 60 * 60
# #13125: the Mac verifier stops this long after the cap, even if its stdin stays open.
VERIFIER_MARGIN = 5 * 60
# #13125: a clock that keeps counting while the Mac sleeps. time.monotonic() on macOS is
# mach_absolute_time (== CLOCK_UPTIME_RAW) and stops in sleep, so a cap on it alone stretches
# across a sleeping Mac. CLOCK_MONOTONIC_RAW is mach_continuous_time: it counts sleep and no
# wall-clock step or slew moves it (man clock_gettime). Linux spells the same clock BOOTTIME.
# Its sleep counting is taken from the man page and is unmeasured: the Mac it was checked on
# had not slept since boot (kern.sleeptime 0), so it read the same as CLOCK_UPTIME_RAW. The
# wall-clock arm still catches an honest sleep, since the wall clock advances through it.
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


def hold(stream, start, limit, clocks=sign_in_clocks, tick=30.0):
    """Why: stdin EOF ends the verifier on app exit, lock and sleep, but a hung app that keeps
    the pipe open would leave it serving past the sign-in cap (#13125, A-1).
    What: waits for one byte or EOF on `stream`; returns "eof" then, or "deadline" once
    `within_cap(start, clocks(), limit)` fails. A read error counts as EOF.
    Test: `test_verifier_main_exits_at_deadline_with_stdin_open`, `test_hold_deadline_counts_sleep_arm`.
    """
    ended = threading.Event()

    def watch():
        try:
            stream.read(1)
        finally:
            ended.set()

    threading.Thread(target=watch, daemon=True).start()
    while not ended.wait(min(tick, limit)):
        if not within_cap(start, clocks(), limit):
            return "deadline"
    return "eof"


# #13199: a device turn's result carries its Bedrock round and AWS status in these headers;
# only the bedrock-result route forwards them. ta-chat answers 409 rounds_unsupported past round 1.
BEDROCK_RESULT_HEADERS = ("X-TA-Bedrock-Round", "X-TA-Bedrock-Status")
segment = r"[A-Za-z0-9_.-]+"
upload_route = re.compile(r"/api/assistants/([A-Za-z0-9_-]{1,64})/chat/attach/([A-Za-z0-9_-]{1,340})")
# #14331: the owner may answer or dismiss an assistant's question from the Mac and from a paired phone.
# #14797: and accept, dismiss or unlink a thread's suggested project.
routes = {
    "GET": re.compile(rf"/api/(assistants|threads|assistants/{segment}/(projects|threads/{segment}|chat/stream/{segment}))"),
    "POST": re.compile(rf"/api/assistants/{segment}/(threads|threads/thr_[0-9a-f]{{16}}/(name|project|project/(accept|dismiss|unlink)|delete|feedback|turns/turn_[0-9a-f]{{16}}/request/(answer|dismiss|claim|release|resend))|chat/turn|chat/cancel/turn_[0-9a-f]{{16}}|chat/turn/turn_[0-9a-f]{{16}}/bedrock-result)"),
}

config_instance = r"(?!settings/)[A-Za-z0-9_-]{1,64}"
config_prefix = "/api/console/assistants/"
# #14462: the owner's Apple contacts, for the console on this Mac. The phone service never serves these.
contacts_route = re.compile(config_prefix + r"settings/contacts/(state|preview|apply|undo)")
CONTACTS_LIMIT = 8 * 1024 * 1024
# #14672: the memory browser reads one assistant's list and one drawer by UUID; no memory write is forwarded.
memory_read = r"memory(/[0-9A-Fa-f]{8}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{12})?"
config_routes = {
    "GET": re.compile(config_prefix + rf"(settings/(profile|projects)|{config_instance}/(project|search-indexes|skills|sign-ins|{memory_read}))"),
    "PUT": re.compile(config_prefix + config_instance + "/project"),
    "POST": re.compile(config_prefix + r"settings/(projects|contacts/(state|preview|apply|undo))"),
    "PATCH": re.compile(config_prefix + r"settings/(profile|projects)"),
}


def local_console_port(chat_port):
    """The local TA directory names the console serving this chat instance."""
    conn = http.client.HTTPConnection("127.0.0.1", chat_port, timeout=5)
    try:
        conn.request("GET", "/api/assistants", headers={"Accept": "application/json"})
        result = conn.getresponse()
        if result.status != 200:
            raise ValueError("Local service directory unavailable")
        data = result.read(65537)
        if len(data) > 65536:
            raise ValueError("Local service directory too large")
        directory = json.loads(data)
        description = directory.get("backend") if isinstance(directory, dict) else None
        match = re.fullmatch(r"console http://127\.0\.0\.1:([1-9][0-9]{0,4})", description or "")
        if not match or int(match[1]) > 65535:
            raise ValueError("No local console advertised")
        return int(match[1])
    finally:
        conn.close()


workspace_route = re.compile(r"/api/workspace/(roots|files|read|document|save|append|attachment|produced)")


def workspace_target(operation, body):
    """Translate a signed native operation to a single existing TA endpoint."""
    fields = json.loads(body)
    if not isinstance(fields, dict):
        raise ValueError("Expected an object")
    if operation == "roots":
        return "GET", "/api/docs/roots", None
    if operation in ("files", "read", "document"):
        values = {k: fields[k] for k in ("root", "path")}
        if not all(isinstance(v, str) for v in values.values()):
            raise ValueError("Invalid document reference")
        leaf = {"files": "list", "read": "read", "document": "blocks"}[operation]
        if operation == "files" and fields.get("dates") is True:
            values["dates"] = "1"
        return "GET", "/api/docs/" + leaf + "?" + urlencode(values), None
    if operation in ("save", "append"):
        return "POST", "/api/docs/" + ("block" if operation == "save" else "append"), body
    assistant = fields["assistant"]
    if not isinstance(assistant, str) or not re.fullmatch(r"[A-Za-z0-9_-]{1,64}", assistant):
        raise ValueError("Invalid assistant")
    prefix = "/api/assistants/" + assistant
    if operation == "attachment":
        if not re.fullmatch(r"att_[0-9a-f]{16}", fields["id"]):
            raise ValueError("Invalid attachment ID")
        return "GET", prefix + "/chat/attachments/" + fields["id"], None
    name, thread = fields["name"], fields["thread"]
    if (not re.fullmatch(r"thr_[0-9a-f]{16}", thread) or not name or name.startswith(".") or
            "/" in name or "\\" in name or any(ord(c) < 32 for c in name)):
        raise ValueError("Invalid conversation file")
    return "GET", prefix + "/threads/" + thread + "/files/" + quote(name, safe=""), None


device_route = re.compile(r"/api/paired-devices/(status|invite|approve|revoke|workspace|okg)")


def administer_device(operation, body):
    """Use the installed pairing service's local control interface."""
    fields = json.loads(body)
    required = {"status": set(), "invite": set(), "approve": {"id"}, "revoke": {"id"},
                "workspace": {"id", "enabled"}, "okg": {"id", "assistant", "enabled"}}[operation]
    if not isinstance(fields, dict) or fields.keys() != required:
        raise ValueError("Invalid pairing request")
    args = [operation]
    if "id" in fields:
        if not isinstance(fields["id"], str) or not re.fullmatch(r"[a-f0-9]{64}", fields["id"]):
            raise ValueError("Invalid device ID")
        args.append(fields["id"])
    if operation == "okg":  # #14438: the switch for one assistant's knowledge tree
        if not isinstance(fields["assistant"], str) or not re.fullmatch(config_instance, fields["assistant"]):
            raise ValueError("Invalid assistant name")
        args.append(fields["assistant"])
    if operation in ("workspace", "okg"):
        if not isinstance(fields["enabled"], bool):
            raise ValueError("Expected a boolean")
        args.append("on" if fields["enabled"] else "off")
    runtime = Path.home() / "Library/Application Support/Trusty Mobile Gateway/runtime"
    if operation == "invite":
        args.extend(["--origin", (runtime / "origin.txt").read_text().strip()])
    script = runtime / "mobile_gateway.py"
    if not script.is_file():
        raise FileNotFoundError("Pairing service unavailable")
    # The local service prompts for biometric approval before enrolling a phone.
    result = subprocess.run([sys.executable, "-I", str(script), *args], stdin=subprocess.DEVNULL,
                            stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, timeout=120, check=True)
    response = json.loads(result.stdout)
    if operation == "status":
        # The control interface also returns public keys; the UI needs fingerprints only.
        return {group: [{key: item[key] for key in ("id", "fingerprint", "workspace", "okg_assistants") if key in item}
                        for item in response[group]] for group in ("devices", "pending")}
    if operation == "invite":
        return {"url": response["url"], "expires": response["expires"]}
    return {}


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
        # #14837: the panel is a client without a conversation id by design: this gateway has no
        # /api/speech/conversation route, so each of its speech requests is checked as a new start.
        return marin_speech.serve(self, body)

    def may_deliver(self):
        return True

    def workspace_allowed(self):
        return not getattr(self.server, "phone_grant", None)

    def verified(self, upstream):
        """Connect ``upstream``; whether ta-chat holds the other end (#14093).

        ``auto_open`` is off, so the request goes out on the checked connection or not at all.
        """
        upstream.connect()
        upstream.auto_open = 0
        return upstream_peer.trusted(upstream.sock)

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
        workspace = workspace_route.fullmatch(self.path) if self.command == "POST" else None
        devices = device_route.fullmatch(self.path) if self.command == "POST" else None
        rule = config_routes.get(self.command)
        config = rule is not None and rule.fullmatch(self.path) is not None
        usage = self.command == "POST" and self.path == "/api/usage"
        if (usage or devices or config) and (not getattr(self.server, "owner_admin", False) or
                        self.client_address[0] != "127.0.0.1" or self.server.server_address[0] != "127.0.0.1"):
            return self.send_error(404)
        speech = self.command == "POST" and self.path == "/api/speech"
        prepare = self.command == "POST" and self.path == "/api/speech/prepare"
        chat_route = routes.get(self.command)
        if not (usage or prepare or speech or upload or workspace or devices or config or (chat_route and chat_route.fullmatch(self.path))):
            return self.send_error(404)
        try:
            length = int(self.headers.get("Content-Length", "0"))
            limit = self.speech_limit if speech else (5 * 1024 * 1024 if upload else 1024 * 1024)
            if config:
                limit = CONTACTS_LIMIT if contacts_route.fullmatch(self.path) else 65536
                if length > limit:
                    return self.send_error(413)
                if self.command == "GET" and length:
                    return self.send_error(400)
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

        if devices:
            try:
                result = administer_device(devices.group(1), body)
            except (TypeError, ValueError, RecursionError):
                return self.send_error(400, "Invalid pairing request")
            except (OSError, KeyError, subprocess.SubprocessError):
                return self.send_error(503, "Could not complete the pairing operation")
            data = json.dumps(result).encode()
            self.send_response(200)
            self.send_header("Cache-Control", "no-store")
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)
            return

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

        method, path = self.command, self.path
        if usage:
            try:
                from zoneinfo import ZoneInfo, ZoneInfoNotFoundError
                zone = json.loads(body)["zone"]
                if not isinstance(zone, str) or len(zone) > 128:
                    return self.send_error(400)
                ZoneInfo(zone)
            except (TypeError, ValueError, KeyError, RecursionError, ZoneInfoNotFoundError):
                return self.send_error(400)
            method, path, body = "GET", "/api/usage?" + urlencode({"zone": zone}), None
        if workspace:
            if not self.workspace_allowed():
                self.send_response(403)
                self.send_header("X-TA-Workspace", "disabled")
                self.send_header("Content-Length", "0")
                self.end_headers()
                return
            try:
                method, path, body = workspace_target(workspace.group(1), body)
            except (KeyError, TypeError, ValueError, RecursionError):
                return self.send_error(400, "Invalid workspace request")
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

        port = self.upstream_port
        config_origin = None
        if config:
            try:
                port = local_console_port(self.upstream_port)
            except (TypeError, ValueError, OSError, http.client.HTTPException):
                return self.send_error(503, "Local configuration service unavailable")
            config_origin = self.headers.get("Origin")
            if self.command != "GET" or config_origin is not None:
                if config_origin != f"http://127.0.0.1:{port}":
                    return self.send_error(403, "Matching console origin required")
            # #14320: the console's reads need its Origin too; the app sends none on a GET.
            config_origin = f"http://127.0.0.1:{port}"
        upstream = http.client.HTTPConnection("127.0.0.1", port, timeout=300)
        started = False
        try:
            headers = {"Content-Type": "application/octet-stream" if upload else "application/json", "Accept": self.headers.get("Accept", "*/*")}
            if self.command == "GET" and "/chat/stream/" in self.path and self.headers.get("X-TA-Progress") == "1":
                headers["X-TA-Progress"] = "1"
            if self.path.endswith("/bedrock-result"):  # the device turn's result: its round and AWS status
                for name in BEDROCK_RESULT_HEADERS:
                    if self.headers.get(name) is not None:
                        headers[name] = self.headers[name]
            if config_origin is not None:
                headers["Origin"] = config_origin
            # Only a verified Mac or phone session may authenticate writes to local TA.
            # Never relay caller credentials or attach these to console/config routes.
            # The ask runs on the signed stream GET, after the turn POST.
            stream = method == "GET" and re.fullmatch(
                r"/api/assistants/[A-Za-z0-9_-]{1,64}/chat/stream/turn_[0-9a-f]{16}", path)
            loopback = self.client_address[0] == self.server.server_address[0] == "127.0.0.1"
            phone_file = getattr(self.server, "phone_owner_file", None)
            if phone_file is not None and (method == "POST" or stream):
                # #14306: the phone server sets this and never owner_admin, so admin routes stay
                # refused. Without a usable token the request stops here, not at ta-chat.
                token = owner_token(phone_file) if loopback and not config and port == self.upstream_port else None
                if token is None:
                    self.log_fail = "owner_token"
                    return self.send_error(503, "Owner token unavailable")
                if not self.verified(upstream):
                    self.log_fail = "owner_upstream"
                    return self.send_error(503, "Owner token unavailable")
                headers[OWNER_TOKEN_HEADER] = token
            elif ((method == "POST" or stream) and not config and port == 47617
                    and getattr(self.server, "owner_admin", False) and loopback):
                token = owner_token(getattr(self.server, "mac_owner_file", None))
                if token is not None and self.verified(upstream):
                    headers[OWNER_TOKEN_HEADER] = token
            upstream.request(method, path, body=body or None, headers=headers)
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

    do_GET = do_POST = do_PUT = do_PATCH = forward


def main():
    phone = len(sys.argv) == 3 and sys.argv[1] == "--phone-enrollment"
    if phone:
        enrollment = Path(sys.argv[2])
    elif sys.argv[1:] == ["--mac-unlock"]:
        enrollment = Path(__file__).with_name("mac-unlock.json")
    elif not sys.argv[1:]:
        enrollment = Path(__file__).with_name("enrollment.json")
    else:
        raise SystemExit("Unknown enrollment mode")
    enrolled = json.loads(enrollment.read_text())
    if enrolled["uid"] != str(os.getuid()) or pwd.getpwuid(os.getuid()).pw_name != enrolled["user"]:
        raise SystemExit("Enrollment belongs to a different Mac account")
    started = sign_in_clocks()
    challenge = secrets.token_hex(32)
    print(challenge, flush=True)
    grant = json.loads(sys.stdin.buffer.readline(4096))
    verify(public(enrolled["publicKey"]), grant["proof"], "\n".join([
        "ta-session-v1", challenge, enrolled["uid"], grant["key"]]))
    with ThreadingHTTPServer(("127.0.0.1", 0), Gateway) as server:
        server.prepared_voice = marin_speech.PreparedVoice()
        # #14837: the phone gateway's state folder; its GET /api/speech/usage reads this count too.
        server.marin_usage = marin_usage.Ledger(Path.home() / "Library/Application Support/Trusty Mobile Gateway")
        server.owner_admin = not phone
        if sys.argv[1:] == ["--mac-unlock"]:
            server.mac_owner_file = Path.home() / "Library/Application Support/Trusty Mobile Gateway/owner-token"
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
        # #13125: so does the sign-in cap plus a margin, counted from the verifier's start.
        hold(sys.stdin.buffer, started, SIGN_IN_CAP + VERIFIER_MARGIN)
        server.shutdown()


if __name__ == "__main__":
    main()
