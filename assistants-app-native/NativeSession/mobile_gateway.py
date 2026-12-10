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
from gateway import (
    Gateway,
    ThreadingHTTPServer,
    InvalidSignature,
    public,
    verify,
    routes,
    upload_route,
    workspace_route,
)

DEFAULT_STATE = Path.home() / "Library/Application Support/Trusty Mobile Gateway"
HEX = re.compile(r"[a-f0-9]{64}")
NONCE = re.compile(r"[0-9a-fA-F-]{36}")
INVITE_LIFETIME = 300
SESSION_LIFETIME = 3600



def warm_runner(agent):
    """Start the existing launchd job if idle and probe its actual ask socket."""
    path = Path.home() / "Library/Application Support/trusty-agents" / f"trusty-agents-{agent}.sock"
    def reachable():
        try:
            with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as peer:
                peer.settimeout(0.25)
                peer.connect(str(path))
                return True
        except OSError:
            return False
    if reachable():
        return True
    label = f"com.trusty.assistants.ask.{agent}"
    if not (Path.home() / "Library/LaunchAgents" / (label + ".plist")).is_file():
        return False
    try:
        subprocess.run(["/bin/launchctl", "kickstart", f"gui/{os.getuid()}/{label}"],
                       check=True, timeout=8, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    except (OSError, subprocess.SubprocessError):
        return False
    deadline = time.monotonic() + 8
    while time.monotonic() < deadline:
        if reachable():
            return True
        time.sleep(0.1)
    return False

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
                CREATE TABLE IF NOT EXISTS workspace_access (device TEXT PRIMARY KEY, approval TEXT NOT NULL);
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
            return [
                dict(id=row["id"], fingerprint=row["id"], workspace=bool(row["permitted"]))
                for row in db.execute(
                    "SELECT d.id,w.device IS NOT NULL AS permitted FROM devices d LEFT JOIN workspace_access w "
                    "ON d.id=w.device AND d.approval=w.approval ORDER BY d.rowid"
                )
            ]

    def set_workspace(self, device, allowed):
        with self.db() as db:
            row = db.execute("SELECT approval FROM devices WHERE id=?", (device,)).fetchone()
            if not row:
                raise ValueError("Device is not enrolled")
            db.execute("DELETE FROM workspace_access WHERE device=?", (device,))
            if allowed:
                db.execute("INSERT INTO workspace_access VALUES(?,?)", (device, row["approval"]))

    def workspace_allowed(self, key, grant):
        with self.db() as db:
            return (
                db.execute(
                    "SELECT 1 FROM workspace_access WHERE device=? AND approval=?", (fingerprint(key), grant)
                ).fetchone()
                is not None
            )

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
            db.execute("DELETE FROM workspace_access WHERE device=?", (device,))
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

    def active(self, handle, workspace=False):
        row = self.sessions.get(handle)
        return (
            row
            and row["expires"] > time.monotonic()
            and self.store.grant(row["key"]) == row["grant"]
            and (not workspace or self.store.workspace_allowed(row["key"], row["grant"]))
        )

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


class MobileGateway(Gateway):
    timeout = 15
    speech_limit = 64 * 1024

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
        result = self.server.sessions.authorize(
            handle,
            self.headers.get("X-TA-Nonce", ""),
            self.command,
            self.path,
            body,
            self.headers.get("X-TA-Signature", ""),
        )
        if result == 200:
            self.server.track(self.connection, handle, workspace=False)
        return result

    def workspace_allowed(self):
        handle = self.headers.get("X-TA-Session", "")
        with self.server.sessions.lock:
            if not self.server.sessions.active(handle, workspace=True):
                return False
        self.server.track(self.connection, handle, workspace=True)
        return True

    def may_deliver(self):
        with self.server.sessions.lock:
            return self.server.sessions.active(
                self.headers.get("X-TA-Session", ""), workspace=bool(workspace_route.fullmatch(self.path))
            )

    def mobile(self):
        if self.command == "POST" and self.path == "/api/speech/prepare":
            if self.headers.get("Transfer-Encoding") or self.headers.get("Content-Length", "0") != "0":
                return self.send_error(400)
            try:
                status = self.authenticate(b"")
            except (TypeError, ValueError, InvalidSignature):
                status = 401
            if status != 200:
                return self.send_error(status)
            try:
                self.server.prepared_voice.prepare()
            except OSError:
                return self.send_error(503)
            self.send_response(204)
            self.end_headers()
            return
        warm = re.fullmatch(r"/api/assistants/([a-zA-Z0-9_-]{1,64})/runner/warm", self.path)
        if self.command == "POST" and warm:
            if self.headers.get("Transfer-Encoding") or self.headers.get("Content-Length", "0") != "0":
                return self.send_error(400)
            try:
                status = self.authenticate(b"")
            except (TypeError, ValueError, InvalidSignature):
                status = 401
            if status != 200:
                return self.send_error(status)
            ready = warm_runner(warm[1])
            body = json.dumps({"ready": ready}).encode()
            self.send_response(200 if ready else 503)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
            return
        mobile_paths = ("/mobile/enroll", "/mobile/challenge", "/mobile/session")
        if self.path not in mobile_paths or self.command != "POST":
            chat_route = routes.get(self.command)
            if not (chat_route and chat_route.fullmatch(self.path)) and not (
                self.command == "POST"
                and (
                    self.path == "/api/speech"
                    or upload_route.fullmatch(self.path)
                    or workspace_route.fullmatch(self.path)
                )
            ):
                return self.send_error(404)
            if not HEX.fullmatch(self.headers.get("X-TA-Session", "")):
                return self.send_error(401)
            return super().forward()
        try:
            length = int(self.headers.get("Content-Length", "0"))
            if self.headers.get("Transfer-Encoding") or not 0 < length <= 4096:
                return self.send_error(400)
            data = json.loads(self.rfile.read(length))
            if not isinstance(data, dict) or any(not isinstance(v, str) for v in data.values()):
                return self.send_error(400)
            if self.path == "/mobile/enroll":
                status, result = self.server.sessions.store.enroll(data["token"], data["key"])
            elif self.path == "/mobile/challenge":
                status, result = self.server.sessions.issue(data["key"])
            else:
                status, result = self.server.sessions.open(data["key"], data["challenge"], data["proof"])
        except (KeyError, ValueError, TypeError, InvalidSignature):
            return self.send_error(403)
        body = json.dumps(result).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.wfile.write(body)

    do_GET = do_POST = do_PUT = do_PATCH = mobile


class MobileServer(ThreadingHTTPServer):
    def __init__(self, port, store):
        self.slots = threading.BoundedSemaphore(32)
        from marin_speech import PreparedVoice
        self.prepared_voice = PreparedVoice()
        self.speech_slots = threading.BoundedSemaphore(2)
        self.sessions = Sessions(store)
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

    def track(self, connection, handle, workspace):
        with self.connection_lock:
            self.connections[connection] = (handle, workspace)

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
            for conn, (handle, workspace) in active:
                if not self.sessions.active(handle, workspace):
                    with contextlib.suppress(OSError):
                        conn.shutdown(socket.SHUT_RDWR)


def main():
    os.umask(0o077)
    bundled = HERE / "enrollment.json"
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--state-dir", type=Path, default=DEFAULT_STATE)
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
    capability = commands.add_parser("workspace")
    capability.add_argument("id")
    capability.add_argument("mode", choices=["on", "off"])
    args = cli.parse_args()
    store = Store(args.state_dir, json.loads(args.enrollment.read_text()))
    if args.cmd == "serve":
        with MobileServer(args.port, store) as server:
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
    elif args.cmd == "workspace":
        store.set_workspace(args.id, args.mode == "on")
        result = {"id": args.id, "workspace": args.mode == "on"}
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
