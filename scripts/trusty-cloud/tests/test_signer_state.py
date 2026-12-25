"""What a run's verbs say of its signer, which tc-run never ends (#14192).

Why: a signer that lives on can still spend; a run that hides it reads as fully gone.
What: the real `signer/tc_signer.py` in front of a fake Bedrock: ended, alive, past its deadline but alive, unknown,
its pid now another process, a tunnel that still reaches it; its own ends; and the saved and printed state after a
stop of a run over the fake node.
Test: this file.
"""
# #14192: the signer in the end report.

import json
import os
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import unittest
from datetime import datetime, timedelta
from pathlib import Path
from unittest import mock

from tc_run import agent, cli, nodes
from tc_run.rundir import RunDir, now_iso
from tests import test_stop_paths
from tests.test_stop_paths import WAIT_S, NodeCase, setUpModule, wait_until  # noqa: F401 - the pinned known_hosts

SIGNER_DIR = Path(__file__).resolve().parent.parent / "signer"
sys.path.insert(0, str(SIGNER_DIR / "tests"))
from test_tc_signer import ERGO, FakeBedrock, body, cred_json  # noqa: E402


class RealSigner:
    def start_signer(self, log, *extra):
        def starts():
            return log.read_text().count('"start"') if log.exists() else 0

        known, upstream = starts(), FakeBedrock()
        self.addCleanup(upstream.server_close)
        self.addCleanup(upstream.shutdown)
        proc = subprocess.Popen([sys.executable, "-I", str(SIGNER_DIR / "tc_signer.py"), "--port", "0", "--log", str(log),
                                 "--upstream", f"http://127.0.0.1:{upstream.server_address[1]}", *extra],
                                stdin=subprocess.PIPE, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        self.addCleanup(proc.wait)
        self.addCleanup(lambda: proc.poll() is None and proc.kill())
        proc.stdin.write(cred_json())
        proc.stdin.close()
        self.assertTrue(wait_until(lambda: starts() > known), "the signer's start")
        self.upstream = upstream
        return proc


class SignerStateTest(RealSigner, unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="tcg", dir="/tmp"))
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.log = self.tmp / "signer.jsonl"

    def said(self):
        return nodes.signer_state({"model": "live", "signer_log": str(self.log)})

    def first(self):
        return json.loads(self.log.read_text().splitlines()[0])

    def test_alive_then_ended(self):
        proc = self.start_signer(self.log)
        self.assertRegex(self.said(), rf"^alive \(pid {proc.pid}, deadline 20\S+; no tunnel on this host reaches it\)$")
        proc.terminate()
        proc.wait(WAIT_S)
        self.assertEqual(self.said(), "ended")

    def test_past_its_deadline_but_alive(self):
        proc = self.start_signer(self.log)
        self.log.write_text(json.dumps({**self.first(), "time": "2026-01-01T00:00:00.000+00:00"}) + "\n")
        self.assertRegex(self.said(), rf"^alive \(pid {proc.pid}, deadline 2026-01-01T00:\S+, which has passed;")

    def test_a_stop_line_alone_does_not_say_ended(self):
        self.start_signer(self.log)
        with open(self.log, "a") as handle:
            handle.write('{"event": "stop", "reason": "deadline"}\n')
        self.assertIn("alive", self.said())

    def test_what_cannot_be_read_is_unknown(self):
        self.assertIn("unknown (FileNotFoundError", self.said())
        for text in ("", "no json\n", '{"event": "start"}\n', '{"event": "start", "pid": null, "port": 1}\n'):
            with self.subTest(text=text):
                self.log.write_text(text)
                self.assertIn("unknown (", self.said())
        failed = subprocess.CompletedProcess([], 1, "", "ps: no")
        self.start_signer(self.log)
        for how in ({"side_effect": OSError("no ps")}, {"return_value": failed}):
            with self.subTest(how=how), mock.patch.object(nodes.subprocess, "run", **how):
                self.assertIn("unknown (", self.said())

    def test_a_pid_that_is_another_process_now_is_an_ended_signer(self):
        proc = self.start_signer(self.log)
        line = self.first()
        proc.kill()
        proc.wait(WAIT_S)
        self.log.write_text(json.dumps({**line, "pid": os.getpid()}) + "\n")
        self.assertEqual(self.said(), "ended")

    def test_a_tunnel_that_still_reaches_it_is_named(self):
        self.start_signer(self.log)
        target = f"/x/signer.sock:127.0.0.1:{self.first()['port']}"
        ssh = subprocess.Popen(["bash", "-c", f'exec -a ssh perl -e "sleep 600" -- -R {target}'])
        self.addCleanup(ssh.wait)
        self.addCleanup(ssh.kill)
        self.assertTrue(wait_until(lambda: f"tunnel pid {ssh.pid} still reaches it" in self.said(), 20), self.said())

    def test_the_signer_ends_at_its_own_deadline(self):
        proc = self.start_signer(self.log, "--deadline-min", "0.05")
        self.assertEqual(proc.wait(WAIT_S), 3)
        self.assertEqual(self.said(), "ended")

    def test_a_spent_budget_ends_the_signing_and_the_deadline_the_process(self):
        import http.client

        proc = self.start_signer(self.log, "--budget", "0.01", "--deadline-min", "0.2")

        def post():
            conn = http.client.HTTPConnection("127.0.0.1", self.first()["port"], timeout=WAIT_S)
            conn.request("POST", f"{ERGO}/converse", body(max_tokens=10_000), {"Content-Type": "application/json"})
            status = conn.getresponse().status
            conn.close()
            return status

        self.assertEqual([post(), post()], [400, 400])
        self.assertIn("budget_exhausted", self.log.read_text())
        self.assertEqual(self.upstream.requests, [], "no paid call")
        self.assertIn("alive", self.said(), "it lives on, and signs nothing")
        self.assertEqual(proc.wait(WAIT_S), 3)
        self.assertEqual(self.said(), "ended")


