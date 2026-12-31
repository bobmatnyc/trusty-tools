"""Stand-in for ssh: the "node" is a folder on this machine; no connection is opened (#14589).

Usage: fake_ssh.py NODE_DIR [ssh options] -- HOST REMOTE. NODE_DIR/mode with the text `down` answers as a dead network.
Every remote command goes to NODE_DIR/ssh.log. `-R node_path:local_path` is a real socket for as long as this lives.
stdin and stdout pass through this process, so killing it cuts the link as a lost connection does.
Test: `tests.test_flow`.
"""

import os
import socket
import subprocess
import sys
import threading

HERE = os.path.dirname(os.path.realpath(__file__))
sys.path.insert(0, os.path.join(os.path.dirname(HERE), "node"))
from bridge import accept  # noqa: E402


def pump(src: int, dst: int) -> None:
    try:
        while data := os.read(src, 65536):
            while data:
                data = data[os.write(dst, data):]
    except OSError:
        pass
    os.close(dst)


def main(argv: list[str]) -> int:
    node, options, remote = argv[0], argv[1:argv.index("--")], argv[-1]
    with open(f"{node}/ssh.log", "a", encoding="utf-8") as log:
        log.write(remote + "\n")
    if os.path.exists(f"{node}/mode"):
        print("ssh: connect: Operation timed out", file=sys.stderr)
        return 255
    if "-R" in options:
        path, target = options[options.index("-R") + 1].split(":")
        listener = socket.socket(socket.AF_UNIX)
        listener.bind(path)
        listener.listen()
        threading.Thread(target=accept, args=(listener, target), daemon=True).start()
    env = {"PATH": f"{HERE}/fake_bin:{os.environ['PATH']}", "HOME": f"{node}/home",
           "AGENT_RUN_CGROUP_ROOT": f"{node}/cgroup", "AGENT_RUN_NET_UNIX": f"{node}/net_unix"}
    proc = subprocess.Popen(["sh", "-c", remote], env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                            start_new_session=True)
    assert proc.stdin and proc.stdout
    threading.Thread(target=pump, args=(0, os.dup(proc.stdin.fileno())), daemon=True).start()
    proc.stdin.close()
    pump(proc.stdout.fileno(), os.dup(1))
    return proc.wait()


if __name__ == "__main__":
    code = main(sys.argv[1:])
    sys.stdout.flush()
    os._exit(code)              # a pump may still wait for stdin
