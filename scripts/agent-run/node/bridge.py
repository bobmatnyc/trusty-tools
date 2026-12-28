"""First program in the sandbox: join a loopback port to the model socket, then run the agent (#14589).

Why: the sandbox has no network; the agent speaks HTTP over TCP, and the only way out is one unix socket.
What: `bridge.py SOCKET URL_VARIABLE COMMAND...` listens on a free port of 127.0.0.1, puts its URL into
URL_VARIABLE for the command only, copies bytes both ways, and exits with the command's own code
(128 + n for signal n). It logs and adds nothing.
Test: `tests.test_flow.FlowTest.test_the_work_and_the_figures_come_back`.
"""

from __future__ import annotations

import os
import socket
import subprocess
import sys
import threading


def pump(src: socket.socket, dst: socket.socket) -> None:
    """Copy src to dst until src ends, then half-close dst."""
    try:
        while data := src.recv(65536):
            dst.sendall(data)
    except OSError:
        pass
    try:
        dst.shutdown(socket.SHUT_WR)
    except OSError:
        pass


def join(client: socket.socket, path: str) -> None:
    """One client connection to one new socket connection; a dead socket closes the client."""
    with client, socket.socket(socket.AF_UNIX) as up:
        try:
            up.connect(path)
        except OSError:
            return
        back = threading.Thread(target=pump, args=(up, client), daemon=True)
        back.start()
        pump(client, up)
        back.join()


def accept(listener: socket.socket, path: str) -> None:
    while True:
        client, _ = listener.accept()
        threading.Thread(target=join, args=(client, path), daemon=True).start()


def main(argv: list[str]) -> int:
    path, variable, *command = argv
    if sys.stdin.readline() != "go\n":          # the supervisor says so once it has seen this process in the scope
        return 1
    listener = socket.create_server(("127.0.0.1", 0))
    threading.Thread(target=accept, args=(listener, path), daemon=True).start()
    env = {**os.environ, variable: f"http://127.0.0.1:{listener.getsockname()[1]}"}
    code = subprocess.run(command, env=env, stdin=subprocess.DEVNULL, check=False).returncode
    return code if code >= 0 else 128 - code


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
