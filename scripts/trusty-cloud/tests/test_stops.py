"""Stop-control proof, offline: each stop ends the run with no further spend (#14140).

Why: the live run is paid; every stop must end it at once, without the
operator noticing first.
What: a real agent (`tc_run.agent.Agent`) with a fake node and a fake
JSON-RPC pipe, a real signer (`signer/tc_signer.py`, in-process in front of a
fake Bedrock, or as a process for the kill), the real forwarder
(`signer/uds_forward.py`) and `signer/tests/fake_tunnel.py` in place of
`ssh -R`. Each test fires one stop and asserts: no further call reaches
upstream, the stop and the run state are recorded in `run.json`, and the
coding, forwarder and test containers are removed in the fake node.
No docker, ssh or AWS call.
Test: this file.
"""
# #14140: stop-control tests.

import http.client
import json
import os
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time
import unittest
import unittest.mock
from decimal import Decimal
from pathlib import Path

HERE = Path(__file__).resolve().parent
SIGNER_DIR = HERE.parent / "signer"
sys.path.insert(0, str(HERE.parent))
sys.path.insert(0, str(SIGNER_DIR))
sys.path.insert(0, str(SIGNER_DIR / "tests"))

import tc_signer  # noqa: E402
from tc_run import cli, nodes  # noqa: E402
from tc_run.agent import Agent  # noqa: E402
from tc_run.local_node import LocalNode  # noqa: E402
from tc_run.rpc import NoReply, RpcError  # noqa: E402
from tc_run.rundir import RunDir  # noqa: E402
from test_tc_signer import ERGO, FakeBedrock, SilentSocket, body, cred_json, utcnow  # noqa: E402

FAKE_TUNNEL = SIGNER_DIR / "tests" / "fake_tunnel.py"
UDS_FORWARD = SIGNER_DIR / "uds_forward.py"
STOP_BOUND_S = 5.0     # the driver must have ended the run within this after the stop fires


def git(*args, cwd):
    subprocess.run(["git", *args], cwd=cwd, check=True, capture_output=True)