class EndReportTest(RealSigner, NodeCase):
    def test_each_exit_path_reports_a_live_signer_that_no_tunnel_reaches(self):
        log = self.tmp / "signer.jsonl"
        log.unlink()
        proc = self.start_signer(log)
        for path in ("stop", "teardown", "cleanup", "signal", "deadline"):
            with self.subTest(path=path):
                self.new_node()
                self.launch(*(["--deadline-min", "0.1"] if path == "deadline" else []))
                self.assertTrue(wait_until(lambda: self.agent.state.get("tunnel_pid")))
                _, out, _ = self.verb("status", self.rd.path.name)
                self.assertIn(f"tunnel pid {self.agent.state['tunnel_pid']} still reaches it", out)
                self.assertNotIn("fully_decommissioned", out)
                if path == "signal":
                    self.agent.on_signal(signal.SIGTERM, None)
                elif path != "deadline":
                    _, out, _ = self.verb(path, self.rd.path.name)
                    self.assertIn("; no tunnel on this host reaches it)\nfully_decommissioned=no", out)
                self.thread.join(WAIT_S)
                self.assertFalse(self.thread.is_alive())
                self.assert_nothing_left()
                state = self.rd.load()
                self.assertIn("; no tunnel on this host reaches it)", state["signer"])
                self.assertEqual(state["cleanup"]["result"], "clean", "the signer does not change it")
                code, out, _ = self.verb("status", self.rd.path.name)
                self.assertEqual((code, "alive" in out, "fully_decommissioned=no" in out, "cleanup=clean" in out),
                                 (0, True, True, True), out)
        proc.terminate()
        proc.wait(WAIT_S)
        code, out, _ = self.verb("status", self.rd.path.name)
        self.assertEqual((code, "signer=ended\n" in out, "fully_decommissioned" in out), (0, True, False), out)

    def kill_container(self, suffix):
        name = self.agent.state["container"] + suffix
        os.kill(self.node_state()["containers"][name], signal.SIGKILL)

    def test_each_end_the_agent_detects_reports_the_signer_and_leaves_nothing(self):
        log = self.tmp / "signer.jsonl"
        ends = {"tunnel": lambda: os.kill(self.agent.state["tunnel_pid"], signal.SIGKILL),
                "forwarder": lambda: self.kill_container("-fwd"), "node": lambda: self.kill_container(""),
                "events": lambda: self.agent.lose_events(OSError("disk full")), "boot": None, "no-reply": None,
                "signer refuses on budget": lambda: log.open("a").write('{"event": "refused", "refused": "budget_exhausted"}\n'),
                "signer dies": lambda: (self.proc.kill(), self.proc.wait(WAIT_S))}
        for path, end in ends.items():
            with self.subTest(path=path), mock.patch.object(agent, "TASK_REPLY_LIMIT_S",
                                                            2.0 if path == "no-reply" else agent.TASK_REPLY_LIMIT_S):
                log.unlink(missing_ok=True)
                self.proc = self.start_signer(log)
                self.new_node(**({"FAKE_TCODE_MUTE": "task.run"} if path == "no-reply" else {}))
                if path == "boot":                      # the tunnel is up by then
                    no = mock.patch.object(nodes.EvoNode, "wait_socket", side_effect=nodes.NodeError("no socket"))
                    no.start()
                    self.addCleanup(no.stop)
                self.launch()
                if end:
                    self.assertTrue(wait_until(lambda: self.agent.booted), "the end of boot")
                    end()
                self.thread.join(WAIT_S)
                self.assertFalse(self.thread.is_alive(), "the agent must end")
                if path == "boot":
                    no.stop()
                self.assert_nothing_left()
                state = self.rd.load()
                self.assertEqual((state["stop"]["by"], state["cleanup"]["result"]), (path.split()[0], "clean"))
                _, out, _ = self.verb("status", self.rd.path.name)
                if path == "signer dies":
                    self.assertIn("signer=ended\n", out)
                else:
                    self.assertIn("; no tunnel on this host reaches it)\nfully_decommissioned=no", out)
                    self.assertIn("a spent budget signs nothing, but lives until its deadline", out)
                    start = json.loads(log.read_text().splitlines()[0])
                    end = datetime.fromisoformat(start["time"]) + timedelta(seconds=start["deadline_s"])
                    for report in (out, state["signer"]):
                        self.assertIn(f"alive (pid {self.proc.pid}, deadline {end.isoformat(timespec='seconds')};", report)
                self.proc.kill()
                self.proc.wait(WAIT_S)

    def test_after_a_kill_of_the_agent_the_next_verb_reports_the_signer(self):
        log = self.tmp / "signer.jsonl"
        log.unlink()
        self.start_signer(log)
        for verb in ("stop", "teardown", "cleanup"):
            with self.subTest(verb=verb):
                shutil.rmtree(self.runs, True)
                self.new_node()
                test_stop_paths.KillTest.start(self)
                os.kill(self.state["agent_pid"], signal.SIGKILL)
                test_stop_paths.KillTest.gone(self, self.state["agent_pid"])
                _, out, _ = self.verb(verb, self.state["run_id"])
                self.assertIn("; no tunnel on this host reaches it)\nfully_decommissioned=no", out)
                self.assertIn("; no tunnel on this host reaches it)", self.rd.load()["signer"])
                self.assert_nothing_left()

    def test_an_unknown_signer_keeps_the_run_from_reading_fully_decommissioned(self):
        self.launch()
        self.assertTrue(wait_until(lambda: self.agent.state.get("tunnel_pid")))
        _, out, _ = self.verb("stop", self.rd.path.name)            # this case's log has no pid
        self.assertIn("signer=unknown (", out)
        self.assertIn("fully_decommissioned=no", out)
        self.assertEqual(self.rd.load()["cleanup"]["result"], "clean")


