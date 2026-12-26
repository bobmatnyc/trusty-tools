"""A run whose work is done ends by itself (#14187).

Why: a completion is one more way to end a run, so it must leave nothing behind and must not race an operator.
What: the idle rule on a fake clock; the real agent over `tests/fake_evo.py`: a finished run, a follow-up and a steer
inside the wait, a request at the moment of the end, every stop during the automatic test step, a failure at each step
of the automatic end, and the signer's own end.
Test: this file.
"""
# #14187: completion.

import errno
import json
import os
import shutil
import signal
import threading
import time
import types
import unittest
from unittest import mock

from tc_run import cli, completion, ctl, ops
from tc_run.agent import Agent
from tc_run.gate import RunEnding
from tests import test_stop_paths
from tests.test_signer_state import RealSigner
from tests.test_stop_paths import NodeCase, RealAgentCase, setUpModule, wait_until  # noqa: F401 - the known_hosts

LIMIT_S = 60.0          # a bound for a loaded host, never an expected duration
SHORT = {"FAKE_TCODE_SLICES": 1, "FAKE_TCODE_SLICE_S": 0.05}


class RuleTest(unittest.TestCase):
    """How long a completed run waits, on a fake clock."""

    def setUp(self):
        self.now = 100.0
        clock = mock.patch.object(completion.time, "monotonic", lambda: self.now)
        clock.start()
        self.addCleanup(clock.stop)
        self.task = {"status": "running"}
        self.agent = types.SimpleNamespace(state={"tasks": [self.task], "follow_up_wait_s": 60}, ending=False)
        self.rule = completion.Completion(self.agent)

    def due_after(self, seconds):
        self.now += seconds
        return self.rule.due()

    def test_a_running_task_or_no_task_is_never_complete(self):
        self.assertFalse(self.due_after(0) or self.due_after(10_000))
        self.agent.state["tasks"] = []
        self.assertFalse(self.due_after(0) or self.due_after(10_000))

    def test_each_end_of_the_last_task_starts_the_wait(self):
        for status in ("done", "failed", "cancelled"):
            with self.subTest(status=status):
                self.rule, self.task["status"] = completion.Completion(self.agent), status
                self.assertEqual([self.due_after(s) for s in (0, 59, 1)], [False, False, True])

    def test_a_request_holds_the_run_and_starts_the_wait_again(self):
        self.task["status"] = "done"
        self.assertFalse(self.due_after(0) or self.due_after(59))
        with self.rule.request():
            self.assertFalse(self.due_after(10_000), "a request is being served")
        self.assertEqual([self.due_after(s) for s in (0, 59, 1)], [False, False, True])

    def test_a_request_that_fails_does_not_hold_the_run_for_ever(self):
        self.task["status"] = "done"
        with self.assertRaises(ValueError), self.rule.request():
            raise ValueError
        self.assertEqual([self.due_after(s) for s in (0, 60)], [False, True])

    def test_a_complete_run_takes_no_request(self):
        self.task["status"] = "done"
        self.assertEqual([self.due_after(s) for s in (0, 60)], [False, True])
        with self.assertRaisesRegex(RunEnding, "complete and is ending"), self.rule.request():
            self.fail("served")

    def test_a_run_that_is_being_stopped_is_not_completed(self):
        self.task["status"], self.agent.ending = "done", True
        self.assertFalse(self.due_after(0) or self.due_after(10_000))

    def test_the_wait_is_a_bounded_option_kept_in_the_record(self):
        def state(*extra):
            return cli.new_state(cli._parser().parse_args(
                ["start", "--node", "local", "--repo", "/tmp", "--sha", "HEAD", "--task", "t", "--test", "true", *extra]), "r1")

        self.assertEqual(state()["follow_up_wait_s"], completion.DEFAULT_WAIT_S)
        for good in ("0", "600"):
            self.assertEqual(state("--follow-up-wait-s", good)["follow_up_wait_s"], float(good))
        for bad in ("-1", "601", "nan", "inf"):
            with self.subTest(bad=bad), self.assertRaisesRegex(cli.UsageError, "--follow-up-wait-s must be"):
                state("--follow-up-wait-s", bad)


