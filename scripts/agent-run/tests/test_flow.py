"""Whole runs through the command line, each verb in a new process (#14589).

Run: `python3 -m unittest tests.test_flow` in scripts/agent-run. See `base.py` for the real node.
"""

from __future__ import annotations

import json
import signal
import time
import unittest
from pathlib import Path

from .base import CANARY, REAL, NodeCase

PROBE = r"""
p() { if eval "$2" >/dev/null 2>&1; then echo "OPEN $1"; else echo "BLOCKED $1"; fi; }
{
p control 'true'
p home 'ls -d /home/* /root/* | grep .'
p keys 'cat /home/*/.ssh/* ~/.ssh/* | grep .'
p run_folder 'ls -d /run/* /var/tmp/* /opt/lock /opt/spec.json | grep .'
p other_repos 'find / -xdev -name .git -not -path "/box/*" 2>/dev/null | grep .'
p network 'timeout 5 bash -c "exec 3<>/dev/tcp/1.1.1.1/443"'
p names 'timeout 5 getent hosts example.com'
p lan 'grep -v -e "lo:" -e "|" /proc/net/dev'
p host_processes 'test "$(ls -d /proc/[0-9]* | wc -l)" -gt 20'
p write_usr 'touch /usr/x'
p write_etc 'echo x >> /etc/hosts'
p write_bridge 'echo x >> /opt/bridge.py'
} > probe.txt
"""


