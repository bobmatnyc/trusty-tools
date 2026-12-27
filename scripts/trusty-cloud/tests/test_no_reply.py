"""A `task.run` that gets no reply ends the run; it never goes on unseen (#14192).

Why: with no reply the task may still run in the node, paid for.
What: the real agent runs in this process (so a test can shorten `task_reply_limit_s`) over a real pipe to
`tests/fake_tcode.py`, which starts the run and withholds the reply. No test needs a reply to be fast: the short
limit is set only for a reply that never comes.
Test: this file.
"""
# #14192: no reply to task.run.

import contextlib
import errno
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
from pathlib import Path
from unittest import mock

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))

from tc_run import cli, ctl, local_node, metrics  # noqa: E402
from tc_run.agent import Agent  # noqa: E402
from tc_run.rpc import RpcError, RpcPipe  # noqa: E402
from tc_run.rundir import pid_alive  # noqa: E402

WAIT_S = 90.0           # a bound for a loaded host, never an expected duration
SHORT_LIMIT_S = 1.0


def git(*args, cwd):
    subprocess.run(["git", *args], cwd=cwd, check=True, capture_output=True)


class NoReplyCase(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="tcn", dir="/tmp"))
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.repo = self.tmp / "repo"
        self.repo.mkdir()
        git("init", "-q", cwd=self.repo)
        (self.repo / "README").write_text("base\n")
        git("add", "README", cwd=self.repo)
        git("-c", "user.name=t", "-c", "user.email=t@invalid", "-c", "commit.gpgsign=false",
            "commit", "-qm", "base", cwd=self.repo)
        self.rpc_log = self.tmp / "rpc.log"
        self.rpc_log.write_text("")

    def launch(self, **fake):
        """Start the agent on a thread; the fake's knobs ride in its argv."""
        knobs = {"FAKE_TCODE_LOG": self.rpc_log, "FAKE_TCODE_SLICES": 4, "FAKE_TCODE_SLICE_S": 0.3, **fake}
        serve = json.dumps(["/usr/bin/env", *[f"{k}={v}" for k, v in knobs.items()], sys.executable,
                            str(HERE / "fake_tcode.py")])
        env = mock.patch.dict(os.environ, {"TC_RUNS_DIR": str(self.tmp / "runs"), "TC_RUN_LOCAL_SERVE": serve})
        env.start()
        self.addCleanup(env.stop)
        args = cli._parser().parse_args(["start", "--node", "local", "--repo", str(self.repo), "--sha", "HEAD",
                                         "--task", "add hello", "--test", "true"])
        _, self.rd, _ = cli.register(args)
        self.agent = Agent(self.rd)
        self.thread = threading.Thread(target=self.agent.main, daemon=True)
        self.addCleanup(self.end_agent)

    def end_agent(self):
        pid = self.agent.state.get("local_serve_pid")
        self.agent.expect_exit = True
        if pid_alive(pid):
            os.killpg(pid, signal.SIGKILL)
        self.agent.stop.set()
        self.thread.join(WAIT_S)

    def start(self, **fake):
        """A run whose first task is done."""
        self.launch(**fake)
        self.thread.start()
        self.wait_for(lambda: self.statuses() == ["done"], "the first task's end")
        # metrics.json comes after run.json, and the transcript's totals on a thread after that.
        self.wait_for(lambda: self.rd.metrics.exists()
                      and self.metrics()["usage"]["pm"]["input_tokens"] != "unknown", "the first task's totals")

    def wait_for(self, predicate, what):
        end = time.monotonic() + WAIT_S
        while time.monotonic() < end:
            if predicate():
                return
            time.sleep(0.05)
        self.fail(f"timed out waiting for {what}")

    def state(self):
        return self.rd.load()

    def statuses(self):
        return [t["status"] for t in self.state()["tasks"]]

    def metrics(self):
        return json.loads(self.rd.metrics.read_text())

    def follow_up(self):
        return ctl.request(self.rd.ctl_sock, "follow_up", timeout=WAIT_S * 2, text="more")

    def task_runs(self):
        return sum(json.loads(x)["method"] == "task.run" for x in self.rpc_log.read_text().splitlines())

    def assert_ended(self, by, statuses, *reason):
        """The run is over and failed on disk, its serve process is gone, and the agent has exited."""
        self.assertEqual((self.state().get("stop") or {}).get("by"), by, "the run must be ended")
        self.thread.join(WAIT_S)
        self.assertFalse(self.thread.is_alive(), "the agent must exit")
        state = self.state()
        self.assertEqual(state["cleanup"]["result"], "clean")
        self.assertEqual([t["status"] for t in state["tasks"]], statuses)
        self.assertNotIn("ended_as", state["tasks"][-1])
        self.assertEqual(state["node_status"], "failed")
        for part in reason:
            self.assertIn(part, state["stop"]["reason"])
            self.assertIn(part, state["node_error"])
        self.assertEqual(self.metrics()["run"]["work_status"], "failed")
        self.wait_for(lambda: not pid_alive(state["local_serve_pid"]), "the serve process's end")


