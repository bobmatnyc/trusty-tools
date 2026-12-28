"""A run's records count as incomplete until the agent has proven and saved that they are complete (#14192).

Why: each way to lose an event used to need its own detection, and a saved mark; what nobody detected read complete.
What: healthy runs of each kind are sealed `complete`; one event lost at each position, a dead node, a disk that is
full from the N-th write on, and an agent killed at different moments never are, in any verb's report.
Test: this file.
"""
# #14192: the record path.

import contextlib
import errno
import io
import json
import os
import shutil
import signal
import subprocess
import sys
import threading
import time
import unittest
from unittest import mock

from tc_run import cli, ctl, metrics, records
from tc_run.rpc import RpcPipe
from tc_run.rundir import RunDir, pid_alive
from tests.test_dead_agent import LONG, DeadAgentCase
from tests.test_no_reply import WAIT_S, NoReplyCase

SHORT = {"FAKE_TCODE_SLICES": 1, "FAKE_TCODE_SLICE_S": 0.05}
ENDLESS = {"FAKE_TCODE_SLICES": 100000, "FAKE_TCODE_SLICE_S": 0.05}


def full(*_):
    raise OSError(errno.ENOSPC, "No space left on device")


class SealCase(NoReplyCase):
    def verb(self, *args):
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            code = cli.main([args[0], self.rd.path.name, *args[1:]])
        return code, out.getvalue(), err.getvalue()

    def ask(self, op, **fields):
        return ctl.request(self.rd.ctl_sock, op, timeout=WAIT_S, **fields)

    def end(self):
        """Stop the run, unless it has ended itself."""
        with contextlib.suppress(OSError):
            self.ask("stop")
        self.thread.join(WAIT_S)
        self.assertFalse(self.thread.is_alive(), "the agent must end")

    def assert_incomplete(self):
        code, out, err = self.verb("status")
        self.assertIn("records=incomplete: ", out)
        self.assertNotIn("work_status=running", out)
        self.assertIn("records incomplete: ", err)
        self.assertEqual(code, 0, "the mark is saved")
        self.assertEqual(self.metrics()["calls"], "unknown")
        self.assertEqual(self.metrics()["cost"]["total_usd"], "unknown")
        extra = json.loads((self.rd.path / "measurements.json").read_text())
        self.assertIn("incomplete", extra["records"])

    def assert_complete(self, statuses):
        self.assertEqual(self.state().get("records"), {"format": 2, "state": "complete"})
        self.assertEqual(self.statuses(), statuses)
        code, out, err = self.verb("status")
        self.assertEqual((code, "records=complete\n" in out, "incomplete" in err), (0, True, False), out + err)
        self.assertEqual(len(self.metrics()["calls"]),
                         sum(e["kind"] == "llm_responded" for e in self.rd.read_events()))
        self.assertEqual(json.loads((self.rd.path / "measurements.json").read_text())["records"], "complete")


class HealthyRunTest(SealCase):
    def recorded(self, kind):
        return any(e["kind"] == kind for e in self.rd.read_events())

    def test_a_first_task_a_steer_to_the_idle_session_and_a_follow_up(self):
        self.start(**SHORT)
        self.assertIs(self.ask("send", text="note")["ok"], True)
        self.wait_for(lambda: self.recorded("session_input"), "the steer")
        self.assertIs(self.follow_up()["ok"], True)
        self.wait_for(lambda: self.statuses() == ["done", "done"], "the follow-up's end")
        self.assertEqual(self.state()["records"]["state"], "open", "the run can still go on")
        self.end()
        self.assert_complete(["done", "done"])

    def test_a_first_task_alone(self):
        self.start(**SHORT)
        self.end()
        self.assert_complete(["done"])

    def test_a_steer_and_a_cancel_of_a_running_task(self):
        self.launch(**ENDLESS)
        self.thread.start()
        self.wait_for(lambda: self.agent.attached.is_set(), "the session")
        self.assertIs(self.ask("send", text="use tabs")["ok"], True)
        self.wait_for(lambda: "steer reached request: use tabs" in json.dumps(self.rd.read_events()), "the steer")
        self.ask("cancel")
        self.wait_for(lambda: self.statuses() == ["cancelled"], "the cancel")
        self.end()
        self.assert_complete(["cancelled"])

    def test_an_operator_stop_of_a_running_task(self):
        self.launch(**ENDLESS)
        self.thread.start()
        self.wait_for(lambda: self.recorded("llm_responded"), "a model call")
        self.end()
        self.assert_complete(["cancelled"])

    def test_a_refused_follow_up_is_no_lost_record(self):
        self.launch(**ENDLESS)
        self.thread.start()
        self.wait_for(lambda: self.agent.attached.is_set(), "the session")
        self.assertIn("already executing", self.follow_up()["error"])
        self.end()
        self.assert_complete(["cancelled", "failed"])

    def test_events_still_queued_when_the_run_ends_are_recorded(self):
        self.launch(**ENDLESS)
        apply, late = self.agent.apply_event, []

        def slow(env):
            late.append(self.agent.stop.wait(0.3))          # tcode sends far more than this records before the stop
            apply(env)

        self.agent.apply_event = slow
        self.thread.start()
        self.wait_for(lambda: len(self.rd.read_events()) >= 3, "some events")
        self.end()
        self.assertIn(True, late, "control: events were still queued")
        self.assert_complete(["cancelled"])


