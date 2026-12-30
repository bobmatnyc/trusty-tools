"""One JSON line per mobile gateway request, written after the response (#12453, M50).

Why: the gateway had no record of who called, from where, or what failed
(review 2026-12-09, sections 5-7).
What: ``AccessLog`` appends redacted entries to an owner-only file (0600 in a
0700 directory), rotates it daily or at 10 MB, gzips rotated files and keeps
30 days, and holds the live file plus every rotated file under 300 MB in
total, deleting the oldest rotated files first. ``entry`` builds the redacted fields from a finished request. A
logging failure never reaches the request: it is reported once to stderr.
``read_since`` and ``table`` back the ``mobile_gateway.py log`` subcommand.
``AccessLogged`` is the request-handler mixin that writes the line.
Test: ``test_access_log``.

Never logged: bodies, question or answer text, attachment names, invite
tokens, the owner token, signatures, nonces, session handles, full client
addresses, raw paths or query strings.
"""

from __future__ import annotations

import datetime as dt
import gzip
import hashlib
import ipaddress
import json
import os
from pathlib import Path
import re
import shutil
import sys
import threading
import time

DEFAULT_PATH = Path.home() / "Library/Logs/Trusty Mobile Gateway/access.jsonl"
MAX_BYTES = 10 * 1024 * 1024
KEEP_DAYS = 30
MAX_TOTAL_BYTES = 300 * 1024 * 1024
FIELDS = (
    "ts", "src_ip", "device", "session", "method", "route", "status",
    "latency_ms", "bytes_in", "bytes_out", "action", "auth_fail",
)

_ASSISTANT = re.compile(r"[A-Za-z0-9_-]{1,64}")
_SEG = r"[A-Za-z0-9_.-]+"
# (method, pattern, template, action); "{a}" is replaced by the kept assistant id.
_ROUTES = [
    ("POST", r"/mobile/enroll", "/mobile/enroll", "enroll"),
    ("POST", r"/mobile/challenge", "/mobile/challenge", "challenge"),
    ("POST", r"/mobile/session", "/mobile/session", "session"),
    ("POST", r"/mobile/renew", "/mobile/renew", "renew"),
    ("POST", r"/api/speech", "/api/speech", "speech"),
    ("GET", r"/api/speech/controls", "/api/speech/controls", "read"),
    ("GET", r"/api/assistants", "/api/assistants", "read"),
    ("GET", r"/api/threads", "/api/threads", "read"),
    # #14339: the phone's settings reads; usage is a POST that changes nothing.
    ("POST", r"/api/usage", "/api/usage", "read"),
    ("GET", r"/api/console/assistants/settings/profile", "/api/console/assistants/settings/profile", "read"),
    ("GET", r"/api/console/assistants/([A-Za-z0-9_-]{1,64})/sign-ins", "/api/console/assistants/{a}/sign-ins", "read"),
    # #14392: the phone's reads of a knowledge tree; a POST because the body is content.
    ("POST", r"/api/console/assistants/([A-Za-z0-9_-]{1,64})/okg/(types|list|suggest|search|neighbours|show)",
     "/api/console/assistants/{a}/okg/{op}", "read"),
    ("GET", rf"/api/assistants/({_SEG})/projects", "/api/assistants/{a}/projects", "read"),
    ("GET", rf"/api/assistants/({_SEG})/threads/{_SEG}", "/api/assistants/{a}/threads/{thread}", "read"),
    ("GET", rf"/api/assistants/({_SEG})/chat/stream/{_SEG}", "/api/assistants/{a}/chat/stream/{stream}", "read"),
    ("POST", rf"/api/assistants/({_SEG})/threads", "/api/assistants/{a}/threads", "thread_write"),
    ("POST", rf"/api/assistants/({_SEG})/threads/thr_[0-9a-f]{{16}}/(name|project|project/(?:accept|dismiss|unlink)|delete|feedback)",
     "/api/assistants/{a}/threads/{thread}/{op}", "thread_write"),  # #14797: project actions
    ("POST", rf"/api/assistants/({_SEG})/threads/thr_[0-9a-f]{{16}}/turns/turn_[0-9a-f]{{16}}/request/(answer|dismiss|claim|release|resend)",
     "/api/assistants/{a}/threads/{thread}/turns/{turn}/request/{op}", "thread_write"),  # #14331
    ("POST", rf"/api/assistants/({_SEG})/chat/turn", "/api/assistants/{a}/chat/turn", "turn"),
    ("POST", rf"/api/assistants/({_SEG})/chat/cancel/turn_[0-9a-f]{{16}}",
     "/api/assistants/{a}/chat/cancel/{turn}", "cancel"),
    ("POST", rf"/api/assistants/({_SEG})/chat/turn/turn_[0-9a-f]{{16}}/bedrock-result",
     "/api/assistants/{a}/chat/turn/{turn}/bedrock-result", "device_result"),
    ("POST", r"/api/assistants/([A-Za-z0-9_-]{1,64})/chat/attach/[A-Za-z0-9_-]{1,340}",
     "/api/assistants/{a}/chat/attach/{name}", "attach"),
]
_COMPILED = [(m, re.compile(p), t, a) for m, p, t, a in _ROUTES]