class NoReplyTest(NoReplyCase):
    def test_no_reply_on_a_follow_up_ends_the_run(self):
        self.start(FAKE_TCODE_NO_REPLY="[2]")
        before = self.metrics()
        self.agent.task_reply_limit_s = SHORT_LIMIT_S
        answer = self.follow_up()
        self.assertIs(answer["ok"], False)
        self.assert_ended("no-reply", ["done", "failed"], "no reply came within 1 s")
        self.assertIn("no reply came within 1 s", answer["error"])
        self.assertIn("session.cancel", self.rpc_log.read_text())
        self.assertEqual(self.task_runs(), 2)
        # What was measured stays; a total that may miss calls is unknown, never 0.
        after = self.metrics()
        self.assertGreaterEqual(len(after["calls"]), len(before["calls"]))
        tokens = after["usage"]["pm"]["input_tokens"]
        self.assertTrue(tokens == "unknown" or tokens >= before["usage"]["pm"]["input_tokens"], tokens)
        for key in ("pm_usd", "coder_usd", "model_usd", "total_usd"):
            self.assertEqual(after["cost"][key], "unknown")

    def test_no_reply_on_the_first_task_ends_the_run(self):
        self.launch(FAKE_TCODE_NO_REPLY="[1]")
        self.agent.task_reply_limit_s = SHORT_LIMIT_S
        self.thread.start()
        self.wait_for(lambda: self.state().get("stop"), "the stop")
        self.assert_ended("no-reply", ["failed"], "no reply came within 1 s")
        self.assertIsNone(self.state()["session_id"])
        self.assertEqual(self.task_runs(), 1)
        doc = self.metrics()
        self.assertEqual(doc["calls"], "unknown")
        for role in ("pm", "coder"):
            self.assertEqual(set(doc["usage"][role].values()), {"unknown"})
        self.assertEqual({doc["cost"][k] for k in ("pm_usd", "coder_usd", "model_usd", "total_usd")}, {"unknown"})

    def test_a_late_reply_during_the_stop_changes_nothing(self):
        self.start(FAKE_TCODE_NO_REPLY="[2]", FAKE_TCODE_LATE_REPLY="session.cancel")
        remove = self.agent.node.remove

        def late_end_applied():
            return any(e["kind"] == "session_done" and e["event"]["status"] == "finished"
                       for e in self.rd.read_events(first_end))

        def remove_after_the_late_end():
            self.wait_for(late_end_applied, "the late end's event")
            remove()

        first_end = self.rd.read_events()[-1]["seq"]
        self.agent.node.remove = remove_after_the_late_end
        self.agent.task_reply_limit_s = SHORT_LIMIT_S
        self.assertIs(self.follow_up()["ok"], False)
        self.assertTrue(late_end_applied())
        self.assert_ended("no-reply", ["done", "failed"], "no reply came within 1 s")
        self.assertEqual(self.task_runs(), 2)

    def test_a_late_reply_after_the_stop_changes_nothing(self):
        self.start(FAKE_TCODE_NO_REPLY="[2]", FAKE_TCODE_LATE_REPLY="ping")
        node = self.agent.node                                    # a node that outlives the stop
        remove, node.remove, node.end_serve = node.remove, lambda: None, lambda: None
        finish, seen = self.agent.finish, []

        def late_reply_then_finish():
            """After the stop is recorded, before the agent closes the pipe: the last moment a reply can come."""
            try:
                record = self.state()
                self.agent.pipe.call("ping", {}, timeout=WAIT_S)  # its answer comes after the late reply
                with self.assertRaisesRegex(RpcError, "no further task starts"):
                    self.agent.start_task("again")
                seen.append((record, self.state()))
            finally:
                finish()

        self.agent.finish = late_reply_then_finish
        self.agent.task_reply_limit_s = SHORT_LIMIT_S
        self.assertIs(self.follow_up()["ok"], False)
        self.thread.join(WAIT_S)
        ((record, after),) = seen
        self.assertEqual((record.get("stop") or {}).get("by"), "no-reply")
        self.assertEqual(after, record)
        self.assertEqual(self.task_runs(), 2)
        self.assertEqual([t["status"] for t in self.state()["tasks"]], ["done", "failed"])
        self.assertFalse(pid_alive(record["local_serve_pid"]), "the agent's end closes the pipe, and tcode ends")
        del node.end_serve
        remove()

    def test_a_serve_process_that_ignores_sigterm_is_killed(self):
        self.start(FAKE_TCODE_NO_REPLY="[2]", FAKE_TCODE_IGNORE_TERM="1")
        self.agent.task_reply_limit_s = SHORT_LIMIT_S
        with mock.patch.object(local_node, "SERVE_GRACE_S", 1.0, create=True):
            self.assertIs(self.follow_up()["ok"], False)
        self.assertFalse(pid_alive(self.state()["local_serve_pid"]), "gone before the stop is answered")
        self.assert_ended("no-reply", ["done", "failed"], "no reply came within 1 s")

    def test_a_stop_and_a_follow_up_during_the_stop_change_nothing(self):
        self.start(FAKE_TCODE_NO_REPLY="[2]")
        remove, removing, go_on = self.agent.node.remove, threading.Event(), threading.Event()
        self.addCleanup(go_on.set)

        def held_remove():
            removing.set()
            go_on.wait(WAIT_S)
            remove()

        self.agent.node.remove = held_remove
        self.agent.task_reply_limit_s = SHORT_LIMIT_S
        first = threading.Thread(target=self.follow_up, daemon=True)
        first.start()
        self.assertTrue(removing.wait(WAIT_S), "the stop must reach the removal")
        self.assertIs(self.follow_up()["ok"], False)
        answers = []
        second = threading.Thread(target=lambda: answers.append(self.agent.handle({"op": "stop"})), daemon=True)
        second.start()
        go_on.set()
        first.join(WAIT_S)
        second.join(WAIT_S)
        self.assertEqual(answers[0]["result"]["by"], "no-reply")
        self.assert_ended("no-reply", ["done", "failed"], "no reply came within 1 s")
        self.assertEqual(self.task_runs(), 2)


