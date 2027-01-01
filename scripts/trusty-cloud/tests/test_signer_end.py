"""tc-run ends its own signer, and says "gone" only with proof (#14626).

Why: the signer can spend until its own deadline; on the real node it outlived tc-run in four of five exits and a crash.
What: the real signer and the real agent over `tests/fake_evo.py`. The five exits, a crash of the driver followed by each
verb, and the normal end. Each check reads the signer's process as soon as tc-run has finished, before any fallback
of the test ends it. `tests.test_signer_end_guard` has the signals tc-run must not send, and the ends it cannot prove.
Test: this file.
"""
# #14626: the signer's end.

import http.client
import json
import os
import shutil
import signal
import socket
import threading
import unittest

from tc_run.rundir import parse_iso
from tests.test_completion import LIMIT_S, CompletionCase, setUpModule  # noqa: F401 - the known_hosts
from tests.test_signer_state import ERGO, RealSigner, body
from tests.test_stop_paths import RealAgentCase, wait_until

RUNNING = {"FAKE_TCODE_SLICES": 100000}


class OwnSigner(RealSigner):
    """One real signer per run, in the log that `start_args` names."""

    def new_signer(self, *extra):
        self.log = self.tmp / "signer.jsonl"
        self.log.unlink(missing_ok=True)
        self.signer = self.start_signer(self.log, *extra)
        return self.signer

    def rows(self):
        return [json.loads(row) for row in self.log.read_text().splitlines()]

    def assert_signer_gone(self):
        """Read first: nothing of this test has touched the signer yet."""
        self.assertIsNotNone(self.signer.poll(), "tc-run has finished, and its signer still lives")

    def assert_ended_by(self, by, code=0):
        """The record of the end, checked against the process and the signer's own log."""
        self.assert_signer_gone()
        self.assertEqual(self.signer.returncode, code)
        state = self.rd.load()
        end, known = state["signer_end"], state["signer_process"]
        self.assertEqual((end["result"], end["by"], end["why"], state["signer"]), ("ended", by, None, "ended"), end)
        self.assertEqual((end["pid"], end["started"]), (self.signer.pid, known["started"]))
        self.assertIn(str(self.signer.pid), end["proof"])
        if by.startswith("the signer itself"):          # #14692
            self.assertEqual((end["signals"], end["log_stop"]["reason"]), ([], "driver_gone"))
        elif by != "not tc-run":
            (sent,), last = end["signals"], self.rows()[-1]
            self.assertEqual((sent["signal"], sent["by"], last["event"], last["reason"]), ("SIGTERM", by, "stop", "signal"))
            self.assertEqual(end["log_stop"]["time"], last["time"])
            self.assertLessEqual(parse_iso(sent["at"]), parse_iso(last["time"]))
            self.assertLessEqual(parse_iso(last["time"]), parse_iso(end["at"]))
            if state.get("stop"):                       # `stop.at` is after the save and the first removal
                self.assertLessEqual(parse_iso(state["stop"]["at"]), parse_iso(sent["at"]), "the signer's end is the last step")
        code, out, err = self.verb("status", self.rd.path.name)
        self.assertEqual((code, "signer=ended\n" in out, "fully_decommissioned" in out), (0, True, False), out + err)
        self.assertIn(f"signer_end=ended by {by}", out)


