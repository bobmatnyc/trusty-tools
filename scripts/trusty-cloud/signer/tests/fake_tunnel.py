# #14140: test stand-in for `ssh -R <socket>:127.0.0.1:<port>`: a unix-socket listener that forwards to a TCP port.
"""Usage: python3 fake_tunnel.py <socket path> <tcp port>. Killing this process is a tunnel drop."""
from __future__ import annotations

import os
import socket
import sys
import threading

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))  # -I drops the script dir
from uds_forward import join  # noqa: E402


def main(path: str, port: int) -> None:
    listener = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    listener.bind(path)
    os.chmod(path, 0o600)          # what sshd's default StreamLocalBindMask 0177 gives
    listener.listen(16)
    print("ready", flush=True)
    while True:
        conn, _ = listener.accept()
        up = socket.create_connection(("127.0.0.1", port))
        threading.Thread(target=join, args=(conn, up), daemon=True).start()


if __name__ == "__main__":
    main(sys.argv[1], int(sys.argv[2]))
