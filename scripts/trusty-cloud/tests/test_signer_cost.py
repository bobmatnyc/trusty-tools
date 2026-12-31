"""`metrics.json` takes a live run's cost from its signer's log (#14193).

What: a log written by the real `signer/tc_signer.py` in front of a fake Bedrock, priced against the events tcode
would send; the ways a call cannot be matched or can be missing; and a completed run over the fake node.
Test: this file.
"""
# #14193: signer cost.

import http.client
import json
import shutil
import tempfile
import threading
import time
import unittest
from decimal import Decimal
from pathlib import Path
from unittest import mock

from tc_run import metrics
from tc_run.rundir import now_iso
from tests.test_completion import LIMIT_S, CompletionCase
from tests.test_metrics import state, turn
from tests.test_signer_state import ERGO, RealSigner, body
from tests.test_stop_paths import setUpModule, wait_until  # noqa: F401 - the pinned known_hosts

COST = ("pm_usd", "coder_usd", "model_usd", "total_usd", "known_usd")


class LogCase(RealSigner, unittest.TestCase):
    """A real signer's log."""

    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="tcy", dir="/tmp"))
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.log = self.tmp / "signer.jsonl"
        self.proc = self.start_signer(self.log)
        self.started, self.events = now_iso(), []

    def rows(self, event="call"):
        return [r for r in map(json.loads, self.log.read_text().splitlines()) if r["event"] == event]

    def call(self, role, tokens, status=200, usage=True):
        """One model call: through the signer, and as tcode's two events (`role` None: only the signer sees it)."""
        n_in, n_out, read, write = tokens
        reply = {"output": {"message": {}}, "usage": {
            "inputTokens": n_in, "outputTokens": n_out, "cacheReadInputTokens": read, "cacheWriteInputTokens": write}}
        if not usage:
            del reply["usage"]
        self.upstream.reply = (status, {"content-type": "application/json"}, json.dumps(reply).encode())
        conn = http.client.HTTPConnection("127.0.0.1", self.rows("start")[-1]["port"], timeout=LIMIT_S)
        conn.request("POST", f"{ERGO}/converse", body(1000), {"content-type": "application/json"})
        conn.getresponse().read()
        conn.close()
        if role is None:
            return
        good = status == 200 and usage
        counts = {"prompt_tokens": n_in, "completion_tokens": n_out, "cache_read_tokens": read or "unknown",
                  "cache_write_tokens": write} if good else dict.fromkeys(
                      ("prompt_tokens", "completion_tokens", "cache_read_tokens", "cache_write_tokens"), "unknown")
        for kind, more in (("llm_requested", {}), ("llm_responded", {**counts, "result": "ok" if good else "failed"})):
            self.events.append({"seq": len(self.events) + 1, "at": now_iso(), "kind": kind,
                                "event": {"role": role, "model": "m", "latency_ms": 5, **more}})

    def stop_signer(self):
        self.proc.terminate()
        self.proc.wait(LIMIT_S)
        return self.rows("stop")[-1]

    def doc(self, transcript=None, **over):
        doc = metrics.build(state(**{
            "model": "live", "signer_log": str(self.log), "compute_usd": 0.0,
            "times": {"started": self.started, "checkout_done": None, "ended": None},
            "tasks": [{"started": self.started, "ended": now_iso(), "status": "done"}], **over}),
            self.events, transcript or {"turns": [turn("pm", 9, 9), turn("coder", 9, 9)]})
        self.assertEqual(metrics.validate(doc), [])
        return doc

    def cost(self, **over):
        cost = self.doc(**over)["cost"]
        return [cost[k] for k in COST]

    def logged(self):
        return round(float(sum(Decimal(r["cost_usd"]) for r in self.rows())), 6)


