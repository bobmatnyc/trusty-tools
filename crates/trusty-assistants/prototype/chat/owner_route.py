"""Which console an ask goes to: loopback, or the tailnet listener for the owner (#13070).

Why: the console grants the owner origin only on its tailnet listener, to the
owner's untagged node, with the shared owner token (owner ruling Dkg). The
mobile gateway holds that token and adds it to what it forwards here; a
browser never has it. An ask that carries the valid token must reach the
console's tailnet listener with the token; every other request stays on the
loopback console exactly as before.
What: ``read_token`` reads the token file under the console's own rules (a
regular file with no group or other permission bit, 32 to 4096 visible ASCII
bytes after trailing whitespace), and also refuses a symlink and a file the
caller does not own (#14092). ``OwnerRoute.pick`` compares the request's
``X-TA-Owner-Token`` with it in constant time; a match picks the tailnet
backend (``<tailnet ip>:7788``, the ip from ``tailscale ip -4`` on first use,
or ``--owner-console IP:PORT``; the CLI is found on PATH, else at fixed install
paths, because a LaunchAgent's PATH is bare), anything else the loopback backend. ``pick``
records the turn's backend so ``OwnerRoute.cancel`` reaches the one running it.
The token value is never logged; only ``owner token: rejected`` style facts.
Test: ``test_owner_route.py``.

All custom prototype code will be ported to Tauri and Rust.
"""

from __future__ import annotations

import hmac
import ipaddress
import os
import shutil
import stat
import subprocess
import sys
import threading
from pathlib import Path
from typing import Any, Callable, Optional

from console_backend import ConsoleBackend, check_port

OWNER_TOKEN_HEADER = "X-TA-Owner-Token"
TOKEN_FILE_ENV = "TA_OWNER_TOKEN_FILE"
DEFAULT_TOKEN_FILE = Path.home() / "Library/Application Support/Trusty Mobile Gateway/owner-token"
TAILNET_CONSOLE_PORT = 7788  # trusty-console's default; `serve --tailscale` binds it on the tailnet ip
MIN_TOKEN_BYTES = 32
MAX_TOKEN_BYTES = 4096
# The Tailscale CGNAT range, built from its parts (#13070).
TAILNET_NET = ipaddress.IPv4Network(((100 << 24) | (64 << 16), 10))


