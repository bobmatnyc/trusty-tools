"""The signals tc-run must not send, and the ends it must not claim (#14626).

Why: a reused pid, another run's signer or a stranger must never get a signal, and "gone" needs proof.
What: `signer_end.end` over real processes: strangers and signers on the recorded pid, a record without a start time,
`ps` that fails before or after the first signal, a signer that does not act on SIGTERM, calls in flight; then the
verbs and `start` over the fake node. Every process is one that the test itself started.
Test: this file.
"""
# #14626: guards of the signer's end.

import http.client
import json
import os
import shutil
import signal
import subprocess
import tempfile
import threading
import time
import unittest
from pathlib import Path
from unittest import mock

from tc_run import cli, metrics, nodes, signer_end, signers
from tests.test_signer_state import ERGO, RealSigner, body
from tests.test_stop_paths import WAIT_S, NodeCase, setUpModule, wait_until  # noqa: F401 - the pinned known_hosts
import tc_signer  # noqa: E402 - its folder is on the path since `test_signer_state`

OTHER = "2026-01-01T00:00:00Z"
TIMEOUT = subprocess.TimeoutExpired("ps", 10)


class SignerCase(RealSigner, unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="tcn", dir="/tmp"))
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.log = self.tmp / "signer.jsonl"
        self.proc = self.start_signer(self.log)
        self.state = {"model": "live", "signer_log": str(self.log)}
        self.state["signer_process"] = signers.identify(self.state)
        self.sent, real = [], os.kill

        def kill(pid, sig):
            if sig:
                self.sent.append((pid, sig))
            real(pid, sig)

        patch = mock.patch.object(os, "kill", kill)
        patch.start()
        self.addCleanup(patch.stop)

    def end(self):
        self.saves = []
        signer_end.end(self.state, "tc-run test", lambda: self.saves.append(json.loads(json.dumps(self.state["signer_end"]))))
        return self.state["signer_end"]

    def assert_left_alone(self, why, proc=None):
        rec = self.end()
        self.assertEqual((rec["result"], rec["proof"], rec["signals"], self.sent), ("incomplete", None, [], []), rec)
        self.assertRegex(rec["why"], why)
        self.assertIsNone((proc or self.proc).poll(), "it must live on")
        self.assertNotEqual(self.state["signer"], "ended")


class IdentityTest(SignerCase):
    def test_start_records_the_pid_and_a_start_time_that_no_locale_or_zone_changes(self):
        known = self.state["signer_process"]
        self.assertEqual((known["pid"], known["why"]), (self.proc.pid, None))
        self.assertRegex(known["started"], r"^20\d\d-\d\d-\d\dT\d\d:\d\d:\d\dZ$")
        for env in ({"TZ": "Asia/Tokyo"}, {"LC_ALL": "de_DE.UTF-8"}, {"LC_TIME": "fr_FR.UTF-8", "TZ": "America/New_York"}):
            with self.subTest(env=env), mock.patch.dict(os.environ, env):
                self.assertEqual(signers.identify(self.state), known)
                self.assertEqual(signers.check(self.state)[0], "alive")

    def test_what_is_no_signer_of_this_run_gets_no_start_time(self):
        start = json.loads(self.log.read_text().splitlines()[0])
        other = self.tmp / "other.jsonl"
        other.write_text(json.dumps(start) + "\n")
        self.assertIn("no signer with this log", signers.identify({**self.state, "signer_log": str(other)})["why"])
        for pid in (None, 0, -1, 1, "7", os.getpid(), 2**70):
            with self.subTest(pid=pid):
                self.log.write_text(json.dumps({**start, "pid": pid}) + "\n")
                known = signers.identify(self.state)
                self.assertEqual((known["started"], bool(known["why"])), (None, True))
                self.state = {"model": "live", "signer_log": str(self.log), "signer_process": known}
                self.end()
                self.assertEqual(self.sent, [])