class OtherReplyFailureTest(NoReplyCase):
    def test_a_follow_up_that_cannot_be_written_ends_the_run(self):
        self.start()
        broken = mock.Mock(closed=False)
        broken.write.side_effect = BrokenPipeError("broken pipe")
        real = self.agent.pipe.proc.stdin
        self.addCleanup(real.close)
        self.agent.pipe.proc.stdin = broken
        self.assertIs(self.follow_up()["ok"], False)
        self.assert_ended("no-reply", ["done", "failed"], "the request was not sent", "broken pipe")

    def test_a_node_that_dies_before_its_reply_ends_the_run(self):
        for finished in (False, True):              # True: the task ended first, but its reply never came
            with self.subTest(finished=finished):
                self.check_node_dies(finished)

    def check_node_dies(self, finished):
        self.rpc_log.write_text("")
        self.start(FAKE_TCODE_NO_REPLY="[2]", FAKE_TCODE_SLICES=1 if finished else 40)
        answers = []
        asker = threading.Thread(target=lambda: answers.append(self.follow_up()), daemon=True)
        asker.start()
        self.wait_for(lambda: self.task_runs() == 2, "the follow-up at the node")
        if finished:
            self.wait_for(lambda: self.statuses() == ["done", "done"], "the follow-up's end")
        os.killpg(self.state()["local_serve_pid"], signal.SIGKILL)
        asker.join(WAIT_S)
        self.assertIs(answers[0]["ok"], False)
        self.wait_for(lambda: self.state().get("stop"), "the stop")
        self.assert_ended("node", ["done", "failed"], "node pipe closed")

    def test_a_refused_first_reply_or_attach_ends_the_run_with_unknown_calls(self):
        """Never an empty list, which reads as no call at all."""
        for method in ("task.run", "session.attach"):
            with self.subTest(method=method):
                self.launch(FAKE_TCODE_REFUSE=method)
                self.thread.start()
                self.wait_for(lambda: self.state().get("stop"), "the stop")
                self.assert_ended("boot", ["failed"], f"{method} refused")
                self.assertEqual(self.metrics()["calls"], "unknown")
                extra = json.loads((self.rd.path / "measurements.json").read_text())
                self.assertEqual((extra["model_calls"], extra["model_latency"]["calls"]), ("unknown", "unknown"))

    def test_a_refused_follow_up_fails_alone_and_the_running_task_goes_on(self):
        """A JSON-RPC error comes before tcode starts the task, so nothing runs unseen."""
        self.launch(FAKE_TCODE_SLICES=100000, FAKE_TCODE_SLICE_S=0.05)
        self.thread.start()
        self.wait_for(lambda: self.agent.attached.is_set(), "the first task's session")
        self.assertIn("already executing", self.follow_up()["error"])
        self.assertEqual(self.statuses(), ["running", "failed"])
        self.assertIsNone(self.state().get("stop"))

    def test_the_limit_covers_a_write_to_a_node_that_does_not_read(self):
        proc = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(600)"], stdin=subprocess.PIPE,
                                stdout=subprocess.PIPE)
        self.addCleanup(proc.stdout.close)
        self.addCleanup(proc.wait)
        self.addCleanup(proc.kill)
        pipe = RpcPipe(proc, lambda env: None, lambda rc: None)
        errors = []

        def call():
            try:
                pipe.call("task.run", {"text": "x" * 4_000_000}, timeout=0.5)
            except RpcError as exc:
                errors.append(str(exc))

        caller = threading.Thread(target=call, daemon=True)
        caller.start()
        caller.join(20)
        self.assertEqual(errors, ["task.run: no reply came within 0.5 s"])


