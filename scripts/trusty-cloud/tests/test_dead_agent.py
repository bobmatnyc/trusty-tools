"""A run whose agent died without recording its end is incomplete in every verb's report (#14192).

Why: `events_lost` was only in the agent's memory; after a disk that stayed full, a later verb wrote partial calls
and latency sums as complete, the task stayed `running`, and `finalize` refused for ever.
What: the real CLI and a real agent process over `tests/fake_tcode.py`. A run directory with no write permission
stands for the full disk: every save fails, also the agent's last one. The permission comes back for the recovery.
Test: this file.
"""
# #14192: runs with incomplete records.

import contextlib
import io
import json
import os
import shutil
import signal
import unittest
from unittest import mock

from tc_run import cli, metrics, ops
from tc_run.local_node import LocalNode
from tc_run.rundir import RunDir, pid_alive
from tests import test_flow

VERBS = ("status", "watch", "stop", "finalize", "teardown", "cleanup")
LONG = {"FAKE_TCODE_SLICES": "100000", "FAKE_TCODE_SLICE_S": "0.05"}


class DeadAgentCase(test_flow.FlowTest):
    """The flow harness; `load_tests` below keeps its own tests from running twice."""

    def setUp(self):
        super().setUp()
        self.addCleanup(self.disk, full=False)

    def tearDown(self):
        self.disk(full=False)
        super().tearDown()

    def disk(self, full):
        if self.run_id and self.run_dir().exists():
            os.chmod(self.run_dir(), 0o500 if full else 0o700)
            if (self.run_dir() / "events.jsonl").exists():
                os.chmod(self.run_dir() / "events.jsonl", 0o400 if full else 0o600)

    def state(self):
        return json.loads((self.run_dir() / "run.json").read_text())

    def doc(self, name="metrics.json"):
        return json.loads((self.run_dir() / name).read_text())

    def running(self, task):
        """A healthy run in the middle of its first task or of a follow-up."""
        if task == "first":
            self.env["TC_RUN_LOCAL_SERVE"] = self.serve(**LONG)
            self.start()
        else:
            self.env["TC_RUN_LOCAL_SERVE"] = self.serve(FAKE_TCODE_SLICES="40", FAKE_TCODE_SLICE_S="0.05")
            self.start()
            self.wait_for(lambda: self.state()["tasks"][-1]["status"] == "done", "the first task's end")
            self.wait_for(lambda: (self.run_dir() / "metrics.json").exists()
                          and self.doc()["usage"]["pm"]["turns"] != "unknown", "the first task's totals")
            self.tc("follow-up", self.run_id, "more")
        seen = len(self.events())
        self.wait_for(lambda: len(self.events()) >= seen + 6, "some recorded events")
        self.assertEqual(self.state()["tasks"][-1]["status"], "running")

    def dead(self, task):
        """The agent ended on a full disk that stayed full: run.json still says `running`, with no mark."""
        self.running(task)
        pid = self.state()["agent_pid"]
        self.disk(full=True)
        self.wait_for(lambda: not pid_alive(pid), "the agent's end", limit=60)
        state = self.state()
        self.assertEqual((state["tasks"][-1]["status"], state["records"]["state"]), ("running", "open"))

    def assert_incomplete_on_disk(self):
        state, doc, extra = self.state(), self.doc(), self.doc("measurements.json")
        self.assertEqual((state["tasks"][-1]["status"], doc["calls"], extra["model_latency"]["sum_ms"]),
                         ("failed", "unknown", "unknown"))
        self.assertEqual(state["records"]["state"], "incomplete")
        self.assertTrue(state["records"]["why"])
        self.assertEqual(metrics.validate(doc), [])
        self.assertEqual(doc["run"]["work_status"], "failed")
        self.assertEqual(doc["calls"], "unknown")
        for role in ("pm", "coder"):
            self.assertEqual(set(doc["usage"][role].values()), {"unknown"})
        self.assertEqual({doc["cost"][k] for k in ("pm_usd", "coder_usd", "model_usd", "total_usd")}, {"unknown"})
        self.assertEqual(extra["model_calls"], "unknown")
        self.assertEqual(set(extra["model_latency"].values()), {"unknown"})


