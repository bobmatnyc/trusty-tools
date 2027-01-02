# #14140: container-side end of the signer tunnel: TCP on the coding container's loopback -> the ssh -R unix socket.
"""Forward 127.0.0.1:<port> inside the coding container's network namespace to the signer's unix socket on the node.

Why: the signer runs on the Studio and the node reaches it through `ssh -R <socket path>:127.0.0.1:<port>`. A unix
socket in a 0700 directory needs no sshd change, and other node users and the LAN cannot reach it. The AWS SDK
in tcode speaks TCP only, so this process gives it a TCP port on the container's own loopback, which no other
network namespace can reach.
What: each accepted connection is joined to a new connection to the socket, and bytes are copied both ways
until each side closes. When the socket cannot be reached (the tunnel dropped), the connection is reset, and
the listener closes and the process exits with code 4; #14692: so it does, within 0.2 s, when the socket file is gone. When a connection carries no byte in either direction
for --idle-timeout seconds (a silent partition: the node's sshd still holds a dead listener), both ends are reset and
the process exits with code 5. Either way the call fails, and later calls get connection refused, exactly as
with a dead signer. The idle bound is the client timeout of a non-streaming call; tcode needs no change.
Usage: python3 uds_forward.py --socket /run/tc-signer/signer.sock [--port 8711] [--idle-timeout 300]
       Run it in the coder's network namespace: a sidecar `--network container:<coder>` (tc-run does this).
Test: tests/test_tc_signer.py (TunnelTests, IdleTimeoutTests)
"""
from __future__ import annotations

import argparse
import json
import os
import socket
import struct
import sys
import threading
import time

CONNECT_TIMEOUT = 2.0      # seconds to reach the unix socket; a live tunnel answers at once
# #14140: above tcode's 240 s stream-attempt cut (crates/trusty-common/src/bedrock_attempt.rs:22), so only a
# connection that is silent both ways for this long is cut.
DEFAULT_IDLE_TIMEOUT = 300.0
EXIT_TUNNEL_DOWN = 4
EXIT_IDLE_TIMEOUT = 5


class Link:
    """One client connection joined to one socket connection, with the time of its last byte."""

    def __init__(self, client: socket.socket, up: socket.socket, idle: float, on_idle: threading.Event) -> None:
        self.client, self.up, self.idle, self.on_idle = client, up, idle, on_idle
        self.last = time.monotonic()
        self.dead = False

    def pump(self, src: socket.socket, dst: socket.socket) -> None:
        """Copy src to dst until src ends; on a timeout, give up only if both ways were silent for `idle`."""
        src.settimeout(min(self.idle, 1.0))
        try:
            while not self.dead:
                try:
                    data = src.recv(65536)
                except socket.timeout:
                    if time.monotonic() - self.last >= self.idle:
                        self.expire()
                        return
                    continue
                if not data:
                    break
                self.last = time.monotonic()
                dst.sendall(data)
        except OSError:
            pass
        finally:
            try:
                dst.shutdown(socket.SHUT_WR)
            except OSError:
                pass

    def expire(self) -> None:
        if self.dead:
            return
        self.dead = True
        log(event="idle_timeout", idle_s=self.idle)
        reset(self.client)
        reset(self.up)
        self.on_idle.set()

    def run(self) -> None:
        back = threading.Thread(target=self.pump, args=(self.up, self.client), daemon=True)
        back.start()
        self.pump(self.client, self.up)
        back.join()
        for s in (self.client, self.up):
            try:
                s.close()
            except OSError:
                pass


def pump(src: socket.socket, dst: socket.socket) -> None:
    """Copy src to dst until src ends, then half-close dst (no idle bound; the test tunnel uses it)."""
    try:
        while data := src.recv(65536):
            dst.sendall(data)
    except OSError:
        pass
    finally:
        try:
            dst.shutdown(socket.SHUT_WR)
        except OSError:
            pass


def join(a: socket.socket, b: socket.socket) -> None:
    """Copy both ways; close both when both directions have ended."""
    back = threading.Thread(target=pump, args=(b, a), daemon=True)
    back.start()
    pump(a, b)
    back.join()
    a.close()
    b.close()


def reset(conn: socket.socket) -> None:
    """Close with a TCP reset, so the client fails at once instead of waiting for a reply."""
    try:
        conn.setsockopt(socket.SOL_SOCKET, socket.SO_LINGER, struct.pack("ii", 1, 0))
    except OSError:
        pass
    try:
        conn.close()
    except OSError:
        pass


def log(**fields: object) -> None:
    print(json.dumps(fields), flush=True)


def serve(port: int, path: str, idle: float = DEFAULT_IDLE_TIMEOUT) -> int:
    """Forward until the socket is unreachable or a connection goes idle. Returns the exit code."""
    listener = socket.create_server(("127.0.0.1", port))
    listener.settimeout(0.2)
    idle_hit = threading.Event()
    log(event="start", port=listener.getsockname()[1], socket=path, idle_timeout_s=idle)
    try:
        while not idle_hit.is_set():
            if not os.path.exists(path):                # #14692: an open connection would keep the tunnel's ssh alive
                log(event="tunnel_down", error="the socket file is gone")
                return EXIT_TUNNEL_DOWN
            try:
                client, _ = listener.accept()
            except socket.timeout:
                continue
            client.settimeout(None)
            up = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            up.settimeout(CONNECT_TIMEOUT)
            try:
                up.connect(path)
            except OSError as exc:
                up.close()
                reset(client)
                log(event="tunnel_down", error=type(exc).__name__)
                return EXIT_TUNNEL_DOWN
            threading.Thread(target=Link(client, up, idle, idle_hit).run, daemon=True).start()
        return EXIT_IDLE_TIMEOUT
    finally:
        listener.close()


def main(argv: list[str]) -> int:
    p = argparse.ArgumentParser(prog="uds_forward.py", description="container loopback TCP -> signer unix socket")
    p.add_argument("--socket", required=True)
    p.add_argument("--port", type=int, default=8711)
    p.add_argument("--idle-timeout", type=float, default=DEFAULT_IDLE_TIMEOUT,
                   help="seconds a connection may carry no byte either way before it is cut (default 300)")
    a = p.parse_args(argv)
    if a.idle_timeout <= 0:
        p.error("--idle-timeout must be above 0")
    return serve(a.port, a.socket, a.idle_timeout)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
