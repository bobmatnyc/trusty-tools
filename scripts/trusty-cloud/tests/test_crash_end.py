"""Nothing of a run outlives its killed driver, with nobody acting (#14692).

Why: a SIGKILL runs no handler, so no code of tc-run can end the signer or cut the link; each part must notice it by itself.
What: the real agent and the real signer over `tests/fake_evo.py`. No test here calls a verb, sends the signer a signal or
removes anything before it has measured the ends. The bounds are those in README.md.
Test: this file; the signer alone in `signer/tests/test_tc_signer.py` (`DriverTests`), the recorded end in
`tests.test_signer_end`.
"""
# #14692: the driver's crash.

import http.client
import http.server
import json
import os
import shutil
import signal
import socket
import subprocess
import tempfile
import threading
import time
import unittest
from pathlib import Path
from unittest import mock

from tc_run import cli, nodes, rundir, signer_end, signers
from tc_run.rundir import parse_iso, pid_alive
from tests.test_completion import LIMIT_S
from tests.test_signer_end import RUNNING, OwnSigner, setUpModule  # noqa: F401 - the known_hosts
from tests.test_signer_state import ERGO, body
from tests.test_stop_paths import TC_RUN, RealAgentCase, same_process, wait_until

NO_CALL_S, SIGNER_S, LINK_S, CODER_S = 1.0, 10.0, 15.0, 20.0


class CrashCase(OwnSigner, RealAgentCase):
    def run_it(self, *extra, **fake):
        shutil.rmtree(self.runs, True)
        self.new_signer()
        self.new_node(**fake)
        self.start(*extra)

    def kill(self, *more):
        """SIGKILL to the driver, and to the other processes given, at one moment."""
        at = time.time()
        for pid in (self.state["agent_pid"], *more):
            os.kill(pid, signal.SIGKILL)
        return at

    def assert_signer_ends_by_itself(self, killed):
        self.assertTrue(wait_until(lambda: self.signer.poll() is not None, SIGNER_S), "the driver is gone, and its signer lives")
        ends = [row for row in self.rows() if row["event"] in ("ending", "stop")]
        self.assertEqual([(row["event"], row["reason"]) for row in ends], [("ending", "driver_gone"), ("stop", "driver_gone")])
        self.assertEqual(self.signer.returncode, 0)
        self.assertLess(parse_iso(ends[0]["time"]).timestamp() - killed, NO_CALL_S)
        self.assertNotIn("signer_end", self.rd.load(), "nobody has recorded anything: the driver is dead, and no verb ran")

    def call(self, conn):
        """One model call; `None` when it was refused or did not reach the signer."""
        try:
            conn.request("POST", f"{ERGO}/converse", body())
            reply = conn.getresponse()
            reply.read()
            return reply.status
        except (OSError, http.client.HTTPException):
            conn.close()
            return None