class FakeNode(LocalNode):
    """A local node with a signer link: the tunnel and forwarder are real local processes."""

    def __init__(self, state, run_dir, sock, signer_port, silent=False, idle=30.0):
        super().__init__(state, run_dir)
        self.sock, self.signer_port, self.silent, self.idle = sock, signer_port, silent, idle
        self.removed: list[str] = []
        self.cleared = 0
        self.fwd_proc = None

    def has_link(self):
        return True

    def prepare_link(self):
        pass

    def spawn_tunnel(self):
        if self.silent:  # the Studio-side ssh to node.example.invalid still runs; its listener is dead and silent
            return subprocess.Popen([sys.executable, "-c", "import time; time.sleep(120)"])
        return subprocess.Popen([sys.executable, "-I", str(FAKE_TUNNEL), self.sock, str(self.signer_port)],
                                stdout=subprocess.PIPE)

    def wait_socket(self, tunnel, limit_s=15.0):
        if not self.silent:
            assert tunnel.stdout.readline().strip() == b"ready"

    def spawn_forwarder(self):
        self.fwd_proc = subprocess.Popen([sys.executable, "-I", str(UDS_FORWARD), "--socket", self.sock,
                                          "--port", "0", "--idle-timeout", str(self.idle)],
                                         stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        return self.fwd_proc

    def remove(self):
        if self.fwd_proc is not None and self.fwd_proc.poll() is None:
            self.fwd_proc.kill()      # removing the sidecar container ends the forwarder
        self.removed += [self.container, f"{self.container}-fwd", f"{self.container}-test"]

    def leftovers(self):
        names = {self.container, f"{self.container}-fwd", f"{self.container}-test"}
        return sorted(names - set(self.removed))

    def clear_link(self):
        self.cleared += 1


class FakePipe:
    """The node's JSON-RPC pipe: answers `session.cancel` and records every call."""

    def __init__(self):
        self.closed = False
        self.calls: list[str] = []

    def call(self, method, params, timeout=60.0):
        self.calls.append(method)
        return {"status": "cancelled"} if method == "session.cancel" else {}

    def close(self):
        self.closed = True

    def end(self, _limit_s):
        self.close()


class StopCase(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="tcs", dir="/tmp"))
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.sock = str(self.tmp / "signer.sock")
        self.signer_log = self.tmp / "signer.jsonl"
        self.upstream = None

    # -- signers -------------------------------------------------------------
    def signer_in_process(self, budget="3.00", deadline_s=60.0):
        self.upstream = FakeBedrock()
        self.addCleanup(self.upstream.server_close)
        self.addCleanup(self.upstream.shutdown)
        out = open(self.signer_log, "a", encoding="utf-8")
        self.addCleanup(out.close)
        creds = tc_signer.read_credentials(cred_json(), utcnow())
        signer = tc_signer.Signer(creds, port=0, budget=Decimal(budget), deadline_s=deadline_s,
                                  upstream=("http", "127.0.0.1", self.upstream.server_address[1]), out=out)
        signer.start()
        self.addCleanup(lambda: signer.stop.set())
        threading.Thread(target=lambda: signer.close(signer.wait()), daemon=True).start()
        return signer.port

    def signer_process(self):
        proc = subprocess.Popen([sys.executable, "-I", str(SIGNER_DIR / "tc_signer.py"), "--port", "0",
                                 "--log", str(self.signer_log)], stdin=subprocess.PIPE,
                                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        self.addCleanup(lambda: proc.poll() is None and proc.kill())
        proc.stdin.write(cred_json())
        proc.stdin.close()
        self.wait_for(lambda: self.signer_log.exists() and self.signer_log.stat().st_size, "signer start")
        return proc, json.loads(self.signer_log.read_text().splitlines()[0])["port"]

    # -- the run -------------------------------------------------------------
    def agent(self, signer_port, silent=False, idle=30.0, model="fake-upstream"):
        """#14140: the in-process signer forwards to a fake Bedrock, so its runs are `fake-upstream`."""
        if silent and not self.signer_log.exists():
            self.signer_log.write_text(json.dumps({"event": "start", "upstream_fake": model != "live"}) + "\n")
        args = cli._parser().parse_args([
            "start", "--node", "local", "--repo", str(self.tmp), "--sha", "HEAD", "--task", "t", "--test", "true",
            "--model", model, "--signer-url", "http://127.0.0.1:8711", "--signer-log", str(self.signer_log)])
        state = cli.new_state(args, "r20261223-220000-abcd")
        state.update(session_id="s1", node_status="active",
                     tasks=[{"text": "t", "started": state["times"]["started"], "ended": None, "status": "running"}])
        rd = RunDir(self.tmp / "run")
        rd.create()
        rd.save(state)
        agent = Agent(rd)
        agent.node = FakeNode(agent.state, rd, self.sock, signer_port, silent, idle)
        agent.pipe = FakePipe()
        self.addCleanup(agent.stop.set)
        self.addCleanup(agent.end_link)
        work = Path(agent.node.workdir)
        work.mkdir()
        git("init", "-q", cwd=work)
        (work / "base.txt").write_text("base\n")
        git("add", "-A", cwd=work)
        git("-c", "user.name=t", "-c", "user.email=t@invalid", "-c", "commit.gpgsign=false",
            "commit", "-qm", "base", cwd=work)
        (work / "hello.txt").write_text("the coder's change\n")
        agent.open_link()
        agent.start_forwarder()
        agent.watch_signer()
        self.fwd_port = agent.forwarder_start["port"]
        return agent

    def post(self, max_tokens=1000):
        conn = http.client.HTTPConnection("127.0.0.1", self.fwd_port, timeout=10)
        try:
            conn.request("POST", f"{ERGO}/converse", body(max_tokens), {"content-type": "application/json"})
            resp = conn.getresponse()
            return resp.status, resp.read()
        finally:
            conn.close()

    def wait_for(self, predicate, what, limit=STOP_BOUND_S):
        end = time.monotonic() + limit
        while time.monotonic() < end:
            if predicate():
                return
            time.sleep(0.05)
        self.fail(f"timed out waiting for {what}")

    def assert_ended(self, agent, by, upstream_calls):
        """The run ended: stop recorded, containers removed, patch kept, and nothing more reaches upstream."""
        self.wait_for(lambda: agent.state.get("stop") and agent.stop.is_set(), f"the stop by {by}")
        on_disk = json.loads(agent.rd.run_json.read_text())
        self.assertEqual(on_disk["stop"]["by"], by, on_disk["stop"])
        self.assertIs(on_disk["stop"]["patch_saved"], True)
        self.assertIn("hello.txt", agent.rd.patch.read_text())
        want_task = "cancelled" if by == "operator" else "failed"
        self.assertEqual([t["status"] for t in on_disk["tasks"]], [want_task])
        self.assertEqual(on_disk["node_status"], "decommissioning" if by == "operator" else "failed")
        if by != "operator":
            self.assertIn(f"stopped by {by}", on_disk["node_error"])
        self.assertIn("session.cancel", agent.pipe.calls)
        self.assertEqual(agent.node.leftovers(), [], "coder, forwarder and test containers are removed")
        self.assertGreaterEqual(agent.node.cleared, 1, "the run's socket path is cleared")
        self.assertIsNotNone(agent.tunnel.poll(), "the tunnel ssh is ended")
        with self.assertRaises((ConnectionError, OSError, http.client.HTTPException)):
            self.post()
        if self.upstream is not None:
            self.assertEqual(len(self.upstream.requests), upstream_calls, "no further call reaches upstream")
        return on_disk


class StopControlTests(StopCase):
    def test_signer_budget_hit_ends_the_run(self):
        agent = self.agent(self.signer_in_process(budget="0.01"))
        status, data = self.post(max_tokens=10_000)
        self.assertEqual(status, 400)
        self.assertIn(b"TC-SIGNER-BUDGET-EXHAUSTED", data)
        rec = self.assert_ended(agent, "signer", upstream_calls=0)
        self.assertIn("budget_exhausted", rec["stop"]["reason"])

    def test_signer_deadline_ends_the_run(self):
        agent = self.agent(self.signer_in_process(deadline_s=0.5))
        rec = self.assert_ended(agent, "signer", upstream_calls=0)
        self.assertIn("deadline", rec["stop"]["reason"])

    def test_signer_killed_ends_the_run(self):
        proc, port = self.signer_process()
        agent = self.agent(port, model="live")   # the signer process forwards to the real Bedrock URL
        proc.send_signal(signal.SIGKILL)
        proc.wait(timeout=5)
        rec = self.assert_ended(agent, "signer", upstream_calls=0)
        self.assertIn(f"signer process {proc.pid} is gone", rec["stop"]["reason"])

    def test_tunnel_ssh_exit_ends_the_run_by_pid(self):
        agent = self.agent(self.signer_in_process())
        self.assertEqual(self.post()[0], 200)
        pid = agent.tunnel.pid
        self.assertEqual(agent.state["tunnel_pid"], pid)
        agent.tunnel.send_signal(signal.SIGKILL)
        rec = self.assert_ended(agent, "tunnel", upstream_calls=1)
        self.assertIn(f"tunnel ssh (pid {pid}) exited", rec["stop"]["reason"])

    def test_forwarder_idle_timeout_on_silent_upstream_ends_the_run(self):
        silent = SilentSocket(self.sock)
        self.addCleanup(silent.close)
        agent = self.agent(self.signer_in_process(), silent=True, idle=0.5)
        start = time.monotonic()
        with self.assertRaises((ConnectionError, http.client.HTTPException)):
            self.post()
        self.assertLess(time.monotonic() - start, 0.5 + STOP_BOUND_S)
        rec = self.assert_ended(agent, "forwarder", upstream_calls=0)
        self.assertIn("code 5 (idle timeout", rec["stop"]["reason"])
        self.assertEqual(silent.accepted, 1, "no further connection reaches the dead tunnel")

    def test_a_missing_reply_cuts_the_model_link_before_the_slow_steps(self):
        """#14192: no paid call can start during the cancel or the patch; the cut is not a stop of its own."""
        agent = self.agent(self.signer_in_process())
        self.assertEqual(self.post()[0], 200)
        agent.state["tasks"].clear()
        seen = self.watch_link(agent)
        with self.assertRaises(RpcError):
            agent.start_task("more")
        agent.stop.set()                                # serve_conn sets it after the answer
        self.assert_link_cut_first(seen)
        rec = self.assert_ended(agent, "no-reply", upstream_calls=1)
        self.assertEqual(rec["stop"]["errors"], [])

    def test_a_reply_without_micro_cuts_the_model_link_before_the_slow_steps(self):
        agent = self.agent(self.signer_in_process())
        self.assertEqual(self.post()[0], 200)
        agent.state["tasks"].clear()
        seen = self.watch_link(agent)
        watched = agent.pipe.call
        agent.pipe.call = lambda method, params, timeout=60.0: \
            {"session_id": "s1", "coder_mode": None} if method == "task.run" else watched(method, params, timeout)
        with self.assertRaises(RpcError):
            agent.start_task("more")
        agent.stop.set()                                # serve_conn sets it after the answer
        self.assert_link_cut_first(seen)
        rec = self.assert_ended(agent, "mode-check", upstream_calls=1)
        self.assertEqual(rec["stop"]["errors"], [])

    def test_lost_events_cut_the_model_link_before_the_slow_steps(self):
        agent = self.agent(self.signer_in_process())
        self.assertEqual(self.post()[0], 200)
        seen = self.watch_link(agent)
        agent.attached.set()
        threading.Thread(target=agent.event_loop, daemon=True).start()
        agent.on_event({"seq": "not a number", "kind": "log"})
        rec = self.assert_ended(agent, "events", upstream_calls=1)
        self.assert_link_cut_first(seen)
        self.assertEqual(rec["stop"]["errors"], [])

    def test_a_signer_log_that_cannot_be_read_ends_the_run(self):
        agent = self.agent(self.signer_in_process())
        with open(self.signer_log, "a", encoding="utf-8") as log:
            log.write("[]\n")                           # JSON, but no record
        rec = self.assert_ended(agent, "signer", upstream_calls=0)
        self.assertIn("the signer log can no longer be read", rec["stop"]["reason"])

    def assert_link_cut_first(self, seen):
        self.assertEqual({s[0] for s in seen} - {"record"}, {"cancel", "patch", "remove"})
        self.assertEqual({s[1:] for s in seen}, {(False, None)}, "the link must be down in every slow step")

    def watch_link(self, agent):
        """Per slow step: (step, whether the tunnel lives, what a model call gets)."""
        real_call, real_shell, real_remove, seen = agent.pipe.call, agent.node.shell, agent.node.remove, []
        real_record = agent.fail_node

        def reaches_upstream():
            try:
                return self.post()[0]
            except (OSError, http.client.HTTPException):
                return None

        def call(method, params, timeout=60.0):
            if method == "session.cancel":
                seen.append(("cancel", agent.tunnel.poll() is None, reaches_upstream()))
            if method == "task.run":
                raise NoReply("task.run: no reply came within 60 s")
            return real_call(method, params, timeout)

        def shell(script, *args, **kwargs):
            seen.append(("patch", agent.tunnel.poll() is None, reaches_upstream()))
            return real_shell(script, *args, **kwargs)

        def slow(step, real):
            def run(*args):
                seen.append((step, agent.tunnel.poll() is None, reaches_upstream()))
                return real(*args)
            return run

        agent.pipe.call, agent.node.shell = call, shell
        agent.node.remove, agent.fail_node = slow("remove", real_remove), slow("record", real_record)
        return seen

    # -- #14192: one test per stop cause; a model call is tried in every slow step --------
    def check_cut(self, by, fire, reason, **signer):
        """After `fire(agent)`: stopped by `by`, and no call got through in any slow step."""
        agent = self.agent(self.signer_in_process(**signer))
        self.assertEqual(self.post()[0], 200)
        seen = self.watch_link(agent)
        fire(agent)
        rec = self.assert_ended(agent, by, upstream_calls=1)
        self.assert_link_cut_first(seen)
        self.assertIn(reason, rec["stop"]["reason"])
        return rec

    def main_with_boot(self, agent, boot):
        """The agent's real main loop, over a run that is already up."""
        agent.boot = boot
        thread = threading.Thread(target=agent.main, daemon=True)
        thread.start()
        self.addCleanup(thread.join, 10)

    def test_every_stop_cause_is_in_the_list_the_tests_cover(self):
        """A new `by` in the code must get a test here."""
        import re
        src = "".join((HERE.parent / "tc_run" / f).read_text() for f in ("agent.py", "stops.py", "completion.py"))
        named = set(re.findall(r'(?:auto_stop|end_run|end_failed)\((?:self, |agent, )?"([a-z-]+)"', src))
        self.assertEqual(named | {"tunnel", "forwarder"},          # these two are `on_child_exit`'s `name`
                         {"operator", "tunnel", "forwarder", "signer", "deadline", "node", "boot", "no-reply", "events",
                          "signal", "mode-check", "completion"})

    def test_cut_first_on_tc_run_stop(self):
        self.check_cut("operator", lambda a: (a.handle({"op": "stop"}), a.stop.set()), "tc-run stop")

    def test_cut_first_on_a_teardown_of_a_running_task(self):
        def fire(agent):
            agent.pipe.proc = unittest.mock.Mock()
            self.assertEqual(agent.handle({"op": "shutdown"}), {"ok": True})
        self.check_cut("operator", fire, "tc-run teardown")

    def test_cut_first_on_a_tunnel_exit(self):
        self.check_cut("tunnel", lambda a: a.tunnel.kill(), "tunnel ssh")

    def test_cut_first_on_a_forwarder_exit(self):
        self.check_cut("forwarder", lambda a: a.forwarder.kill(), "forwarder ssh")

    def test_cut_first_on_the_deadline(self):
        def fire(agent):
            agent.state["deadline_s"] = 1
            self.main_with_boot(agent, lambda: None)
        self.check_cut("deadline", fire, "deadline of 1 s reached")

    def test_cut_first_on_a_boot_failure(self):
        self.check_cut("boot", lambda a: self.main_with_boot(a, unittest.mock.Mock(side_effect=RuntimeError("no"))),
                       "boot: no")

    def test_cut_first_on_a_closed_node_pipe(self):
        self.check_cut("node", lambda a: a.on_eof(3), "node pipe closed")

    def test_cut_first_on_every_signer_stop(self):
        def log(line):
            def fire(_):
                with open(self.signer_log, "a", encoding="utf-8") as handle:
                    handle.write(line + "\n")
            return fire

        for line, reason in (('[]', "can no longer be read"),
                             ('{"event": "refused", "refused": "budget_exhausted"}', "budget_exhausted"),
                             ('{"event": "refused", "refused": "deadline_passed"}', "deadline_passed"),
                             ('{"event": "stop", "reason": "deadline"}', "signer stopped"),
                             ('{"event": "start", "pid": 99999999, "upstream_fake": true}', "is gone"),
                             ('{"event": "start", "upstream_fake": false}', "upstream_fake=False")):
            with self.subTest(line=line):
                shutil.rmtree(self.tmp)
                self.tmp.mkdir()
                self.check_cut("signer", log(line), reason)

    def test_cut_first_on_a_completion(self):
        """No request is open then, but the rule holds: the link is down before the patch, the test and the removal."""
        agent = self.agent(self.signer_in_process())
        self.assertEqual(self.post()[0], 200)
        agent.state["tasks"][0]["status"], agent.completion.wait_s = "done", 0
        agent.state["repo"] = agent.node.workdir
        seen, real = self.watch_link(agent), agent.node.run_test
        agent.node.run_test = lambda *a, **k: (seen.append(("test", agent.tunnel.poll() is None, None)), real(*a, **k))[1]
        self.main_with_boot(agent, lambda: None)
        self.wait_for(lambda: agent.state.get("stop"), "the completion", 30)
        self.assertEqual({s[0] for s in seen}, {"patch", "test", "cancel", "remove"})
        self.assertEqual({s[1:] for s in seen}, {(False, None)}, "the link must be down in every slow step")
        self.assertEqual((agent.state["stop"]["by"], agent.state["test_run"]["exit_code"]), ("completion", 0))
        self.assertEqual(len(self.upstream.requests), 1)

    def test_tc_run_stop_ends_the_run(self):
        agent = self.agent(self.signer_in_process())
        self.assertEqual(self.post()[0], 200)
        answer = agent.handle({"op": "stop"})
        self.assertEqual(answer["result"]["by"], "operator")
        agent.stop.set()   # serve_conn sets it after the answer; handle() is called directly here
        self.assert_ended(agent, "operator", upstream_calls=1)
        self.assertEqual(agent.handle({"op": "stop"})["result"], answer["result"], "a second stop changes nothing")


if __name__ == "__main__":
    unittest.main()
