"""A run whose work is done ends by itself (#14187).

Why: a completion is one more way to end a run, so it must leave nothing behind and must not race an operator.
What: the idle rule on a fake clock; the real agent over `tests/fake_evo.py`: a finished run, a follow-up and a steer
inside the wait, a request at the moment of the end, every stop during the automatic test step, a failure at each step
of the automatic end, and the signer's own end.
Test: this file.
"""
# #14187: completion.

import datetime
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

from tc_run import cli, completion, ctl, nodes, ops, signer_end, stops
from tc_run.agent import Agent
from tc_run.gate import RunEnding
from tc_run.rundir import now_iso, now_utc, parse_iso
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

    def sign_off(self, line):
        """One line of the signer, written now."""
        with open(self.tmp / "signer.jsonl", "a", encoding="utf-8") as log:
            log.write(json.dumps({"time": now_iso().replace("Z", "+00:00"), **line}) + "\n")

    def leave(self, seconds):
        """`seconds` are left of a 120 s deadline, whose stop comes 12 s before it."""
        begun = (now_utc() - datetime.timedelta(seconds=120 - seconds)).isoformat()
        with self.agent.lock:
            self.agent.state["times"]["started"], self.agent.state["deadline_s"] = begun, 120

    def used(self, state):
        """Seconds from the start to the record of the last proof that the node is empty; later than `ended`."""
        return (parse_iso(state["cleanup"]["at"]) - parse_iso(state["times"]["started"])).total_seconds()

    def ended(self, state):
        """Seconds from the start to the end of the run's last container, by the node's own log (#14479)."""
        lines = [line.split() for line in (self.evo / "gone").read_text().splitlines()]
        at = {name: float(when) for when, name in lines if name.startswith(state["container"])}
        self.assertEqual(set(at), {state["container"], state["container"] + "-fwd"})
        self.assertGreaterEqual(self.used(state), max(at.values()) - parse_iso(state["times"]["started"]).timestamp(),
                                "the proof is older than the removal")
        return max(at.values()) - parse_iso(state["times"]["started"]).timestamp()

    def signer_gone(self):
        self.assertTrue(wait_until(lambda: self.agent.completion.signer_gone or self.agent.ending, LIMIT_S))
        self.assertFalse(self.agent.ending, "the signer's end failed the run")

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
                self.assertIs(doc["cost"]["is_final"], True, "#14626: its signer has ended with no call in flight")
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
        self.sign_off({"event": "stop", "reason": "signal"})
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
                if fail == "rmdir":
                    (self.evo / "keeps").touch()        # #14692: else the tunnel's own text removes the folder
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
        patch = self.rd.patch.read_bytes()
        for _ in range(2):                              # the node still does not answer: refused, and not for ever
            code, out, err = self.verb("finalize", state["run_id"])
            self.assertEqual(code, 1, out + err)
            self.assertIn("the test step gave no exit code: ", err)
            self.assertIn("failed", err)
        (self.evo / "fail").unlink()
        code, out, err = self.verb("finalize", state["run_id"])
        self.assertEqual((code, "test exit 0" in out), (0, True), out + err)
        self.assertEqual(self.rd.load()["test_run"]["exit_code"], 0)
        self.assertEqual(json.loads(self.rd.metrics.read_text())["test"]["exit_code"], 0)
        self.assertEqual((self.rd.patch.read_bytes(), self.status()["cleanup"]), (patch, "clean"))
        before = self.rd.metrics.read_bytes()
        code, out, err = self.verb("finalize", state["run_id"])
        self.assertEqual((code, "already finalized" in out), (0, True), out + err)
        self.assertEqual(self.rd.metrics.read_bytes(), before)


