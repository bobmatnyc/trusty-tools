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
import re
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

from tc_run import agent, cli, nodes, signers
from tc_run.rundir import RunDir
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
        return signers.signer_state({"model": "live", "signer_log": str(self.log)})

    def first(self):
        return json.loads(self.log.read_text().splitlines()[0])

    def test_alive_then_ended(self):
        proc = self.start_signer(self.log)
        self.assertRegex(self.said(), rf"^alive \(pid {proc.pid}, port \d+, deadline 20\S+; no tunnel on this host reaches it\)$")
        proc.terminate()
        proc.wait(WAIT_S)
        self.assertEqual(self.said(), "ended")

    def test_past_its_deadline_but_alive(self):
        proc = self.start_signer(self.log)
        self.log.write_text(json.dumps({**self.first(), "time": "2026-01-01T00:00:00.000+00:00"}) + "\n")
        self.assertRegex(self.said(), rf"^alive \(pid {proc.pid}, port \d+, deadline 2026-01-01T00:\S+, which has passed;")

    def test_a_stop_line_alone_does_not_say_ended(self):
        self.start_signer(self.log)
        with open(self.log, "a") as handle:
            handle.write('{"event": "stop", "reason": "deadline"}\n')
        self.assertIn("alive", self.said())

    def test_what_cannot_be_read_is_unknown(self):
        self.assertIn("unknown (KeyError", self.said())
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

    def test_a_later_signer_in_the_same_log_is_another_runs(self):
        line = json.dumps({"event": "start", "time": "2026-01-01T00:00:00.000+00:00", "pid": 999999, "port": 9, "deadline_s": 1})
        self.log.write_text(line + "\n")
        self.start_signer(self.log)
        state = {"model": "live", "signer_log": str(self.log)}
        self.assertIn("alive", signers.signer_state(state))
        self.assertEqual(signers.signer_state({**state, "stop": {"at": "2026-01-01T00:10:00.000Z"}}), "ended")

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
    def assert_decommissioned(self, proc):
        """The two steps that count: `teardown`, then, once the operator ended the signer, `status`."""
        dead = proc.poll() is not None
        code, out, err = self.verb("teardown", self.rd.path.name)
        lost = "work" in self.rd.load()         # #14479: the agent was killed, so nobody saved the task's work
        self.assertEqual((code, "teardown:failed cleanup:clean" in out if lost else "teardown:clean" in out,
                          "fully_decommissioned=no" in out), (int(lost), True, not dead), out + err)
        self.assert_nothing_left()
        proc.terminate()
        proc.wait(WAIT_S)
        code, out, _ = self.verb("status", self.rd.path.name)
        self.assertEqual((code, "signer=ended\n" in out, "fully_decommissioned" in out), (0, True, False), out)

    def test_each_exit_path_reports_a_live_signer_that_no_tunnel_reaches(self):
        log = self.tmp / "signer.jsonl"
        for path in ("stop", "teardown", "cleanup", "signal", "deadline"):
            with self.subTest(path=path):
                log.unlink()
                proc = self.start_signer(log)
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
                self.assert_decommissioned(proc)

    def test_a_stop_at_an_odd_moment_is_decommissioned_in_the_same_two_steps(self):
        boot = test_stop_paths.BootStopTest
        for step, side, stops, late in ((boot.STEPS[0], "before", 1, False), ("tunnel", "after", 1, False),
                                        (boot.CHECKOUT, "before", 1, False), (boot.CHECKOUT, "before", 2, False),
                                        (boot.CHECKOUT, "before", 1, True)):
            with self.subTest(step=step, stops=stops, late=late):
                log = self.tmp / "signer.jsonl"
                log.unlink()
                proc = self.start_signer(log)
                self.new_node()
                if late:
                    (self.evo / "late").touch()
                self.stop_at(step, side, stops)
                self.assert_decommissioned(proc)

    def test_a_failed_removal_is_decommissioned_once_a_teardown_is_clean(self):
        log = self.tmp / "signer.jsonl"
        log.unlink()
        proc = self.start_signer(log)
        (self.evo / "stuck").touch()
        self.launch()
        self.assertTrue(wait_until(lambda: self.agent.state.get("session_id")))
        self.verb("stop", self.rd.path.name)
        code, out, _ = self.verb("teardown", self.rd.path.name)
        self.assertEqual((code, "teardown:leftovers" in out), (1, True), out)
        (self.evo / "stuck").unlink()
        self.assert_decommissioned(proc)

    def stop_after_done(self):
        self.assertTrue(wait_until(lambda: self.agent.state["tasks"] and self.agent.state["tasks"][-1]["status"] == "done"))
        self.ask_stop([])

    def kill_container(self, suffix):
        name = self.agent.state["container"] + suffix
        os.kill(self.node_state()["containers"][name], signal.SIGKILL)

    def test_each_end_the_agent_detects_reports_the_signer_and_leaves_nothing(self):
        log = self.tmp / "signer.jsonl"
        ends = {"tunnel": lambda: os.kill(self.agent.state["tunnel_pid"], signal.SIGKILL),
                "forwarder": lambda: self.kill_container("-fwd"), "node": lambda: self.kill_container(""),
                "events": lambda: self.agent.lose_events(OSError("disk full")), "boot": None, "no-reply": None,
                "signer refuses on budget": lambda: log.open("a").write('{"event": "refused", "refused": "budget_exhausted"}\n'),
                "operator after done": self.stop_after_done, "operator, tcode ignores SIGTERM": self.stop_after_done, "boot refused": None,
                "signer dies": lambda: (self.proc.kill(), self.proc.wait(WAIT_S))}
        for path, end in ends.items():
            with self.subTest(path=path), mock.patch.object(agent, "TASK_REPLY_LIMIT_S",
                                                            2.0 if path == "no-reply" else agent.TASK_REPLY_LIMIT_S):
                log.unlink(missing_ok=True)
                self.proc = self.start_signer(log)
                self.new_node(**{"no-reply": {"FAKE_TCODE_MUTE": "task.run"}, "boot refused": {"FAKE_TCODE_REFUSE": "task.run"},
                                 "operator after done": {"FAKE_TCODE_SLICES": 1},
                                 "operator, tcode ignores SIGTERM": {"FAKE_TCODE_SLICES": 1, "FAKE_TCODE_IGNORE_TERM": 1},
                                 }.get(path, {}))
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
                self.assertEqual((state["stop"]["by"], state["cleanup"]["result"]), (re.split("[ ,]", path)[0], "clean"))
                _, out, _ = self.verb("status", self.rd.path.name)
                if path == "signer dies":
                    self.assertIn("signer=ended\n", out)
                else:
                    self.assertIn("; no tunnel on this host reaches it)\nfully_decommissioned=no", out)
                    self.assertIn("a spent budget signs nothing, but lives until its deadline", out)
                    start = json.loads(log.read_text().splitlines()[0])
                    end = datetime.fromisoformat(start["time"]) + timedelta(seconds=start["deadline_s"])
                    for report in (out, state["signer"]):
                        self.assertIn(f"alive (pid {self.proc.pid}, port {start['port']}, deadline "
                                      f"{end.isoformat(timespec='seconds')};", report)
                self.assert_decommissioned(self.proc)

    def test_after_a_kill_of_the_agent_the_next_verb_reports_the_signer(self):
        log = self.tmp / "signer.jsonl"
        for verb in ("stop", "teardown", "cleanup"):
            with self.subTest(verb=verb):
                log.unlink()
                proc = self.start_signer(log)
                shutil.rmtree(self.runs, True)
                self.new_node()
                test_stop_paths.KillTest.start(self)
                os.kill(self.state["agent_pid"], signal.SIGKILL)
                test_stop_paths.KillTest.gone(self, self.state["agent_pid"])
                _, out, _ = self.verb(verb, self.state["run_id"])
                self.assertIn("; no tunnel on this host reaches it)\nfully_decommissioned=no", out)
                self.assertIn("; no tunnel on this host reaches it)", self.rd.load()["signer"])
                self.assertIn("work", self.rd.load())
                self.assert_nothing_left()
                self.assert_decommissioned(proc)

    def test_an_unknown_signer_keeps_the_run_from_reading_fully_decommissioned(self):
        self.launch()
        self.assertTrue(wait_until(lambda: self.agent.state.get("tunnel_pid")))
        _, out, _ = self.verb("stop", self.rd.path.name)            # this case's log has no pid
        self.assertIn("signer=unknown (", out)
        self.assertIn("fully_decommissioned=no", out)
        self.assertEqual(self.rd.load()["cleanup"]["result"], "clean")