class LostEventTest(SealCase):
    """One event is lost; what the run did before and after it is recorded."""

    def lose(self, how, matches):
        apply, held, self.lost = self.agent.apply_event, [], []

        def tampered(env):
            if not self.lost and matches(env):
                self.lost.append(env["seq"])
                if how == "corrupt":
                    apply({k: v for k, v in env.items() if k != "seq"})
                elif how == "write":
                    with mock.patch("tc_run.agent.open", full, create=True):
                        apply(env)
                elif how == "delay":
                    held.append(env)
                return
            apply(env)
            while held:
                apply(held.pop())

        self.agent.apply_event = tampered

    def test_an_event_lost_at_each_position_of_a_task(self):
        self.start(**SHORT)
        self.end()
        last = self.rd.read_events()[-1]["seq"]
        cases = [("drop", n) for n in range(1, last + 1)] + [(how, n) for how in ("corrupt", "write", "delay")
                                                             for n in (1, last // 2, last)]
        for how, n in cases:
            with self.subTest(how=how, seq=n, last=last):
                self.launch(**SHORT)
                self.lose(how, lambda env, n=n: env["seq"] == n)
                self.thread.start()
                self.wait_for(lambda: self.lost, "the event")
                # The task's end may be what is lost; the stop's own events must not hide the gap either.
                self.wait_for(lambda: self.agent.max_seq >= last or n == last or not self.thread.is_alive()
                              or self.agent.state.get("stop"), "the task's end")
                self.end()
                self.assert_incomplete()

    def test_an_event_lost_during_the_stop(self):
        for how in ("drop", "corrupt", "write", "delay"):
            with self.subTest(how=how):
                self.launch(**ENDLESS)
                self.lose(how, lambda env: env["kind"] == "session_done")
                self.thread.start()
                self.wait_for(lambda: len(self.rd.read_events()) >= 4, "some events")
                self.end()
                self.assertTrue(self.lost)
                self.assert_incomplete()

    def test_an_event_lost_after_the_task_was_done(self):
        """The task stays or becomes what is known of it; the run is incomplete either way."""
        for how in ("corrupt", "write"):
            with self.subTest(how=how):
                self.start(**SHORT)
                self.lose(how, lambda env: env["kind"] == "session_input")
                with contextlib.suppress(OSError):
                    self.ask("send", text="x")
                self.wait_for(lambda: self.lost, "the event")
                self.end()
                self.assert_incomplete()

    def test_a_node_that_dies_during_a_task(self):
        self.launch(**ENDLESS)
        self.thread.start()
        self.wait_for(lambda: self.agent.attached.is_set() and len(self.rd.read_events()) >= 6, "some events")
        os.killpg(self.state()["local_serve_pid"], signal.SIGKILL)
        self.thread.join(WAIT_S)
        self.assertEqual(self.state()["stop"]["by"], "node")
        self.assert_incomplete()

    def test_a_line_that_is_not_json_is_seen(self):
        proc = subprocess.Popen([sys.executable, "-c", "print('{\"jsonrpc\": \"2.0\", \"meth')"],
                                stdin=subprocess.PIPE, stdout=subprocess.PIPE)
        self.addCleanup(proc.stdout.close)
        pipe = RpcPipe(proc, lambda env: None, lambda rc: None)
        pipe.end(WAIT_S)
        self.assertIs(pipe.garbled, True)


class SealArmTest(SealCase):
    """Each reason that `seal` has, alone: the task has ended and no event is known to be lost."""

    def setUp(self):
        super().setUp()
        patch = mock.patch("tc_run.agent.FINISH_WAIT_S", 0.3)
        patch.start()
        self.addCleanup(patch.stop)
        self.go_on = threading.Event()
        self.addCleanup(self.go_on.set)

    def ended_with(self, why):
        self.end()
        self.go_on.set()
        self.assertEqual(self.state()["records"].get("why"), why)
        self.assert_incomplete()

    def test_a_line_that_was_not_json(self):
        self.start(**SHORT)
        self.agent.pipe.garbled = True
        self.ended_with("not every line the node sent was read")

    def test_an_event_that_is_still_being_recorded(self):
        self.start(**SHORT)
        apply, seen = self.agent.apply_event, threading.Event()

        def slow(env):
            seen.set()
            self.go_on.wait(WAIT_S)
            apply(env)

        self.agent.apply_event = slow
        with contextlib.suppress(OSError):
            self.ask("send", text="x")
        self.assertTrue(seen.wait(WAIT_S))
        self.ended_with("a thread that records was still busy when the agent ended")

    def test_a_worker_that_is_still_busy(self):
        self.start(**SHORT)
        self.agent.work(self.go_on.wait, WAIT_S)
        self.ended_with("a thread that records was still busy when the agent ended")


class DiskFullFromTest(SealCase):
    """The disk is full from the N-th write on, for each N until the run ends without reaching it."""

    def run_until(self, n):
        """Whether the N-th write came."""
        self.launch(**SHORT)
        lock, count = threading.Lock(), [0]

        def write():
            with lock:
                count[0] += 1
                if count[0] >= n:
                    full()

        def counted(real):
            def run(*args, **kwargs):
                write()
                return real(*args, **kwargs)
            return run

        self.rd.save = counted(self.rd.save)
        self.agent.rd.save = self.rd.save
        real_open = open

        def open_event(path, *args, **kwargs):
            if str(path) == str(self.rd.events):
                write()
            return real_open(path, *args, **kwargs)

        with mock.patch.object(metrics, "write_atomic", counted(metrics.write_atomic)), \
                mock.patch("tc_run.agent.open", open_event, create=True), \
                mock.patch.object(threading, "excepthook", lambda _: None):       # no first save, no run
            self.thread.start()
            self.wait_for(lambda: not self.thread.is_alive() or self.agent.state.get("stop")
                          or (self.agent.state["tasks"] and self.agent.state["tasks"][-1]["status"] == "done"), "an end")
            self.end()
        return count[0] >= n

    def test_every_verb_after_a_disk_full_from_each_write(self):
        n, reached = 0, True
        while reached:
            n += 1
            with self.subTest(n=n):
                reached = self.run_until(n)
                if not reached:
                    self.assert_complete(["done"])
                    break
                del self.rd.save
                on_disk = self.state()
                self.assertNotEqual((on_disk.get("records") or {}).get("state"), "complete")
                os.chmod(self.rd.path, 0o500)
                try:
                    code, out, _ = self.verb("status")
                finally:
                    os.chmod(self.rd.path, 0o700)
                self.assertNotIn("records=complete", out)
                self.assertNotIn("work_status=running", out)
                if on_disk["tasks"] or on_disk.get("agent_lock"):       # else the run never started
                    self.assertEqual(code, 1, "the mark could not be saved")
                    self.assert_incomplete()
        self.assertGreater(n, 20, "control: the run made that many writes")


class VerbTest(DeadAgentCase):
    ARGS = {"send": ("x",), "follow-up": ("x",)}

    def cli(self, *args):
        out, err = io.StringIO(), io.StringIO()
        with mock.patch.dict(os.environ, self.env), contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            code = cli.main(list(args))
        return code, out.getvalue(), err.getvalue()

    def test_every_verb_names_an_incomplete_run(self):
        self.running("first")
        pid = self.state()["agent_pid"]
        os.kill(pid, signal.SIGKILL)
        self.wait_for(lambda: not pid_alive(pid), "the agent's end")
        saved = self.tmp / "saved"
        shutil.copytree(self.run_dir(), saved, ignore=shutil.ignore_patterns("ctl.sock"))
        for verb in sorted(set(cli.VERBS) - {"start"}):
            with self.subTest(verb=verb):
                shutil.rmtree(self.run_dir())
                shutil.copytree(saved, self.run_dir())
                code, out, err = self.cli(verb, self.run_id, *self.ARGS.get(verb, ()))
                self.assertEqual(code, 1 if verb in ("send", "follow-up", "cancel") else 0, out + err)
                self.assertIn("records incomplete: ", err)
                self.assertEqual(self.state()["records"]["state"], "incomplete")

    def test_an_agent_killed_at_any_moment_leaves_no_run_that_reads_complete_or_running(self):
        for delay in (0, 0.1, 0.2, 0.4, 0.6, 0.9, 1.3, 1.8):
            with self.subTest(delay=delay):
                self.env["TC_RUN_LOCAL_SERVE"] = self.serve(FAKE_TCODE_SLICES="2", FAKE_TCODE_SLICE_S="0.1")
                before = set((self.tmp / "runs").glob("*"))
                starter = subprocess.Popen([str(cli.TC_RUN), "start", "--node", "local", "--repo", str(self.repo), "--sha",
                                            "HEAD", "--task", "t", "--test", "true", "--wait-s", "3"], env=self.env,
                                           stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                self.wait_for(lambda: set((self.tmp / "runs").glob("*/run.json"))
                              - {p / "run.json" for p in before}, "the run directory")
                (path,) = set((self.tmp / "runs").glob("*")) - before
                self.run_id = path.name
                self.wait_for(lambda: self.state()["agent_pid"], "the agent")
                time.sleep(delay)                       # the moment of the kill, not a wait for something
                pid = self.state()["agent_pid"]
                os.kill(pid, signal.SIGKILL)
                self.wait_for(lambda: not pid_alive(pid), "the agent's end")
                starter.wait(WAIT_S)
                for verb in ("status", "teardown", "status"):
                    code, out, err = self.cli(verb, self.run_id)
                    self.assertEqual(code, 0, out + err)
                    self.assertNotIn("records=complete", out)
                    self.assertNotIn("work_status=running", out)
                self.assertNotEqual(self.state()["records"]["state"], "complete")

    def test_a_live_stop_on_a_full_disk_exits_1_and_names_the_incomplete_run(self):
        self.running("first")
        self.disk(full=True)
        proc = self.tc("stop", self.run_id, check=False)
        self.assertEqual(proc.returncode, 1, proc.stdout + proc.stderr)
        self.assertIn("records incomplete: ", proc.stderr)
        self.disk(full=False)
        self.assertEqual(self.tc("stop", self.run_id).returncode, 0)
        self.assertTrue(self.state()["stop"])
        self.assertEqual(self.state()["records"]["state"], "incomplete")

    def test_an_event_lost_after_done_on_a_full_disk_marks_the_run_after_the_recovery(self):
        self.env["TC_RUN_LOCAL_SERVE"] = self.serve(FAKE_TCODE_SLICES="1", FAKE_TCODE_SLICE_S="0.05")
        self.start()
        self.wait_for(lambda: self.state()["tasks"][-1]["status"] == "done", "the task's end")
        pid = self.state()["agent_pid"]
        self.disk(full=True)
        self.tc("send", self.run_id, "x", check=False)
        self.wait_for(lambda: not pid_alive(pid), "the agent's end", limit=60)
        self.disk(full=False)
        for verb in ("status", "finalize", "teardown"):
            proc = self.tc(verb, self.run_id)
            self.assertIn("records incomplete: ", proc.stderr)
        self.assertEqual((self.doc()["calls"], self.state()["tasks"][-1]["status"]), ("unknown", "done"))

    def test_a_run_of_older_code_is_unproven_and_left_as_it_is(self):
        self.start()
        self.tc("stop", self.run_id)
        state = self.state()
        state.pop("records", None)
        path = self.run_dir() / "run.json"
        path.write_text(json.dumps(state))
        before = path.read_bytes()
        proc = self.tc("status", self.run_id)
        self.assertIn("records=unproven (older tc-run)", proc.stdout)
        self.assertNotIn("incomplete", proc.stderr)
        self.assertEqual(path.read_bytes(), before)

    def test_a_dead_agent_whose_lock_another_verb_holds_reads_open_and_nothing_is_written(self):
        self.dead("first")
        self.disk(full=False)
        before = (self.run_dir() / "run.json").read_bytes()
        lock = records.hold(RunDir(self.run_dir()), 5.0)
        try:
            proc = self.tc("status", self.run_id)
            self.assertIn("records=open", proc.stdout)
            self.assertEqual((self.run_dir() / "run.json").read_bytes(), before)
        finally:
            os.close(lock)
        self.assertIn("records=incomplete", self.tc("status", self.run_id).stdout)

    def test_a_live_agent_whose_run_goes_on_reads_open(self):
        self.env["TC_RUN_LOCAL_SERVE"] = self.serve(**LONG)
        self.start()
        self.assertEqual(self.status()["records"], "open")


def load_tests(loader, _tests, _pattern):
    """Only this file's own tests: the harness classes bring theirs along."""
    suite = unittest.TestSuite()
    for case in (HealthyRunTest, LostEventTest, SealArmTest, DiskFullFromTest, VerbTest):
        suite.addTests(case(name) for name in vars(case) if name.startswith("test_"))
    return suite


if __name__ == "__main__":
    unittest.main()
