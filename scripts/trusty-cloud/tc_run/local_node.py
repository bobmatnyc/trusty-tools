"""The local node: `tcode serve --stdio` (or the tests' stub) on the Mac, no container (#14140).

Why: split out of `nodes.py` for the 500-SLOC cap; the same verbs as the remote node, with a local work directory.
What: `$TC_RUN_LOCAL_SERVE` (a JSON argv) is the serve command. A mock run's tcode gets
`guard.local_mock_env` (no driver credential, the empty AWS chain, `TCODE_MOCK_LLM`) and an empty
`/tmp/tc-mock-home-*` directory as `HOME` and cwd, removed with the run.
Test: `tests.test_mock_guard.MockEnvTest`, `tests.test_flow`.
"""
# #14140: local node.

from __future__ import annotations

import json
import os
import shutil
import signal
import subprocess
import tempfile
from pathlib import Path

from .guard import local_mock_env
from .nodes import TEST_SCRIPT, Node, NodeError
from .rundir import pid_alive


class LocalNode(Node):
    """A local `tcode serve --stdio` (or a stub) with a local work directory."""

    kind = "local"
    provider = "local"
    instance_type = "process"
    region = "local"

    @property
    def workdir(self) -> str:
        return str(self.run_dir.path / "node-work")

    @property
    def mock_record_path(self) -> str:
        return str(self.run_dir.path / "node-mock-requests.jsonl")

    def mock_home(self) -> str:
        """#14140: the empty `HOME` (and cwd) of a mock run's tcode, made once under /tmp and kept in run.json."""
        home = self.state.get("local_home")
        if not home or not os.path.isdir(home):
            home = self.state["local_home"] = tempfile.mkdtemp(prefix="tc-mock-home-", dir="/tmp")
        return home

    def serve_env(self) -> dict[str, str] | None:
        if self.state.get("model") != "mock":
            return None
        return local_mock_env(os.environ, self.mock_home(), self.state["mock_mode"], self.mock_record_path)

    def serve_cwd(self) -> str | None:
        return self.mock_home() if self.state.get("model") == "mock" else None

    def tcode_version(self) -> str:
        """The serve argv with a trailing `serve --stdio` replaced by `--version`, in the serve env and cwd."""
        argv = self.serve_argv()
        if argv[-2:] == ["serve", "--stdio"]:
            argv = argv[:-2]
        proc = subprocess.run([*argv, "--version"], capture_output=True, timeout=60, env=self.serve_env(),
                              cwd=self.serve_cwd())
        return proc.stdout.decode(errors="replace")

    def serve_argv(self) -> list[str]:
        raw = os.environ.get("TC_RUN_LOCAL_SERVE")
        if not raw:
            raise NodeError("--node local needs TC_RUN_LOCAL_SERVE (a JSON argv list)")
        return list(json.loads(raw))

    def spawn_serve(self) -> subprocess.Popen[bytes]:
        Path(self.workdir).mkdir(parents=True, exist_ok=True)
        proc = super().spawn_serve()
        self.state["local_serve_pid"] = proc.pid
        return proc

    def exec_argv(self, script: str) -> list[str]:
        return ["sh", "-c", script]

    def test_argv(self) -> tuple[list[str], dict[str, str]]:
        return ["sh", "-c", TEST_SCRIPT], {}

    def remove(self) -> None:
        pid = self.state.get("local_serve_pid")
        if pid_alive(pid):
            os.killpg(pid, signal.SIGTERM)
        home = self.state.get("local_home")
        if home and os.path.basename(home).startswith("tc-mock-home-"):
            shutil.rmtree(home, ignore_errors=True)

    def leftovers(self) -> list[str]:
        pid = self.state.get("local_serve_pid")
        return [f"process {pid}"] if pid_alive(pid) else []

    def compute_usd(self) -> float | None:
        return 0.0