class UnsavedPatchTest(CompletionCase):
    """The node holds the only copy of a patch that is not saved: the automatic end leaves it there."""

    def setUp(self):
        super().setUp()
        fast = mock.patch.object(completion, "PATCH_RETRY_S", 0.2, create=True)
        fast.start()
        self.addCleanup(fast.stop)

    def hold(self, **state):
        """A finished run whose patch cannot be read, some tries later."""
        self.launch()
        self.rd.save({**self.rd.load(), **state})
        self.agent.state.update(state)
        (self.evo / "fail").write_text("git diff")
        self.thread.start()
        self.assert_held()

    def assert_held(self):
        done = lambda: "patch" in self.status() or self.agent.ending        # noqa: E731
        self.assertTrue(wait_until(done, LIMIT_S), "the run neither ended nor said why not")
        time.sleep(1)                                   # more tries
        self.assertFalse(self.agent.ending, "the run ended with an unsaved patch")
        self.assertTrue(self.thread.is_alive())
        self.assertIn(self.rd.load()["container"], self.node_state()["containers"])
        self.assertIsNotNone(self.agent.tunnel.poll(), "the model link stays cut")
        self.assertIsNotNone(self.agent.forwarder.poll())
        said = self.status()
        for text in ("NOT SAVED (", "tries again every", "the only copy", "tc-run stop", "At the deadline"):
            self.assertIn(text, said["patch"])
        self.assertEqual(said["cleanup"], "not started (the patch is not saved)")
        self.assertNotIn("stop.by", said)

    def test_the_run_ends_as_usual_once_the_patch_is_saved(self):
        self.hold()
        for op in ("send", "follow_up", "finalize", "cancel"):
            self.assertIn("NOT SAVED (", self.ask(op, text="x").get("error", ""), op)
        (self.evo / "fail").unlink()
        self.join()
        state = self.assert_completed(["done"])
        self.assertEqual((state["stop"]["patch_saved"], state["stop"]["errors"], state["test_run"]["exit_code"]),
                         (True, [], 0))
        self.assertTrue(self.rd.patch.read_bytes())
        self.assert_nothing_left()

    def test_a_full_disk_here_does_not_cost_the_patch(self):
        self.launch()
        full, real = [True], stops.write_atomic

        def write(path, data):
            if full:
                raise OSError(errno.ENOSPC, "No space left on device")
            real(path, data)

        with mock.patch.object(stops, "write_atomic", write), mock.patch.object(ops, "write_atomic", write):
            self.thread.start()
            self.assert_held()
            self.assertIn("No space left", self.status()["patch"])
            full.clear()
            self.join()
        self.assertTrue(self.rd.patch.read_bytes())
        self.assertIs(self.assert_completed(["done"])["stop"]["patch_saved"], True)

    def test_the_deadline_still_ends_the_run_and_says_that_the_patch_is_lost(self):
        self.hold(deadline_s=12)
        self.join()                                     # nobody else ends it
        state = self.rd.load()
        self.assertEqual((state["stop"]["by"], state["stop"]["patch_saved"], state["node_status"]),
                         ("deadline", False, "failed"))
        self.assertIn("the patch was never saved (", self.status()["stop.error"])
        self.assert_nothing_left()

    def test_an_operators_verbs_end_it_as_before(self):
        for verb in ("stop", "teardown", "cleanup"):
            with self.subTest(verb=verb):
                self.hold()
                code, out, err = self.verb(verb, self.rd.path.name)
                self.assertEqual((code, ":clean" in out, "work=FAILED: " in out), (1, True, True), out + err)
                self.join()
                state = self.rd.load()
                self.assertEqual((state["stop"]["by"], state["stop"]["patch_saved"]), ("operator", False))
                self.assertIn("the patch was never saved (", " ".join(state["stop"]["errors"]))
                self.assert_nothing_left()

    def test_a_signer_that_ends_before_or_during_the_hold_changes_nothing(self):
        for when in ("before", "during"):
            with self.subTest(when=when):
                self.launch(wait_s=3 if when == "before" else 0.2)
                (self.evo / "fail").write_text("git diff")
                self.thread.start()
                if when == "before":
                    self.assertTrue(wait_until(self.done, LIMIT_S))
                    self.sign_off({"event": "stop", "reason": "deadline"})
                    self.signer_gone()
                self.assert_held()
                if when == "during":
                    self.sign_off({"event": "stop", "reason": "deadline"})
                    self.assert_held()
                (self.evo / "fail").unlink()
                self.join()
                state = self.assert_completed(["done"])
                self.assertEqual((state["stop"]["patch_saved"], state["test_run"]["exit_code"], state["node_error"]),
                                 (True, 0, None))