class FiveExitsTest(OwnSigner, CompletionCase):
    def check(self, by, fire, wait_s=600, **fake):
        self.new_signer()
        self.launch(wait_s=wait_s, **fake)
        self.thread.start()
        self.assertTrue(wait_until(lambda: self.agent.booted, LIMIT_S))
        self.assertIsNone(self.signer.poll())
        fire()
        self.join()
        self.assert_signer_gone()
        self.assertEqual(self.rd.load()["stop"]["by"], by)
        self.assert_nothing_left()

    def follow_up(self):
        self.assertTrue(wait_until(self.done, LIMIT_S), "tcode refuses a task while another runs")
        self.agent.task_reply_limit_s = 1.0
        threading.Thread(target=self.ask, args=("follow_up",), kwargs={"text": "more"}, daemon=True).start()

    def test_operator_stop(self):
        said = []
        self.check("operator", lambda: said.append(self.verb("stop", self.rd.path.name)), **RUNNING)
        self.assert_ended_by("tc-run agent")
        code, out, err = said[0]
        self.assertEqual((code, "signer=ended\n" in out, "fully_decommissioned" in out), (0, True, False), out + err)

    def test_signer_end_on_a_refusal_while_it_lives_on(self):
        self.check("signer", lambda: self.sign_off({"event": "refused", "refused": "budget_exhausted"}), **RUNNING)
        self.assert_ended_by("tc-run agent")

    def test_signer_end_by_itself(self):
        self.check("signer", lambda: self.signer.terminate(), **RUNNING)
        self.assert_ended_by("not tc-run")
        self.assertEqual(self.rd.load()["signer_end"]["signals"], [])

    def test_deadline(self):
        self.check("deadline", lambda: self.leave(13), **RUNNING)
        self.assert_ended_by("tc-run agent")

    def test_no_reply(self):
        self.check("no-reply", self.follow_up, FAKE_TCODE_NO_REPLY="[2]")
        self.assert_ended_by("tc-run agent")

    def test_mode_check(self):
        self.check("mode-check", self.follow_up, FAKE_TCODE_CODER_MODES='["micro", "directed"]')
        self.assert_ended_by("tc-run agent")

    def test_the_normal_end_and_its_final_account(self):
        self.check("completion", lambda: None, wait_s=0.2)
        self.assert_ended_by("tc-run agent")
        cost = json.loads(self.rd.metrics.read_text())["cost"]
        self.assertEqual((cost["model_usd"], cost["is_final"]), (0.0, True), "the signer ended with no call in flight")
        before = [(self.rd.path / name).read_bytes() for name in ("run.json", "metrics.json")]
        for verb in ("stop", "finalize"):
            code, out, err = self.verb(verb, self.rd.path.name)
            self.assertEqual(code, 0, out + err)
        self.assertEqual([(self.rd.path / name).read_bytes() for name in ("run.json", "metrics.json")], before)


class CrashTest(OwnSigner, RealAgentCase):
    """The driver is killed: the signer ends itself (#14692); the next verb waits for that and proves it."""

    BY = "the signer itself: driver gone"

    def crash(self, **fake):
        shutil.rmtree(self.runs, True)
        self.new_signer()
        self.new_node(**fake)
        self.start()
        os.kill(self.state["agent_pid"], signal.SIGKILL)
        self.gone(self.state["agent_pid"])

    def test_each_verb_after_a_kill_of_the_driver(self):
        for verb in ("cleanup", "stop", "teardown", "finalize"):
            with self.subTest(verb=verb):
                self.crash()
                _, out, err = self.verb(verb, self.state["run_id"])
                self.assert_signer_gone()
                self.assert_ended_by(self.BY)
                self.assertIn("signer=ended\n", out, err)
                if verb == "finalize":                  # it keeps the node's containers, as before
                    self.verb("cleanup", self.state["run_id"])
                self.assert_nothing_left()

    def test_cleanup_all_after_a_kill_of_the_driver(self):
        self.crash()
        self.verb("cleanup", "--all")
        self.assert_signer_gone()
        self.assert_ended_by(self.BY)

    def crash_with_a_call_in_flight(self):
        """An upstream that never answers, so the signer takes its 5 s to end; it has logged `ending` when this returns."""
        silent = socket.create_server(("127.0.0.1", 0))
        self.addCleanup(silent.close)
        self.new_signer("--upstream", f"http://127.0.0.1:{silent.getsockname()[1]}")
        self.start()
        conn = http.client.HTTPConnection("127.0.0.1", self.state["signer_port"], timeout=LIMIT_S)
        self.addCleanup(conn.close)
        conn.request("POST", f"{ERGO}/converse", body())
        self.addCleanup(silent.accept()[0].close)       # the call is admitted and on its way
        os.kill(self.state["agent_pid"], signal.SIGKILL)
        self.gone(self.state["agent_pid"])
        self.assertTrue(wait_until(lambda: self.rows()[-1]["event"] == "ending", LIMIT_S))
        self.assertIsNone(self.signer.poll())

    def test_a_verb_sends_no_signal_while_the_signer_waits_for_a_call(self):
        self.crash_with_a_call_in_flight()
        self.verb("cleanup", self.state["run_id"])
        self.assert_ended_by(self.BY)
        self.assertEqual(self.rows()[-1]["calls_in_flight"], 1)

    def test_a_signer_that_hangs_in_its_own_end_is_ended_by_the_verb_which_says_so(self):
        """An error arm: `ending` in the log is no proof of the end, and no reason to name the signer itself."""
        self.crash_with_a_call_in_flight()
        os.kill(self.signer.pid, signal.SIGSTOP)
        self.verb("cleanup", self.state["run_id"])
        self.assert_signer_gone()
        end = self.rd.load()["signer_end"]
        self.assertEqual((end["result"], end["by"], [s["signal"] for s in end["signals"]]),
                         ("ended", "tc-run cleanup", ["SIGTERM", "SIGKILL"]))

    def test_a_verb_that_only_reads_ends_nothing(self):
        self.crash()
        for verb in ("status", "watch"):
            self.assertEqual(self.verb(verb, self.state["run_id"])[0], 0)
        self.assertTrue(wait_until(lambda: self.signer.poll() is not None, LIMIT_S))
        self.assertEqual(self.rows()[-1]["reason"], "driver_gone")
        self.assertNotIn("signer_end", self.rd.load())

    def test_a_signer_that_hangs_does_not_see_the_drivers_end_and_is_ended_by_the_verb(self):
        """#14692: a stated limit: a stopped signer notices nothing until somebody acts."""
        shutil.rmtree(self.runs, True)
        self.new_signer()
        self.new_node()
        self.start()
        os.kill(self.signer.pid, signal.SIGSTOP)
        os.kill(self.state["agent_pid"], signal.SIGKILL)
        self.gone(self.state["agent_pid"])
        self.verb("cleanup", self.state["run_id"])
        self.assert_signer_gone()
        end = self.rd.load()["signer_end"]
        self.assertEqual((end["result"], end["by"], [s["signal"] for s in end["signals"]]),
                         ("ended", "tc-run cleanup", ["SIGTERM", "SIGKILL"]))