class DeadAgentTest(DeadAgentCase):
    def check_every_verb(self, task):
        self.dead(task)
        self.disk(full=False)
        saved = self.tmp / "saved"
        shutil.copytree(self.run_dir(), saved, ignore=shutil.ignore_patterns("ctl.sock"))
        for verb in VERBS:
            with self.subTest(task=task, verb=verb):
                shutil.rmtree(self.run_dir())
                shutil.copytree(saved, self.run_dir())
                proc = self.tc(verb, self.run_id, check=False)
                self.assert_incomplete_on_disk()
                self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
                self.assertIn("records incomplete:", proc.stderr)
                status = self.status()
                self.assertEqual(status["run.work_status"], "failed")
                self.assertIn("incomplete", status["records"])
                self.assertIn("test exit 0", self.tc("finalize", self.run_id).stdout if verb != "finalize"
                              else proc.stdout)
                self.assertIn("already finalized", self.tc("finalize", self.run_id).stdout)
                self.assert_incomplete_on_disk()

    def test_every_verb_marks_a_first_task_after_the_disk_recovers(self):
        self.check_every_verb("first")

    def test_every_verb_marks_a_follow_up_after_the_disk_recovers(self):
        self.check_every_verb("follow-up")

    def test_a_verb_that_cannot_save_the_mark_says_so_and_shows_no_figure_as_complete(self):
        self.dead("first")
        for verb in VERBS:
            with self.subTest(verb=verb):
                proc = self.tc(verb, self.run_id, check=False)
                self.assertEqual(proc.returncode, 1, proc.stdout + proc.stderr)
                self.assertIn("records incomplete:", proc.stderr)
                self.assertIn("the mark could not be saved", proc.stderr)
                if verb == "status":            # `watch` prints the recorded events, which hold the word
                    self.assertIn("records=incomplete", proc.stdout)
                    self.assertNotIn("running", proc.stdout)
        self.assertEqual(self.state()["tasks"][-1]["status"], "running")
        self.disk(full=False)
        self.tc("stop", self.run_id)
        self.assert_incomplete_on_disk()

    def test_metrics_that_cannot_be_replaced_are_set_aside(self):
        self.dead("follow-up")
        self.disk(full=False)
        with mock.patch.dict(os.environ, self.env), mock.patch.object(metrics, "write_atomic", side_effect=OSError("full")), \
                contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()) as err:
            self.assertEqual(cli.main(["status", self.run_id]), 1)
        self.assertIn("metrics.json could not be written", err.getvalue())
        self.assertFalse((self.run_dir() / "metrics.json").exists())
        self.assertFalse((self.run_dir() / "measurements.json").exists())
        self.assertEqual(self.state()["tasks"][-1]["status"], "failed")
        self.tc("finalize", self.run_id)
        self.assert_incomplete_on_disk()

    def test_a_dead_agents_pid_taken_by_another_process_does_not_hide_its_end(self):
        self.dead("first")
        self.disk(full=False)
        (self.run_dir() / "run.json").write_text(json.dumps({**self.state(), "agent_pid": os.getpid()}))
        self.tc("status", self.run_id)
        self.assert_incomplete_on_disk()

    def test_a_dead_agent_has_its_model_link_cut_before_the_removal(self):
        self.dead("first")
        self.disk(full=False)
        for verb in ("stop", "teardown", "cleanup"):
            with self.subTest(verb=verb):
                order = []
                with mock.patch.dict(os.environ, self.env), contextlib.redirect_stdout(io.StringIO()), \
                        contextlib.redirect_stderr(io.StringIO()), \
                        mock.patch.object(ops, "end_tunnel", lambda _: order.append("cut")), \
                        mock.patch.object(LocalNode, "remove", lambda _: order.append("remove")):
                    cli.main([verb, self.run_id])
                self.assertEqual(order, ["cut", "remove"])