class SignerCostTest(LogCase):
    def test_a_runs_total_and_each_role_come_from_the_signer_log(self):
        self.call("pm", (1000, 100, 0, 0))
        self.call("coder", (2000, 200, 500, 30))
        self.call("coder", (1000, 100, 0, 0))                   # the PM's counts: matched, as the price is the same
        self.assertEqual(self.cost(), ["unknown"] * 4 + [self.logged()], "the signer may still have a call open")
        spent = self.stop_signer()["spent_usd"]
        doc = self.doc()
        cost, total = doc["cost"], self.logged()
        self.assertGreater(total, 0)
        self.assertEqual((cost["model_usd"], cost["total_usd"], cost["known_usd"]), (total, total, total))
        self.assertEqual((cost["pm_usd"], cost["coder_usd"]), (0.00143, 0.004348))
        self.assertAlmostEqual(cost["pm_usd"] + cost["coder_usd"], total, 6)
        self.assertEqual((cost["cost_basis"], cost["is_worst_case"]), ("signer", False))
        self.assertEqual(cost["budget_left_usd"], round(5.0 - total, 6))
        self.assertEqual((doc["reconciliation"]["signer_usd"], doc["reconciliation"]["transcript_usd"]), (total, "unknown"))
        self.assertEqual(Decimal(spent), sum(Decimal(r["cost_usd"]) for r in self.rows()))

    def test_a_retried_call_whose_first_attempt_is_still_open_leaves_every_figure_open(self):
        """The AWS client left attempt 1, and its retry was answered: tcode reports one good call."""
        done = {"teardown": {"result": "clean", "leftover": []}}
        handler, first, go = self.upstream.RequestHandlerClass, [1], threading.Event()
        self.addCleanup(go.set)
        post = handler.do_POST

        def stalls(request):
            if first:
                first.pop()
                go.wait(LIMIT_S)
            post(request)

        with mock.patch.object(handler, "do_POST", stalls):
            conn = http.client.HTTPConnection("127.0.0.1", self.rows("start")[-1]["port"], timeout=1)
            conn.request("POST", f"{ERGO}/converse", body(1000), {"content-type": "application/json"})
            with self.assertRaises(TimeoutError):
                conn.getresponse()
            conn.close()
            self.call("pm", (1000, 100, 0, 0))
            cost = self.doc(**done)["cost"]
            self.assertEqual([cost[k] for k in COST], ["unknown"] * 4 + [0.00143])
            self.assertEqual((cost["is_final"], cost["budget_left_usd"]), (False, "unknown"))
            go.set()
            self.assertTrue(wait_until(lambda: len(self.rows()) == 2, LIMIT_S))
        self.assertIs(self.doc(**done)["cost"]["is_final"], False, "the signer lives")
        self.stop_signer()
        cost = self.doc(**done)["cost"]
        self.assertEqual([cost[k] for k in COST], ["unknown", "unknown"] + [self.logged()] * 3)
        self.assertIs(cost["is_final"], True)

    def test_a_signer_that_was_killed_or_whose_log_lost_a_line_never_has_a_total(self):
        self.call("pm", (1000, 100, 0, 0))
        self.call("pm", (2000, 100, 0, 0))
        self.stop_signer()
        rows = self.log.read_text().splitlines(True)
        for case, kept in (("killed", rows[:-1]), ("lost a call", rows[:1] + rows[2:])):
            with self.subTest(case=case):
                self.log.write_text("".join(kept))
                self.assertEqual(self.cost()[:4], ["unknown"] * 4)

    def test_a_call_that_only_the_signer_saw_makes_the_roles_unknown_and_stays_in_the_total(self):
        self.call("pm", (1000, 100, 0, 0))
        self.call(None, (3000, 100, 0, 0))
        self.assertEqual(self.cost(), ["unknown"] * 4 + [self.logged()], "another call may still be open")
        self.stop_signer()
        self.assertEqual(self.cost(), ["unknown", "unknown"] + [self.logged()] * 3)

    def test_a_call_that_the_signer_did_not_log_makes_the_cost_unknown(self):
        self.call("pm", (1000, 100, 0, 0))
        for event in ({"result": "ok", "prompt_tokens": 7, "completion_tokens": 7, "role": "coder"},
                      {"result": "failed", "role": "coder"}):
            with self.subTest(event=event):
                kept = list(self.events)
                self.events += [{"seq": 90, "at": now_iso(), "kind": "llm_requested", "event": {"role": "coder"}},
                                {"seq": 91, "at": now_iso(), "kind": "llm_responded", "event": event}]
                self.assertEqual(self.cost(), ["unknown"] * 4 + [self.logged()])
                self.events = kept

    def test_a_failed_call_is_unknown_for_its_role_only(self):
        self.call("pm", (1000, 100, 0, 0))
        self.call("coder", (0, 0, 0, 0), status=500)
        self.assertEqual(self.cost()[2], "unknown", "its cost may still come")
        self.stop_signer()
        self.assertEqual(self.cost(), [0.00143, "unknown"] + [self.logged()] * 3)

    def test_a_call_booked_at_its_worst_case_is_named_and_is_no_lower_bound(self):
        self.call("pm", (1000, 100, 0, 0))
        self.call("coder", (5, 5, 0, 0), usage=False)
        cost = self.doc()["cost"]
        self.assertEqual((cost["model_usd"], cost["is_worst_case"], cost["known_usd"]), ("unknown", True, 0.00143))
        self.stop_signer()
        cost = self.doc()["cost"]
        self.assertEqual((cost["model_usd"], cost["is_worst_case"]), (self.logged(), True))
        self.assertEqual((cost["pm_usd"], cost["coder_usd"]), ("unknown", "unknown"))

    def test_a_running_task_or_lost_events_leave_the_total_open(self):
        self.call("pm", (1000, 100, 0, 0))
        self.assertEqual(self.cost(tasks=[{"started": self.started, "ended": None, "status": "running"}]),
                         ["unknown"] * 4 + [self.logged()])
        lost = {"records": {"state": "incomplete", "why": "x"}}
        self.assertEqual(self.cost(**lost), ["unknown"] * 4 + [self.logged()])
        self.stop_signer()                                      # its own account does not need tcode's events
        self.assertEqual(self.cost(**lost), ["unknown", "unknown"] + [self.logged()] * 3)

    def test_a_signer_that_ended_with_a_call_in_flight_never_has_a_total(self):
        self.call("pm", (1000, 100, 0, 0))
        self.stop_signer()
        self.log.write_text(self.log.read_text().replace('"calls_in_flight": 0', '"calls_in_flight": 1'))
        self.assertEqual(self.cost(), ["unknown"] * 4 + [self.logged()])

    def test_a_line_that_cannot_be_read_leaves_the_total_open(self):
        self.call("pm", (1000, 100, 0, 0))
        text = self.log.read_text()
        for bad in ('{"event": "call", "cost_u\n', '[]\n', '{"event": "call"}\n', '{"event": "call", "cost_usd": "NaN"}\n'):
            with self.subTest(bad=bad):
                self.log.write_text(text + bad)
                self.assertEqual(self.cost(), ["unknown"] * 4 + [0.00143])

    def test_only_this_runs_signer_counts(self):
        self.call("pm", (1000, 100, 0, 0))
        self.stop_signer()
        mine, cost = self.log.read_text(), self.cost()
        self.assertEqual(cost, [0.00143, 0.0, 0.00143, 0.00143, 0.00143], "0.0: tcode reported no coder call")
        old = mine.replace('"time": "20', '"time": "19')        # an earlier run's lines, a century ago
        late = mine.replace('"time": "20', '"time": "21')       # a later run's
        self.log.write_text(old + mine + late)
        self.assertEqual(self.cost(), cost)

    def test_a_log_that_is_gone_is_never_a_cost_of_zero(self):
        self.call("pm", (1000, 100, 0, 0))
        self.log.unlink(missing_ok=True)
        turns = {"turns": [{**turn("pm", 9, 9), "cost_usd": 0.5}, {**turn("coder", 9, 9), "cost_usd": 0.5}]}
        for transcript in ({"turns": [turn("pm", 9, 9), turn("coder", 9, 9)]}, turns):
            cost = self.doc(transcript, teardown={"result": "clean", "leftover": []})["cost"]
            self.assertEqual([cost[k] for k in COST[:4]], ["unknown"] * 4)
            self.assertEqual((cost["cost_basis"], cost["is_final"]), ("price-table", False))

    def test_a_mock_run_reads_no_signer_log(self):
        self.call("pm", (1000, 100, 0, 0))
        self.assertEqual(self.doc(model="mock")["cost"]["cost_basis"], "price-table")