class SignerEndTest(CrashCase):
    def test_a_kill_during_a_task_ends_the_signer_while_calls_come_in(self):
        """A client goes on calling, on one open connection and on new ones: no call is admitted later than 1 s."""
        self.run_it(**RUNNING)
        port, over, taken = self.state["signer_port"], threading.Event(), []

        def client(keep):
            conn = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
            while not over.is_set():
                asked = time.time()
                if self.call(conn) == 200:
                    taken.append(asked)
                if not keep:
                    conn.close()
                time.sleep(0.02)
            conn.close()

        clients = [threading.Thread(target=client, args=(keep,), daemon=True) for keep in (True, False)]
        for one in clients:
            one.start()
        self.assertTrue(wait_until(lambda: len(taken) > 20, LIMIT_S), "the signer signs no call")
        killed = self.kill()
        self.assert_signer_ends_by_itself(killed)
        over.set()
        for one in clients:
            one.join(LIMIT_S)
        self.assertLess(max(taken), killed + NO_CALL_S)
        self.assertEqual(self.rows()[-1]["calls_in_flight"], 0)

    def test_the_signer_closes_its_side_of_an_open_connection(self):
        """An acceptance criterion of #14692: an ssh stays as long as one forwarded connection is open. Here a client keeps
        one open and silent; only the signer's own end closes it."""
        self.run_it(**RUNNING)
        with socket.create_connection(("127.0.0.1", self.state["signer_port"]), timeout=SIGNER_S) as conn:
            conn.sendall(b"POST ")
            killed = self.kill()
            self.assertEqual(conn.recv(1), b"")
            self.assertLess(time.time() - killed, SIGNER_S)
        self.assert_signer_ends_by_itself(killed)

    def test_a_kill_in_the_test_step_ends_the_signer(self):
        at = self.tmp / "at"
        self.run_it("--follow-up-wait-s", "0", "--test", f"touch {at}; sleep 600", FAKE_TCODE_SLICES=1, FAKE_TCODE_SLICE_S=0.05)
        self.assertTrue(wait_until(at.exists, LIMIT_S), "the test step was not reached")
        self.assert_signer_ends_by_itself(self.kill())

    def test_a_driver_that_is_only_stopped_ends_nothing(self):
        """A stated limit: SIGSTOP or a sleeping Mac closes no connection. It must also not end a run that goes on."""
        self.run_it(**RUNNING)
        os.kill(self.state["agent_pid"], signal.SIGSTOP)
        time.sleep(3)
        self.assertIsNone(self.signer.poll())
        self.assertEqual([row["event"] for row in self.rows()], ["start"])
        os.kill(self.state["agent_pid"], signal.SIGCONT)
        code, out, err = self.verb("stop", self.state["run_id"])
        self.assertEqual(code, 0, out + err)
        self.assert_ended_by("tc-run agent")
        self.assert_nothing_left()


# A git remote over "ssh" that waits until the file `go` is there; the text `fail` in it breaks the clone.
SLOW_REMOTE = """touch "$0.at"
n=0
while [ ! -e "$0.go" ] && [ -e "$0" ] && [ $n -lt 600 ]; do sleep 0.1; n=$((n+1)); done
[ "$(cat "$0.go")" != fail ] || { echo "no such host" >&2; exit 128; }
for last; do :; done
eval "exec $last"
"""