class LiveAgentTest(DeadAgentCase):
    def test_a_stop_whose_agent_cannot_save_says_so(self):
        self.start()
        self.wait_for(lambda: self.state()["tasks"][-1]["status"] == "done", "the task's end")
        self.disk(full=True)
        proc = self.tc("stop", self.run_id, check=False)
        self.assertEqual(proc.returncode, 1, "#14192: a verb that could not save the run's end has failed")
        self.assertIn("save run.json failed", proc.stderr)

    def test_a_healthy_running_task_is_left_unchanged(self):
        for task in ("first", "follow-up"):
            with self.subTest(task=task):
                self.running(task)
                pid = self.state()["agent_pid"]
                os.kill(pid, signal.SIGSTOP)            # alive, but it answers nothing: still not dead
                self.addCleanup(lambda p=pid: pid_alive(p) and os.kill(p, signal.SIGCONT))
                before = (self.run_dir() / "run.json").read_bytes()
                for verb in ("status", "watch"):
                    self.assertNotIn("incomplete", "".join(self.tc(verb, self.run_id).stderr))
                self.assertEqual((self.run_dir() / "run.json").read_bytes(), before)
                os.kill(pid, signal.SIGCONT)
                self.assertEqual(self.status()["run.work_status"], "running")
                self.assertEqual(self.status()["records"], "open")
                self.assertIn("still running", self.tc("finalize", self.run_id, check=False).stderr)
                state, seen = self.state(), len(self.events())
                self.assertEqual((state["tasks"][-1]["status"], state["records"]["state"], state.get("stop")),
                                 ("running", "open", None))
                self.wait_for(lambda: len(self.events()) > seen, "the run to go on")
                self.tc("teardown", self.run_id)

    def test_a_task_that_ends_while_a_verb_looks_is_not_marked(self):
        """The verb read `running`, then the agent recorded `done` and went."""
        self.start()
        self.wait_for(lambda: self.state()["tasks"][-1]["status"] == "done", "the task's end")
        self.tc("stop", self.run_id)
        self.wait_for(lambda: not pid_alive(self.state()["agent_pid"]), "the agent's end")
        late = self.state()
        early = json.loads(json.dumps(late))
        early["tasks"][-1]["status"], early["records"] = "running", {"format": 2, "state": "open"}
        real, reads = RunDir.load, []

        def load(rd):
            reads.append(1)
            return early if len(reads) == 1 else real(rd)

        with mock.patch.dict(os.environ, self.env), mock.patch.object(RunDir, "load", load), \
                contextlib.redirect_stdout(io.StringIO()) as out:
            self.assertEqual(cli.main(["status", self.run_id]), 0)
        self.assertIn("run.work_status=done", out.getvalue())
        self.assertEqual(self.state(), late)

    def test_teardown_and_cleanup_of_a_running_task_end_it_through_the_one_stop(self):
        for verb in ("teardown", "cleanup"):
            with self.subTest(verb=verb):
                self.running("first")
                self.tc(verb, self.run_id)
                state = self.state()
                self.assertEqual((state["stop"]["by"], state["tasks"][-1]["status"]), ("operator", "cancelled"))
                self.assertEqual(state["records"]["state"], "complete")
                self.assertEqual(self.doc()["teardown"], {"result": "clean", "leftover": []})
                self.assertFalse(pid_alive(state["local_serve_pid"]))


def load_tests(loader, _tests, _pattern):
    """Only this file's own tests: the harness class brings `test_flow`'s along."""
    suite = unittest.TestSuite()
    for case in (DeadAgentTest, LiveAgentTest):
        suite.addTests(case(name) for name in vars(case) if name.startswith("test_"))
    return suite


if __name__ == "__main__":
    unittest.main()