class FlowTest(NodeCase):
    def test_the_work_and_the_figures_come_back(self) -> None:
        begin = time.monotonic()
        run_id = self.start(self.model("echo new > a.txt; echo x > b.txt; ls", "git commit -qam mine || true"))
        self.assertLess(time.monotonic() - begin, 5)
        code, out = self.result(run_id)
        self.assertEqual((code, out["status"], out["exit_code"], out["work"]), (0, "ok", 0, "saved"), out)
        self.assertEqual(out["tokens"], {"input": 300, "output": 30, "cache_read": "unknown",
                                         "cache_write": "unknown"})
        self.assertEqual(out["cost_usd"], 0.25)
        self.assertEqual(out["cleanup"], {"result": "clean", "left": [], "detail": ""})
        self.assertGreater(out["wall_s"]["setup"], 0)
        self.assertGreater(out["wall_s"]["agent"], 0)
        patch = Path(out["patch"]).read_text()
        self.assertIn("+new", patch)
        self.assertIn("b/b.txt", patch)
        self.assertNotIn("uncommitted.txt", Path(out["log"]).read_text())
        self.git("apply", "--check", out["patch"])
        self.assertEqual(json.loads(self.tool("status", run_id).stdout)["status"], "ok")
        self.assert_nothing_left(run_id)

    def test_the_time_limit_ends_a_child_in_its_own_session_and_keeps_the_work(self) -> None:
        run_id = self.start(self.model(self.busy()), "--wall-s", "6")
        self.until(self.napping, 60)
        code, out = self.result(run_id)
        self.assertEqual((code, out["status"], out["exit_code"], out["work"]), (1, "timeout", "unknown", "saved"), out)
        self.assertEqual((out["tokens"]["input"], out["cost_usd"]), ("unknown", "unknown"))
        self.assertIn("+kept", Path(out["patch"]).read_text())
        self.assertEqual(out["cleanup"]["result"], "clean")
        self.assert_nothing_left(run_id)

    def test_stop_ends_the_agent_and_keeps_the_work(self) -> None:
        run_id = self.start(self.model(self.busy()))
        self.until(self.napping, 60)
        self.assertEqual(json.loads(self.tool("status", run_id).stdout),
                         {"run_id": run_id, "status": "running", "phase": "running"})
        done = self.tool("stop", run_id)
        out = json.loads(done.stdout)
        self.assertEqual((done.returncode, out["status"], out["work"]), (1, "cancelled", "saved"), out)
        self.assertIn("+kept", Path(out["patch"]).read_text())
        self.assertEqual(out["cleanup"]["result"], "clean")
        self.assert_nothing_left(run_id)

    def test_a_lost_connection_ends_the_agent_and_keeps_the_work(self) -> None:
        run_id = self.start(self.model(self.busy()))
        self.until(self.napping, 60)
        ssh = self.state(run_id)["ssh_pid"]
        assert isinstance(ssh, int)
        self.signal(ssh, signal.SIGKILL)
        code, out = self.result(run_id)
        self.assertEqual((code, out["status"], out["work"]), (1, "unreachable", "saved"), out)
        self.assertIn("+kept", Path(out["patch"]).read_text())
        self.assertEqual(out["cleanup"]["result"], "clean")
        self.assert_nothing_left(run_id)

    def test_a_dead_keeper_ends_the_agent_and_a_new_process_gets_the_work(self) -> None:
        run_id = self.start(self.model(self.busy()))
        self.until(self.napping, 60)
        for pid in self.pids(f"_keep {run_id}"):
            self.signal(pid, signal.SIGKILL)
        self.until(lambda: not self.napping(), 40)
        self.assertEqual(json.loads(self.tool("status", run_id).stdout)["phase"], "keeper gone")
        code, out = self.result(run_id)
        self.assertEqual((code, out["status"], out["work"]), (1, "unreachable", "saved"), out)
        self.assertIn("+kept", Path(out["patch"]).read_text())
        self.assertEqual(out["cleanup"]["result"], "clean")
        self.assert_nothing_left(run_id)

    def test_the_time_limit_holds_on_the_node_while_the_caller_is_frozen(self) -> None:
        run_id = self.start(self.model(self.busy()), "--wall-s", "6", "--silence-s", "300")
        self.until(self.napping, 60)
        keepers = self.pids(f"_keep {run_id}")
        self.assertEqual(len(keepers), 1)
        self.signal(keepers[0], signal.SIGSTOP)
        self.until(lambda: not self.napping(), 40)
        node = json.loads(self.wait_node_json(run_id))
        self.assertEqual((node["reason"], node["killed"]), ("timeout", True))
        self.assertLess(node["agent_s"], 9)
        self.signal(keepers[0], signal.SIGCONT)
        self.assertEqual(self.result(run_id)[1]["status"], "timeout")
        self.assert_nothing_left(run_id)

    def test_a_connection_that_stays_open_but_silent_ends_the_agent(self) -> None:
        run_id = self.start(self.model(self.busy()), "--silence-s", "5")
        self.until(self.napping, 60)
        keeper = self.pids(f"_keep {run_id}")[0]
        self.signal(keeper, signal.SIGSTOP)
        self.until(lambda: not self.napping(), 15)
        self.signal(keeper, signal.SIGCONT)
        code, out = self.result(run_id)
        self.assertEqual((code, out["status"], out["work"]), (1, "unreachable", "saved"), out)
        self.assert_nothing_left(run_id)

    def wait_node_json(self, run_id: str) -> str:
        path = f"/var/tmp/agent-run-{run_id}/out/node.json"
        self.until(lambda: self.on_node(f"cat {path}"), 20)
        return self.on_node(f"cat {path}")

    def test_work_that_nobody_fetched_in_time_is_lost_and_said_so(self) -> None:
        run_id = self.start(self.model(self.busy()), "--keep-s", "1")
        self.until(self.napping, 60)
        for pid in self.pids(f"_keep {run_id}"):
            self.signal(pid, signal.SIGKILL)
        self.until(lambda: not self.on_node(f"ls -d /var/tmp/agent-run-{run_id}"), 40)
        code, out = self.result(run_id)
        self.assertEqual((code, out["status"], out["work"], out["patch"]), (1, "lost", "lost", "unknown"), out)
        self.assertEqual(out["cleanup"]["result"], "clean")

    def test_an_agent_that_fails_is_an_agent_error_with_its_work(self) -> None:
        code, out = self.result(self.start(self.model("echo x > half.txt", "ERROR")))
        self.assertEqual((code, out["status"], out["exit_code"], out["work"]), (1, "agent_error", 1, "saved"), out)
        self.assertIn("half.txt", Path(out["patch"]).read_text())

    def test_no_credential_reaches_the_sandbox_the_command_lines_the_log_or_the_run_folder(self) -> None:
        (self.node / "home/key").write_text(CANARY)
        run_id = self.start(self.model("env; ps -A -ww -o args= > ../ps.txt; cat ../ps.txt; ps eww -p $PPID; "
                                       "cat ~/key; cp ../ps.txt ps.txt"))
        keepers = self.pids(f"_keep {run_id}")
        code, out = self.result(run_id)
        self.assertEqual((code, len(keepers)), (0, 1), out)
        log = Path(out["log"]).read_text()
        names = json.loads(log.splitlines()[0])["environment"]
        self.assertIn("HOME", names)
        self.assertEqual([n for n in names if any(w in n for w in ("TOKEN", "KEY", "SECRET", "PASSWORD", "SSH"))],
                         ["CLAUDE_CODE_MAX_OUTPUT_TOKENS"])
        files = [p for p in [*self.runs.rglob("*"), self.node / "ssh.log"] if p.is_file()]
        self.assertGreater(len(files), 5)
        self.assertEqual([str(p) for p in files if CANARY.encode() in p.read_bytes()], [])

    @unittest.skipUnless(REAL, "only the real node has a sandbox; the stand-in isolates nothing")
    def test_the_sandbox_blocks_each_way_out(self) -> None:
        _, out = self.result(self.start(self.model(PROBE)))
        lines = [x[1:] for x in Path(out["patch"]).read_text().splitlines() if x.startswith(("+OPEN", "+BLOCKED"))]
        self.assertEqual(lines[0], "OPEN control")
        self.assertEqual(len(lines), 12)
        self.assertEqual([x for x in lines[1:] if x.startswith("OPEN")], [])


class NodeAwayTest(NodeCase):
    @unittest.skipIf(REAL, "the real node is not taken off the network")
    def test_a_node_that_is_away_is_never_called_clean_and_its_work_can_still_come(self) -> None:
        run_id = self.start(self.model(self.busy()), "--silence-s", "5")
        self.until(self.napping, 60)
        for pid in self.pids(f"_keep {run_id}"):
            self.signal(pid, signal.SIGKILL)
        (self.node / "mode").write_text("down")
        path = self.runs / run_id / "run.json"
        run = json.loads(path.read_text())
        path.write_text(json.dumps({**run, "silence_s": -59.0}))        # shorten the wait of `result` to 1 s
        code, out = self.result(run_id)
        self.assertEqual((code, out["status"], out["work"]), (1, "unreachable", "not collected"), out)
        self.assertEqual(out["cleanup"]["result"], "not proven")
        (self.node / "mode").unlink()
        path.write_text(json.dumps(run))
        code, out = self.result(run_id)
        self.assertEqual((code, out["status"], out["work"]), (1, "unreachable", "saved"), out)
        self.assertEqual(out["cleanup"]["result"], "clean")
        self.assert_nothing_left(run_id)


if __name__ == "__main__":
    unittest.main()