class SlowCloneTest(CrashCase):
    """A clone may take up to 1800 s, so the driver holds its signer before it."""

    def clone(self):
        """`tc-run start` of a repository that must be cloned first, up to the middle of that clone."""
        shutil.rmtree(self.runs, True)
        remote = self.tmp / "remote"
        for path in self.tmp.glob("remote*"):
            path.unlink()
        remote.write_text(SLOW_REMOTE)
        self.go = Path(f"{remote}.go")
        env = mock.patch.dict(os.environ, GIT_SSH_COMMAND=f"/bin/sh {remote}", GIT_SSH_VARIANT="simple")
        env.start()
        self.addCleanup(env.stop)
        self.new_signer()
        self.new_node(**RUNNING)
        self.start_verb = subprocess.Popen([str(TC_RUN), *self.start_args("--repo", f"ssh://node.invalid{self.repo}")],
                                           stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        self.addCleanup(self.start_verb.communicate)
        self.addCleanup(lambda: self.start_verb.poll() is None and self.start_verb.kill())
        self.assertTrue(wait_until(Path(f"{remote}.at").exists, LIMIT_S), "the clone was not reached")
        (self.rd,) = [rundir.RunDir(p) for p in self.runs.iterdir()]
        self.state, seen = self.rd.load(), time.time()
        pid = self.state["agent_pid"]
        self.addCleanup(lambda: same_process(pid, seen) and os.kill(pid, signal.SIGKILL))

    def test_a_kill_during_the_clone_ends_the_signer(self):
        self.clone()
        self.assert_signer_ends_by_itself(self.kill())
        self.go.write_text("fail")

    def test_a_long_clone_changes_nothing_for_the_run(self):
        self.clone()
        time.sleep(5)                                   # longer than any wait for the hold itself
        self.assertEqual([row["event"] for row in self.rows()], ["start"])
        self.go.touch()
        out, err = self.start_verb.communicate(timeout=LIMIT_S)
        self.assertEqual(self.start_verb.returncode, 0, out + err)
        self.assertIsNone(self.signer.poll())
        code, out, err = self.verb("stop", self.rd.path.name)
        self.assertEqual(code, 0, out + err)
        self.assert_ended_by("tc-run agent")
        self.assert_nothing_left()

    def test_a_clone_that_fails_ends_the_signer_as_any_failed_boot(self):
        self.clone()
        self.go.write_text("fail")
        out, err = self.start_verb.communicate(timeout=LIMIT_S)
        self.assertEqual(self.start_verb.returncode, 1, out + err)
        self.gone(self.state["agent_pid"])
        stop = self.rd.load()["stop"]
        self.assertEqual((stop["by"], "git clone failed" in stop["reason"]), ("boot", True), stop)
        self.assert_ended_by("tc-run agent")


class TwoRunsTest(CrashCase):
    """A signer has one driver. A run that is not it never ends it, with no verb (the review of #14692)."""

    def setUp(self):
        super().setUp()
        self.go = self.tmp / "go"
        self.other_runs = self.tmp / "other-runs"       # `start` refuses a second run only inside one TC_RUNS_DIR

    def start_the_holder(self):
        """The holder: about 6 s of a task, then a test step that waits for `go`."""
        self.run_it("--follow-up-wait-s", "0", "--test", f"while [ ! -e {self.go} ]; do sleep 0.1; done; echo passed",
                    FAKE_TCODE_SLICES=20, FAKE_TCODE_SLICE_S=0.3)
        self.holder = (self.rd, self.evo, dict(os.environ))

    def second(self):
        """From here `verb` and `start_args` mean the second run, with a runs directory and a node of its own."""
        self.new_node(**RUNNING)
        env = mock.patch.dict(os.environ, TC_RUNS_DIR=str(self.other_runs))
        env.start()
        self.addCleanup(env.stop)

    def assert_no_verb_ends_the_signer(self, rd):
        run_id = rd.path.name
        for verb in (("status", run_id), ("stop", run_id), ("finalize", run_id), ("teardown", run_id), ("cleanup", run_id),
                     ("cleanup", "--all")):
            with self.subTest(verb=verb[0]):
                code, out, err = self.verb(*verb)
                self.assertNotIn("Traceback", err)
                state = rd.load()
                self.assertEqual((state.get("signer_end"), state["signer_process"], state.get("signer")), (None, None, None))
                self.assertEqual(state["signer_other"]["pid"], self.signer.pid)
                self.assertNotIn("signer=alive", out)
                self.assertNotIn("signer=ended", out)
                self.assertNotIn("fully_decommissioned=no", out)
                if verb[0] == "status":
                    self.assertIn(f"signer=none (pid {self.signer.pid} is another run's", out)
                if verb[0] in ("status", "stop", "cleanup"):
                    self.assertEqual(code, 0, out + err)

    def assert_the_holders_signer_lives(self):
        time.sleep(1)                                   # a signal would show in the signer's log by now
        self.assertIsNone(self.signer.poll(), "the holder's signer was ended")
        self.assertEqual([row["event"] for row in self.rows() if row["event"] in ("ending", "stop")], [])

    def assert_the_holder_goes_on_and_ends_normally(self):
        self.assert_the_holders_signer_lives()
        self.rd, self.evo, env = self.holder
        self.assertIsNone(self.rd.load().get("stop"), "the holder's run was ended")
        conn = http.client.HTTPConnection("127.0.0.1", self.state["signer_port"], timeout=5)
        self.addCleanup(conn.close)
        self.assertEqual(self.call(conn), 200, "the holder's signer signs no call")
        self.go.touch()
        with mock.patch.dict(os.environ, env):
            self.gone(self.state["agent_pid"])
            state = self.rd.load()
            self.assertEqual((state["stop"]["by"], state["test_run"]["exit_code"]), ("completion", 0), state["test_run"])
            self.assert_ended_by("tc-run agent")
            self.assert_nothing_left()

    def test_a_refused_run_leaves_the_holder_and_its_signer_alone(self):
        self.start_the_holder()
        self.second()
        proc = subprocess.run([str(TC_RUN), *self.start_args()], capture_output=True, text=True, timeout=LIMIT_S)
        self.assertEqual(proc.returncode, 1, proc.stdout + proc.stderr)
        self.assertIn("HTTP 409", proc.stderr)
        refused = rundir.RunDir(self.other_runs / proc.stdout.strip())
        self.gone(refused.load()["agent_pid"])
        self.assert_the_holders_signer_lives()
        state = refused.load()
        self.assertEqual((state["stop"]["by"], "HTTP 409" in state["stop"]["reason"]), ("boot", True), state["stop"])
        self.assertIn("HTTP 409", state["signer_other"]["why"])
        self.assertEqual(json.loads(refused.metrics.read_text())["cost"]["cost_basis"], "price-table", "the holder's calls are not its own")
        self.assert_no_verb_ends_the_signer(refused)
        self.assert_the_holder_goes_on_and_ends_normally()

    def test_a_run_that_was_killed_before_it_asked_leaves_the_holder_alone(self):
        """Its record names the signer, but it never held it: the verb asks the signer first."""
        self.start_the_holder()
        self.second()
        _, rd, state = cli.register(cli._parser().parse_args(self.start_args()))
        dead = subprocess.Popen(["true"])
        dead.wait()
        state["agent_pid"] = dead.pid
        rd.save(state)
        self.verb("stop", rd.path.name)
        self.assert_no_verb_ends_the_signer(rd)
        self.assert_the_holder_goes_on_and_ends_normally()

    def test_a_signer_that_nobody_holds_is_ended_by_the_verb(self):
        """The other side: the agent was killed before it asked, and nobody else has the signer."""
        self.new_signer()
        self.second()
        _, self.rd, state = cli.register(cli._parser().parse_args(self.start_args()))
        dead = subprocess.Popen(["true"])
        dead.wait()
        state["agent_pid"] = dead.pid
        self.rd.save(state)
        self.verb("stop", self.rd.path.name)
        self.assert_ended_by("tc-run stop")


class LinkEndTest(CrashCase):
    """The tunnel, the run folder and the containers of the node. The tunnel's text runs here as it is sent to the node."""

    def assert_node_ends_by_itself(self, killed, tunnel_dead=False):
        fwd, limits = f"{self.state['container']}-fwd", {}
        steps = (self.evo / "steps").read_bytes()
        looks = {"tunnel": lambda: not pid_alive(self.state["tunnel_pid"]), "folder": lambda: not self.node_state()["dirs"],
                 "forwarder": lambda: fwd not in self.node_state()["containers"],
                 "coder": lambda: self.state["container"] not in self.node_state()["containers"],
                 "every process of the node": lambda: not self.pids()}
        self.assertTrue(wait_until(lambda: [limits.setdefault(k, time.time() - killed) for k, gone in looks.items()
                                            if k not in limits and gone()] and False or len(limits) == len(looks), CODER_S), limits)
        self.assertLess(max(limits[k] for k in ("tunnel", "folder", "forwarder")), LINK_S, limits)
        self.assertEqual((self.evo / "steps").read_bytes(), steps, "a command reached the node, so something acted")
        self.assertFalse((self.evo / "node" / "tc-runs" / self.state["run_id"]).exists())

    def running(self):
        self.run_it(**RUNNING)
        node = self.node_state()
        self.assertEqual((len(node["containers"]), len(node["dirs"]), pid_alive(self.state["tunnel_pid"])), (2, 1, True))

    def test_a_kill_of_the_driver_ends_the_tunnel_and_removes_the_folder(self):
        self.running()
        killed = self.kill()
        self.assert_node_ends_by_itself(killed)
        self.assert_signer_ends_by_itself(killed)

    def test_a_kill_of_the_driver_and_its_tunnel_at_one_moment(self):
        """Then no process of the Mac is left to do anything: the node's sshd closes the text's stdin."""
        self.running()
        killed = self.kill(self.state["tunnel_pid"])
        self.assert_node_ends_by_itself(killed)
        self.assert_signer_ends_by_itself(killed)

    def test_the_status_and_the_cleanup_after_it(self):
        self.running()
        killed = self.kill()
        self.assert_node_ends_by_itself(killed)
        self.assert_signer_ends_by_itself(killed)       # `status` only reads: it waits for nothing
        code, out, err = self.verb("status", self.state["run_id"])
        self.assertEqual((code, "signer=ended\n" in out), (0, True), out + err)
        code, out, err = self.verb("cleanup", self.state["run_id"])
        self.assertIn("cleanup:clean", out, err)
        self.assert_ended_by("the signer itself: driver gone")
        self.assert_nothing_left()

    def test_a_lost_tunnel_with_a_living_driver_still_saves_the_work(self):
        """The text runs then too, while the agent stops the run: it must not touch a container."""
        self.running()
        (self.evo / "patch").write_bytes(b"the work\n")
        os.kill(self.state["tunnel_pid"], signal.SIGKILL)
        self.gone(self.state["agent_pid"])
        state = self.rd.load()
        self.assertIn(state["stop"]["by"], ("tunnel", "forwarder"))
        self.assertEqual((self.rd.patch.read_bytes(), state["cleanup"]["result"]), (b"the work\n", "clean"))
        self.assert_ended_by("tc-run agent")
        self.assert_nothing_left()


class TunnelTextTest(unittest.TestCase):
    """The text itself, with the time limit that ends it when nothing else does: the Mac lost its power or its network."""

    def setUp(self):
        self.home = Path(tempfile.mkdtemp(prefix="tct", dir="/tmp"))
        self.addCleanup(shutil.rmtree, self.home, True)
        self.folder = self.home / "tc-runs" / "r20261230-100000-abcd"
        self.folder.mkdir(parents=True)
        for name in ("signer.sock", "uds_forward.py"):
            (self.folder / name).touch()

    def run_text(self, limit_s, **kw):
        proc = subprocess.Popen(["sh", "-c", rundir.tunnel_text(str(self.folder), limit_s)], stdin=subprocess.PIPE,
                                stdout=subprocess.PIPE, stderr=subprocess.STDOUT, **kw)
        self.addCleanup(proc.stdout.close)
        self.addCleanup(proc.stdin.close)
        self.addCleanup(lambda: proc.poll() is None and proc.kill())
        return proc

    def test_the_text_is_the_one_proven_on_the_node(self):
        self.assertEqual(rundir.tunnel_text("/home/user/tc-runs/r1", 1820), (
            "sh -c '{ timeout 1820 cat; rm -f -- \"/home/user/tc-runs/r1/signer.sock\"; for i in 1 2 3 4 5 6 7 8 9 10; do "
            "rm -f -- \"/home/user/tc-runs/r1/uds_forward.py\"; rmdir -- \"/home/user/tc-runs/r1\" && break; sleep 1; done; "
            "} >/dev/null 2>&1'"))

    def test_nothing_goes_while_stdin_is_open_and_all_goes_when_it_closes(self):
        proc = self.run_text(600)
        time.sleep(1)
        self.assertEqual(sorted(p.name for p in self.folder.iterdir()), ["signer.sock", "uds_forward.py"])
        proc.stdin.close()
        self.assertEqual((proc.wait(LIMIT_S), proc.stdout.read()), (0, b""))
        self.assertFalse(self.folder.exists())

    def test_the_time_limit_ends_it_with_an_open_stdin(self):
        """`timeout` exits 124 then: the removal must run all the same."""
        proc = self.run_text(1)
        self.assertEqual(proc.wait(LIMIT_S), 0)
        self.assertFalse(self.folder.exists())

    def test_a_folder_that_holds_something_else_stays_and_so_does_that(self):
        """The error arm: only the two files that tc-run made are removed; the folder shows up as a leftover."""
        (self.folder / "other").write_text("not tc-run's")
        proc = self.run_text(600)
        proc.stdin.close()
        self.assertNotEqual(proc.wait(LIMIT_S), None)
        self.assertEqual([p.name for p in self.folder.iterdir()], ["other"])


class NoHolderTest(CrashCase):
    """The error arms of `signer_end.hold`: a run whose signer would not notice a crash must not start."""

    def serve(self, status, close=False):
        class Old(http.server.BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, *args):
                return

            def do_GET(self):
                self.send_response(status)
                self.send_header("content-length", "0")
                if close:
                    self.send_header("connection", "close")
                self.end_headers()

        server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Old)
        threading.Thread(target=server.serve_forever, args=(0.05,), daemon=True).start()
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        return {"signer_port": server.server_address[1], "signer_log": "signer.jsonl"}

    def test_each_answer_that_is_not_a_held_connection_is_an_error(self):
        with http.server.HTTPServer(("127.0.0.1", 0), None) as gone:
            port = gone.server_address[1]
        for state, why in ((self.serve(403), "HTTP 403"), (self.serve(409), "HTTP 409"),
                           (self.serve(200, close=True), "did not keep"), ({"signer_port": port, "signer_log": "x"}, "refused")):
            with self.subTest(why=why), self.assertRaisesRegex(nodes.NodeError, why):
                signer_end.hold(state)

    def test_a_signer_that_was_never_held_and_does_not_say_that_it_is_free_gets_no_signal(self):
        """It can be another run's: an old one has no such path (403), and a silent one says nothing. The operator is told."""
        with http.server.HTTPServer(("127.0.0.1", 0), None) as gone:
            silent = gone.server_address[1]
        self.new_signer()
        for port, why in ((self.serve(403)["signer_port"], "HTTP 403"), (silent, "takes no connection")):
            with self.subTest(why=why):
                state = {"model": "live", "signer_log": str(self.log), "signer_port": port, "signer_held": False}
                state["signer_process"] = signers.identify(state)
                signer_end.end(state, "tc-run cleanup", lambda: None)
                end = state["signer_end"]
                self.assertEqual((end["result"], end["signals"], state["signer_held"]), ("incomplete", [], False), end)
                self.assertIn(why, end["why"])
                self.assertIn(f"kill {self.signer.pid}", end["why"])
                self.assertTrue(state["signer"].startswith("alive"), state["signer"])
        self.assertIsNone(self.signer.poll())

    def test_a_signer_that_was_never_held_and_is_ending_is_waited_for(self):
        self.new_signer()
        state = {"model": "live", "signer_log": str(self.log), "signer_port": self.serve(400)["signer_port"], "signer_held": False}
        state["signer_process"] = signers.identify(state)
        threading.Timer(1.0, self.signer.terminate).start()
        signer_end.end(state, "tc-run cleanup", lambda: None)
        self.assertEqual((state["signer_end"]["result"], state["signer_end"]["by"]), ("ended", "not tc-run"), state["signer_end"])

    def test_a_signer_that_somebody_else_holds_ends_the_boot(self):
        self.own_signer()
        port = json.loads((self.tmp / "signer.jsonl").read_text().splitlines()[0])["port"]
        other = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
        self.addCleanup(other.close)
        other.request("GET", "/tc-run/driver")
        self.assertEqual(other.getresponse().status, 200)
        self.own_signer = lambda: None
        self.launch()
        self.thread.join(LIMIT_S)
        state = self.rd.load()
        self.assertEqual(state["stop"]["by"], "boot")
        self.assertIn("HTTP 409", state["stop"]["reason"])
        self.assertNotIn("tunnel", (self.evo / "steps").read_text(), "the link to a signer that this run does not hold")
        self.assert_nothing_left()
        self.assertIsNone(self.signer_made.poll(), "somebody else holds it")


if __name__ == "__main__":
    unittest.main()
