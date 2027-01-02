"""What `start` refuses, how ssh is called, and which figures count (#14589). No process of a run is started."""

from __future__ import annotations

import json
import os
import socket
import tempfile
import unittest
from pathlib import Path
from unittest import mock

from agent_run.agents import Figures, claude_bash, figures
from agent_run.backend import BackendError
from agent_run.direct import DirectNode, ssh_env

from .base import CANARY, REAL, NodeCase


@unittest.skipIf(REAL, "needs no node")
class RefusalTest(NodeCase):
    def refused(self, socket_path: str, *more: str) -> str:
        done = self.tool("start", "--place", "evo", "--repo", str(self.repo), "--sha", self.sha, "--task-file",
                         str(self.tmp / "task.txt"), "--agent-exe", "/opt/x", "--model-socket", socket_path, *more)
        self.assertEqual((done.returncode, done.stdout), (2, ""), done.stderr)
        self.assertFalse(self.runs.exists(), "a refused start left a run folder")
        self.assertFalse((self.node / "ssh.log").exists(), "a refused start called the node")
        return done.stderr

    def test_start_refuses_without_a_model_socket(self) -> None:
        done = self.tool("start", "--place", "evo", "--repo", str(self.repo), "--sha", self.sha, "--task-file",
                         str(self.tmp / "task.txt"), "--agent-exe", "/opt/x")
        self.assertEqual(done.returncode, 2)
        self.assertIn("--model-socket", done.stderr)
        for path in (str(self.tmp / "absent"), str(self.tmp / "task.txt"), "http://127.0.0.1:1"):
            self.assertIn("not a unix socket", self.refused(path))

    def test_start_refuses_bad_input_and_a_missing_host(self) -> None:
        path = str(self.tmp / "m.sock")
        with socket.socket(socket.AF_UNIX) as s:
            s.bind(path)
            self.assertIn("full commit id", self.refused(path, "--sha", "main"))
            self.assertIn("full commit id", self.refused(path, "--sha", "0" * 40))
            self.assertIn("--wall-s", self.refused(path, "--wall-s", "nan"))
            self.assertIn("--mem", self.refused(path, "--mem", "lots"))
            for host in ("", "-oProxyCommand=x", "a b"):
                self.env["TC_NODE_HOST"] = host
                self.assertIn("TC_NODE_HOST", self.refused(path))

    def test_a_run_id_is_never_a_path(self) -> None:
        for verb in ("status", "stop", "result"):
            self.assertEqual(self.tool(verb, "../x").returncode, 2)


class SshTest(unittest.TestCase):
    def test_ssh_trusts_only_the_pinned_key_and_gets_no_credential(self) -> None:
        env = {"TC_NODE_HOST": "node.example.invalid", "TC_KNOWN_HOSTS": __file__, "AWS_SESSION_TOKEN": CANARY,
               "HOME": "/x"}
        with mock.patch.dict(os.environ, env, clear=True):
            argv = DirectNode().ssh()
            self.assertEqual(ssh_env(), {"HOME": "/x"})
            os.environ["TC_KNOWN_HOSTS"] = "/absent"
            self.assertRaises(BackendError, DirectNode().ssh)
        for option in ("StrictHostKeyChecking=yes", f"UserKnownHostsFile={__file__}", "ControlPath=none", "-a"):
            self.assertIn(option, argv)
        self.assertEqual(argv[-2:], ["--", "node.example.invalid"])


def read(log: bytes) -> Figures:
    with tempfile.NamedTemporaryFile() as f:
        f.write(log)
        f.flush()
        return figures(Path(f.name))


class FiguresTest(unittest.TestCase):
    def test_a_hostile_log_gives_unknown_and_the_last_good_report_still_counts(self) -> None:
        good = b'{"type": "result", "is_error": false, "usage": {"input_tokens": 5, "output_tokens": 1}}\n'
        for bad in (b"[" * 200000 + b'"result"', b'{"type":"result"' + b" " * (5 << 20) + b"}", b'"result" \xff\x00'):
            self.assertEqual(read(good + bad + b"\n").tokens["input"], 5)
        for cost in (b"1e999", b"NaN", b"-1", b"9" * 400, b"[]"):
            got = read(b'{"type":"result","is_error":false,"total_cost_usd":' + cost + b"}")
            self.assertEqual(got.cost_usd, "unknown", cost)

    def test_a_figure_that_was_not_measured_is_unknown_and_never_0(self) -> None:
        def line(**item: object) -> bytes:
            return json.dumps({"type": "result", "is_error": False, **item}).encode()
        for log in (b"", b"no json\n[1]\n", line(), line(usage={"input_tokens": 0, "output_tokens": 0},
                                                         total_cost_usd=0),
                    line(usage={"input_tokens": "9", "output_tokens": True}, total_cost_usd=-1)):
            got = read(log)
            self.assertEqual((set(got.tokens.values()), got.cost_usd), ({"unknown"}, "unknown"), log)
        got = read(line(usage={"input_tokens": 5, "output_tokens": 1, "cache_read_input_tokens": 0},
                           total_cost_usd=0.5))
        self.assertEqual((got.tokens["input"], got.tokens["cache_read"], got.cost_usd), (5, 0, 0.5))
        self.assertTrue(read(b"").is_error)

    def test_the_agent_has_only_bash_and_no_credential_name(self) -> None:
        agent = claude_bash("t", "m")
        self.assertEqual(agent.command[agent.command.index("--tools") + 1], "Bash")
        self.assertEqual([n for n in agent.env if n.endswith(("TOKEN", "KEY", "SECRET"))], [])


if __name__ == "__main__":
    unittest.main()
