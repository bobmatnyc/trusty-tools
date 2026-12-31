"""An error on the thread that reads or records events ends the run (#14192).

Why: with that thread gone the run and its paid work would go on unrecorded until the next stop or the deadline.
What: the real agent in this process over a real pipe to `tests/fake_tcode.py`, whose task goes on far longer than
the test; the event file's `open` fails, or an event or a line is malformed.
Test: this file; `tests.test_stops` proves the model link is cut first.
"""
# #14192: lost events.

import builtins
import contextlib
import errno
import json
import threading
import unittest
from unittest import mock

from tc_run import metrics
from tc_run.rundir import pid_alive
from tests.test_no_reply import WAIT_S, FullDisk, NoReplyCase

LONG = {"FAKE_TCODE_SLICES": 100000, "FAKE_TCODE_SLICE_S": 0.02}
FULL = "No space left on device"


def full(*_):
    raise OSError(errno.ENOSPC, FULL)


class EventLossTest(NoReplyCase):
    def begin(self, task):
        """A run in the middle of its first task or of a follow-up."""
        self.rpc_log.write_text("")
        if task == "first":
            self.launch(**LONG)
            self.thread.start()
        else:
            self.start(FAKE_TCODE_SLICES=3, FAKE_TCODE_SLICE_S=0.5)
            self.assertIs(self.follow_up()["ok"], True)
        self.spy()
        seen = len(self.rd.read_events()) if task != "first" else 0
        self.wait_for(lambda: len(self.rd.read_events()) >= seen + 4, "some recorded events")

    def spy(self):
        """Collect the stops the agent logs in `self.stops`."""
        self.stops, log = [], self.agent.log

        def spied(msg):
            if msg.startswith("stop by"):
                self.stops.append(msg)
            log(msg)

        self.agent.log = spied

    def full_event_file(self):
        """From now on an event write leaves half a line, then fails."""
        real = builtins.open

        def fail(path, *args, **kwargs):
            if str(path) != str(self.rd.events):
                return real(path, *args, **kwargs)
            with real(path, "a") as handle:
                handle.write('{"kind": "llm_resp')
            full()

        return mock.patch("tc_run.agent.open", fail, create=True)

    def assert_over(self):
        self.wait_for(lambda: self.agent.state.get("stop"), "the stop")
        self.thread.join(WAIT_S)
        self.assertFalse(self.thread.is_alive(), "the agent must exit")
        self.assertFalse(pid_alive(self.agent.state["local_serve_pid"]), "the serve process must be gone")
        self.assertEqual(self.agent.state["stop"]["by"], "events")
        self.assertEqual(len(self.stops), 1, self.stops)

    def assert_lost(self, statuses, why, recorded=None):
        self.assert_over()
        self.assert_ended("events", statuses, "events can no longer be recorded", why)
        if recorded is not None:
            kept = self.rd.read_events()
            self.assertEqual(kept[:len(recorded)], recorded, "what was recorded stays")
        doc = self.metrics()
        self.assertEqual(metrics.validate(doc), [])
        self.assertEqual(doc["calls"], "unknown")
        for role in ("pm", "coder"):
            self.assertEqual(set(doc["usage"][role].values()), {"unknown"})
        self.assertEqual({doc["cost"][k] for k in ("pm_usd", "coder_usd", "model_usd", "total_usd")}, {"unknown"})
        extra = json.loads((self.rd.path / "measurements.json").read_text())
        self.assertEqual((extra["model_calls"], extra["model_latency"]["calls"]), ("unknown", "unknown"))

    def test_a_failed_event_write_ends_the_run(self):
        for task, statuses in (("first", ["failed"]), ("follow-up", ["done", "failed"])):
            with self.subTest(task=task):
                self.begin(task)
                recorded = self.rd.read_events()
                with self.full_event_file():
                    self.assert_lost(statuses, FULL, recorded)

    def test_a_disk_that_stays_full_still_ends_the_run_and_nothing_says_done(self):
        for task in ("first", "follow-up"):
            with self.subTest(task=task):
                self.begin(task)
                self.rd.patch.mkdir()
                self.rd.save = full
                with contextlib.redirect_stdout(FullDisk()), self.full_event_file(), \
                        mock.patch.object(metrics, "write_atomic", full):
                    self.assert_over()
                self.assertIn("save run.json failed", " ".join(self.agent.state["stop"]["errors"]))
                self.assertNotEqual(self.statuses()[-1], "done")
                self.assertFalse(self.rd.metrics.exists() and self.metrics()["run"]["work_status"] == "done")

    def test_malformed_events_end_the_run_once(self):
        for task, statuses in (("first", ["failed"]), ("follow-up", ["done", "failed"])):
            with self.subTest(task=task):
                self.begin(task)
                for _ in range(3):
                    self.agent.on_event({"seq": "not a number", "kind": "log"})
                self.assert_lost(statuses, "ValueError")

    def test_events_lost_during_another_stop_leave_its_record_and_make_the_totals_unknown(self):
        self.begin("first")
        end_serve = self.agent.node.end_serve

        def lose_then_end():
            self.agent.on_event({"seq": "not a number", "kind": "log"})
            self.wait_for(lambda: self.agent.stop_errors, "the lost event")
            end_serve()

        self.agent.node.end_serve = lose_then_end
        self.assertEqual(self.agent.handle({"op": "stop"})["result"]["by"], "operator")
        self.agent.stop.set()                           # serve_conn sets it after the answer
        self.thread.join(WAIT_S)
        self.assertEqual(len(self.stops), 1, self.stops)
        self.assertEqual((self.state()["stop"]["by"], self.statuses()), ("operator", ["cancelled"]))
        self.assertIn("events can no longer be recorded", self.state()["stop"]["errors"][0])
        self.assertEqual(self.metrics()["calls"], "unknown")

    def test_an_error_on_the_reader_thread_ends_the_run(self):
        self.launch(FAKE_TCODE_BAD_LINE='["id"]', **LONG)
        self.thread.start()
        self.spy()
        self.wait_for(lambda: self.agent.attached.is_set(), "the session")
        answers = []

        def send():
            try:
                self.agent.handle({"op": "send", "text": "x"})
            except Exception as exc:  # noqa: BLE001 - the test reads it
                answers.append(str(exc))

        asker = threading.Thread(target=send, daemon=True)
        asker.start()
        self.assert_lost(["failed"], "AttributeError")
        asker.join(WAIT_S)
        self.assertIn("can no longer be read", answers[0])

    def test_a_task_whose_end_cannot_be_saved_is_not_done(self):
        self.launch(FAKE_TCODE_SLICES=2, FAKE_TCODE_SLICE_S=0.1)
        real = self.rd.save

        def save(state):
            if state["tasks"] and state["tasks"][-1]["status"] == "done":
                full()
            real(state)

        self.rd.save = save
        self.spy()
        self.thread.start()
        self.assert_lost(["failed"], FULL)


if __name__ == "__main__":
    unittest.main()