class NoSignalTest(SignerCase):
    def test_a_reused_pid_gets_no_signal_and_proves_the_end(self):
        stranger = subprocess.Popen(["sleep", "600"])
        self.addCleanup(stranger.wait)
        self.addCleanup(stranger.kill)
        log = self.tmp / "b.jsonl"
        another_runs = self.start_signer(log)
        for proc in (stranger, another_runs):
            with self.subTest(pid_is_now=proc.args[0]):
                self.state.pop("signer_end", None)
                self.state["signer_process"] = {"pid": proc.pid, "started": OTHER, "why": None}
                rec = self.end()
                self.assertEqual((rec["result"], rec["by"], self.sent), ("ended", "not tc-run", []))
                self.assertIn(f"pid {proc.pid} is another process now", rec["proof"])
                self.assertIsNone(proc.poll())

    def test_a_process_that_does_not_fit_the_record_is_left_alone(self):
        self.state["signer_process"]["started"] = OTHER         # this run's log, but not the recorded process
        self.assert_left_alone("it started at 20.*, not at 2026-01-01T00:00:00Z")
        self.state["signer_process"] = signers.identify(self.state)
        with mock.patch.object(signers, "SIGNER", signers.re.compile("never")):
            self.assert_left_alone("has the signer's start time, but another command")

    def test_a_run_directory_from_before_this_record(self):
        for known in (None, {"pid": self.proc.pid, "started": None, "why": "ps gave no answer"}):
            with self.subTest(known=known):
                self.state.pop("signer_end", None)
                self.state["signer_process"] = known
                self.assert_left_alone(f"{known['why'] if known else 'from before tc-run recorded'}.*sent no signal.*kill {self.proc.pid}$")
        self.proc.terminate()
        self.proc.wait(WAIT_S)
        self.sent.clear()
        self.assertEqual((self.end()["result"], self.sent), ("ended", []), "its pid is gone: that is proof")

    def test_no_answer_from_ps_is_no_proof_and_no_reason_for_a_signal(self):
        for how in ({"side_effect": TIMEOUT}, {"side_effect": OSError("no ps")},
                    {"return_value": subprocess.CompletedProcess([], 1, "", "")},
                    {"return_value": subprocess.CompletedProcess([], 0, f"{self.proc.pid} S Mon\n", "")}):
            with self.subTest(how=how), mock.patch.object(nodes, "ps", **how):
                self.state.pop("signer_end", None)
                self.assert_left_alone("ps|timed out")

    def test_no_second_signal_when_the_process_can_no_longer_be_told(self):
        """The signer does not act on SIGTERM. `ps` then fails, or shows another start time on the pid."""
        os.kill(self.proc.pid, signal.SIGSTOP)
        self.addCleanup(lambda: self.proc.poll() is None and self.proc.kill())
        real = nodes.ps
        for case, why in (("fails", "timed out"), ("another start", "it started at")):
            def ps(*args, case=case):
                if (self.proc.pid, signal.SIGTERM) not in self.sent:
                    return real(*args)
                if case == "fails":
                    raise TIMEOUT
                proc = real(*args)
                proc.stdout = proc.stdout.replace(" 2026 ", " 2025 ").replace(" 2027 ", " 2025 ")
                return proc

            with self.subTest(case=case), mock.patch.object(nodes, "ps", ps), mock.patch.object(signer_end, "TERM_WAIT_S", 0.3):
                self.state.pop("signer_end", None)
                self.sent.clear()
                rec = self.end()
                self.assertEqual(self.sent, [(self.proc.pid, signal.SIGTERM)])
                self.assertEqual((rec["result"], rec["by"], rec["log_stop"]), ("incomplete", "tc-run test", None))
                self.assertIn(why, rec["why"])


class EndTest(SignerCase):
    def test_a_signal_is_on_disk_at_once_so_a_killed_sender_is_still_named(self):
        self.end()
        (first,) = self.saves
        self.assertEqual((first["result"], first["by"], [s["signal"] for s in first["signals"]]),
                         ("incomplete", "tc-run test", ["SIGTERM"]))
        self.state["signer_end"] = first                # the sender was killed here; a verb goes on
        signer_end.end(self.state, "tc-run cleanup", lambda: None)
        rec = self.state["signer_end"]
        self.assertEqual((rec["result"], rec["by"], rec["signals"]), ("ended", "tc-run test", first["signals"]))

    def test_a_signer_that_does_not_act_on_sigterm_is_killed_and_has_no_stop_line(self):
        os.kill(self.proc.pid, signal.SIGSTOP)
        self.sent.clear()
        with mock.patch.object(signer_end, "TERM_WAIT_S", 0.3):
            rec = self.end()
        self.assertEqual(self.proc.wait(WAIT_S), -signal.SIGKILL)
        self.assertEqual([s["signal"] for s in rec["signals"]], ["SIGTERM", "SIGKILL"])
        self.assertEqual((rec["result"], rec["log_stop"]), ("ended", None))

    def test_a_signer_that_no_signal_ends_is_incomplete_and_a_later_try_goes_on(self):
        real = os.kill
        with mock.patch.object(os, "kill", lambda pid, sig: sig and self.sent.append((pid, sig)) or real(pid, 0)), \
                mock.patch.object(signer_end, "TERM_WAIT_S", 0.2), mock.patch.object(signer_end, "KILL_WAIT_S", 0.2):
            rec = self.end()
        self.assertEqual((rec["result"], len(rec["signals"])), ("incomplete", 2))
        self.assertIn("still lives after SIGTERM and SIGKILL", rec["why"])
        with mock.patch.object(os, "kill", side_effect=PermissionError("not yours")), \
                mock.patch.object(signers, "pid_alive", lambda pid: True):
            self.assertRegex(self.end()["why"], "SIGTERM to pid .* failed: not yours")
        rec = self.end()
        self.assertEqual((rec["result"], [s["signal"] for s in rec["signals"]]), ("ended", ["SIGTERM", "SIGKILL", "SIGTERM"]))
        self.assertEqual(rec["log_stop"]["reason"], "signal")

    def stalled_call(self, seconds):
        """One call that Bedrock answers `seconds` after it got it."""
        handler, real, got = self.upstream.RequestHandlerClass, self.upstream.RequestHandlerClass.do_POST, threading.Event()

        def slow(request):
            got.set()
            time.sleep(seconds)
            real(request)

        patch = mock.patch.object(handler, "do_POST", slow)
        patch.start()
        self.addCleanup(patch.stop)
        port = json.loads(self.log.read_text().splitlines()[0])["port"]

        def post():
            conn = http.client.HTTPConnection("127.0.0.1", port, timeout=WAIT_S)
            try:
                conn.request("POST", f"{ERGO}/converse", body(1000), {"content-type": "application/json"})
                conn.getresponse().read()
            except (OSError, http.client.HTTPException):
                pass                                    # the signer ended first
            finally:
                conn.close()

        caller = threading.Thread(target=post, daemon=True)
        caller.start()
        self.addCleanup(caller.join, WAIT_S)
        self.assertTrue(got.wait(WAIT_S))

    def test_a_call_in_flight_is_logged_before_the_end_and_a_longer_one_leaves_the_account_open(self):
        self.assertGreater(signer_end.TERM_WAIT_S, tc_signer.STOP_GRACE + 2, "SIGKILL would cut the signer's last lines")
        for seconds, flying, events in ((1, 0, ["start", "call", "stop"]), (7, 1, ["start", "stop"])):
            with self.subTest(seconds=seconds):
                if self.proc.poll() is not None:
                    self.log.unlink()
                    self.proc = self.start_signer(self.log)
                    self.state = {"model": "live", "signer_log": str(self.log)}
                    self.state["signer_process"] = signers.identify(self.state)
                started = json.loads(self.log.read_text().splitlines()[0])["time"]
                self.stalled_call(seconds)
                rec = self.end()
                self.assertEqual(([s["signal"] for s in rec["signals"]], rec["log_stop"]["calls_in_flight"]), (["SIGTERM"], flying))
                self.assertEqual([json.loads(r)["event"] for r in self.log.read_text().splitlines()], events)
                spend = metrics.signer_cost.read(str(self.log), started, None)
                self.assertIs(spend.settled, flying == 0)