class CompletionCase(NodeCase):
    def launch(self, wait_s=0.2, test="true", **fake):
        """The agent, on a thread of this process, over a fresh node."""
        shutil.rmtree(self.runs, True)
        self.new_node(**{**SHORT, **fake})
        self.runs.mkdir()
        _, self.rd, state = cli.register(cli._parser().parse_args(self.start_args()))
        state.update(follow_up_wait_s=wait_s, test=test)
        self.rd.save(state)
        self.agent = Agent(self.rd)
        self.agent.log = lambda msg: None
        self.thread = threading.Thread(target=self.agent.main, daemon=True)
        self.addCleanup(self.end_agent, self.agent, self.thread)

    def run_to_its_end(self, **kw):
        self.launch(**kw)
        self.thread.start()
        self.join()

    def join(self):
        self.thread.join(LIMIT_S)
        self.assertFalse(self.thread.is_alive(), "nobody stopped the run, and it did not end by itself")

    def done(self, count=1):
        tasks = self.agent.state["tasks"]
        return len(tasks) == count and tasks[-1]["status"] == "done"

    def ask(self, op, **fields):
        try:
            return ctl.request(self.rd.ctl_sock, op, timeout=LIMIT_S, **fields)
        except OSError as exc:
            return {"ok": False, "error": f"no agent: {exc}"}

    def status(self):
        code, out, err = self.verb("status", self.rd.path.name)
        self.assertEqual(code, 0, out + err)
        return dict(line.split("=", 1) for line in out.splitlines())

    def assert_completed(self, statuses, cleanup="clean"):
        state = self.rd.load()
        self.assertEqual((state["stop"] or {}).get("by"), "completion", state["stop"])
        self.assertEqual([t["status"] for t in state["tasks"]], statuses)
        self.assertEqual(state["cleanup"]["result"], cleanup)
        said = self.status()
        self.assertEqual((said["stop.by"], said["cleanup"]), ("completion", cleanup))
        self.assertIsNotNone(self.agent.tunnel.poll())
        return state

    def in_test_step(self):
        """The commands of a test step that says when it runs, and lasts until `go` exists."""
        self.at, self.go = self.tmp / "at-test", self.tmp / "go-test"
        for path in (self.at, self.go):
            path.unlink(missing_ok=True)
        return f"touch {self.at}; while ! test -e {self.go}; do sleep 0.05; done"


class FinishedRunTest(CompletionCase):
    def test_a_finished_run_tests_its_patch_and_tears_down_by_itself(self):
        for final, status in (("finished", "done"), ("failed", "failed")):
            with self.subTest(final=final):
                self.run_to_its_end(FAKE_TCODE_FINAL=final, test="exit 3")
                self.assert_nothing_left()
                state = self.assert_completed([status])
                self.assertTrue(self.rd.patch.read_bytes())
                self.assertEqual((state["stop"]["patch_saved"], state["stop"]["errors"]), (True, []))
                self.assertEqual((state["test_run"]["exit_code"], bool(state["finalized_at"])), (3, True))
                self.assertEqual(state["records"]["state"], "complete")
                self.assertIsNone(state["node_error"])
                doc = json.loads(self.rd.metrics.read_text())
                self.assertEqual((doc["teardown"], doc["run"]["node"]["status"], doc["run"]["work_status"]),
                                 ({"result": "clean", "leftover": []}, "decommissioned", status))
                self.assertIs(doc["cost"]["is_final"], True)
                before = self.rd.metrics.read_bytes()
                for verb, want in (("stop", "stopped:completion"), ("finalize", "already finalized"),
                                   ("teardown", "clean (already torn down")):
                    code, out, err = self.verb(verb, state["run_id"])
                    self.assertEqual((code, want in out), (0, True), out + err)
                self.assertEqual(self.rd.metrics.read_bytes(), before)

    def test_a_follow_up_in_the_wait_runs_and_only_then_the_run_ends(self):
        self.launch(wait_s=6)
        self.thread.start()
        self.assertTrue(wait_until(self.done, LIMIT_S))
        self.assertIs(self.ask("follow_up", text="more")["ok"], True)
        self.join()
        self.assertEqual(self.assert_completed(["done", "done"])["records"]["state"], "complete")
        self.assert_nothing_left()

    def test_a_steer_in_the_wait_starts_it_again(self):
        self.launch(wait_s=4)
        self.thread.start()
        self.assertTrue(wait_until(self.done, LIMIT_S))
        for _ in range(6):                              # longer than the wait in all
            time.sleep(1)
            self.assertIs(self.ask("send", text="x")["ok"], True)
        self.join()
        self.assert_completed(["done"])

    def test_no_verb_says_clean_while_the_agent_lives(self):
        self.launch()
        hold, finish = threading.Event(), self.agent.finish
        self.addCleanup(hold.set)
        self.agent.finish = lambda: (hold.wait(LIMIT_S), finish())
        self.thread.start()
        self.assertTrue(wait_until(lambda: (self.rd.load().get("cleanup") or {}).get("result") == "clean", LIMIT_S))
        said = self.status()
        self.assertEqual((said["stop.by"], said["cleanup"]), ("completion", "ending (the agent has not ended yet)"))
        hold.set()
        self.join()
        self.assertEqual(self.status()["cleanup"], "clean")


