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
import re
import shutil
import signal
import subprocess
import tempfile
import time
from pathlib import Path

from .guard import PM_HISTORY_ENV, local_mock_env
from .nodes import TEST_SCRIPT, Node, NodeError
from .rundir import pid_alive

SERVE_GRACE_S = 10.0


class LocalNode(Node):
    """A local `tcode serve --stdio` (or a stub) with a local work directory."""

    kind = "local"
    provider = "local"
    instance_type = "process"
    region = "local"
    serve: subprocess.Popen[bytes] | None = None    # set when this process started it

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

    def home_env(self) -> dict[str, str]:
        """#14197: the mock run's own home, never the operator's and never a new one.

        Test: `tests.test_template.DeliveryTest.test_no_node_but_a_mock_runs_own_empty_home_gives_the_local_node_a_home`.
        """
        home = self.state.get("local_home") or ""
        if self.state.get("model") != "mock" or not re.fullmatch(r"/tmp/tc-mock-home-\w+", home) \
                or os.path.islink(home) or not os.path.isdir(home):
            raise NodeError("--node local takes a template's CLAUDE.md only in a mock run, into that run's own empty home")
        return {"HOME": home}

    def serve_env(self) -> dict[str, str]:
        if self.state.get("model") != "mock":
            return {**os.environ, **PM_HISTORY_ENV}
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
        self.serve = proc
        return proc

    def serve_alive(self) -> bool:
        """Our own child by its Popen, so an exited one counts as gone before it is reaped; else by pid."""
        return self.serve.poll() is None if self.serve else pid_alive(self.state.get("local_serve_pid"))

    def end_serve(self) -> None:
        """#14192: SIGTERM, then SIGKILL after `SERVE_GRACE_S`: a tcode stuck in a request does not see SIGTERM.

        Test: `tests.test_no_reply.NoReplyTest.test_a_serve_process_that_ignores_sigterm_is_killed`.
        """
        for sig in (signal.SIGTERM, signal.SIGKILL):
            if not self.serve_alive():
                return
            try:
                os.killpg(self.state["local_serve_pid"], sig)
            except (ProcessLookupError, PermissionError):
                pass                            # it exited just now; macOS says EPERM for a zombie's group
            limit = time.monotonic() + SERVE_GRACE_S
            while self.serve_alive() and time.monotonic() < limit:
                time.sleep(0.05)

    def exec_argv(self, script: str) -> list[str]:
        return ["sh", "-c", script]

    def test_argv(self) -> tuple[list[str], dict[str, str]]:
        return ["sh", "-c", TEST_SCRIPT], {}

    def remove(self) -> None:
        self.end_serve()
        home = self.state.get("local_home")
        if home and os.path.basename(home).startswith("tc-mock-home-"):
            shutil.rmtree(home, ignore_errors=True)

    def leftovers(self) -> list[str]:
        return [f"process {self.state['local_serve_pid']}"] if self.serve_alive() else []

    def compute_usd(self) -> float | None:
        return 0.0
