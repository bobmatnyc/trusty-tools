"""One JSON line per mobile gateway request, written after the response (#12453, M50).

Why: the gateway had no record of who called, from where, or what failed
(review 2026-12-09, sections 5-7).
What: ``AccessLog`` appends redacted entries to an owner-only file (0600 in a
0700 directory), rotates it daily or at 10 MB, gzips rotated files and keeps
30 days. ``entry`` builds the redacted fields from a finished request. A
logging failure never reaches the request: it is reported once to stderr.
``read_since`` and ``table`` back the ``mobile_gateway.py log`` subcommand.
Test: ``test_access_log``.

Never logged: bodies, question or answer text, attachment names, invite
tokens, signatures, nonces, session handles, raw paths or query strings.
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
    ("POST", r"/api/speech", "/api/speech", "speech"),
    ("GET", r"/api/assistants", "/api/assistants", "read"),
    ("GET", r"/api/threads", "/api/threads", "read"),
    ("GET", rf"/api/assistants/({_SEG})/projects", "/api/assistants/{a}/projects", "read"),
    ("GET", rf"/api/assistants/({_SEG})/threads/{_SEG}", "/api/assistants/{a}/threads/{thread}", "read"),
    ("GET", rf"/api/assistants/({_SEG})/chat/stream/{_SEG}", "/api/assistants/{a}/chat/stream/{stream}", "read"),
    ("POST", rf"/api/assistants/({_SEG})/threads", "/api/assistants/{a}/threads", "thread_write"),
    ("POST", rf"/api/assistants/({_SEG})/threads/thr_[0-9a-f]{{16}}/(name|project|delete)",
     "/api/assistants/{a}/threads/{thread}/{op}", "thread_write"),
    ("POST", rf"/api/assistants/({_SEG})/chat/turn", "/api/assistants/{a}/chat/turn", "turn"),
    ("POST", rf"/api/assistants/({_SEG})/chat/cancel/turn_[0-9a-f]{{16}}",
     "/api/assistants/{a}/chat/cancel/{turn}", "cancel"),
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


def source(headers) -> str:
    """Client address: the first ``X-Forwarded-For`` hop only for a Funnel request.

    ``tailscale serve`` adds ``X-Forwarded-For`` to tailnet requests too; those
    read ``tailnet``. A request with no proxy header came from this Mac.
    """
    forwarded = headers.get("X-Forwarded-For")
    if headers.get("Tailscale-Funnel-Request") is not None:
        first = (forwarded or "").split(",")[0].strip()
        try:
            return str(ipaddress.ip_address(first))
        except ValueError:
            return "invalid"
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


class AccessLog:
    """Owner-only, self-rotating JSON-lines file. Every method is fail-open."""

    def __init__(self, path: Path = DEFAULT_PATH, max_bytes: int = MAX_BYTES, keep_days: int = KEEP_DAYS):
        self.path = Path(path)
        self.max_bytes = max_bytes
        self.keep_days = keep_days
        self.lock = threading.Lock()
        self.warned = False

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
        stamp = dt.datetime.fromtimestamp(mtime, dt.timezone.utc).strftime("%Y%m%dT%H%M%S%fZ")
        target = self.path.with_name(f"{self.path.stem}-{stamp}{self.path.suffix}.gz")
        moved = self.path.with_name(target.name[:-3])
        os.replace(self.path, moved)
        fd = os.open(target, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
        with open(fd, "wb") as raw, gzip.GzipFile(fileobj=raw, mode="wb", mtime=int(mtime)) as out, open(moved, "rb") as src:
            shutil.copyfileobj(src, out)
        os.chmod(target, 0o600)
        os.utime(target, (mtime, mtime))
        moved.unlink()
        self.prune()

    def rotated(self) -> list[Path]:
        return sorted(self.path.parent.glob(f"{self.path.stem}-*{self.path.suffix}.gz"))

    def prune(self) -> None:
        cutoff = time.time() - self.keep_days * 86400
        for old in self.rotated():
            if old.stat().st_mtime < cutoff:
                old.unlink()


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
    sources = [p for p in log.rotated() if p.stat().st_mtime >= cutoff.timestamp()]
    for path in sources + ([log.path] if log.path.exists() else []):
        opener = gzip.open if path.suffix == ".gz" else open
        with opener(path, "rt", encoding="utf-8") as lines:
            for raw in lines:
                try:
                    record = json.loads(raw)
                    when = dt.datetime.fromisoformat(record["ts"].replace("Z", "+00:00"))
                except (ValueError, KeyError, TypeError, AttributeError):
                    continue
                if when >= cutoff:
                    records.append(record)
    return sorted(records, key=lambda r: r["ts"])


def table(records: list[dict]) -> str:
    """Fixed-width table of every field, one row per record."""
    rows = [list(FIELDS)] + [["-" if r.get(f) is None else str(r.get(f)) for f in FIELDS] for r in records]
    widths = [max(len(row[i]) for row in rows) for i in range(len(FIELDS))]
    return "\n".join("  ".join(cell.ljust(w) for cell, w in zip(row, widths)).rstrip() for row in rows)