class StartRefusalTest(RealSigner, NodeCase):
    """A paid start while the signer of an earlier run lives."""

    def setUp(self):
        super().setUp()
        self.old_log = self.tmp / "old.jsonl"
        self.new_log = self.tmp / "new.jsonl"
        self.new_log.write_text(json.dumps({"event": "start", "upstream_fake": False, "pid": 1, "port": 9}) + "\n")

    def old_run(self, log=None):
        """An ended earlier run."""
        args = cli._parser().parse_args(["start", "--node", "evo", "--repo", str(self.repo), "--sha", "HEAD", "--task", "t",
                                         "--test", "true", "--image", "img:1"])
        state = cli.new_state(args, "r20260101-000000-abcd")
        state.update(model="live", signer_log=str(log or self.old_log), agent_pid=1, stop={"by": "operator", "at": now_iso()})
        rd = RunDir(self.runs / state["run_id"])
        rd.create()
        rd.save(state)
        return rd

    def args(self, model="live", log=None):
        args = [str(log or self.new_log) if a == str(self.tmp / "signer.jsonl") else a for a in self.start_args()]
        return [model if a == "fake-upstream" else a for a in args]

    def assert_refused(self, why, log=None):
        before = sorted(self.runs.iterdir())
        with mock.patch.object(cli, "subprocess") as started:
            started.Popen.side_effect = AssertionError("an agent was started")
            code, out, err = self.verb(*self.args(log=log))
        self.assertEqual((code, out), (1, ""), err)
        self.assertRegex(err, why)
        self.assertIn(f"tc-run status {before[0].name}", err)
        self.assertEqual(sorted(self.runs.iterdir()), before, "no run directory is left")
        self.assertFalse((self.evo / "steps").exists(), "the node was asked nothing: no tunnel, no container")

    def assert_accepted(self, *args, **kwargs):
        _, rd, _ = cli.register(cli._parser().parse_args(self.args(*args, **kwargs)))
        shutil.rmtree(rd.path)

    def test_a_live_old_signer_refuses_until_it_ends(self):
        proc = self.start_signer(self.old_log)
        self.old_run()
        self.assert_refused(rf"alive \(pid {proc.pid}, deadline 20\S+; no tunnel")
        proc.kill()
        proc.wait(WAIT_S)
        self.assert_accepted()

    def test_an_old_signer_whose_state_is_unknown_refuses(self):
        rd = self.old_run()
        self.assert_refused(r"unknown \(FileNotFoundError")
        (rd.path / "run.json").write_text("{")
        self.assert_refused(r"unknown \(")

    def test_a_pid_that_is_another_process_now_does_not_refuse(self):
        self.old_log.write_text(json.dumps({"event": "start", "time": "2026-01-01T00:00:00.000+00:00", "pid": os.getpid(),
                                            "port": 9, "deadline_s": 1800}) + "\n")
        self.old_run()
        self.assert_accepted()

    def test_the_new_runs_own_signer_does_not_refuse(self):
        """Also when it writes to the log of the earlier run."""
        self.new_log.unlink()
        old = self.start_signer(self.new_log)
        old.kill()
        old.wait(WAIT_S)
        self.old_run(self.new_log)
        time.sleep(0.01)                                # log and record have milliseconds
        self.start_signer(self.new_log)
        with mock.patch.object(cli, "check_signer_upstream", self.last_start_of):     # a test's signer is on a fake
            self.assert_accepted()

    def last_start_of(self, path, fake):
        return nodes.last_start(path)

    def test_a_signer_an_earlier_run_used_refuses_the_next_run(self):
        self.start_signer(self.old_log)
        self.old_run()
        with mock.patch.object(cli, "check_signer_upstream", self.last_start_of):
            self.assert_refused(r"alive \(", log=self.old_log)

    def test_a_mock_start_and_a_rehearsal_are_unchanged(self):
        self.start_signer(self.old_log)
        self.old_run()
        self.new_log.write_text('{"event": "start", "upstream_fake": true, "port": 9}\n')
        self.assert_accepted("fake-upstream")
        _, rd, state = cli.register(cli._parser().parse_args(self.args("mock")))
        self.assertEqual((rd.path.exists(), state["model"]), (True, "mock"))


del NodeCase            # its own module runs it


if __name__ == "__main__":
    unittest.main()