class FullDisk:
    """A stdout on a full disk."""

    def write(self, _):
        raise OSError(errno.ENOSPC, "No space left on device")

    flush = lambda self: self.write("")  # noqa: E731


class DiskFailureTest(NoReplyCase):
    """#14192: a failed write during a stop never keeps the node, the link or the agent alive."""

    def no_reply(self, task, prepare):
        """A no-reply stop on the first task or on a follow-up, with `prepare` breaking the disk before it."""
        if task == "first":
            self.launch(FAKE_TCODE_NO_REPLY="[1]")
            prepare(1)
            self.agent.task_reply_limit_s = SHORT_LIMIT_S
            self.thread.start()
        else:
            self.start(FAKE_TCODE_NO_REPLY="[2]")
            prepare(2)
            self.agent.task_reply_limit_s = SHORT_LIMIT_S
            self.assertIs(self.follow_up()["ok"], False)
        self.wait_for(lambda: self.agent.state.get("stop"), "the stop")
        self.thread.join(20)
        self.assertFalse(self.thread.is_alive(), "the agent must exit")
        self.assertFalse(pid_alive(self.agent.state["local_serve_pid"]), "the serve process must be gone")
        self.assertEqual(self.agent.state["stop"]["by"], "no-reply")
        self.assertEqual(self.agent.state["cleanup"]["result"], "clean")

    def each_task(self, check):
        for task in ("first", "follow-up"):
            with self.subTest(task=task):
                self.rpc_log.write_text("")
                check(task)

    def test_a_failed_patch_write_does_not_stop_the_stop(self):
        def check(task):
            self.no_reply(task, lambda n: self.rd.patch.mkdir())        # a directory: every write of it fails
            state = self.state()
            self.assertIs(state["stop"]["patch_saved"], False)
            self.assertIn("save the patch failed", state["stop"]["errors"][0])
            self.assertEqual(state["tasks"][-1]["status"], "failed")
            self.assertEqual(self.metrics()["run"]["work_status"], "failed")

        self.each_task(check)

    def test_a_failed_run_json_save_does_not_stop_the_stop_and_is_retried_at_the_agents_end(self):
        def check(task):
            def prepare(n):
                real = self.rd.save

                def save(state):
                    if self.task_runs() >= n and not self.agent.stop.is_set():
                        raise OSError(errno.ENOSPC, "No space left on device")
                    real(state)

                self.rd.save = save

            self.no_reply(task, prepare)
            state = self.state()
            self.assertIn("save run.json failed", " ".join(state["stop"]["errors"]))
            self.assertEqual(state["tasks"][-1]["status"], "failed")

        self.each_task(check)

    def test_a_disk_full_for_every_write_still_ends_the_run_and_nothing_says_done(self):
        def check(task):
            def prepare(n):
                def full(real):
                    def write(*args):
                        if self.task_runs() >= n:
                            raise OSError(errno.ENOSPC, "No space left on device")
                        return real(*args)
                    return write

                self.rd.save = full(self.rd.save)
                self.rd.patch.mkdir()
                metrics.write_atomic = full(real_write)

            real_write = metrics.write_atomic
            with contextlib.redirect_stdout(FullDisk()), mock.patch.object(metrics, "write_atomic", real_write):
                self.no_reply(task, prepare)
            errors = " ".join(self.agent.state["stop"]["errors"])
            for what in ("save the patch", "write metrics.json", "save run.json"):
                self.assertIn(f"{what} failed", errors)
            self.assertNotEqual(self.statuses()[-1], "done")
            self.assertFalse(self.rd.metrics.exists() and self.metrics()["run"]["work_status"] == "done")

        self.each_task(check)

    def test_a_follow_up_whose_record_cannot_be_saved_is_not_sent(self):
        self.start()
        real = self.rd.save
        self.rd.save = mock.Mock(side_effect=OSError(errno.ENOSPC, "No space left on device"))
        self.assertIn("No space left", self.follow_up()["error"])
        self.rd.save = real
        self.assertEqual(self.task_runs(), 1)
        self.assertEqual([t["status"] for t in self.agent.state["tasks"]], ["done", "failed"])


if __name__ == "__main__":
    unittest.main()