class StartRefusalTest(RealSigner, NodeCase):
    """A paid start while another signer lives on this host, in the layout of the caller: each run has its own folder
    with `tc` (its TC_RUNS_DIR) and `signer.jsonl`. No request is sent to these signers, so none goes to Bedrock."""

    def setUp(self):
        super().setUp()
        self.mine, self.extra = {os.getpid()}, []
        real = nodes.ps

        def ps(*args):
            """The real list, without the signers of tests that run at the same time."""
            proc = real(*args)
            rows = [r for r in proc.stdout.splitlines(True) if "tc_signer" not in r or int(r.split()[0]) in self.mine]
            proc.stdout = "".join(rows + self.extra)
            return proc

        patch = mock.patch.object(nodes, "ps", ps)
        patch.start()
        self.addCleanup(patch.stop)
        self.a, self.b = self.folder("a"), self.folder("b")

    def folder(self, name):
        (self.tmp / name / "tc").mkdir(parents=True)
        return self.tmp / name / "signer.jsonl"

    def signer(self, log, argv=None, cwd=None):
        proc = subprocess.Popen(argv or [sys.executable, "-I", "-B", str(SIGNER_DIR / "tc_signer.py"), "--port", "0", "--budget",
                                         "3.00", "--deadline-min", "30", "--log", str(log)], stdin=subprocess.PIPE,
                                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True, cwd=cwd)
        self.addCleanup(proc.wait)
        self.addCleanup(lambda: proc.poll() is None and proc.kill())
        proc.stdin.write(cred_json())
        proc.stdin.close()
        where = log if log.is_absolute() else Path(cwd) / log
        self.assertTrue(wait_until(lambda: where.exists() and f'"pid": {proc.pid},' in where.read_text()), "the start line")
        self.mine.add(proc.pid)
        return proc

    def end(self, proc):
        proc.terminate()
        proc.wait(WAIT_S)

    def args(self, log, model="live"):
        args = [str(log) if a == str(self.tmp / "signer.jsonl") else a for a in self.start_args()]
        return [model if a == "fake-upstream" else a for a in args]

    def register(self, log, model="live"):
        os.environ["TC_RUNS_DIR"] = str(log.parent / "tc")
        return cli.register(cli._parser().parse_args(self.args(log, model)))[1]

    def assert_refused(self, log, *why):
        os.environ["TC_RUNS_DIR"] = str(log.parent / "tc")
        before = sorted((log.parent / "tc").iterdir())
        with mock.patch.object(cli, "subprocess") as started:
            started.Popen.side_effect = AssertionError("an agent was started")
            code, out, err = self.verb(*self.args(log))
        self.assertEqual((code, out), (1, ""), err)
        for text in why:
            self.assertRegex(err, text)
        self.assertEqual(sorted((log.parent / "tc").iterdir()), before, "no run directory is left")
        self.assertFalse((self.evo / "steps").exists(), "the node was asked nothing: no tunnel, no container")

    def test_a_signer_of_a_run_in_another_folder_refuses_until_it_ends(self):
        old = self.signer(self.a)
        self.register(self.a)
        self.signer(self.b)
        port = json.loads(self.a.read_text())["port"]
        self.assert_refused(self.b, rf"pid {old.pid}, log {self.a}, port {port}, deadline 20\S+\. Check",
                            rf"ps -ww -o pid,command -p {old.pid}\n")
        self.end(old)
        self.assertTrue(self.register(self.b).exists())

    def test_a_living_signer_whose_log_is_lost_refuses_and_an_ended_one_does_not(self):
        old = self.signer(self.a)                       # by hand: no run ever used it
        self.a.unlink()
        self.signer(self.b)
        self.assert_refused(self.b, rf"pid {old.pid}, .*port and deadline unknown \(no whole")
        self.a.write_text('{"event": "start"}\n')
        self.assert_refused(self.b, rf"pid {old.pid}, .*port and deadline unknown \(no whole")
        self.end(old)
        self.a.unlink()
        self.assertTrue(self.register(self.b).exists())

    def test_a_host_that_cannot_be_examined_refuses(self):
        self.signer(self.b)
        me = f"{os.getpid()} python\n"
        for how in ({"side_effect": OSError("no ps")}, {"side_effect": subprocess.TimeoutExpired("ps", 10)},
                    {"return_value": subprocess.CompletedProcess([], 1, me, "")},
                    {"return_value": subprocess.CompletedProcess([], 0, "", "")},
                    {"return_value": subprocess.CompletedProcess([], 0, "1 /sbin/launchd\n", "")},
                    {"return_value": subprocess.CompletedProcess([], 0, me + "77 /usr/bin/pyth", "")}):
            with self.subTest(how=how), mock.patch.object(nodes, "ps", **how):
                self.assert_refused(self.b, "the processes of this host cannot be listed")

    def test_the_new_runs_own_signer_is_known_by_its_log_and_pid(self):
        """Also after an ended signer in the same log, and with a relative `--log`."""
        self.end(self.signer(self.b))
        own = self.signer(self.b)
        shutil.rmtree(self.register(self.b).path)
        self.end(own)
        self.b.unlink()
        self.signer(Path("signer.jsonl"), [sys.executable, "-I", str(SIGNER_DIR / "tc_signer.py"), "--port", "0", "--log",
                                           "signer.jsonl"], cwd=self.b.parent)
        self.assertTrue(self.register(self.b).exists())

    def test_its_own_log_does_not_excuse_another_or_a_used_signer(self):
        first = self.signer(self.b)
        self.signer(self.b)                             # two signers, one log: only the last one is this run's
        self.assert_refused(self.b, rf"pid {first.pid}, ")
        self.end(first)
        with open(self.b, "a") as log:
            log.write('{"event": "call", "cost_usd": "0.1"}\n')
        self.assert_refused(self.b, "no paid start")

    def test_only_a_running_signer_counts(self):
        path = "/x/signer/tc_signer.py"
        signers = (f"python3 {path} --port 0", "python3.12 -I -B tc_signer.py --port 0", "/v/bin/pypy3 ../s/tc_signer.py --port=1",
                   f"/A b/Python.app/Contents/MacOS/Python -W ignore -X dev {path} --budget 1 --port 0",
                   "python3 /my dir/signer/tc_signer.py --port 0", "python3 -m signer.tc_signer --port 0")
        others = (f"vim {path}", f"grep -r port {path} --port", "python3 -m unittest signer/tests/test_tc_signer.py --port",
                  f"python3 -m pytest {path}", f"python3 /v/bin/pytest {path}", f"python3 tool.py {path} --port 0",
                  f"/bin/zsh -c python3 {path} --port 0", f"python3 -c import x; '{path} --port 0'", f"tail -f {path} --port")
        self.signer(self.b)
        for command, refused in [(c, True) for c in signers] + [(c, False) for c in others]:
            with self.subTest(command=command):
                self.extra = [f"999999 {command}\n"]
                if refused:
                    self.assert_refused(self.b, "pid 999999, log unknown, port and deadline unknown")
                else:
                    shutil.rmtree(self.register(self.b).path)

    def test_a_signer_by_another_path_and_python_and_a_real_look_alike(self):
        (self.tmp / "py dir").mkdir()
        (self.tmp / "py dir" / "python3-other").symlink_to(sys.executable)
        (self.tmp / "s").symlink_to(SIGNER_DIR)
        look = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(600)", "tc_signer.py", "--port", "0"])
        self.addCleanup(look.wait)
        self.addCleanup(look.kill)
        self.mine.add(look.pid)
        self.signer(self.b)
        shutil.rmtree(self.register(self.b).path)
        old = self.signer(self.a, [str(self.tmp / "py dir" / "python3-other"), "s/tc_signer.py", "--port", "0", "--log", str(self.a)],
                          cwd=self.tmp)
        self.assert_refused(self.b, rf"pid {old.pid}, ")

    def test_two_starts_at_once_with_their_own_folders_both_refuse(self):
        """Each caller starts its signer first, so whichever start looks second sees the other's signer."""
        pids = [self.signer(log).pid for log in (self.a, self.b)]
        starts = [subprocess.Popen([str(cli.TC_RUN), *self.args(log)], env={**os.environ, "TC_RUNS_DIR": str(log.parent / "tc")},
                                   stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True) for log in (self.a, self.b)]
        for start, other, log in zip(starts, reversed(pids), (self.a, self.b)):
            text = start.communicate(timeout=WAIT_S)[0]
            self.assertEqual(start.returncode, 1, text)
            self.assertIn(f"pid {other}, ", text)
            self.assertEqual(list((log.parent / "tc").iterdir()), [])
        self.assertFalse((self.evo / "steps").exists())

    def test_a_mock_start_and_a_rehearsal_are_unchanged(self):
        self.signer(self.a)
        self.b.write_text('{"event": "start", "upstream_fake": true, "port": 9}\n')
        self.assertTrue(self.register(self.b, "fake-upstream").exists())
        self.assertTrue(self.register(self.b, "mock").exists())