class CrashInTheTestStepTest(OwnSigner, RealAgentCase):
    """The driver is killed while the run's own test step runs: patch.diff is on disk already."""

    def test_the_record_says_that_the_work_is_saved(self):
        for verb in ("cleanup", "stop", "teardown", "finalize"):
            with self.subTest(verb=verb):
                shutil.rmtree(self.runs, True)
                self.new_signer()
                self.new_node(FAKE_TCODE_SLICES=1, FAKE_TCODE_SLICE_S=0.05)
                at = self.tmp / f"at-{verb}"
                self.start("--follow-up-wait-s", "0", "--test", f"test -e {at} || {{ touch {at}; sleep 600; }}")
                self.assertTrue(wait_until(at.exists, LIMIT_S), "the test step was not reached")
                os.kill(self.state["agent_pid"], signal.SIGKILL)
                self.gone(self.state["agent_pid"])
                patch = self.rd.patch.read_bytes()
                self.assertTrue(patch)
                code, out, err = self.verb(verb, self.state["run_id"])
                self.assertNotIn("work=FAILED", out, err)
                state, doc = self.rd.load(), json.loads(self.rd.metrics.read_text())
                self.assertEqual((code, state.get("work"), state["patch"]["bytes"]), (0, None, len(patch)), out + err)
                self.assertEqual(doc["run"]["work_status"], "done")
                self.assertIn("run.work_status=done", self.verb("status", self.state["run_id"])[1])
                if verb == "finalize":                  # it tests the saved patch: the container is gone
                    self.assertEqual((state["test_run"]["exit_code"], bool(state["finalized_at"])), (0, True))
                    tests = [s for s in (self.evo / "steps").read_text().splitlines() if "-test" in s]
                    self.assertRegex(tests[-2], rf"^\d+ docker .*rm -f {state['container']}-test$", "only this run's own")
                    self.assertIn(" run ", tests[-1])
                    code, out, err = self.verb("cleanup", self.state["run_id"])
                    self.assertEqual((code, "cleanup:clean" in out), (0, True), out + err)
                    self.assert_nothing_left()
                else:
                    self.assertEqual((state["stop"]["patch_saved"], doc["test"]["exit_code"]), (True, "unknown"))
                    self.assert_nothing_left()


del CompletionCase, RealAgentCase       # their own modules run them


if __name__ == "__main__":
    unittest.main()
