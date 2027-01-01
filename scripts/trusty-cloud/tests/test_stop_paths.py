"""A stop leaves nothing behind, whatever moment it comes at (#14192).

Why: the paid run's link, containers and files must go on every exit path, not only on those someone thought of.
What: the real agent (in this process, or as the real `tc-run start`) over `tests/fake_evo.py`, a node that keeps
what it was given. A stop at each side of each node command of boot; a slow worker that holds the agent's lock; the
deadline during boot; signals and kills; a removal that fails.
Test: this file.
"""
# #14192: stop paths.

import contextlib
import fcntl
import io
import itertools
import json
import os
import re
import select
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from pathlib import Path
from unittest import mock

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
sys.path.insert(0, str(HERE))

from pinned import pin_known_hosts  # noqa: E402
from tc_run import cli, ctl, nodes, records  # noqa: E402
from tc_run.agent import Agent  # noqa: E402
from tc_run.rundir import RunDir, now_iso, pid_alive, write_atomic  # noqa: E402
from test_stops import StopCase, git  # noqa: E402
from test_tc_signer import cred_json  # noqa: E402

WAIT_S = 150.0          # a bound for a loaded host, never an expected duration; below the 300 s boot waits for `ping`
TEST_STEP_S = 60        # the slow test step; a stop that waited for it would take this long
TC_RUN = HERE.parent / "tc-run"


# #14479: the real agent, which waits between its lock and its control socket: until `go` exists, for ever, or it dies there.
GAP_AGENT = """
import os, sys, time
sys.path.insert(0, sys.argv[1])
from tc_run import agent, ctl
real = ctl.listen
def listen(path):
    (path.parent / "in-gap").touch()
    while not (path.parent / "go").exists():
        time.sleep(0.02)
    if (path.parent / "go").read_text() == "die":
        os._exit(9)
    return real(path)
ctl.listen = listen
sys.exit(agent.run(sys.argv[2]))
"""


def setUpModule():
    unittest.addModuleCleanup(pin_known_hosts())


def wait_until(predicate, limit=WAIT_S):
    end = time.monotonic() + limit
    while not predicate() and time.monotonic() < end:
        time.sleep(0.02)
    return bool(predicate())


def same_process(pid, seen):
    """Whether `pid` is alive and still the process noted at `seen` (epoch): a Mac reuses a pid after some minutes."""
    if not pid_alive(pid):
        return False
    age = subprocess.run(["ps", "-o", "etime=", "-p", str(pid)], capture_output=True, text=True).stdout.strip()
    days, _, clock = age.rpartition("-")
    seconds = sum(int(part) * 60 ** n for n, part in enumerate(reversed(clock.split(":")))) if clock else 0
    return bool(age) and time.time() - int(days or 0) * 86400 - seconds < seen + 3


