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
import access_log
import marin_speech
import marin_usage
import okg_reads
import okg_switch
import phone_reads
# #13125: session rules live in mobile_sessions.py, shared with the prototype gateway.
from mobile_sessions import NONCE, Sessions

DEFAULT_STATE = Path.home() / "Library/Application Support/Trusty Mobile Gateway"
HEX = re.compile(r"[a-f0-9]{64}")
INVITE_LIFETIME = 300
CONTROL_PATHS = ("/mobile/enroll", "/mobile/challenge", "/mobile/session", "/mobile/renew")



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


class MobileGateway(access_log.AccessLogged, Gateway):
    timeout = 15
    speech_limit = 64 * 1024

    def note_key(self, key):
        with contextlib.suppress(Exception):
            self.log_device = fingerprint(key)

    def size_fail(self):
        """True when a 400/413 came from the body-size or framing checks."""
        try:
            length = int(self.headers.get("Content-Length", "0"))
        except (TypeError, ValueError):
            return True
        if self.headers.get("Transfer-Encoding"):
            return True
        control = self.path in CONTROL_PATHS
        limit = 4096 if control else self.speech_limit if self.path == "/api/speech" else (
            5 * 1024 * 1024 if upload_route.fullmatch(self.path) else 1024 * 1024)
        return not (1 if control else 0) <= length <= limit

    def speak(self, body):
        if not self.server.speech_slots.acquire(blocking=False):
            marin_speech.log_end("busy", 429)
            return self.send_error(429, "Voice playback is busy")
        try:
            if not self.may_deliver():
                marin_speech.log_end("session_ended", 401)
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
            self.log_fail = {409: "replay"}.get(result, "expired" if NONCE.fullmatch(nonce) else "malformed")
        else:
            self.server.track(self.connection, handle, workspace=False)
        return result

    def workspace_allowed(self):
        handle = self.headers.get("X-TA-Session", "")
        with self.server.sessions.lock:
            # #13125: a workspace call is a new request; a retired handle is refused.
            if not self.server.sessions.active_for_new(handle, workspace=True):
                return False
        self.server.track(self.connection, handle, workspace=True)
        return True

    def may_deliver(self):
        # #13125: an authorized stream outlives a retire; cap and revocation still end it.
        with self.server.sessions.lock:
            return self.server.sessions.stream_alive(
                self.headers.get("X-TA-Session", ""), workspace=bool(workspace_route.fullmatch(self.path))
            )

    def marin_device(self):
        """#14837: the paired device a Marin conversation is bound to, the fingerprint of the session's key."""
        with self.server.sessions.lock:
            row = self.server.sessions.sessions.get(self.headers.get("X-TA-Session", ""))
        return fingerprint(row["key"]) if row else ""

    def authenticate_empty(self):
        """The status of a signed request that carries no body: 200, or the refusal to send."""
        if self.headers.get("Transfer-Encoding") or self.headers.get("Content-Length", "0") != "0":
            return 400
        try:
            return self.authenticate(b"")
        except (TypeError, ValueError, InvalidSignature):
            return 401

    def mobile(self):
        # #14306: no dot segment is ever forwarded; the route patterns alone admit "..".
        if not {".", ".."}.isdisjoint(self.path.split("/")):
            return self.send_error(404)
        session = self.headers.get("X-TA-Session", "")
        if HEX.fullmatch(session) and self.path not in CONTROL_PATHS:
            self.log_handle = session
        # #14339: the phone's read-only settings; Gateway.forward keeps its own for the Mac.
        if phone_reads.matches(self.command, self.path):
            return phone_reads.serve(self)
        # #14392: the phone's reads of a knowledge tree.
        if okg_reads.matches(self.command, self.path):
            return okg_reads.serve(self)
        if self.command == "GET" and self.path == "/api/speech/controls":
            status = self.authenticate_empty()
            return marin_speech.send_controls(self) if status == 200 else self.send_error(status)
        if marin_usage.matches(self.command, self.path):  # #14837: Marin use today and this month
            return marin_usage.serve(self)
        conversation = marin_usage.conversation_route(self.command, self.path)
        if conversation:  # #14837: the start and the end of a Marin conversation
            return marin_usage.serve_conversation(self, conversation[1])
        if self.command == "POST" and self.path == "/api/speech/prepare":
            # #14837: not a conversation, and never refused for the limit. It opens the worker's realtime
            # connection and sends no response.create; the provider bills only responses, so an unused connection
            # costs nothing. The speech request that takes it counts its own use.
            status = self.authenticate_empty()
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
            status = self.authenticate_empty()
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
        if self.path not in CONTROL_PATHS or self.command != "POST":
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
            if not HEX.fullmatch(session):
                self.log_fail = "malformed"
                return self.send_error(401)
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
            elif self.path == "/mobile/renew":
                # #13125: renew keeps the sign-in time of the handle it replaces.
                status, result = self.server.sessions.renew(
                    data["key"], data["session"], data["challenge"], data["proof"])
            else:
                status, result = self.server.sessions.open(data["key"], data["challenge"], data["proof"])
        except (KeyError, ValueError, TypeError, InvalidSignature) as error:
            self.log_fail = "bad_sig" if isinstance(error, InvalidSignature) else "malformed"
            return self.send_error(403)
        if status in (401, 403):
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

    do_GET = do_POST = do_PUT = do_PATCH = mobile


