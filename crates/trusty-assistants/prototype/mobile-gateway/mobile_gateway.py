"""Trusty's public mobile gateway and local-only device administration."""

import argparse
import base64
import contextlib
import hashlib
import json
import os
from pathlib import Path
import pwd
import re
import secrets
import socket
import sqlite3
import subprocess
import sys
import threading
import time
from urllib.parse import urlencode, urlsplit

sys.dont_write_bytecode = True
HERE = Path(__file__).resolve().parent
sys.path.append(str(HERE))
from gateway import Gateway, ThreadingHTTPServer, InvalidSignature, public, verify, routes, upload_route
import access_log

DEFAULT_STATE = Path.home() / "Library/Application Support/Trusty Mobile Gateway"
HEX = re.compile(r"[a-f0-9]{64}")
NONCE = re.compile(r"[0-9a-fA-F-]{36}")
INVITE_LIFETIME = 300
SESSION_LIFETIME = 3600


def fingerprint(key):
    raw = base64.b64decode(key, validate=True)
    if len(raw) != 65 or raw[0] != 4 or base64.b64encode(raw).decode() != key:
        raise ValueError("Invalid device public key")
    public(key)
    return hashlib.sha256(raw).hexdigest()


class Store:
    def __init__(self, folder, enrollment):
        folder.mkdir(parents=True, mode=0o700, exist_ok=True)
        self.path = folder / "devices.sqlite3"
        self.enrollment = enrollment
        if enrollment["uid"] != str(os.getuid()) or enrollment["user"] != pwd.getpwuid(os.getuid()).pw_name:
            raise ValueError("Enrollment belongs to a different Mac account")
        public(enrollment["publicKey"])
        with self.db() as db:
            db.executescript("""
                CREATE TABLE IF NOT EXISTS invites (
                    token TEXT PRIMARY KEY, expires INTEGER NOT NULL, device TEXT, key TEXT, approved INTEGER DEFAULT 0);
                CREATE TABLE IF NOT EXISTS devices (
                    id TEXT PRIMARY KEY, key TEXT NOT NULL, approval TEXT NOT NULL, proof TEXT NOT NULL);
            """)

    @contextlib.contextmanager
    def db(self):
        with contextlib.closing(sqlite3.connect(self.path, timeout=5, isolation_level=None)) as db:
            db.row_factory = sqlite3.Row
            db.execute("BEGIN IMMEDIATE")
            with db:
                yield db

    def invite(self, origin):
        parts = urlsplit(origin)
        if (
            parts.scheme != "https"
            or not parts.hostname
            or parts.username
            or parts.password
            or parts.path not in ("", "/")
            or parts.query
            or parts.fragment
        ):
            raise ValueError("Expected a public HTTPS origin")
        token = secrets.token_hex(32)
        expires = int(time.time()) + INVITE_LIFETIME
        with self.db() as db:
            db.execute("DELETE FROM invites WHERE expires <= ?", (time.time(),))
            if db.execute("SELECT COUNT(*) FROM invites").fetchone()[0] >= 16:
                raise ValueError("Too many outstanding invitations")
            db.execute("INSERT INTO invites (token,expires) VALUES (?,?)", (self.digest(token), expires))
        query = urlencode({"origin": origin.rstrip("/"), "token": token})
        return {"url": "trustypair://pair?" + query, "token": token, "expires": expires}

    @staticmethod
    def digest(token):
        if not HEX.fullmatch(token):
            raise ValueError("Invalid invitation")
        return hashlib.sha256(token.encode()).hexdigest()

    def enroll(self, token, key):
        digest = self.digest(token)
        with self.db() as db:
            row = db.execute("SELECT * FROM invites WHERE token=? AND expires>?", (digest, time.time())).fetchone()
            if not row or row["key"] not in (None, key):
                return 403, {}
            device = fingerprint(key)
            if row["approved"] and db.execute("SELECT 1 FROM devices WHERE id=?", (device,)).fetchone():
                return 200, {"identity": self.enrollment["publicKey"]}
            db.execute("UPDATE invites SET device=?,key=? WHERE token=?", (device, key, digest))
            return 202, {"pending": True}

    def pending(self):
        with self.db() as db:
            return [
                dict(row)
                for row in db.execute(
                    "SELECT device AS id, key, device AS fingerprint FROM invites "
                    "WHERE device IS NOT NULL AND approved=0 AND expires>? GROUP BY device,key",
                    (time.time(),),
                )
            ]

    def prepare_approval(self, device):
        with self.db() as db:
            row = db.execute(
                "SELECT * FROM invites WHERE device=? AND approved=0 AND expires>? ORDER BY expires DESC LIMIT 1",
                (device, time.time()),
            ).fetchone()
            if not row:
                raise ValueError("No matching pending device")
            return dict(row)

    def approve(self, row, proof):
        # The Mac signature binds the device public key and this single-use invitation.
        message = "\n".join(["ta-session-v1", row["token"], self.enrollment["uid"], row["key"]])
        verify(public(self.enrollment["publicKey"]), proof, message)
        with self.db() as db:
            count = db.execute(
                "UPDATE invites SET approved=1 WHERE token=? AND device=? AND key=? AND approved=0 AND expires>?",
                (row["token"], row["device"], row["key"], time.time()),
            ).rowcount
            if not count:
                raise ValueError("Invitation expired or was changed")
            db.execute(
                "INSERT OR REPLACE INTO devices VALUES(?,?,?,?)", (row["device"], row["key"], row["token"], proof)
            )

    def devices(self):
        with self.db() as db:
            return [dict(row) for row in db.execute("SELECT id, id AS fingerprint FROM devices ORDER BY rowid")]

    def grant(self, key):
        device = fingerprint(key)
        with self.db() as db:
            row = db.execute("SELECT * FROM devices WHERE id=? AND key=?", (device, key)).fetchone()
        if row:
            verify(
                public(self.enrollment["publicKey"]),
                row["proof"],
                "\n".join(["ta-session-v1", row["approval"], self.enrollment["uid"], key]),
            )
            return row["approval"]
        return None

    def revoke(self, device):
        with self.db() as db:
            db.execute("DELETE FROM invites WHERE device=?", (device,))
            return db.execute("DELETE FROM devices WHERE id=?", (device,)).rowcount > 0


