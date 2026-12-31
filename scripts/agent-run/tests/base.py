"""What the flow tests share: a small repository, the fake model, and a node (#14589).

Why: the same tests run against a stand-in node here and, with AGENT_RUN_TEST_REAL=1 and TC_NODE_HOST, against the
real one. There the bwrap, the control groups and the ssh are real; the model and the agent stay fake.
Test: `tests.test_flow`.
"""

from __future__ import annotations

import json
import os
import random
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
TOOL = HERE.parent / "agent-run"
REAL = os.environ.get("AGENT_RUN_TEST_REAL") == "1"
CANARY = "canary-credential-value-14589"


class NodeCase(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="agent-run-t-", dir="/tmp"))
        self.addCleanup(shutil.rmtree, self.tmp, ignore_errors=True)
        self.node = self.tmp / "node"
        (self.node / "cgroup").mkdir(parents=True)
        (self.node / "cgroup/cgroup.controllers").touch()
        (self.node / "net_unix").touch()
        (self.node / "home").mkdir()
        self.runs = self.tmp / "runs"
        self.env = {**os.environ, "AGENT_RUNS_DIR": str(self.runs), "AWS_SECRET_ACCESS_KEY": CANARY,
                    "ANTHROPIC_API_KEY": CANARY}
        if not REAL:
            self.env["TC_NODE_HOST"] = "node.example.invalid"
            self.env["AGENT_RUN_SSH"] = json.dumps([sys.executable, str(HERE / "fake_ssh.py"), str(self.node)])
        self.repo = self.tmp / "repo"
        self.repo.mkdir()
        (self.repo / "a.txt").write_text("old\n")
        (self.repo / ".gitignore").write_text("*.log\n")
        self.git("init", "-q", "-b", "main")
        self.git("add", "-A")
        self.git("-c", "user.name=t", "-c", "user.email=t@invalid", "-c", "commit.gpgsign=false", "commit", "-qm", "1")
        self.sha = self.git("rev-parse", "HEAD").strip()
        (self.repo / "uncommitted.txt").write_text("not part of the commit\n")
        (self.tmp / "task.txt").write_text("Do the task.\n")
        self.limits: list[str] = []
        self.nap = f"{random.randint(7000, 7999)}.{random.randint(1000, 9999)}"

    def git(self, *args: str) -> str:
        return subprocess.run(["git", "-C", str(self.repo), *args], check=True, capture_output=True, text=True).stdout

    def model(self, *commands: str) -> Path:
        path, script = self.tmp / "model.sock", self.tmp / "commands.json"
        script.write_text(json.dumps(commands))
        proc = subprocess.Popen([sys.executable, "-I", str(HERE / "fake_model.py"), str(path), str(script)])
        self.addCleanup(proc.wait)
        self.addCleanup(proc.kill)
        self.until(path.exists, 10)
        return path

    def tool(self, *args: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run([str(TOOL), *args], env=self.env, capture_output=True, text=True, timeout=240)

    def start(self, socket: Path, *more: str) -> str:
        done = self.tool("start", "--place", "evo", "--repo", str(self.repo), "--sha", self.sha, "--task-file",
                         str(self.tmp / "task.txt"), "--agent-file", str(HERE / "fake_claude.py"),
                         "--model-socket", str(socket), "--mem", "1G", "--cpus", "1", "--keep-s", "600", *self.limits, *more)
        self.assertEqual(done.returncode, 0, done.stderr)
        run_id = done.stdout.strip()
        self.addCleanup(self.end, run_id)
        return run_id

    def end(self, run_id: str) -> None:
        """No keeper, ssh or node process of a failed test stays."""
        pid = self.state(run_id).get("ssh_pid")
        for victim in [*self.pids(f"_keep {run_id}"), *([pid] if isinstance(pid, int) else [])]:
            self.signal(victim, signal.SIGKILL)
        if not REAL:
            for victim in self.pids(run_id) + self.pids(f"sleep {self.nap}"):
                self.signal(victim, signal.SIGKILL)
            for old in Path("/var/tmp").glob(f"agent-run-{run_id}*"):
                subprocess.run(["chmod", "-R", "u+rwx", str(old)], capture_output=True)
                subprocess.run(["rm", "-rf", str(old)], capture_output=True)

    @staticmethod
    def signal(pid: int, number: int) -> None:
        try:
            os.kill(pid, number)
        except ProcessLookupError:
            pass

    @staticmethod
    def pids(text: str) -> list[int]:
        out = subprocess.run(["pgrep", "-f", text], capture_output=True, text=True).stdout
        return [int(x) for x in out.split()]

    def state(self, run_id: str) -> dict[str, object]:
        try:
            state: dict[str, object] = json.loads((self.runs / run_id / "state.json").read_text())
            return state
        except FileNotFoundError:
            return {}

    def until(self, condition, limit_s: float) -> None:
        limit = time.monotonic() + limit_s
        while not condition():
            self.assertLess(time.monotonic(), limit, "the awaited state did not come")
            time.sleep(0.05)

    def on_node(self, command: str) -> str:
        if REAL:
            keys = os.path.expanduser(os.environ.get("TC_KNOWN_HOSTS", "~/.config/trusty-cloud/known_hosts.evo"))
            argv = ["ssh", "-o", "BatchMode=yes", "-o", "StrictHostKeyChecking=yes", "-o",
                    f"UserKnownHostsFile={keys}", os.environ["TC_NODE_HOST"], command]
        else:
            argv = ["sh", "-c", command]
        return subprocess.run(argv, capture_output=True, text=True, timeout=60).stdout

    def napping(self) -> bool:
        """The process that the agent put into its own session is alive on the node."""
        return bool(self.on_node(f"ps -A -o args= | grep -Fx 'sleep {self.nap}'").strip())

    def busy(self) -> str:
        """Saves a file, starts a child in its own session by a double fork, and then never ends."""
        # Here the parents wait a second: the stand-in looks at the process tree every 30 ms and would miss the child.
        wait = "0" if REAL else "1"
        child = ("import os, time; pid = os.fork(); pid and (time.sleep(WAIT), os._exit(0)); os.setsid(); pid = os.fork(); "
                 "pid and (time.sleep(WAIT), os._exit(0)); os.execvp('sleep', ['sleep', 'NAP'])")
        child = child.replace("WAIT", wait).replace("NAP", self.nap)
        return f'echo kept > kept.txt; python3 -c "{child}"; sleep 600'

    def result(self, run_id: str, wait_s: float = 120) -> tuple[int, dict]:
        limit = time.monotonic() + wait_s
        while True:
            done = self.tool("result", run_id)
            self.assertIn(done.returncode, (0, 1, 3, 4), done.stderr)
            if done.returncode != 3 or time.monotonic() > limit:
                return done.returncode, json.loads(done.stdout)
            time.sleep(0.3)

    def assert_nothing_left(self, run_id: str) -> None:
        self.assertFalse(self.napping(), "the child in its own session is still alive")
        self.assertEqual(self.on_node(f"ls -d /var/tmp/agent-run-{run_id}*"), "")
        self.until(lambda: not self.pids(run_id), 5)