class MobileServer(ThreadingHTTPServer):
    def __init__(self, port, store, access_log_path=None):
        """``access_log_path`` None writes no access log; ``main`` always passes one."""
        self.access_log = None if access_log_path is None else access_log.AccessLog(access_log_path)
        self.slots = threading.BoundedSemaphore(32)
        from marin_speech import PreparedVoice
        self.prepared_voice = PreparedVoice()
        self.speech_slots = threading.BoundedSemaphore(2)
        self.sessions = Sessions(store)
        # #14306: the owner token beside the device store; Gateway.forward adds it for a signed
        # phone write. Never set owner_admin here: that flag opens the Mac-only admin routes.
        self.phone_owner_file = store.path.parent / "owner-token"
        self.marin_usage = marin_usage.Ledger(store.path.parent)  # #14837: shared with the Mac gateway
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
                try:
                    alive = self.sessions.stream_alive(handle, workspace)
                except Exception:  # noqa: BLE001 - #13125: a failed check shuts the stream
                    alive = False
                if not alive:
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
    cli.add_argument("--access-log", type=Path, default=access_log.DEFAULT_PATH)
    commands = cli.add_subparsers(dest="cmd", required=True)
    commands.add_parser("serve").add_argument("--port", type=int, default=47620)
    commands.add_parser("invite").add_argument("--origin", required=True)
    for cmd in ("pending", "devices", "status"):
        commands.add_parser(cmd)
    for cmd in ("approve", "revoke"):
        commands.add_parser(cmd).add_argument("id")
    commands.add_parser("log").add_argument("--since", default="24h", help="90s, 15m, 24h or 7d")
    for name in ("workspace", "okg"):  # #14392: okg opens a knowledge tree to one device
        capability = commands.add_parser(name)
        capability.add_argument("id")
        if name == "okg":
            capability.add_argument("assistant")  # #14438: one switch per device and assistant
        capability.add_argument("mode", choices=["on", "off"])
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
        result = okg_switch.mark(store, store.devices())
    elif args.cmd == "status":
        result = {"devices": okg_switch.mark(store, store.devices()), "pending": store.pending()}
    elif args.cmd == "workspace":
        store.set_workspace(args.id, args.mode == "on")
        result = {"id": args.id, "workspace": args.mode == "on"}
    elif args.cmd == "okg":
        okg_switch.turn(store, args.id, args.assistant, args.mode == "on")
        result = {"id": args.id, "assistant": args.assistant, "okg": args.mode == "on"}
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
