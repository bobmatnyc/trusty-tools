"""The backend for a Linux node over plain ssh, the agent in bwrap (#14589).

Why: no daemon and no root on the node; its program is sent with each command.
What: every verb is one ssh. `run` is the long one: it carries heartbeats on stdin and the model socket with `-R`, so
the agent and the link end together. `$TC_NODE_HOST` and the pinned key file `$TC_KNOWN_HOSTS` are those of
scripts/trusty-cloud (`tc_run/nodes.py`); there is no default host. `$AGENT_RUN_SSH` (a JSON argv) is the tests' ssh.
Test: `tests.test_refusals`, `tests.test_flow`.
"""

from __future__ import annotations

import io
import json
import os
import re
import shlex
import subprocess
import tarfile
from pathlib import Path

from .backend import BackendError, Fetched

NODE = Path(__file__).resolve().parent.parent / "node"
HOST = re.compile(r"[A-Za-z0-9_][A-Za-z0-9._@-]*")
KNOWN_HOSTS = "~/.config/trusty-cloud/known_hosts.evo"
SHORT_S = 90.0
LONG_S = 600.0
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

    def call(self, remote: str, stdin: bytes, limit_s: float) -> bytes:
        try:
            done = subprocess.run([*self.ssh(), remote], input=stdin, capture_output=True, timeout=limit_s,
                                  env=ssh_env(), check=False)
        except subprocess.TimeoutExpired:
            raise BackendError(f"the node gave no answer in {limit_s:g} s") from None
        if done.returncode:
            text = done.stderr.decode(errors="replace").strip()[-300:]
            raise BackendError(f"the node's answer was exit {done.returncode}: {text}")
        return done.stdout

    def program(self, verb: str, run_id: str, limit_s: float) -> bytes:
        return self.call(shlex.join(["python3", "-I", "-", verb, folder(run_id)]),
                         (NODE / "supervisor.py").read_bytes(), limit_s)

    def prepare(self, run_id: str, bundle: bytes) -> None:
        d = shlex.quote(folder(run_id))
        self.call(f"umask 077 && mkdir {d} && mkdir {d}/sock && tar -xf - -C {d}", bundle, LONG_S)

    def run(self, run_id: str, model_socket: str) -> subprocess.Popen[bytes]:
        d = folder(run_id)
        argv = self.ssh("-o", "ExitOnForwardFailure=yes", "-R", f"{d}/sock/s:{model_socket}")
        return subprocess.Popen([*argv, shlex.join(["python3", "-I", "-B", f"{d}/supervisor.py", "run", d])],
                                stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                                env=ssh_env(), start_new_session=True)

    def fetch(self, run_id: str) -> Fetched:
        head, _, body = self.program("fetch", run_id, LONG_S).partition(b"\n")
        files: dict[str, bytes] = {}
        try:
            state = json.loads(head)["state"]
            if state in ("absent", "running"):
                return Fetched(state, files)
            with tarfile.open(fileobj=io.BytesIO(body)) as tar:
                for member in tar:                  # read by name; nothing is unpacked by path
                    data = tar.extractfile(member) if member.isreg() and member.name in FILES else None
                    if data:
                        files[member.name] = data.read()
        except (ValueError, KeyError, TypeError, tarfile.TarError) as exc:
            raise BackendError(f"the node's answer cannot be read: {type(exc).__name__}") from None
        return Fetched("done", files)

    def remove(self, run_id: str) -> None:
        self.program("remove", run_id, LONG_S)

    def look(self, run_id: str) -> list[str]:
        try:
            left = json.loads(self.program("look", run_id, SHORT_S))["left"]
        except (ValueError, KeyError, TypeError):
            raise BackendError("the look gave no readable answer") from None
        if not isinstance(left, list):
            raise BackendError("the look gave no readable answer")
        return [str(x) for x in left]