class VerbTest(NodeCase):
    ENDING = ("stop", "teardown", "cleanup", "finalize")

    def ended_run(self):
        """A run whose agent could not end its signer."""
        self.launch()
        self.assertTrue(wait_until(lambda: self.agent.booted))
        with mock.patch.object(nodes, "ps", side_effect=TIMEOUT):
            self.agent.auto_stop("operator", "test")
            self.thread.join(WAIT_S)
        self.assertIsNone(self.signer_made.poll())
        state = self.rd.load()
        self.assertEqual((state["signer_end"]["result"], state["cleanup"]["result"]), ("incomplete", "clean"))
        return state

    def test_a_signer_that_is_not_proven_ended_fails_each_verb_and_a_later_one_ends_it(self):
        run_id = self.ended_run()["run_id"]
        with mock.patch.object(nodes, "ps", side_effect=TIMEOUT):
            for verb in self.ENDING:
                with self.subTest(verb=verb):
                    code, out, err = self.verb(verb, run_id)
                    self.assertEqual((code, "signer=unknown (" in out), (1, True), out + err)
                    self.assertRegex(out, r"signer_end=incomplete: .*timed out.*\nfully_decommissioned=no: .*timed out")
            code, out, err = self.verb("cleanup", "--all")
            self.assertEqual((code, f"{run_id} signer=unknown (" in out, "fully_decommissioned=no: " in out), (1, True, True), out + err)
            code, out, _ = self.verb("status", run_id)
            self.assertEqual((code, "fully_decommissioned=no: " in out), (0, True), "`status` only reports")
        self.assertIsNone(self.signer_made.poll())
        code, out, err = self.verb("cleanup", run_id)
        self.assertIsNotNone(self.signer_made.poll())
        self.assertEqual((code, "signer=ended\n" in out, "fully_decommissioned" in out), (0, True, False), out + err)

    def test_an_older_run_directory_is_named_and_its_signer_left_alone(self):
        state = self.ended_run()
        for key in ("signer_process", "signer_end"):
            del state[key]
        self.rd.save(state)
        code, out, err = self.verb("cleanup", state["run_id"])
        self.assertEqual(code, 1, out + err)
        self.assertRegex(out, rf"fully_decommissioned=no: this run directory is from before .* kill {self.signer_made.pid}\n")
        self.assertIsNone(self.signer_made.poll())

    def test_a_signer_belongs_to_one_run(self):
        self.runs.mkdir()
        args = cli._parser().parse_args(self.start_args())
        _, first, state = cli.register(args)
        self.assertEqual(state["signer_process"]["pid"], self.signer_made.pid)
        state["stop"] = {"by": "operator"}              # it has ended; its later verbs may still end the signer
        first.save(state)
        with self.assertRaisesRegex(cli.UsageError, rf"\(pid {self.signer_made.pid}\) belongs to run {state['run_id']}"):
            cli.register(args)
        self.assertEqual([p.name for p in self.runs.iterdir()], [state["run_id"]])


del NodeCase, RealSigner


if __name__ == "__main__":
    unittest.main()