class RaceTest(CompletionCase):
    def test_a_request_during_the_automatic_end_is_refused_at_once(self):
        self.launch(test=self.in_test_step())
        self.thread.start()
        self.assertTrue(wait_until(self.at.exists, LIMIT_S), "the test step was not reached")
        self.assertIsNotNone(self.agent.tunnel.poll(), "the model link is cut before the test step")
        self.assertIsNotNone(self.agent.forwarder.poll())
        begun = time.monotonic()
        for op in ("send", "follow_up", "cancel", "finalize"):
            answer = self.ask(op, text="more")
            self.assertIn("complete and is ending by itself", answer.get("error", ""), op)
        self.assertLess(time.monotonic() - begun, 20, "a refusal waited for the test step")
        self.assertNotIn("clean", self.status()["cleanup"])
        self.go.touch()
        self.join()
        self.assert_completed(["done"])

    def test_a_follow_up_at_the_moment_of_the_end_runs_or_is_refused(self):
        """Whoever is first, no task is lost: an accepted one runs to its end, a refused one leaves no trace."""
        seen = set()
        for delay in (0.6, 0.9, 1.0, 1.05, 1.1, 1.2, 1.5, 2.0):
            with self.subTest(delay=delay):
                self.launch(wait_s=0.5)
                self.thread.start()
                self.assertTrue(wait_until(self.done, LIMIT_S))
                time.sleep(delay)
                answer = self.ask("follow_up", text="more")
                self.join()
                self.assert_nothing_left()
                seen.add(answer["ok"])
                state = self.assert_completed(["done", "done"] if answer["ok"] else ["done"])
                self.assertEqual(state["records"]["state"], "complete")

    def test_a_stop_at_the_moment_of_the_end_leaves_nothing(self):
        for delay in (0.5, 0.9, 1.0, 1.1, 1.3, 1.6, 2.0):
            with self.subTest(delay=delay):
                self.launch(wait_s=0.5)
                self.thread.start()
                self.assertTrue(wait_until(self.done, LIMIT_S))
                time.sleep(delay)
                code, out, err = self.verb("stop", self.rd.path.name)
                self.assertEqual((code, "cleanup:clean" in out), (0, True), out + err)
                self.join()
                self.assert_nothing_left()
                state = self.rd.load()
                self.assertIn(state["stop"]["by"], ("operator", "completion"))
                self.assertEqual((state["tasks"][0]["status"], state["stop"]["patch_saved"]), ("done", True))

    def test_every_stop_ends_the_automatic_test_step(self):
        for by, fire in (("operator", lambda: self.verb("stop", self.rd.path.name)),
                         ("operator", lambda: self.verb("teardown", self.rd.path.name)),
                         ("deadline", lambda: self.agent.enforce_deadline()),
                         ("signal", lambda: self.agent.on_signal(signal.SIGTERM, None)),
                         ("node", lambda: self.agent.on_eof(3))):
            with self.subTest(by=by):
                self.launch(test=self.in_test_step())
                self.thread.start()
                self.assertTrue(wait_until(self.at.exists, LIMIT_S), "the test step was not reached")
                fire()
                self.join()
                self.assert_nothing_left()
                state = self.rd.load()
                self.assertEqual((state["stop"]["by"], state["cleanup"]["result"]), (by, "clean"))
                self.assertEqual((state["test_run"], state["finalized_at"]), (None, None), "a cut test is no result")
                self.assertEqual(state["stop"]["errors"], [], "the cut is the stop's, not a failure of the test step")
                self.assertTrue(self.rd.patch.read_bytes())

    def test_the_signers_end_during_the_automatic_test_step_does_not_fail_the_run(self):
        self.launch(test=self.in_test_step())
        self.thread.start()
        self.assertTrue(wait_until(self.at.exists, LIMIT_S), "the test step was not reached")
        with open(self.tmp / "signer.jsonl", "a", encoding="utf-8") as log:
            log.write('{"event": "stop", "reason": "signal"}\n')
        time.sleep(1.5)                                 # three polls of the signer watch
        self.go.touch()
        self.join()
        self.assertEqual(self.assert_completed(["done"])["test_run"]["exit_code"], 0)