class Sessions:
    """All challenges and sessions disappear on service restart; approval survives."""

    def __init__(self, store):
        self.store = store
        self.lock = threading.Lock()
        self.challenges = {}
        self.sessions = {}

    def prune(self):
        now = time.monotonic()
        for table in (self.challenges, self.sessions):
            for token in [token for token, row in table.items() if row["expires"] <= now]:
                del table[token]

    def issue(self, key):
        grant = self.store.grant(key)
        if not grant:
            return 403, {}
        with self.lock:
            self.prune()
            if len(self.challenges) >= 128:
                return 429, {}
            challenge = secrets.token_hex(32)
            self.challenges[challenge] = dict(key=key, grant=grant, expires=time.monotonic() + 60)
        return 200, {"challenge": challenge}

    def open(self, key, challenge, proof):
        with self.lock:
            self.prune()
            row = self.challenges.get(challenge)
            if not row or row["key"] != key or row["grant"] != self.store.grant(key):
                return 403, {}
            verify(public(key), proof, "\n".join(["ta-mobile-session-v1", challenge, key]))
            del self.challenges[challenge]
            # A new unlock replaces the preceding connection for this phone.
            for handle in [h for h, s in self.sessions.items() if s["key"] == key]:
                del self.sessions[handle]
            if len(self.sessions) >= 64:
                return 429, {}
            handle = secrets.token_hex(32)
            self.sessions[handle] = dict(
                key=key, grant=row["grant"], expires=time.monotonic() + SESSION_LIFETIME, nonces=set()
            )
        return 200, {"session": handle, "identity": self.store.enrollment["publicKey"]}

    def active(self, handle):
        row = self.sessions.get(handle)
        return row and row["expires"] > time.monotonic() and self.store.grant(row["key"]) == row["grant"]

    def authorize(self, handle, nonce, method, path, body, proof):
        with self.lock:
            if not NONCE.fullmatch(nonce) or not self.active(handle):
                return 401
            row = self.sessions[handle]
            verify(
                public(row["key"]),
                proof,
                "\n".join(["ta-request-v1", handle, nonce, method, path, hashlib.sha256(body).hexdigest()]),
            )
            if nonce in row["nonces"]:
                return 409
            if len(row["nonces"]) >= 32768:
                del self.sessions[handle]
                return 401
            row["nonces"].add(nonce)
            return 200


class _Counted:
    """Byte-counting proxy over the handler's rfile or wfile; everything else passes through."""

    def __init__(self, stream):
        self.stream = stream
        self.count = 0

    def _add(self, data):
        self.count += len(data) if data else 0
        return data

    def read(self, *args):
        return self._add(self.stream.read(*args))

    def readline(self, *args):
        return self._add(self.stream.readline(*args))

    def write(self, data):
        written = self.stream.write(data)
        self.count += written if isinstance(written, int) else len(data)
        return written

    def __getattr__(self, name):
        return getattr(self.stream, name)