class NodeCase(unittest.TestCase):
    """A run over the fake node."""

    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="tcp", dir="/tmp"))
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.repo, self.runs = self.tmp / "repo", self.tmp / "runs"
        self.signer_made, self.signer_log = None, self.tmp / "signer.jsonl"
        self.repo.mkdir()
        git("init", "-q", cwd=self.repo)
        git("-c", "user.name=t", "-c", "user.email=t@invalid", "-c", "commit.gpgsign=false", "commit", "-qm", "base",
            "--allow-empty", cwd=self.repo)
        env = mock.patch.dict(os.environ, {
            "PATH": f"{HERE / 'fake_bin'}:{os.environ['PATH']}", "TC_RUNS_DIR": str(self.runs),
            "FAKE_PYTHON": sys.executable, "FAKE_SSH_PROGRAM": str(HERE / "fake_evo.py")})
        env.start()
        self.addCleanup(env.stop)
        self.new_node()

    def new_node(self, **fake):
        """A fresh, empty node; `fake` are `fake_tcode.py`'s knobs."""
        self.evo = Path(tempfile.mkdtemp(prefix="evo", dir=self.tmp))
        self.addCleanup(self.end_processes, self.evo)
        knobs = [f"{k}={v}" for k, v in {"FAKE_TCODE_PROJECT": self.evo, "FAKE_TCODE_SLICES": 100000, **fake}.items()]
        os.environ.update(FAKE_NODE=str(self.evo), FAKE_NODE_SERVE=json.dumps(
            ["/usr/bin/env", *knobs, sys.executable, str(HERE / "fake_tcode.py")]))

    def new_hanging_node(self):
        """#14692: without a hang the tunnel ends itself after a crash, and a verb has nothing to end."""
        self.new_node()
        (self.evo / "keeps").touch()

    def end_processes(self, evo):
        """Each noted process that still lives, with its session: a container's children are not noted (#14626)."""
        ours = set(self.pids(evo))
        listed = subprocess.run(["ps", "-axo", "pid="], capture_output=True, text=True).stdout.split() if ours else []
        for pid in {*map(int, listed), *ours}:
            with contextlib.suppress(ProcessLookupError, PermissionError):
                if pid in ours or os.getsid(pid) in ours:
                    os.kill(pid, signal.SIGKILL)

    def pids(self, evo=None):
        path = (evo or self.evo) / "pids"
        rows = [row.split() for row in path.read_text().splitlines()] if path.exists() else []
        return [int(pid) for pid, seen in rows if same_process(int(pid), float(seen))]

    def own_signer(self):
        """#14626: every run ends its signer, so each start needs one that lives. A test's own signer or log stays."""
        log = self.signer_log
        if self.signer_made is None and log.exists() or self.signer_made is not None and self.signer_made.poll() is None:
            return
        log.unlink(missing_ok=True)
        self.signer_made = proc = subprocess.Popen(
            [sys.executable, "-I", str(HERE.parent / "signer" / "tc_signer.py"), "--port", "0", "--log", str(log),
             "--upstream", "http://127.0.0.1:9"], stdin=subprocess.PIPE, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        self.addCleanup(proc.wait)
        self.addCleanup(lambda: proc.poll() is None and proc.kill())
        proc.stdin.write(cred_json())
        proc.stdin.close()
        self.assertTrue(wait_until(lambda: log.exists() and log.read_text().endswith("\n")), "the signer's start line")

    def start_args(self, *extra):
        self.own_signer()
        return ["start", "--node", "evo", "--image", "img:1", "--test-image", "test:1", "--repo", str(self.repo), "--sha", "HEAD", "--task", "t",
                "--test", "true", "--model", "fake-upstream", "--signer-url", "http://127.0.0.1:8711",
                "--fwd-image", "fwd:1", "--signer-log", str(self.signer_log), *extra]

    def launch(self, *extra):
        """The agent, on a thread of this process."""
        self.runs.mkdir(exist_ok=True)
        for path in self.runs.iterdir():                # an ended run of this test must not hold the signer
            shutil.rmtree(path)
        _, self.rd, _ = cli.register(cli._parser().parse_args(self.start_args(*extra)))
        self.agent = Agent(self.rd)
        self.agent.log = lambda msg: None
        self.thread = threading.Thread(target=self.agent.main, daemon=True)
        self.thread.start()
        self.addCleanup(self.end_agent, self.agent, self.thread)

    def end_agent(self, agent, thread):
        """After a failed check: the agent must not live on into another test, with that test's node."""
        if thread.is_alive():
            agent.auto_stop("operator", "the test is over")
            thread.join(WAIT_S)

    def node_state(self):
        path = self.evo / "state.json"
        return json.loads(path.read_text()) if path.exists() else {"containers": {}, "late": {}, "dirs": []}

    def verb(self, *args):
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            code = cli.main(list(args))
        return code, out.getvalue(), err.getvalue()

    def assert_nothing_left(self):
        wait_until(lambda: not self.pids(), 5)
        steps = (self.evo / "steps").read_text()
        self.assertEqual(self.pids(), [], f"a process still lives; the node was asked:\n{steps}")
        node = self.node_state()
        self.assertEqual((node["containers"], node["late"], node["dirs"]), ({}, {}, []), steps)

    def ask_stop(self, answers):
        with contextlib.suppress(OSError):
            answers.append(ctl.request(self.rd.ctl_sock, "stop", timeout=WAIT_S).get("result"))

    def stop_at(self, step, side, stops=1):
        """`stops` stops while the node command `step` is held; the command may go on once they are answered."""
        (self.evo / "hold").write_text(f"{side} {step}")
        self.launch()
        self.assertTrue(wait_until((self.evo / "held").exists), f"step {step} was not reached")
        answers = []
        askers = [threading.Thread(target=self.ask_stop, args=(answers,), daemon=True) for _ in range(stops)]
        for asker in askers:
            asker.start()
        wait_until(lambda: len(answers) == stops, 10)
        (self.evo / "go").touch()
        for asker in askers:
            asker.join(WAIT_S)
        self.thread.join(WAIT_S)
        self.assertFalse(self.thread.is_alive(), "the agent must end")
        return answers


class BootStopTest(NodeCase):
    CODER, SIDECAR, CHECKOUT = " run -i ", " run --rm ", "git init"
    STEPS = ("printf", "install", "cat >", "rm -f", "tunnel", "for i in", CODER, SIDECAR, CHECKOUT)

    def test_a_stop_at_every_boot_step_leaves_nothing(self):
        for step in self.STEPS:
            for side in ("before", "after"):
                if side == "after" and step in (self.CODER, self.SIDECAR):
                    continue                            # `after` is that container's end
                with self.subTest(step=step, side=side):
                    self.new_node()
                    self.stop_at(step, side)
                    self.assert_nothing_left()
                    state = self.rd.load()
                    self.assertEqual((state["stop"]["by"], state["cleanup"]["result"], state["node_status"]),
                                     ("operator", "clean", "decommissioning"))

    def test_a_container_that_appears_after_the_stops_listing_is_removed(self):
        (self.evo / "late").touch()
        self.stop_at(self.CHECKOUT, "before")
        self.assert_nothing_left()
        self.assertEqual(self.rd.load()["cleanup"]["result"], "clean")

    def test_two_stops_at_once_give_one_record(self):
        first, second = self.stop_at(self.CHECKOUT, "before", stops=2)
        self.assertEqual(first, second)
        self.assert_nothing_left()

    def test_the_deadline_ends_a_boot_whose_node_does_not_answer(self):
        self.new_node(FAKE_TCODE_MUTE="ping")
        self.launch("--deadline-min", "0.05")
        self.assertTrue(wait_until(lambda: self.agent.state.get("stop")), "3 s of deadline, and boot goes on")
        self.assertEqual(self.agent.state["stop"]["by"], "deadline")
        self.thread.join(WAIT_S)
        self.assertFalse(self.thread.is_alive(), "the agent must end")
        self.assert_nothing_left()

    def test_a_removal_that_fails_is_recorded_and_cleanup_finishes_it(self):
        (self.evo / "stuck").touch()
        (self.evo / "volume").touch()
        self.launch()
        self.assertTrue(wait_until(lambda: self.agent.state.get("session_id")))
        self.ask_stop([])
        self.thread.join(WAIT_S)
        state = self.rd.load()
        self.assertEqual(state["cleanup"]["result"], "leftovers")
        self.assertIn(f"{state['container']}-fwd", state["cleanup"]["detail"])
        code, out, _ = self.verb("stop", state["run_id"])
        self.assertIn(f"cleanup:leftovers: container {state['container']}", out)
        code, out, _ = self.verb("cleanup", state["run_id"])
        self.assertEqual((code, "cleanup:leftovers" in out), (1, True), out)
        self.assertRegex(out, rf"left: .*container {state['container']}.*, volume v1\n")
        (self.evo / "stuck").unlink()
        code, out, _ = self.verb("cleanup", state["run_id"])
        self.assertEqual((code, "cleanup:clean" in out), (0, True), out)
        self.assertFalse((self.evo / "volume").exists())
        self.assert_nothing_left()


class RealAgentCase(NodeCase):
    """The real `tc-run start`, whose agent is another process."""

    def start(self, *extra):
        proc = subprocess.run([str(TC_RUN), *self.start_args(*extra)], capture_output=True, text=True, timeout=WAIT_S)
        self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
        self.rd = RunDir(self.runs / proc.stdout.strip())
        self.state, seen = self.rd.load(), time.time()
        pid = self.state["agent_pid"]
        self.addCleanup(lambda: same_process(pid, seen) and os.kill(pid, signal.SIGKILL))

    def gone(self, pid):
        self.assertTrue(wait_until(lambda: not pid_alive(pid)), f"pid {pid} still lives")


class KillTest(RealAgentCase):
    def test_start_returns_when_its_agent_ends_before_a_session(self):
        """A killed agent, or a stop from another shell, makes no session: `start` waited for one until `--wait-s`."""
        for how in ("SIGKILL", "tc-run stop"):
            with self.subTest(how=how):
                shutil.rmtree(self.runs, True)
                self.new_node()
                (self.evo / "hold").write_text("before git init")
                start = subprocess.Popen([str(TC_RUN), *self.start_args("--wait-s", "60")], stdout=subprocess.PIPE,
                                         stderr=subprocess.PIPE, text=True)
                self.assertTrue(wait_until((self.evo / "held").exists))
                (self.rd,) = [RunDir(p) for p in self.runs.iterdir()]
                run_id, pid = self.rd.path.name, self.rd.load()["agent_pid"]
                if how == "SIGKILL":
                    os.kill(pid, signal.SIGKILL)
                else:
                    self.assertEqual(self.verb("stop", run_id)[0], 0)
                out, err = start.communicate(timeout=WAIT_S)
                self.assertEqual((start.returncode, out.strip()), (1, run_id), err)
                self.assertIn("start failed: ", err)
                self.assertNotIn("no session after", err)
                (self.evo / "go").touch()
                self.assertEqual(self.verb("teardown", run_id)[0], 0)
                self.assert_nothing_left()

    def test_a_folder_that_stays_is_never_clean_and_a_later_cleanup_removes_it(self):
        """`rmdir`: it fails, so the folder stays. `ls -A`: the listing fails, so what is left is not known."""
        for verb in ("stop", "teardown", "cleanup"):
            for agent in ("alive", "killed"):
                for fail, want in (("rmdir", "leftovers"), ("ls -A", "unproven")):
                    with self.subTest(verb=verb, agent=agent, fail=fail):
                        shutil.rmtree(self.runs, True)
                        self.new_hanging_node()         # else the tunnel's own text removes the folder
                        self.start()
                        if agent == "killed":
                            os.kill(self.state["agent_pid"], signal.SIGKILL)
                            self.gone(self.state["agent_pid"])
                        (self.evo / "fail").write_text(fail)
                        run_id = self.state["run_id"]
                        code, out, err = self.verb(verb, run_id)
                        self.assertEqual(self.rd.load()["cleanup"]["result"], want, out + err)
                        self.assertNotIn(f"{verb}:clean", out)
                        self.assertNotIn("cleanup:clean", out)
                        self.assertIn(f"folder tc-runs/{run_id}" if fail == "rmdir" else "ls -A", out)
                        if verb != "stop":              # `stop` ended the run; its exit code says that
                            self.assertEqual(code, 1, out + err)
                        self.assertIn(self.verb("cleanup", run_id)[0], (1,), "it still fails")
                        (self.evo / "fail").unlink()
                        code, out, err = self.verb("cleanup", run_id)
                        # #14479: a killed agent saved no work
                        self.assertEqual((code, "cleanup:clean" in out), (int(agent == "killed"), True), out + err)
                        self.assertEqual(self.rd.load()["cleanup"]["result"], "clean")
                        self.assert_nothing_left()

    def test_cleanup_all_removes_a_folder_no_record_names_and_settles_the_run(self):
        self.start()
        (self.evo / "fail").write_text("rmdir")
        self.verb("stop", self.state["run_id"])
        (self.evo / "fail").unlink()
        state = self.rd.load()
        del state["evo_dir"]                            # as after a kill before the first save of it
        self.rd.save(state)
        code, out, err = self.verb("cleanup", "--all")
        self.assertEqual((code, "cleanup:clean" in out), (0, True), out + err)
        self.assertEqual(self.rd.load()["cleanup"]["result"], "clean")
        self.assert_nothing_left()

    def test_a_signal_to_the_agent_ends_the_run(self):
        for sig in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
            with self.subTest(sig=sig.name):
                shutil.rmtree(self.runs, True)
                self.new_node()
                self.start()
                os.kill(self.state["agent_pid"], sig)
                self.gone(self.state["agent_pid"])
                self.assert_nothing_left()
                state = self.rd.load()
                self.assertEqual((state["stop"]["by"], state["cleanup"]["result"]), ("signal", "clean"))
                self.assertIn(sig.name, state["stop"]["reason"])

    def test_after_a_kill_the_next_verb_ends_the_tunnel_and_removes_the_rest(self):
        for verb in ("stop", "teardown", "cleanup"):
            with self.subTest(verb=verb):
                shutil.rmtree(self.runs, True)
                self.new_hanging_node()
                self.start()
                os.kill(self.state["agent_pid"], signal.SIGKILL)
                self.gone(self.state["agent_pid"])
                fwd = f"{self.state['container']}-fwd"
                self.assertTrue(wait_until(lambda: list(self.node_state()["containers"]) == [fwd]),
                                "tcode ends with its pipe; the sidecar stays")
                self.assertTrue(pid_alive(self.state["tunnel_pid"]), "nothing could end the tunnel")
                code, out, err = self.verb(verb, self.state["run_id"])
                self.assertFalse(pid_alive(self.state["tunnel_pid"]), "the verb returned before the tunnel's end")
                self.assertEqual((code, "work=FAILED: " in out), (1, True), out + err)      # #14479: its work is lost
                self.assert_nothing_left()
                state = self.rd.load()
                self.assertEqual((state["stop"]["by"], state["cleanup"]["result"]), ("operator", "clean"))

    def test_a_tunnel_that_ignores_sigterm_is_killed_by_the_next_verb(self):
        self.new_hanging_node()
        self.start()
        os.kill(self.state["agent_pid"], signal.SIGKILL)
        self.gone(self.state["agent_pid"])
        os.kill(self.state["tunnel_pid"], signal.SIGSTOP)       # a stopped process does not act on SIGTERM
        with mock.patch("tc_run.gate.GRACE_S", 0.5):
            self.verb("stop", self.state["run_id"])
        self.assertFalse(pid_alive(self.state["tunnel_pid"]))

    def test_stop_waits_for_the_agents_end(self):
        self.start()
        code, out, err = self.verb("stop", self.state["run_id"])
        record = (self.rd.path / "run.json").read_bytes()
        self.assertEqual((code, self.rd.ctl_sock.exists()), (0, False), out + err)
        self.gone(self.state["agent_pid"])
        self.assertEqual((self.rd.path / "run.json").read_bytes(), record, "the agent wrote after the verb returned")
        self.assertIn("cleanup:clean", out)
        self.assert_nothing_left()


class NotGoneTest(RealAgentCase):
    """A verb says `clean` only for a run whose agent is gone, or can never start."""

    ENDING = (("stop",), ("teardown",), ("cleanup",), ("cleanup", "--all"))

    def ending(self, verb, run_id):
        return [*verb, *([] if "--all" in verb else [run_id])]

    def start_with(self, order, *extra):
        """`tc-run start` in this process; `order(launch, rd)` runs where it would start the agent."""
        real = subprocess.Popen

        def popen(argv, **kw):
            if "_agent" not in argv:
                return real(argv, **kw)
            return order(lambda other=None: real(other or argv, **kw), RunDir(Path(argv[-1])))

        with mock.patch.object(cli.subprocess, "Popen", popen):
            return self.verb(*self.start_args("--wait-s", "60", *extra))

    def test_a_run_ended_before_its_agent_has_the_lock_never_starts(self):
        for verb in self.ENDING:
            with self.subTest(verb=verb):
                shutil.rmtree(self.runs, True)
                self.new_node()
                said = []

                def order(launch, rd):
                    self.rd = rd
                    said.append(self.verb(*self.ending(verb, rd.path.name)))
                    return launch()

                code, _, err = self.start_with(order)
                self.assertIn(f"{verb[0]}:clean" if verb[0] != "stop" else "cleanup:clean", said[0][1], said)
                self.assertEqual((said[0][0], code), (0, 1), err)
                self.assertRegex(err, "start failed: a verb ended it first")
                self.assertEqual(self.node_state()["dirs"], [])
                self.assertNotIn("tunnel", (self.evo / "steps").read_text())
                code, out, err = self.verb("teardown", self.rd.path.name)
                self.assertEqual((code, "teardown:clean" in out), (0, True), out + err)
                self.assert_nothing_left()

    def test_an_agent_that_read_the_run_before_the_verb_does_not_start_it(self):
        self.runs.mkdir()
        _, self.rd, _ = cli.register(cli._parser().parse_args(self.start_args()))
        agent = Agent(self.rd)
        agent.log = lambda msg: None
        self.assertEqual(self.verb("stop", self.rd.path.name)[0], 0)
        thread = threading.Thread(target=agent.main, daemon=True)
        thread.start()
        self.addCleanup(self.end_agent, agent, thread)
        thread.join(10)
        self.assertFalse(thread.is_alive(), "it works on a run that a verb has ended")
        self.assertFalse(agent.gate.procs)

    def test_a_stop_at_the_moment_the_agent_takes_the_lock(self):
        """Whoever has the lock first, a verb that says `clean` is right, and nothing starts later."""
        for delay in (0, 0.05, 0.1, 0.15, 0.2, 0.3, 0.5):
            with self.subTest(delay=delay):
                shutil.rmtree(self.runs, True)
                self.new_node()
                said, agents = [], []

                def order(launch, rd):
                    self.rd = rd
                    agents.append(launch())
                    time.sleep(delay)
                    said.append(self.verb("stop", rd.path.name))
                    return agents[0]

                self.start_with(order)
                self.assertEqual((said[0][0], "cleanup:clean" in said[0][1]), (0, True), said)
                self.assertEqual(agents[0].wait(WAIT_S), 0)
                if (self.evo / "steps").exists():
                    self.assert_nothing_left()

    def in_gap(self, verb, then):
        """`verb` while the agent has its lock and no socket; 1 s later `then` goes to the agent. Its answer and time."""
        shutil.rmtree(self.runs, True)
        self.new_node()
        said = []

        def order(launch, rd):
            self.rd = rd
            agent = launch([sys.executable, "-c", GAP_AGENT, str(HERE.parent), str(rd.path)])
            self.addCleanup(agent.wait)
            self.addCleanup(agent.kill)
            self.assertTrue(wait_until((rd.path / "in-gap").exists))
            if then is not None:
                later = threading.Timer(1, lambda: write_atomic(rd.path / "go", then.encode()))
                later.start()
                self.addCleanup(later.join)
            began = time.monotonic()
            said.append((*self.verb(*self.ending(verb, rd.path.name)), time.monotonic() - began))
            if then is None:
                agent.kill()
            self.agent_exit = agent.wait(WAIT_S)
            return agent

        self.start_with(order)
        return said[0]

    def test_a_stop_between_the_agents_lock_and_its_socket_is_not_lost(self):
        for verb in self.ENDING:
            with self.subTest(verb=verb):
                code, out, err, took = self.in_gap(verb, "open")
                self.assertEqual((code, "clean" in out, "unproven" in out), (0, True, False), out + err)
                self.assertEqual((self.rd.load()["stop"]["by"], self.agent_exit), ("operator", 0))
                self.assertLess(took, 25)
                self.assert_nothing_left()

    def test_an_agent_that_never_opens_its_socket_is_not_clean_and_the_wait_is_bounded(self):
        for verb in self.ENDING:
            with self.subTest(verb=verb):
                code, out, err, took = self.in_gap(verb, None)
                self.assertEqual((code, ":clean" in out), (1, False), out + err)
                self.assertIn("unproven: the run's agent has not ended", out)
                self.assertTrue(28 < took < 45, took)

    def test_an_agent_that_dies_before_its_socket_ends_the_wait(self):
        """Then the verb itself removes and lists; it says `clean` for what the node answered, and for nothing else."""
        for verb in self.ENDING:
            for answers in (True, False):
                with self.subTest(verb=verb, node_answers=answers):
                    if not answers:
                        real = self.new_node
                        self.new_node = lambda real=real: (real(), (self.evo / "fail").write_text("docker"))
                        self.addCleanup(setattr, self, "new_node", real)
                    code, out, err, took = self.in_gap(verb, "die")
                    if not answers:
                        self.new_node = real
                    self.assertEqual(self.agent_exit, 9)
                    self.assertLess(took, 15, "it waited for a dead agent")
                    self.assertEqual((":clean" in out, bool(re.search(":(unproven|failed)", out))), (answers, not answers), out + err)
                    if answers or verb != ("stop",):            # `stop` exits 0 when only the node does not answer (#14140)
                        self.assertEqual(code == 0, answers, out + err)
                    listed = [x for x in (self.evo / "steps").read_text().splitlines() if "docker" in x and " ps " in x]
                    self.assertEqual(bool(listed), True, "no listing")

    def test_no_verb_says_clean_while_a_hung_agent_lives(self):
        """All four at once: each waits 30 s for the agent."""
        cases = []
        for verb in self.ENDING:
            self.runs = self.tmp / f"runs-{len(cases)}"
            os.environ["TC_RUNS_DIR"] = str(self.runs)
            self.signer_made, self.signer_log = None, self.tmp / f"signer-{len(cases)}.jsonl"     # #14692: one run holds one signer
            self.new_node()
            self.start()
            os.kill(self.state["agent_pid"], signal.SIGSTOP)
            before = (self.rd.path / "run.json").read_bytes()
            argv = [str(TC_RUN), *self.ending(verb, self.state["run_id"])]
            proc = subprocess.Popen(argv, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
            cases.append((verb, self.evo, self.runs, self.rd, self.state, before, proc))
        for verb, self.evo, self.runs, self.rd, self.state, before, proc in cases:
            with self.subTest(verb=verb):
                out = proc.communicate(timeout=WAIT_S)[0]
                after = (self.rd.path / "run.json").read_bytes()
                os.kill(self.state["agent_pid"], signal.SIGCONT)
                self.assertEqual(proc.returncode, 1, out)
                self.assertNotIn(":clean", out)
                self.assertRegex(out, "unproven: .*agent")
                self.assertEqual(after, before, "a living agent writes run.json too")
                os.environ.update(TC_RUNS_DIR=str(self.runs), FAKE_NODE=str(self.evo))
                code, out, err = self.verb("teardown", self.state["run_id"])
                self.assertEqual((code, "teardown:clean" in out), (0, True), out + err)
                self.gone(self.state["agent_pid"])
                self.assert_nothing_left()

    def older(self, command):
        """A run directory of tc-run before the lock: a pid, no `agent_lock`; the pid now shows `command`."""
        self.runs.mkdir(exist_ok=True)
        _, self.rd, state = cli.register(cli._parser().parse_args(self.start_args()))
        name = command.format(run=self.rd.path)
        proc = subprocess.Popen(["bash", "-c", 'exec -a "$0" sleep 600', name])
        self.addCleanup(proc.wait)
        self.addCleanup(proc.kill)
        self.assertTrue(wait_until(lambda: subprocess.run(
            ["ps", "-ww", "-o", "command=", "-p", str(proc.pid)], capture_output=True, text=True).stdout.startswith(name)))
        state["agent_pid"] = proc.pid
        self.rd.save(state)
        return proc

    def test_an_older_run_whose_pid_is_another_process_can_be_ended(self):
        self.older("other-program --flag")
        begun = time.monotonic()
        code, out, err = self.verb("teardown", self.rd.path.name)
        self.assertEqual((code, "teardown:clean" in out), (0, True), out + err)
        self.assertLess(time.monotonic() - begun, 25, "it waited 30 s for a stranger")

    def test_an_older_run_whose_agent_lives_is_not_clean(self):
        self.older("python3 -I tc-run _agent {run}")
        code, out, err = self.verb("cleanup", self.rd.path.name)
        self.assertEqual((code, ":clean" in out), (1, False), out + err)

    def test_a_tunnel_whose_pid_was_never_saved_is_ended(self):
        """The agent died between the start of the tunnel and its save: neither the pid nor the folder is on record."""
        for verb in self.ENDING:
            with self.subTest(verb=verb):
                shutil.rmtree(self.runs, True)
                self.new_hanging_node()
                self.start()
                pid, run_id = self.state["agent_pid"], self.state["run_id"]
                os.kill(pid, signal.SIGKILL)
                self.gone(pid)
                tunnel = self.state.pop("tunnel_pid")
                self.rd.save({k: v for k, v in self.state.items() if k != "evo_dir"})
                with mock.patch("tc_run.nodes.ps", side_effect=OSError("no ps")):
                    code, out, err = self.verb(*self.ending(verb, run_id))
                self.assertNotIn(":clean", out, err)
                self.assertTrue(verb == ("stop",) or code == 1, out)
                self.assertTrue(pid_alive(tunnel))
                code, out, err = self.verb(*self.ending(("teardown",) if verb == ("stop",) else verb, run_id))
                self.assertEqual((code, ":clean" in out, "work=FAILED: " in out), (1, True, True), out + err)
                self.gone(tunnel)
                self.assert_nothing_left()


class TunnelProofTest(RealAgentCase):
    """After a SIGKILL of the agent, with the tunnel's pid on record: `clean` only when the tunnel's end is proven."""

    ENDING = NotGoneTest.ENDING

    def killed(self):
        shutil.rmtree(self.runs, True)
        self.new_hanging_node()
        self.start()
        os.kill(self.state["agent_pid"], signal.SIGKILL)
        self.gone(self.state["agent_pid"])
        self.assertTrue(pid_alive(self.state["tunnel_pid"]))

    def end(self, verb):
        return self.verb(*verb, *([] if "--all" in verb else [self.state["run_id"]]))

    def assert_unproven(self, verb, answer, why):
        code, out, err = answer
        self.assertEqual((code, ":clean" in out), (1, False), out + err)
        self.assertIn(why, out)
        self.assertTrue(pid_alive(self.state["tunnel_pid"]))
        self.assertEqual(self.node_state()["containers"], {}, "the containers go in any case")
        self.assertNotIn("cleanup=clean", self.verb("status", self.state["run_id"])[1])

    def assert_a_later_verb_is_clean(self, verb):
        code, out, err = self.end(("teardown",) if verb == ("stop",) else verb)
        self.assertEqual((code, ":clean" in out, "work=FAILED: " in out), (1, True, True), out + err)      # #14479
        self.gone(self.state["tunnel_pid"])
        self.assert_nothing_left()

    def test_no_verb_says_clean_when_ps_fails_and_the_tunnel_lives(self):
        no_answer = subprocess.CompletedProcess(["ps"], 1, "", "ps: no answer")
        for verb in self.ENDING:
            for why, ps in (("timed out", {"side_effect": subprocess.TimeoutExpired("ps", 10)}),
                            ("ps shows no command", {"return_value": no_answer})):
                with self.subTest(verb=verb, ps=why):
                    self.killed()
                    with mock.patch("tc_run.nodes.ps", **ps):
                        answer = self.end(verb)
                    self.assert_unproven(verb, answer, why)
                    self.assert_a_later_verb_is_clean(verb)

    def test_a_ps_that_fails_after_the_sigterm_is_no_proof_of_the_end(self):
        """The tunnel does not act on SIGTERM; `ps` answers once before the signal, and then no more."""
        for verb in self.ENDING:
            with self.subTest(verb=verb):
                self.killed()
                tunnel, real, real_ps, sent = self.state["tunnel_pid"], os.kill, nodes.ps, []

                def kill(pid, sig):                     # the signals to the tunnel have no effect
                    return sent.append(sig) if pid == tunnel and sig else real(pid, sig)

                def ps(*args):
                    if sent:
                        raise subprocess.TimeoutExpired("ps", 10)
                    return real_ps(*args)

                with mock.patch.object(os, "kill", kill), mock.patch("tc_run.nodes.ps", ps):
                    answer = self.end(verb)
                self.assertEqual(sent[0], signal.SIGTERM)
                self.assertNotIn(signal.SIGKILL, sent, "nothing shows that the pid is still the tunnel's")
                self.assert_unproven(verb, answer, "timed out")
                self.assert_a_later_verb_is_clean(verb)

    def test_a_tunnel_that_outlives_sigkill_is_not_proven_gone(self):
        for verb in self.ENDING:
            with self.subTest(verb=verb):
                self.killed()
                tunnel, real, sent = self.state["tunnel_pid"], os.kill, []

                def kill(pid, sig):                     # the signals to the tunnel have no effect
                    return sent.append(sig) if pid == tunnel and sig else real(pid, sig)

                with mock.patch.object(os, "kill", kill), mock.patch("tc_run.ops.GRACE_S", 0.3):
                    answer = self.end(verb)
                self.assertEqual(sent[:2], [signal.SIGTERM, signal.SIGKILL])
                self.assert_unproven(verb, answer, "still running after SIGKILL")
                self.assert_a_later_verb_is_clean(verb)

    def test_a_verb_that_gives_up_on_a_hung_agent_names_a_tunnel_that_may_live(self):
        self.killed()
        clock = mock.Mock(monotonic=mock.Mock(side_effect=itertools.count(0, 31)))     # the 30 s pass at once
        for verb in self.ENDING:
            with self.subTest(verb=verb), mock.patch.object(cli.records, "agent_gone", return_value=False), \
                    mock.patch.object(cli, "time", clock), \
                    mock.patch("tc_run.nodes.ps", side_effect=subprocess.TimeoutExpired("ps", 10)):
                code, out, err = self.end(verb)
                self.assertEqual((code, ":clean" in out), (1, False), out + err)
                self.assertRegex(out, "unproven: the run's agent has not ended .*tunnel .* may still live: .*timed out")

    def test_a_foreign_process_on_the_pid_is_no_reason_for_unproven(self):
        for evo_dir in ("kept", "lost"):
            for verb in self.ENDING:
                with self.subTest(verb=verb, evo_dir=evo_dir):
                    self.killed()
                    os.kill(self.state["tunnel_pid"], signal.SIGKILL)
                    self.gone(self.state["tunnel_pid"])
                    foreign = subprocess.Popen(["sleep", "600"])
                    self.addCleanup(foreign.wait)
                    self.addCleanup(foreign.kill)
                    state = {**self.rd.load(), "tunnel_pid": foreign.pid}
                    if evo_dir == "lost":
                        del state["evo_dir"]
                    self.rd.save(state)
                    code, out, err = self.end(verb)
                    self.assertNotIn("unproven", out, err)
                    self.assertEqual((code, "work=FAILED: " in out), (1, True), out + err)        # #14479
                    if evo_dir == "kept" or verb == ("cleanup", "--all"):   # else its folder is left, and named
                        self.assertIn(":clean", out, err)
                    self.assertIsNone(foreign.poll(), "it is not the tunnel")


class LockHeldTest(StopCase):
    """A stop cuts the link at once, also while a worker holds the agent's lock in a slow node command."""

    def check(self, fire, by):
        self.tmp = Path(tempfile.mkdtemp(prefix="tcs", dir="/tmp"))
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.sock, self.signer_log = str(self.tmp / "signer.sock"), self.tmp / "signer.jsonl"
        agent = self.agent(self.signer_in_process())
        for task in agent.state["tasks"]:
            task["status"] = "done"
        git("add", "-A", cwd=agent.node.workdir)
        agent.state["test"], agent.state["repo"] = f"sleep {TEST_STEP_S}", agent.node.workdir
        started, real = threading.Event(), agent.node.run_test

        def run_test(*args, **kwargs):
            started.set()
            return real(*args, **kwargs)

        agent.node.run_test = run_test
        answers = []

        def finalize():
            try:
                answers.append(agent.handle({"op": "finalize"}))
            except Exception as exc:  # noqa: BLE001 - the test reads it
                answers.append(exc)

        worker = threading.Thread(target=finalize, daemon=True)
        worker.start()
        self.assertTrue(started.wait(WAIT_S), answers)
        begun = time.monotonic()
        stopper = threading.Thread(target=fire, args=(agent,), daemon=True)
        stopper.start()
        self.assertTrue(wait_until(lambda: agent.tunnel.poll() is not None, 5), "the link is up during the finalize")
        self.assertTrue(wait_until(lambda: agent.state.get("stop")))
        self.assertLess(time.monotonic() - begun, TEST_STEP_S - 5, "the stop waited for the test")
        worker.join(WAIT_S)
        stopper.join(WAIT_S)
        self.assertEqual(agent.state["stop"]["by"], by)
        self.assertEqual((agent.state["test_run"], agent.state["finalized_at"]), (None, None), "a cut test is no result")
        self.assertNotEqual(getattr(answers[0], "get", lambda _: None)("ok"), True)

    def test_every_stop_cause_cuts_the_link_while_a_finalize_runs(self):
        # The signer's end is no cause here: no task runs (`test_completion.IdleSignerTest`).
        for by, fire in (("operator", lambda a: a.handle({"op": "stop"})),
                         ("deadline", lambda a: a.enforce_deadline()), ("node", lambda a: a.on_eof(3)),
                         ("forwarder", lambda a: a.forwarder.kill()),
                         ("events", lambda a: a.lose_events(ValueError("x")))):
            with self.subTest(by=by):
                self.check(fire, by)


class FakeNodeTest(NodeCase):
    """The fake must not blame tc-run for its own faults, nor touch other processes."""

    def test_a_test_writes_no_program_that_macos_would_scan(self):
        """See `fake_bin/ssh`: a new file's scan held a `tc-run start` for longer than its test waits."""
        self.assertEqual(shutil.which("ssh"), str(HERE / "fake_bin" / "ssh"))
        self.assertEqual([p for p in self.tmp.rglob("*") if p.is_file() and os.access(p, os.X_OK)
                          and "hooks" not in p.parts], [])

    def test_the_clean_up_ends_the_children_of_a_container(self):
        first = subprocess.Popen(["sh", "-c", "sleep 600 & echo $!; wait"], stdout=subprocess.PIPE, start_new_session=True)
        self.addCleanup(first.stdout.close)
        child = int(first.stdout.readline())
        (self.evo / "pids").write_text(f"{first.pid} {time.time()}\n")
        self.end_processes(self.evo)
        first.wait(WAIT_S)
        self.assertTrue(wait_until(lambda: not pid_alive(child), 5), "a test that ends leaves a process")

    def test_the_clean_up_leaves_a_process_that_reused_a_noted_pid(self):
        ours, stranger = (subprocess.Popen(["sleep", "600"]) for _ in range(2))
        for proc in (ours, stranger):
            self.addCleanup(proc.wait)
            self.addCleanup(proc.kill)
        now = time.time()
        (self.evo / "pids").write_text(f"{ours.pid} {now}\n{stranger.pid} {now - 60}\n")
        self.end_processes(self.evo)
        self.assertEqual(ours.wait(WAIT_S), -signal.SIGKILL)
        self.assertIsNone(stranger.poll(), "it started a minute after the noted process")

    def test_a_container_is_listed_before_its_first_output(self):
        """`rm -f` right after the sidecar's start line must find it, as docker does."""
        with open(self.evo / "lock", "a") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)        # nobody can be listed now
            words = ["run", "--name", "c-fwd"]
            fake = subprocess.Popen([sys.executable, "-c", "import sys; sys.path.insert(0, sys.argv[1]); import fake_evo; "
                                     f"fake_evo.run_container({words})", str(HERE)], stdout=subprocess.PIPE)
            self.addCleanup(fake.stdout.close)
            self.addCleanup(fake.wait)
            self.addCleanup(fake.kill)
            self.assertEqual(select.select([fake.stdout], [], [], 2)[0], [], "it runs, and is not listed")
            fcntl.flock(lock, fcntl.LOCK_UN)
            self.assertIn(b"start", fake.stdout.readline())
            fcntl.flock(lock, fcntl.LOCK_EX)
            self.assertEqual(list(self.node_state()["containers"]), ["c-fwd"])


class EndingAgentTest(NodeCase):
    """#14692: an agent that is ending answers a ping, then takes its socket away; only its lock says that it is gone."""

    def ask(self, verb, how, lives=False):
        """`verb` on a run whose agent, played by a thread, answers one ping and no more."""
        args = ["start", "--node", "local", "--repo", str(self.repo), "--sha", "HEAD", "--task", "t", "--test", "true"]
        run_id, self.rd, state = cli.register(cli._parser().parse_args(args))
        state.update(agent_pid=os.getpid(), agent_lock=True, node_status="failed", records={"format": 2, "state": "complete"},
                     cleanup={"result": "clean"}, stop={"by": "boot", "reason": "r", "at": now_iso(), "cleanup": "clean"})
        self.rd.save(state)
        lock, sock, away, request = records.hold(self.rd), ctl.listen(self.rd.ctl_sock), threading.Event(), ctl.request

        def end():
            for answer in (b'{"ok": true}\n', b"")[:2 if how == "no answer" else 1]:
                conn, _ = sock.accept()
                ctl.read_line(conn)
                conn.sendall(answer)
                conn.close()
                if how == "no answer":
                    away.set()
            sock.close()
            if how != "refused":
                self.rd.ctl_sock.unlink()
            if not lives:
                os.close(lock)
            away.set()

        def after(path, op, *rest, **fields):
            if op != "ping":
                self.assertTrue(away.wait(WAIT_S))
            return request(path, op, *rest, **fields)

        agent = threading.Thread(target=end, daemon=True)
        agent.start()
        with mock.patch.object(ctl, "request", after):
            said = self.verb(verb, run_id)
        agent.join(WAIT_S)
        if lives:
            os.close(lock)
        return said

    def test_a_verb_goes_on_when_the_agent_takes_its_socket_away(self):
        for verb, want in (("teardown", "teardown:clean\n"), ("stop", "stopped:boot patch_saved:false cleanup:clean\n")):
            for how in ("gone", "refused", "no answer"):
                with self.subTest(verb=verb, how=how):
                    self.assertEqual(self.ask(verb, how), (0, want, ""))

    def test_a_lost_socket_does_not_prove_that_the_agent_is_gone(self):
        clock = mock.Mock(monotonic=itertools.count().__next__)         # the 30 s pass at once
        for verb in ("teardown", "stop"):
            with self.subTest(verb=verb), mock.patch.object(cli, "time", clock):
                code, out, err = self.ask(verb, "gone", lives=True)
                self.assertEqual((code, out.partition(":")[0], err), (1, "unproven", ""), out)
                self.assertIsNone(self.rd.load()["teardown"])


class SourceTest(unittest.TestCase):
    def test_only_the_gate_starts_processes_for_a_run(self):
        """A process started elsewhere could outlive a stop. The exceptions run before the agent, or only read."""
        allowed = {"gate.py": None, "cli.py": 1, "guard.py": 2, "local_node.py": 1, "nodes.py": 1}
        for path in sorted((HERE.parent / "tc_run").glob("*.py")):
            count = len(re.findall(r"subprocess\.(?:Popen|run|call|check_output)\(|os\.(?:system|fork|posix_spawn)",
                                   path.read_text()))
            with self.subTest(file=path.name):
                if allowed.get(path.name, 0) is not None:
                    self.assertEqual(count, allowed.get(path.name, 0))


class LocalLinkTest(NodeCase):
    def test_start_refuses_a_link_model_on_the_local_node_and_leaves_no_run(self):
        for model, fake in (("live", False), ("fake-upstream", True)):
            with self.subTest(model=model):
                log = self.tmp / f"{model}.jsonl"
                log.write_text(json.dumps({"event": "start", "upstream_fake": fake}) + "\n")
                with mock.patch.object(cli.subprocess, "Popen", side_effect=AssertionError("an agent was started")):
                    code, _, err = self.verb("start", "--node", "local", "--repo", str(self.repo), "--sha", "HEAD",
                                             "--task", "t", "--test", "true", "--model", model, "--signer-url",
                                             "http://127.0.0.1:8711", "--signer-log", str(log))
                self.assertEqual(code, 1)
                self.assertIn("--node local", err)
                self.assertEqual(list(self.runs.glob("*")), [])


if __name__ == "__main__":
    unittest.main()