def route(method: str, path: str) -> tuple[str, str | None]:
    """Return (template, action) for a request; an unknown path becomes ``"other"``.

    Only the assistant id survives, and only when it is a plain id of at most 64
    characters. Thread, turn and stream ids, attachment names and query strings
    never reach the log.
    """
    for want, pattern, template, action in _COMPILED:
        match = pattern.fullmatch(path) if want == method else None
        if match:
            groups = match.groups()
            assistant = groups[0] if groups else ""
            kept = assistant if _ASSISTANT.fullmatch(assistant) else "{id}"
            op = groups[1] if len(groups) > 1 else ""
            return template.replace("{a}", kept).replace("{op}", op), action
    return "other", None


def shorten(text: str) -> str:
    """The client's network, never its address: IPv4 /24, IPv6 /48 (#14306).

    An IPv6 address that carries an IPv4 one (IPv4-mapped, or 6to4, whose /48
    holds all of it) is shortened as that IPv4 address. Text that is not an
    address is the fixed word ``invalid``.
    """
    try:
        address = ipaddress.ip_address(text)
    except ValueError:
        return "invalid"
    if address.version == 6:
        address = address.ipv4_mapped or address.sixtofour or address
    # Built from the integer, so an IPv6 scope id is dropped.
    if address.version == 4:
        return str(ipaddress.IPv4Network((int(address), 24), strict=False))
    return str(ipaddress.IPv6Network((int(address), 48), strict=False))


def source(headers) -> str:
    """Client network: the first ``X-Forwarded-For`` hop only for a Funnel request.

    ``tailscale serve`` adds ``X-Forwarded-For`` to tailnet requests too; those
    read ``tailnet``. A request with no proxy header came from this Mac.
    """
    forwarded = headers.get("X-Forwarded-For")
    if headers.get("Tailscale-Funnel-Request") is not None:
        return shorten((forwarded or "").split(",")[0].strip())
    return "tailnet" if forwarded else "local"


def short_hash(value: str | None, width: int) -> str | None:
    """First ``width`` hex of sha256(value); ``None`` for an empty value."""
    return hashlib.sha256(value.encode()).hexdigest()[:width] if value else None


def entry(*, headers, method: str, path: str, status: int | None, started: float,
          bytes_in: int, bytes_out: int, device: str | None, handle: str | None,
          auth_fail: str | None) -> dict:
    """Build one redacted access-log record. ``device`` is a full fingerprint."""
    template, action = route(method, path)
    return {
        "ts": dt.datetime.now(dt.timezone.utc).isoformat(timespec="milliseconds").replace("+00:00", "Z"),
        "src_ip": source(headers),
        "device": device[:12] if device else None,
        "session": short_hash(handle, 8),
        "method": method if method in ("GET", "POST") else "other",
        "route": template,
        "status": status,
        "latency_ms": round((time.monotonic() - started) * 1000, 1),
        "bytes_in": bytes_in,
        "bytes_out": bytes_out,
        "action": action,
        "auth_fail": auth_fail,
    }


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