class MobileGateway(Gateway):
    timeout = 15
    speech_limit = 64 * 1024

    # M50 (#12453): one redacted access-log line per request, after the response.
    def setup(self):
        super().setup()
        self.rfile, self.wfile = _Counted(self.rfile), _Counted(self.wfile)

    def handle_one_request(self):
        self.raw_requestline, self.command, self.path, self.headers = b"", None, "", None
        self.log_started, self.log_status, self.log_device = time.monotonic(), None, None
        self.log_handle, self.log_fail, self.log_body_from = None, None, None
        out_from = self.wfile.count
        try:
            super().handle_one_request()
        finally:
            if self.raw_requestline:
                self.write_access_log(out_from)

    def parse_request(self):
        parsed = super().parse_request()
        self.log_body_from = self.rfile.count
        return parsed

    def send_response_only(self, code, message=None):
        self.log_status = code
        super().send_response_only(code, message)

    def note_key(self, key):
        with contextlib.suppress(Exception):
            self.log_device = fingerprint(key)

    def size_fail(self):
        """True when a 400/413 came from the body-size or framing checks."""
        try:
            length = int(self.headers.get("Content-Length", "0"))
        except (TypeError, ValueError, AttributeError):
            return True
        if self.headers.get("Transfer-Encoding"):
            return True
        control = self.path in ("/mobile/enroll", "/mobile/challenge", "/mobile/session")
        speech = self.path == "/api/speech"
        limit = 4096 if control else self.speech_limit if speech else (
            5 * 1024 * 1024 if upload_route.fullmatch(self.path or "") else 1024 * 1024)
        return not (1 if control else 0) <= length <= limit

    def write_access_log(self, out_from):
        log = getattr(self.server, "access_log", None)
        if log is None:
            return
        try:
            fail = self.log_fail
            if fail is None and self.log_status in (400, 413) and self.headers is not None:
                fail = "size" if self.size_fail() else "malformed"
            body_from = self.log_body_from if self.log_body_from is not None else self.rfile.count
            log.write(access_log.entry(
                headers=getattr(self, "headers", None) or {}, method=self.command or "", path=self.path or "",
                status=self.log_status, started=self.log_started, bytes_in=self.rfile.count - body_from,
                bytes_out=self.wfile.count - out_from, device=self.log_device, handle=self.log_handle,
                auth_fail=fail,
            ))
        except Exception as error:  # noqa: BLE001 - a logging failure never alters the request
            log.warn(error)

    def speak(self, body):
        if not self.server.speech_slots.acquire(blocking=False):
            return self.send_error(429, "Voice playback is busy")
        try:
            if not self.may_deliver():
                return self.send_error(401)
            return super().speak(body)
        finally:
            self.server.speech_slots.release()

    def authenticate(self, body):
        handle = self.headers.get("X-TA-Session", "")
        nonce = self.headers.get("X-TA-Nonce", "")
        with self.server.sessions.lock:
            row = self.server.sessions.sessions.get(handle)
        if row:
            self.note_key(row["key"])
        try:
            result = self.server.sessions.authorize(
                handle,
                nonce,
                self.command,
                self.path,
                body,
                self.headers.get("X-TA-Signature", ""),
            )
        except (InvalidSignature, ValueError, TypeError):
            self.log_fail = "bad_sig"
            raise
        if result != 200:
            self.log_fail = {409: "replay"}.get(result, "malformed" if not NONCE.fullmatch(nonce) else "expired")
        if result == 200:
            self.server.track(self.connection, handle)
        return result

    def may_deliver(self):
        with self.server.sessions.lock:
            return self.server.sessions.active(self.headers.get("X-TA-Session", ""))

    def mobile(self):
        mobile_paths = ("/mobile/enroll", "/mobile/challenge", "/mobile/session")
        if self.path not in mobile_paths or self.command != "POST":
            if not routes[self.command].fullmatch(self.path) and not (
                self.command == "POST" and (self.path == "/api/speech" or upload_route.fullmatch(self.path))
            ):
                return self.send_error(404)
            if not HEX.fullmatch(self.headers.get("X-TA-Session", "")):
                self.log_fail = "malformed"
                return self.send_error(401)
            self.log_handle = self.headers.get("X-TA-Session")
            return super().forward()
        try:
            length = int(self.headers.get("Content-Length", "0"))
            if self.headers.get("Transfer-Encoding") or not 0 < length <= 4096:
                return self.send_error(400)
            data = json.loads(self.rfile.read(length))
            if not isinstance(data, dict) or any(not isinstance(v, str) for v in data.values()):
                self.log_fail = "malformed"
                return self.send_error(400)
            self.note_key(data.get("key"))
            if self.path == "/mobile/enroll":
                status, result = self.server.sessions.store.enroll(data["token"], data["key"])
            elif self.path == "/mobile/challenge":
                status, result = self.server.sessions.issue(data["key"])
            else:
                status, result = self.server.sessions.open(data["key"], data["challenge"], data["proof"])
        except InvalidSignature:
            self.log_fail = "bad_sig"
            return self.send_error(403)
        except (KeyError, ValueError, TypeError):
            self.log_fail = "malformed"
            return self.send_error(403)
        if status == 403:
            self.log_fail = {"/mobile/enroll": "unknown_invite", "/mobile/challenge": "unknown_key"}.get(
                self.path, "expired")
        self.log_handle = result.get("session") if status == 200 else None
        body = json.dumps(result).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.wfile.write(body)

    do_GET = do_POST = mobile


