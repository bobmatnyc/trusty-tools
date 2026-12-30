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
import threading
import time
import unittest

from tc_run import nodes, signer_end
from tc_run.rundir import parse_iso
from tests.test_completion import LIMIT_S
from tests.test_signer_end import RUNNING, OwnSigner, setUpModule  # noqa: F401 - the known_hosts
from tests.test_signer_state import ERGO, body
from tests.test_stop_paths import RealAgentCase, wait_until

NO_CALL_S, SIGNER_S = 1.0, 10.0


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


if __name__ == "__main__":
    unittest.main()