class AccessLogged:
    """Request-handler mixin: one redacted line per request, after the response (#12453, M50).

    What: goes before ``BaseHTTPRequestHandler`` in the bases. The handler sets
    ``log_device``, ``log_handle`` and ``log_fail`` as it learns them; the line
    goes to ``server.access_log``, and nothing is written when that is None.
    Test: ``test_access_log.FieldTest``, ``test_access_log.FailOpenTest``.
    """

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

    def size_fail(self):
        """True when a 400 or 413 came from the body-size or framing checks."""
        return False

    def write_access_log(self, out_from):
        log = getattr(self.server, "access_log", None)
        if log is None:
            return
        try:
            fail = self.log_fail
            if fail is None and self.log_status in (400, 413) and self.headers is not None:
                fail = "size" if self.size_fail() else "malformed"
            body_from = self.log_body_from if self.log_body_from is not None else self.rfile.count
            log.write(entry(
                headers=self.headers or {}, method=self.command or "", path=self.path or "",
                status=self.log_status, started=self.log_started, bytes_in=self.rfile.count - body_from,
                bytes_out=self.wfile.count - out_from, device=self.log_device, handle=self.log_handle,
                auth_fail=fail,
            ))
        except Exception as error:  # noqa: BLE001 - a logging failure never alters the request
            log.warn(error)