class MobileServer(ThreadingHTTPServer):
    def __init__(self, port, store, access_log_path=access_log.DEFAULT_PATH):
        self.access_log = access_log.AccessLog(access_log_path)
        self.slots = threading.BoundedSemaphore(32)
        self.speech_slots = threading.BoundedSemaphore(2)
        self.sessions = Sessions(store)
        # #13070: the owner token beside the device store; gateway.Gateway.forward adds it.
        self.owner_token_file = store.path.parent / "owner-token"
        self.connections = {}
        self.connection_lock = threading.Lock()
        super().__init__(("127.0.0.1", port), MobileGateway)

    def process_request(self, request, address):
        if self.slots.acquire(blocking=False):
            try:
                return super().process_request(request, address)
            except BaseException:
                self.slots.release()
                raise
        self.shutdown_request(request)

    def track(self, connection, handle):
        with self.connection_lock:
            self.connections[connection] = handle

    def process_request_thread(self, request, address):
        try:
            super().process_request_thread(request, address)
        finally:
            with self.connection_lock:
                self.connections.pop(request, None)
            self.slots.release()

    def service_actions(self):
        # Revoke even a quiet long-running stream without waiting for the next event.
        with self.connection_lock:
            active = list(self.connections.items())
        with self.sessions.lock:
            for conn, handle in active:
                if not self.sessions.active(handle):
                    with contextlib.suppress(OSError):
                        conn.shutdown(socket.SHUT_RDWR)


def main():
    os.umask(0o077)
    bundled = HERE / "enrollment.json"
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--state-dir", type=Path, default=DEFAULT_STATE)
    cli.add_argument("--access-log", type=Path, default=access_log.DEFAULT_PATH)
    cli.add_argument(
        "--enrollment",
        type=Path,
        default=bundled
        if bundled.exists()
        else HERE.parent / "Trusty Assistants.app/Contents/Resources/enrollment.json",
    )
    commands = cli.add_subparsers(dest="cmd", required=True)
    commands.add_parser("serve").add_argument("--port", type=int, default=47620)
    commands.add_parser("invite").add_argument("--origin", required=True)
    for cmd in ("pending", "devices", "status"):
        commands.add_parser(cmd)
    for cmd in ("approve", "revoke"):
        commands.add_parser(cmd).add_argument("id")
    commands.add_parser("log").add_argument("--since", default="24h", help="90s, 15m, 24h or 7d")
    args = cli.parse_args()
    if args.cmd == "log":
        try:
            seconds = access_log.parse_duration(args.since)
        except ValueError as error:
            cli.error(str(error))
        print(access_log.table(access_log.read_since(access_log.AccessLog(args.access_log), seconds)))
        return
    store = Store(args.state_dir, json.loads(args.enrollment.read_text()))
    if args.cmd == "serve":
        with MobileServer(args.port, store, args.access_log) as server:
            server.serve_forever()
        return
    if args.cmd == "invite":
        result = store.invite(args.origin)
    elif args.cmd == "pending":
        result = store.pending()
    elif args.cmd == "devices":
        result = store.devices()
    elif args.cmd == "status":
        result = {"devices": store.devices(), "pending": store.pending()}
    elif args.cmd == "revoke":
        if not store.revoke(args.id):
            cli.exit(1, "Device is not enrolled.\n")
        result = {"revoked": True}
    else:
        row = store.prepare_approval(args.id)
        helper = HERE / "approve.swift"
        if not helper.is_file():
            helper = HERE.parent / "iPhone/Tools/approve.swift"
        proof = json.loads(
            subprocess.check_output(["/usr/bin/swift", str(helper), row["key"], row["token"], "--pair-device"])
        )
        store.approve(row, proof["proof"])
        result = {"approved": args.id}
    print(json.dumps(result))


if __name__ == "__main__":
    main()