class FailureTest(CompletionCase):
    """A failure in the middle of the automatic end: it is recorded, the run still ends, and nothing reads as clean."""

    def test_a_removal_that_is_not_proven_never_reads_as_clean(self):
        for fail, want in (("ls -A", "unproven"), ("volume ls", "unproven"), ("rmdir", "leftovers")):
            with self.subTest(fail=fail):
                self.launch()
                (self.evo / "fail").write_text(fail)
                self.thread.start()
                self.join()
                state = self.assert_completed(["done"], cleanup=want)
                self.assertEqual(state["node_status"], "failed")
                self.assertEqual(state["teardown"]["result"], "failed" if want == "unproven" else "leftovers")
                self.assertIsNot(json.loads(self.rd.metrics.read_text())["teardown"]["result"], "clean")
                self.assertEqual(state["test_run"]["exit_code"], 0, "the test ran before the removal")
                (self.evo / "fail").unlink()
                code, out, err = self.verb("cleanup", state["run_id"])
                self.assertEqual((code, "cleanup:clean" in out), (0, True), out + err)
                self.assertEqual(self.status()["cleanup"], "clean")
                self.assert_nothing_left()

    def test_a_patch_that_cannot_be_read_is_recorded_and_the_run_still_ends(self):
        self.launch()
        (self.evo / "fail").write_text("git diff")
        self.thread.start()
        self.join()
        state = self.assert_completed(["done"])
        self.assertEqual((state["stop"]["patch_saved"], state["finalized_at"], state["test_run"]), (False, None, None))
        self.assertIn("finalize saved no patch", " ".join(state["stop"]["errors"]))
        self.assertIn("finalize saved no patch", self.status()["stop.error"])
        self.assert_nothing_left()

    def test_a_finalize_that_fails_is_recorded_and_the_run_still_ends(self):
        full = OSError(errno.ENOSPC, "No space left on device")
        for name in ("run_test_step", "fetch_transcript"):
            with self.subTest(step=name):
                self.launch()
                real, calls = getattr(ops, name), []

                def fails(*args, real=real, calls=calls):
                    if threading.current_thread() is self.thread:       # the automatic end, not the task's own fetch
                        calls.append(1)
                        raise full
                    return real(*args)

                with mock.patch.object(ops, name, fails):
                    self.thread.start()
                    self.join()
                self.assertTrue(calls)
                state = self.assert_completed(["done"])
                self.assertIn("finalize failed: OSError", state["stop"]["errors"][0])
                self.assertEqual((state["stop"]["patch_saved"], state["finalized_at"]), (True, None))
                self.assert_nothing_left()
                code, out, err = self.verb("finalize", state["run_id"])     # the saved patch can still be tested
                self.assertEqual((code, "test exit 0" in out), (0, True), out + err)

    def test_a_test_step_with_no_result_is_named(self):
        self.launch()
        (self.evo / "fail").write_text("TC_TEST=")
        self.thread.start()
        self.join()
        state = self.assert_completed(["done"])
        self.assertIn("the test step gave no exit code", state["stop"]["errors"][0])
        self.assertIsNone(state["test_run"]["exit_code"])
        self.assert_nothing_left()


class SignerEndTest(RealSigner, CompletionCase):
    def test_a_completed_run_names_a_signer_that_lives_and_later_its_end(self):
        """tc-run never ends the signer; the operator or its own deadline does. `status` says which it is."""
        log = self.tmp / "signer.jsonl"
        log.unlink()
        proc = self.start_signer(log)
        self.run_to_its_end()
        self.assert_completed(["done"])
        said = self.status()
        self.assertIn(f"alive (pid {proc.pid}", said["signer"])
        self.assertIn("no tunnel on this host reaches it", said["signer"])
        self.assertTrue(said["fully_decommissioned"].startswith("no"))
        proc.terminate()
        proc.wait(LIMIT_S)
        said = self.status()
        self.assertEqual((said["signer"], "fully_decommissioned" in said, said["cleanup"]), ("ended", False, "clean"))


class StartTest(RealAgentCase):
    def test_a_run_that_completes_at_once_is_a_good_start_and_needs_no_verb(self):
        self.new_node(**SHORT)

        def order(launch, rd):
            """`start` reads the run only after its agent has gone."""
            self.rd, agent = rd, launch()
            agent.wait(LIMIT_S)
            return agent

        code, out, err = test_stop_paths.NotGoneTest.start_with(self, order, "--follow-up-wait-s", "0")
        self.assertEqual((code, out.strip()), (0, self.rd.path.name), err)
        self.assertEqual(self.rd.load()["stop"]["by"], "completion")
        self.assert_nothing_left()


if __name__ == "__main__":
    unittest.main()