class SlowPatchTest(CompletionCase):
    """A patch command that takes longer than one node command may (#14472)."""

    def saving(self):
        """The automatic end is in its first try to save the patch; with a `hold`, that try has taken it.

        #14692: the node notes a step before it takes the hold. A stop between the two left the hold to the second try.
        """
        self.thread.start()
        if (self.evo / "hold").exists():
            self.assertTrue(wait_until((self.evo / "held").exists, LIMIT_S), "no try to save the patch took the hold")
        steps = self.evo / "steps"
        self.assertTrue(wait_until(lambda: steps.exists() and "git diff" in steps.read_text(), LIMIT_S))

    def assert_not_saved_yet(self):
        said = self.status()
        self.assertRegex(said.get("patch", ""), r"^NOT SAVED \(the save that began at \S+ has not ended\)")
        self.assertEqual(said["cleanup"], "not started (the patch is not saved)")
        self.assertNotIn("stop.by", said)
        self.assertIsNotNone(self.agent.tunnel.poll(), "the model link is cut before the save")
        self.assertIsNotNone(self.agent.forwarder.poll())

    def test_a_patch_slower_than_one_node_command_is_saved_and_the_run_ends_as_usual(self):
        self.launch()
        self.agent.state["deadline_s"] = 40
        (self.evo / "slow").write_text("5 git diff")
        with mock.patch.object(nodes, "NODE_CMD_TIMEOUT_S", 3.0):
            self.saving()
            self.join()
        state = self.assert_completed(["done"])
        self.assertEqual((state["stop"]["patch_saved"], state["stop"]["errors"], state["test_run"]["exit_code"]),
                         (True, [], 0))
        self.assertTrue(self.rd.patch.read_bytes())
        self.assertEqual((self.evo / "steps").read_text().count("git diff"), 1, "the first try had the time it needs")
        self.assert_nothing_left()

    def test_status_says_during_a_slow_save_that_the_patch_is_not_saved(self):
        self.launch()
        (self.evo / "hold").write_text("before git diff")
        self.saving()
        self.assert_not_saved_yet()
        self.assertIn("NOT SAVED (", self.ask("send", text="x")["error"])
        (self.evo / "go").touch()
        self.join()
        self.assertNotIn("patch", self.status())
        self.assertIs(self.assert_completed(["done"])["stop"]["patch_saved"], True)

    def test_a_patch_command_that_never_returns_is_lost_at_the_deadline_and_the_node_is_empty_before_it(self):
        self.launch()
        (self.evo / "slow").write_text("600 git diff")
        self.saving()
        self.assert_not_saved_yet()
        self.leave(14)
        self.join()
        state = self.rd.load()
        self.assertEqual((state["stop"]["by"], state["stop"]["patch_saved"], state["node_status"],
                          state["cleanup"]["result"]), ("deadline", False, "failed", "clean"))
        self.assertIn("the patch was never saved (", self.status()["stop.error"])
        self.assertLess(self.ended(state), 120, "the last try left no time for the removal")
        self.assertGreater(self.ended(state), 116, "the last try gave up more time than the removal needs")
        self.assert_nothing_left()

    def test_a_save_that_the_deadlines_stop_cuts_is_made_again_when_it_fits_before_the_removal(self):
        """A 40 s patch whose save starts 75 s before a 30 min deadline, at a fifth of the time."""
        self.launch()
        (self.evo / "slow").write_text("8 git diff")
        self.saving()
        self.leave(15)
        self.join()
        state = self.rd.load()
        self.assertEqual((state["stop"]["by"], state["stop"]["patch_saved"], state["stop"]["errors"],
                          state["cleanup"]["result"]), ("deadline", True, [], "clean"))
        self.assertEqual((self.evo / "steps").read_text().count("git diff"), 2, "the first try was cut")
        self.assertTrue(self.rd.patch.read_bytes())
        self.assertLess(self.ended(state), 120)
        self.assert_nothing_left()

    def test_every_stop_cuts_a_slow_save_and_tries_once_more(self):
        for by, fire in (("operator", lambda: self.verb("stop", self.rd.path.name)),
                         ("operator", lambda: self.verb("teardown", self.rd.path.name)),
                         ("operator", lambda: self.verb("cleanup", self.rd.path.name)),
                         ("deadline", lambda: self.agent.enforce_deadline()),
                         ("signal", lambda: self.agent.on_signal(signal.SIGTERM, None)),
                         ("node", lambda: self.agent.on_eof(3))):
            with self.subTest(by=by):
                self.launch()
                (self.evo / "hold").write_text("before git diff")       # the first try only
                self.saving()
                begun = time.monotonic()
                self.assertTrue(self.agent.lock.acquire(timeout=5), "a slow save holds the agent's lock")
                self.agent.lock.release()
                fire()
                self.join()
                self.assertLess(time.monotonic() - begun, 30, "the stop waited for the save")
                state = self.rd.load()
                self.assertEqual((state["stop"]["by"], state["stop"]["patch_saved"], state["stop"]["errors"],
                                  state["cleanup"]["result"]), (by, True, [], "clean"))
                self.assertTrue(self.rd.patch.read_bytes())
                self.assert_nothing_left()

    def test_which_limit_a_save_has(self):
        """The automatic end: until the deadline's stop. A stop: 60 s, less near the deadline."""
        for deadline, claimed, strict, left, want in (
                (1800, True, True, 1000, 940), (1800, True, True, 61, 1), (1800, True, False, 1000, 60),
                (1800, True, False, 70, 60), (1800, True, False, 60, 50), (1800, True, False, 5, 1),
                (300, True, False, 30, 25), (60, True, False, 6, 5), (1800, False, False, 1000, 60),
                (1800, False, False, 60, 50)):
            with self.subTest(deadline=deadline, claimed=claimed, strict=strict, left=left), \
                    mock.patch.object(stops, "remaining_s", lambda _, left=left: left):
                agent = types.SimpleNamespace(state={"deadline_s": deadline},
                                              completion=types.SimpleNamespace(claimed=claimed))
                self.assertEqual(stops.save_limit_s(agent, strict), want)