def read_token(path: Optional[Path]) -> Optional[str]:
    """The token in ``path``, or None when the file is not one the console would accept.

    Why: a symlink or another user's file must not stand in for the owner's
    token, and a stat-then-open pair lets the file change between the check
    and the read (#14092).
    What: opens ``path`` once with ``O_NOFOLLOW`` (a final-component symlink
    fails with ELOOP) and ``O_NONBLOCK`` (a FIFO cannot hang the open), then
    checks the open descriptor with ``fstat``: a regular file, owned by
    ``os.geteuid()``, with no group or other bit. Any refusal or ``OSError``
    is None; there is no fallback source and the value is never logged.
    Test: ``test_owner_route.ReadTokenTests``.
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
        while len(raw) <= MAX_TOKEN_BYTES:
            chunk = os.read(fd, MAX_TOKEN_BYTES + 1 - len(raw))
            if not chunk:
                break
            raw += chunk
    except OSError:
        return None
    finally:
        os.close(fd)
    token = raw.rstrip(b" \t\r\n\f\v")
    if len(raw) > MAX_TOKEN_BYTES or len(token) < MIN_TOKEN_BYTES or not all(33 <= b <= 126 for b in token):
        return None
    return token.decode("ascii")


def token_matches(presented: Optional[str], path: Optional[Path]) -> bool:
    """Whether ``presented`` equals the token in ``path``, compared in constant time."""
    token = read_token(path)
    if token is None or not presented:
        return False
    return hmac.compare_digest(token.encode("ascii"), presented.encode("utf-8", "replace"))


def has_owner_token(headers: Any, path: Optional[Path]) -> bool:
    """Whether ``headers`` carry exactly one ``X-TA-Owner-Token`` equal to the token in ``path``.

    Why: a POST with no ``Origin`` has no same-origin proof, so only the owner
    token admits it (#13159). What: a missing, repeated or wrong header, or an
    unusable token file, is False (fail closed).
    Test: ``test_owner_token_guard.TurnRouteTests``, ``test_owner_token_guard.ThreadDeleteTests``,
    ``test_owner_token_guard.EveryWriteRouteTests``, ``test_device_turn.AuthTests``.
    """
    values = headers.get_all(OWNER_TOKEN_HEADER) or []
    return len(values) == 1 and token_matches(values[0], path)


def check_tailnet_host(host: str) -> str:
    """Return ``host`` if it is an IPv4 address in the Tailscale CGNAT range ``TAILNET_NET``."""
    try:
        addr = ipaddress.IPv4Address(host)
    except ValueError:
        raise ValueError(f"bad tailnet ip {host!r}") from None
    if addr not in TAILNET_NET:
        raise ValueError(f"{host} is not a tailnet address (outside the Tailscale CGNAT range)")
    return host


# Where the CLI lives when it is not on PATH, in the order tried: the Intel-Mac
# and Homebrew-on-Intel install, Homebrew on Apple silicon, the macOS app's CLI.
# A LaunchAgent runs with PATH=/usr/bin:/bin, which finds none of them (#12453).
TAILSCALE_CANDIDATES: tuple[str, ...] = (
    "/usr/local/bin/tailscale",
    "/opt/homebrew/bin/tailscale",
    "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
)


def find_tailscale() -> Optional[str]:
    """``tailscale`` on PATH, else the first ``TAILSCALE_CANDIDATES`` file that is executable; None if neither."""
    found = shutil.which("tailscale")
    if found:
        return found
    for path in TAILSCALE_CANDIDATES:
        if os.path.isfile(path) and os.access(path, os.X_OK):
            return path
    return None


def detect_tailnet_ip() -> Optional[str]:
    """This Mac's tailnet IPv4 from ``tailscale ip -4``, as the console finds it; None on failure."""
    try:
        exe = find_tailscale()
        if exe is None:
            raise FileNotFoundError("tailscale")
        out = subprocess.run([exe, "ip", "-4"], capture_output=True, text=True, timeout=5, check=True)
        return check_tailnet_host(out.stdout.strip().splitlines()[0].strip())
    except (OSError, subprocess.SubprocessError, ValueError, IndexError) as e:
        print(f"owner route: no tailnet ip ({type(e).__name__}); owner asks go to loopback", file=sys.stderr)
        return None


def parse_owner_console(value: str) -> Optional[tuple[str, int]]:
    """``--owner-console``: ``auto`` (None: detect), or ``IP:PORT`` with a tailnet ip."""
    if value == "auto":
        return None
    host, sep, port = value.rpartition(":")
    if not sep:
        raise ValueError(f"bad --owner-console {value!r}: expected auto or IP:PORT")
    return check_tailnet_host(host), check_port(port)


def add_args(parser: Any) -> None:
    """``--owner-token-file`` and ``--owner-console``."""
    parser.add_argument("--owner-token-file", type=Path, default=Path(os.environ.get(TOKEN_FILE_ENV) or DEFAULT_TOKEN_FILE),
                        help=f"the owner token the mobile gateway sends (default ${TOKEN_FILE_ENV}, else {DEFAULT_TOKEN_FILE})")
    parser.add_argument("--owner-console", default="auto",
                        help=f"owner asks' console: auto (tailscale ip -4, port {TAILNET_CONSOLE_PORT}) or TAILNET_IP:PORT")


def configure(parser: Any, args: Any) -> "OwnerRoute":
    """The ``OwnerRoute`` the flags name; a bad ``--owner-console`` is a usage error."""
    try:
        console = parse_owner_console(args.owner_console)
    except ValueError as e:
        parser.error(str(e))
    return OwnerRoute(args.owner_token_file, console)


class OwnerRoute:
    """Pick a console backend per ask; send a turn's cancel to the backend running it."""

    def __init__(self, token_file: Optional[Path], console: Optional[tuple[str, int]] = None,
                 detect: Callable[[], Optional[str]] = detect_tailnet_ip) -> None:
        self.token_file = token_file
        self._console = console
        self._detect = detect
        self._tailnet: Optional[ConsoleBackend] = None
        self._build_lock = threading.Lock()  # held across `tailscale ip -4`; never with _lock
        self._lock = threading.Lock()  # guards the two tables below
        self._turns: dict[str, ConsoleBackend] = {}  # turn id -> the backend its ask runs on
        self._pending: set[str] = set()  # turns cancelled after their claim, before their pick

    def _tailnet_backend(self) -> Optional[ConsoleBackend]:
        with self._build_lock:
            if self._tailnet is None:
                addr = self._console
                if addr is None:
                    ip = self._detect()
                    addr = None if ip is None else (ip, TAILNET_CONSOLE_PORT)
                if addr is not None:
                    self._tailnet = ConsoleBackend(addr[1], tailnet_host=addr[0], owner_token_file=self.token_file)
            return self._tailnet

    def pick(self, headers: Any, loopback: ConsoleBackend, turn_id: str) -> ConsoleBackend:
        """The backend for ``turn_id``'s ask, recorded until ``release``.

        A single ``X-TA-Owner-Token`` equal to the token file picks the tailnet
        backend; no header, a wrong or repeated one, an unusable file, or no
        tailnet ip picks ``loopback``, so the ask runs as a non-owner ask.
        A cancel that arrived before the pick is applied to the chosen backend,
        which then refuses the ask when it connects.
        """
        values = headers.get_all(OWNER_TOKEN_HEADER) or []
        chosen = loopback
        if values:
            if len(values) == 1 and token_matches(values[0], self.token_file):
                chosen = self._tailnet_backend() or loopback
            else:
                print("owner route: owner token: rejected; ask goes to loopback", file=sys.stderr)
        with self._lock:
            self._turns[turn_id] = chosen
            pending = turn_id in self._pending
            self._pending.discard(turn_id)
        if pending:
            chosen.cancel(turn_id)
        return chosen

    def cancel(self, turn_id: str) -> None:
        """Cancel ``turn_id``'s ask on the backend running it, or when it is picked."""
        with self._lock:
            backend = self._turns.get(turn_id)
            if backend is None:
                self._pending.add(turn_id)
                return
        backend.cancel(turn_id)

    def release(self, turn_id: str) -> None:
        """Forget ``turn_id`` once its stream ends."""
        with self._lock:
            self._turns.pop(turn_id, None)
            self._pending.discard(turn_id)