class AccessLog:
    """Owner-only, self-rotating JSON-lines file. Every method is fail-open."""

    def __init__(self, path: Path = DEFAULT_PATH, max_bytes: int = MAX_BYTES, keep_days: int = KEEP_DAYS,
                 max_total_bytes: int = MAX_TOTAL_BYTES):
        """Prune once at start, so an idle gateway still ages files out.

        ``max_total_bytes`` bounds the live file plus every rotated file. It must
        hold the live file and one rotated file, so it is at least ``2 * max_bytes``.
        """
        if max_total_bytes < 2 * max_bytes:
            raise ValueError("max_total_bytes must be at least 2 * max_bytes")
        self.path = Path(path)
        self.max_bytes = max_bytes
        self.keep_days = keep_days
        self.max_total_bytes = max_total_bytes
        self.lock = threading.Lock()
        self.warned = False
        try:
            with self.lock:
                self.prune()
        except Exception as error:  # noqa: BLE001 - logging must never stop the gateway
            self.warn(error)

    def write(self, record: dict) -> bool:
        """Append one line; on any error report once to stderr and return False."""
        try:
            line = (json.dumps(record, separators=(",", ":"), ensure_ascii=True) + "\n").encode()
            with self.lock:
                self.path.parent.mkdir(parents=True, mode=0o700, exist_ok=True)
                os.chmod(self.path.parent, 0o700)
                self.rotate_if_due(len(line))
                fd = os.open(self.path, os.O_WRONLY | os.O_APPEND | os.O_CREAT, 0o600)
                try:
                    os.fchmod(fd, 0o600)
                    os.write(fd, line)
                finally:
                    os.close(fd)
            return True
        except Exception as error:  # noqa: BLE001 - logging must never fail a request
            self.warn(error)
            return False

    def warn(self, error: BaseException) -> None:
        if not self.warned:
            self.warned = True
            with_type = f"{type(error).__name__}: {error}"
            try:
                print(f"mobile gateway: access log disabled until it recovers: {with_type}", file=sys.stderr, flush=True)
            except Exception:  # noqa: BLE001
                pass

    def rotate_if_due(self, incoming: int) -> None:
        """Rotate when the file is from an earlier UTC day or would pass ``max_bytes``."""
        try:
            info = self.path.stat()
        except FileNotFoundError:
            return
        day = dt.datetime.fromtimestamp(info.st_mtime, dt.timezone.utc).date()
        if info.st_size and (info.st_size + incoming > self.max_bytes
                             or day < dt.datetime.now(dt.timezone.utc).date()):
            self.rotate(info.st_mtime)

    def rotate(self, mtime: float) -> None:
        """Move the live file aside and gzip it; a failed gzip leaves no partial ``.gz``.

        The ``.gz`` is written under a ``.tmp`` name and renamed only when complete.
        On failure the ``.tmp`` is deleted and the moved ``access-<stamp>.jsonl``
        stays, where ``prune`` counts it against the age and size limits.
        """
        stamp = dt.datetime.fromtimestamp(mtime, dt.timezone.utc).strftime("%Y%m%dT%H%M%S%fZ")
        target = self.path.with_name(f"{self.path.stem}-{stamp}{self.path.suffix}.gz")
        moved = self.path.with_name(target.name[:-3])
        temp = target.with_name(target.name + ".tmp")
        os.replace(self.path, moved)
        # The moved file counts in the total; the reserve holds room for the .tmp.
        self.prune(keep=moved)
        try:
            fd = os.open(temp, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
            with open(fd, "wb") as raw, gzip.GzipFile(fileobj=raw, mode="wb", mtime=int(mtime)) as out, \
                    open(moved, "rb") as src:
                shutil.copyfileobj(src, out)
            os.chmod(temp, 0o600)
            os.utime(temp, (mtime, mtime))
            os.replace(temp, target)
        except BaseException:
            temp.unlink(missing_ok=True)
            raise
        moved.unlink()
        self.prune()

    def rotated(self) -> list[Path]:
        """Complete rotated files, the ones ``read_since`` reads."""
        return sorted(self.path.parent.glob(f"{self.path.stem}-*{self.path.suffix}.gz"))

    def owned(self) -> list[tuple[Path, int, float]]:
        """(path, size, mtime) of every rotated file, oldest first.

        Covers ``.gz`` files, an uncompressed ``.jsonl`` a failed rotation left,
        and a ``.gz.tmp`` a killed process left. A file that vanishes is skipped.
        """
        stem, suffix = self.path.stem, self.path.suffix
        found = []
        for pattern in (f"{stem}-*{suffix}.gz", f"{stem}-*{suffix}", f"{stem}-*{suffix}.gz.tmp"):
            for path in self.path.parent.glob(pattern):
                try:
                    info = path.stat()
                except FileNotFoundError:
                    continue
                found.append((path, info.st_size, info.st_mtime))
        return sorted(found, key=lambda item: (item[2], item[0].name))

    def prune(self, keep: Path | None = None) -> None:
        """Delete rotated files older than ``keep_days``, then the oldest until under the cap.

        The cap leaves ``max_bytes`` for the live file, so rotated plus live never
        pass ``max_total_bytes``. ``keep`` is counted but never deleted.
        """
        cutoff = time.time() - self.keep_days * 86400
        files = self.owned()
        total = sum(size for _, size, _ in files)
        for path, size, mtime in files:
            if path != keep and (mtime < cutoff or total + self.max_bytes > self.max_total_bytes):
                path.unlink(missing_ok=True)
                total -= size


def parse_duration(text: str) -> float:
    """``90s``, ``15m``, ``24h``, ``7d`` -> seconds."""
    match = re.fullmatch(r"(\d+)([smhd])", text.strip())
    if not match:
        raise ValueError("Expected a duration such as 90s, 15m, 24h or 7d")
    return int(match.group(1)) * {"s": 1, "m": 60, "h": 3600, "d": 86400}[match.group(2)]


def read_since(log: AccessLog, seconds: float) -> list[dict]:
    """Records no older than ``seconds``, oldest first, from the live and rotated files."""
    cutoff = dt.datetime.now(dt.timezone.utc) - dt.timedelta(seconds=seconds)
    records = []
    for path in log.rotated() + [log.path]:
        opener = gzip.open if path.suffix == ".gz" else open
        try:
            if path != log.path and path.stat().st_mtime < cutoff.timestamp():
                continue
            with opener(path, "rt", encoding="utf-8") as lines:
                for raw in lines:
                    try:
                        record = json.loads(raw)
                        when = dt.datetime.fromisoformat(record["ts"].replace("Z", "+00:00"))
                    except (ValueError, KeyError, TypeError, AttributeError):
                        continue
                    if when >= cutoff:
                        records.append(record)
        except FileNotFoundError:
            continue  # no live file yet, or rotated away while listing
        except (OSError, EOFError) as error:  # #12453: a truncated file must not hide the rest
            print(f"mobile gateway: skipped {path.name}: {type(error).__name__}: {error}", file=sys.stderr)
    return sorted(records, key=lambda r: r["ts"])


def table(records: list[dict]) -> str:
    """Fixed-width table of every field, one row per record."""
    rows = [list(FIELDS)] + [["-" if r.get(f) is None else str(r.get(f)) for f in FIELDS] for r in records]
    widths = [max(len(row[i]) for row in rows) for i in range(len(FIELDS))]
    return "\n".join("  ".join(cell.ljust(w) for cell, w in zip(row, widths)).rstrip() for row in rows)
