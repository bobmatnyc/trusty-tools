"""The backend for a Linux node over plain ssh, the agent in bwrap (#14589).

Why: no daemon and no root on the node; its program is sent with each command.
What: every verb is one ssh. `run` is the long one: it carries heartbeats on stdin and the model socket with `-R`, so
the agent and the link end together. `$TC_NODE_HOST` and the pinned key file `$TC_KNOWN_HOSTS` are those of
scripts/trusty-cloud (`tc_run/nodes.py`); there is no default host. `$AGENT_RUN_SSH` (a JSON argv) is the tests' ssh.
Test: `tests.test_refusals`, `tests.test_flow`.
"""

from __future__ import annotations

import json
import os
import re
import shlex
import shutil
import subprocess
import tarfile
import tempfile
import threading
from pathlib import Path
from typing import IO

from .backend import BackendError, Fetched

NODE = Path(__file__).resolve().parent.parent / "node"
HOST = re.compile(r"[A-Za-z0-9_][A-Za-z0-9._@-]*")
KNOWN_HOSTS = "~/.config/trusty-cloud/known_hosts.evo"
SHORT_S = 90.0
LONG_S = 600.0
ANSWER = 1024 * 1024        # bytes; the longest answer that is not the saved work
FILES = ("patch.diff", "agent.log", "node.json")
OPTIONS = ("-T", "-a", "-x", "-o", "BatchMode=yes", "-o", "ConnectTimeout=10", "-o", "ControlMaster=no",
           "-o", "ControlPath=none", "-o", "ServerAliveInterval=5", "-o", "ServerAliveCountMax=3",
           "-o", "StrictHostKeyChecking=yes", "-o", "UpdateHostKeys=no", "-o", "GlobalKnownHostsFile=/dev/null",
           "-o", "KnownHostsCommand=none")


def folder(run_id: str) -> str:
    """The run folder on the node: a neutral path, because a mount source can be read inside the sandbox."""
    return f"/var/tmp/agent-run-{run_id}"


def ssh_env() -> dict[str, str]:
    """ssh gets these names only, so no credential of the caller can travel with it."""
    names = ("PATH", "HOME", "USER", "LOGNAME", "SSH_AUTH_SOCK")
    return {n: os.environ[n] for n in names if n in os.environ}


def node_program() -> bytes:
    """`tree.py` and `supervisor.py` as one program that needs no other file on the node."""
    parts = [(name, (NODE / f"{file}.py").read_text(encoding="utf-8"))
             for name, file in (("tree", "tree"), ("__main__", "supervisor"))]
    return f"""import sys, types
for name, text in {parts!r}:
    module = types.ModuleType(name)
    sys.modules.setdefault(name, module)
    exec(compile(text, name, "exec"), module.__dict__)
""".encode()


class DirectNode:
    def host(self) -> str:
        host = os.environ.get("TC_NODE_HOST", "")
        if not HOST.fullmatch(host):
            raise BackendError("set TC_NODE_HOST to the plain ssh host name of the node")
        return host

    def ssh(self, *options: str) -> list[str]:
        host = self.host()
        if raw := os.environ.get("AGENT_RUN_SSH"):
            words: list[str] = json.loads(raw)
            return [*words, *options, "--", host]
        keys = os.path.expanduser(os.environ.get("TC_KNOWN_HOSTS") or KNOWN_HOSTS)
        if any(c.isspace() for c in keys) or not os.path.isfile(keys) or not os.path.getsize(keys):
            raise BackendError("set TC_KNOWN_HOSTS to the file with the node's pinned host key")
        return ["ssh", *OPTIONS, "-o", f"UserKnownHostsFile={keys}", *options, "--", host]

    def check(self) -> None:
        self.ssh()

    def call(self, remote: str, stdin: IO[bytes], out: IO[bytes], limit_s: float, limit: int = ANSWER) -> None:
        """One command on the node. Its answer goes to `out`; the command is cut at `limit` bytes or `limit_s`."""
        with tempfile.TemporaryFile() as err:
            proc = subprocess.Popen([*self.ssh(), remote], stdin=stdin, stdout=subprocess.PIPE, stderr=err,
                                    env=ssh_env())
            assert proc.stdout
            timer = threading.Timer(limit_s, proc.kill)
            timer.start()
            size = 0
            try:
                while data := proc.stdout.read(1 << 20):
                    size += len(data)
                    if size > limit:
                        raise BackendError(f"the node sent more than {limit} bytes")
                    out.write(data)
                code = proc.wait()
            finally:
                timer.cancel()
                proc.kill()
                proc.wait()
                proc.stdout.close()
            if code:
                err.seek(0)
                text = err.read(4096).decode(errors="replace").strip()[-300:]
                raise BackendError(f"the node gave no answer in {limit_s:g} s" if code == -9 else
                                   f"the node's answer was exit {code}: {text}")
        out.seek(0)

    def program(self, verb: str, run_id: str, out: IO[bytes], limit_s: float, limit: int = ANSWER) -> None:
        with tempfile.TemporaryFile() as text:
            text.write(node_program())
            text.seek(0)
            self.call(shlex.join(["python3", "-I", "-", verb, folder(run_id)]), text, out, limit_s, limit)

    def prepare(self, run_id: str, bundle: IO[bytes]) -> None:
        d = shlex.quote(folder(run_id))
        with tempfile.TemporaryFile() as out:
            self.call(f"umask 077 && mkdir {d} && mkdir {d}/sock && tar -xf - -C {d}", bundle, out, LONG_S)

    def run(self, run_id: str, model_socket: str) -> subprocess.Popen[bytes]:
        d = folder(run_id)
        argv = self.ssh("-o", "ExitOnForwardFailure=yes", "-R", f"{d}/sock/s:{model_socket}")
        return subprocess.Popen([*argv, shlex.join(["python3", "-I", "-B", f"{d}/supervisor.py", "run", d])],
                                stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                                env=ssh_env(), start_new_session=True)

    def fetch(self, run_id: str, into: Path, limit: int) -> Fetched:
        files: dict[str, Path] = {}
        try:
            with tempfile.TemporaryFile(dir=into) as answer:
                self.program("fetch", run_id, answer, LONG_S, limit)
                state = json.loads(answer.readline(ANSWER))["state"]
                if state in ("absent", "running"):
                    return Fetched(state, files)
                with tarfile.open(fileobj=answer, mode="r|") as tar:
                    for member in tar:              # stored by our own names; nothing is unpacked by path
                        data = tar.extractfile(member) if member.isreg() and member.name in FILES else None
                        if data:
                            files[member.name] = into / f"fetched-{member.name}"
                            with open(files[member.name], "wb") as f:
                                shutil.copyfileobj(data, f, 1 << 20)
        except (ValueError, KeyError, TypeError, tarfile.TarError) as exc:
            raise BackendError(f"the node's answer cannot be read: {type(exc).__name__}") from None
        return Fetched("done", files)

    def remove(self, run_id: str) -> None:
        with tempfile.TemporaryFile() as out:
            self.program("remove", run_id, out, LONG_S)

    def look(self, run_id: str) -> list[str]:
        try:
            with tempfile.TemporaryFile() as out:
                self.program("look", run_id, out, SHORT_S)
                left = json.loads(out.read())["left"]
        except (ValueError, KeyError, TypeError):
            raise BackendError("the look gave no readable answer") from None
        if not isinstance(left, list):
            raise BackendError("the look gave no readable answer")
        return [str(x) for x in left]