class CompletedRunTest(RealSigner, CompletionCase):
    def test_a_call_that_the_stop_cut_is_in_the_total_the_agent_writes(self):
        """#14626: the last save comes after the signer's end, so no later `status` has to settle the total."""
        log = self.tmp / "signer.jsonl"
        log.unlink(missing_ok=True)
        proc = self.start_signer(log)
        self.launch()
        handler, answer = self.upstream.RequestHandlerClass, self.upstream.RequestHandlerClass.do_POST

        def open_until_the_run_has_ended(request):
            wait_until(lambda: self.agent.stop.is_set(), LIMIT_S)
            time.sleep(1)                               # SIGTERM has come: the signer waits for this call
            answer(request)

        def call():
            conn = http.client.HTTPConnection("127.0.0.1", json.loads(log.read_text().splitlines()[0])["port"], timeout=LIMIT_S)
            conn.request("POST", f"{ERGO}/converse", body(1000), {"content-type": "application/json"})
            conn.getresponse().read()
            conn.close()

        with mock.patch.object(handler, "do_POST", open_until_the_run_has_ended):
            caller = threading.Thread(target=call, daemon=True)
            caller.start()
            self.thread.start()
            self.join()
            caller.join(LIMIT_S)
        self.assertIsNotNone(proc.poll())
        (row,) = [r for r in map(json.loads, log.read_text().splitlines()) if r["event"] == "call"]
        cost, before = json.loads(self.rd.metrics.read_text())["cost"], self.rd.metrics.read_bytes()
        self.assertEqual((cost["model_usd"], cost["pm_usd"], cost["coder_usd"], cost["is_final"]),
                         (round(float(row["cost_usd"]), 6), "unknown", "unknown", True))
        self.assert_completed(["done"])
        self.assertEqual(self.status()["cost.known_usd"], str(cost["model_usd"]))
        self.assertEqual(self.rd.metrics.read_bytes(), before, "a status writes nothing")


if __name__ == "__main__":
    unittest.main()