class IdleSignerTest(CompletionCase):
    """A signer that ends fails the run only while a task runs."""

    ENDS = {"stop": {"event": "stop", "reason": "deadline"},
            "budget": {"event": "refused", "refused": "budget_exhausted"},
            "deadline": {"event": "refused", "refused": "deadline_passed"}}

    def begin(self, wait_s=4, **fake):
        self.launch(wait_s=wait_s, **fake)
        self.thread.start()

    def test_in_the_wait_the_run_completes_with_its_test_and_takes_no_model_work(self):
        for name, line in self.ENDS.items():
            with self.subTest(end=name):
                self.begin()
                self.assertTrue(wait_until(self.done, LIMIT_S))
                self.sign_off(line)
                self.signer_gone()
                self.assertTrue(wait_until(lambda: self.agent.tunnel.poll() is not None, LIMIT_S),
                                "a later signer on this port could be paid through the link")
                self.assertTrue(wait_until(lambda: self.agent.forwarder.poll() is not None, LIMIT_S))
                calls = (self.evo / "steps").read_text().count("tunnel")
                for op in ("follow_up", "send"):
                    answer = self.ask(op, text="more")
                    self.assertIs(answer["ok"], False)
                    self.assertRegex(answer["error"], "signer (stopped|refused).* no model call is possible")
                self.assertIs(self.ask("cancel")["ok"], True)               # needs no model
                self.join()
                state = self.assert_completed(["done"])
                self.assertEqual((state["test_run"]["exit_code"], state["node_status"], state["node_error"]),
                                 (0, "decommissioned", None))
                self.assertIn("signer", state["stop"]["reason"])
                self.assertEqual((self.evo / "steps").read_text().count("tunnel"), calls, "no new link")
                self.assert_nothing_left()

    def test_an_operators_finalize_goes_on_without_the_signer(self):
        self.launch(wait_s=3, test=self.in_test_step())
        self.thread.start()
        self.assertTrue(wait_until(self.done, LIMIT_S))
        answer = []
        worker = threading.Thread(target=lambda: answer.append(self.ask("finalize")), daemon=True)
        worker.start()
        self.assertTrue(wait_until(self.at.exists, LIMIT_S), "the test step was not reached")
        self.sign_off(self.ENDS["stop"])
        self.signer_gone()                              # it does not wait for the test step
        self.go.touch()
        worker.join(LIMIT_S)
        self.assertIs(answer[0]["ok"], True, answer)
        self.join()
        self.assertEqual(self.assert_completed(["done"])["test_run"]["exit_code"], 0)

    def test_a_signer_that_dies_in_the_wait_does_not_fail_the_run(self):
        self.begin()
        self.assertTrue(wait_until(self.done, LIMIT_S))
        time.sleep(1.2)                                 # two looks at the living signer
        self.signer_made.kill()
        self.signer_made.wait()
        self.signer_gone()
        self.join()
        self.assertEqual(self.assert_completed(["done"])["test_run"]["exit_code"], 0)

    def test_during_a_task_or_its_start_the_run_fails(self):
        for name, line in self.ENDS.items():
            with self.subTest(end=name):
                self.begin(FAKE_TCODE_SLICES=100000)
                self.assertTrue(wait_until(lambda: self.agent.state.get("boot_done"), LIMIT_S))
                self.sign_off(line)
                self.join()
                state = self.rd.load()
                self.assertEqual((state["stop"]["by"], state["node_status"]), ("signer", "failed"))
                self.assertNotEqual(state["tasks"][0]["status"], "done")
        self.begin(FAKE_TCODE_SLICES=100000)
        self.assertTrue(wait_until(lambda: self.agent.state["tasks"], LIMIT_S))
        self.agent.state["tasks"][0].update(status="done", ended=now_iso())
        with self.agent.completion.request("follow_up"):                    # accepted, and not yet in `tasks`
            time.sleep(0.01)
            self.agent.completion.signer_ended("the signer stopped", now_iso())
        self.join()
        self.assertEqual(self.rd.load()["stop"]["by"], "signer")

    def test_a_refusal_during_a_task_that_is_read_after_the_tasks_end_fails_the_run(self):
        self.begin(wait_s=30)
        self.assertTrue(wait_until(self.done, LIMIT_S))
        self.sign_off({**self.ENDS["budget"], "time": self.agent.state["tasks"][0]["started"].replace("Z", "+00:00")})
        self.join()
        state = self.rd.load()
        self.assertEqual((state["stop"]["by"], state["node_status"]), ("signer", "failed"))


class SignerEndTest(RealSigner, CompletionCase):
    def test_a_completed_run_names_a_signer_that_it_could_not_end_and_later_its_end(self):
        """#14626: the signals have no effect here. The operator or the signer's own deadline ends it then."""
        log = self.tmp / "signer.jsonl"
        for name in ("TERM_WAIT_S", "KILL_WAIT_S"):
            short = mock.patch.object(signer_end, name, 0.2)
            short.start()
            self.addCleanup(short.stop)
        kill = mock.patch.object(signer_end.os, "kill", lambda pid, sig, real=os.kill: real(pid, 0) if pid == proc.pid else real(pid, sig))
        proc = self.start_signer(log)
        with kill:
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