class CallerContractTest(RealSigner, NodeCase):
    """What the caller of a paid run reads; it runs `stop`, `finalize`, `teardown`, ends the signer, then `status`."""

    def tool(self, *args):
        proc = subprocess.run([str(cli.TC_RUN), *args], stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, timeout=WAIT_S)
        return proc.returncode, proc.stdout

    def test_the_callers_order_and_what_it_reads(self):
        log = self.tmp / "signer.jsonl"
        log.unlink()
        signer = self.start_signer(log)
        test_stop_paths.KillTest.start(self)
        run_id, state = self.state["run_id"], self.state
        self.assertTrue(signers.processes()[state["agent_pid"]].endswith(f"tc-run _agent {self.rd.path}"))
        self.assertTrue(state["tunnel_pid"])
        code, text = self.tool("send", run_id, "use tabs")
        self.assertEqual((code, "queued:true" in text), (0, True), text)
        code, text = self.tool("stop", run_id)                  # exit 0: the agent went within the 30 s it may take
        self.assertEqual((code, signers.processes().get(state["agent_pid"])), (0, None), text)
        self.assertIn("stop by operator", self.rd.agent_log.read_text())
        state = self.rd.load()
        stop, task = state["stop"], state["tasks"][-1]
        self.assertEqual((stop["by"], stop["reason"], stop["cleanup"]), ("operator", "tc-run stop", "clean"))
        self.assertTrue(stop["at"])
        self.assertIsInstance(stop["patch_saved"], bool)
        self.assertEqual((task["status"], task["ended_as"], bool(task["ended"])), ("cancelled", "cancelled", True))
        self.assertEqual((state["node_status"], state["node_error"]), ("decommissioning", None))
        self.assertEqual(state["records"]["state"], "complete")
        code, text = self.tool("finalize", run_id)
        self.assertEqual(code, 0, text)
        code, text = self.tool("teardown", run_id)
        self.assertEqual((code, "teardown:clean" in text, "fully_decommissioned=no" in text), (0, True, True), text)
        code, text = self.tool("cleanup", run_id)
        self.assertEqual((code, "cleanup:clean" in text), (0, True), text)
        signer.terminate()
        signer.wait(WAIT_S)
        code, text = self.tool("status", run_id)
        self.assertEqual((code, "signer=ended\n" in text, "fully_decommissioned" in text), (0, True, False), text)
        self.assert_nothing_left()

    def test_sigterm_to_start_itself_leaves_a_run_that_stop_ends(self):
        for step in ("printf", "tunnel", "git init"):
            with self.subTest(step=step):
                shutil.rmtree(self.runs, True)
                self.new_node()
                (self.evo / "hold").write_text(f"before {step}")
                start = subprocess.Popen([str(cli.TC_RUN), *self.start_args()], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                                         start_new_session=True)
                self.assertTrue(wait_until((self.evo / "held").exists))
                os.killpg(start.pid, signal.SIGTERM)
                start.wait(WAIT_S)
                (self.rd,) = [RunDir(p) for p in self.runs.iterdir()]
                code, text = self.tool("stop", self.rd.path.name)
                self.assertEqual((code, self.rd.load()["stop"]["cleanup"]), (0, "clean"), text)
                self.assert_nothing_left()

    def test_sigterm_to_start_before_there_is_an_agent(self):
        _, rd, _ = cli.register(cli._parser().parse_args(self.start_args()))
        code, text = self.tool("stop", rd.path.name)
        self.assertEqual((code, rd.load()["stop"]["cleanup"]), (0, "clean"), text)


del NodeCase            # its own module runs it


if __name__ == "__main__":
    unittest.main()
