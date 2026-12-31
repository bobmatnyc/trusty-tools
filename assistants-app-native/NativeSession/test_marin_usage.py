"""Marin speech use is counted per day and month and read through a signed route (#14837).

Run with python3 -m unittest test_marin_usage from this directory.
"""
import datetime
import itertools
import json
from pathlib import Path
import socket
import tempfile
import unittest
from unittest.mock import MagicMock, patch

import marin_speech
import marin_usage
import test_marin_speech
import test_mobile_gateway


class Ledger(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.folder = Path(folder.name)
        self.day = datetime.date(2026, 1, 30)
        self.ledger = marin_usage.Ledger(self.folder, today=lambda: self.day)

    def settings(self, **value):
        (self.folder / marin_usage.SETTINGS).write_text(json.dumps(value))

    def test_counter_adds_a_session(self):
        self.ledger.record(6.0, {"output_tokens": 10, "output_token_details.audio_tokens": 8})
        self.ledger.record(3.0, {"output_tokens": 2})
        report = self.ledger.report()
        totals = {"sessions": 2, "seconds": 9.0, "estimated_usd": 0.0036,
                  "usage": {"output_tokens": 12, "output_token_details.audio_tokens": 8}}
        self.assertEqual(report["today"], {"date": "2026-01-30", **totals})
        self.assertEqual(report["month"], {"month": "2026-01", **totals})
        self.assertEqual((report["price_per_minute_usd"], report["spend_limit_usd"]), (0.024, None))
        stored = json.loads((self.folder / marin_usage.LEDGER).read_text())
        self.assertEqual(stored["days"]["2026-01-30"]["sessions"], 2)
        self.assertEqual(list(self.folder.glob(".marin-usage-*")), [])  # the atomic write left no temp file

    def test_day_and_month_roll_over(self):
        self.ledger.record(60.0, {})
        self.day = datetime.date(2026, 1, 31)
        self.ledger.record(30.0, {})
        report = self.ledger.report()
        self.assertEqual((report["today"]["seconds"], report["month"]["seconds"]), (30.0, 90.0))
        self.assertEqual(report["month"]["sessions"], 2)
        self.day = datetime.date(2026, 2, 1)
        self.ledger.record(6.0, {})
        report = self.ledger.report()
        self.assertEqual((report["today"]["date"], report["month"]["month"]), ("2026-02-01", "2026-02"))
        self.assertEqual((report["today"]["sessions"], report["month"]["sessions"]), (1, 1))
        self.assertEqual(report["month"]["seconds"], 6.0)
        self.assertEqual(sorted(self.ledger.load()), ["2026-01-30", "2026-01-31", "2026-02-01"])

    def test_only_the_latest_days_are_kept(self):
        with patch("marin_usage.MAX_DAYS", 3):
            for offset in range(5):
                self.day = datetime.date(2026, 1, 1) + datetime.timedelta(days=offset)
                self.ledger.record(1.0, {})
        self.assertEqual(sorted(self.ledger.load()), ["2026-01-03", "2026-01-04", "2026-01-05"])

    def test_a_damaged_file_is_reported_and_kept(self):
        path = self.folder / marin_usage.LEDGER
        path.write_text('{"days": []}')
        with self.assertRaises(ValueError):
            self.ledger.record(1.0, {})
        self.assertEqual(path.read_text(), '{"days": []}')

    def test_limit_unset_never_reports_reached(self):
        self.ledger.record(600000.0, {})
        self.assertFalse(self.ledger.report()["limit_reached"])
        self.settings(spend_limit_usd=None)
        report = self.ledger.report()
        self.assertEqual((report["spend_limit_usd"], report["limit_reached"]), (None, False))

    def test_limit_set_reports_reached(self):
        self.settings(spend_limit_usd=0.024)
        self.ledger.record(30.0, {})
        self.assertFalse(self.ledger.report()["limit_reached"])
        self.ledger.record(30.0, {})
        report = self.ledger.report()
        self.assertEqual((report["month"]["estimated_usd"], report["limit_reached"]), (0.024, True))
        self.settings(price_per_minute_usd=0.06, spend_limit_usd=1)
        report = self.ledger.report()
        self.assertEqual((report["month"]["estimated_usd"], report["limit_reached"]), (0.06, False))
        self.settings(spend_limit_usd="none")
        with self.assertRaises(ValueError):
            self.ledger.report()


class Relay(unittest.TestCase):
    """The relay counts each session from its frames; the worker sends what the provider reported."""

    AUDIO, serve = test_marin_speech.EndLog.AUDIO, test_marin_speech.EndLog.serve
    USED = {"output_tokens": 7, "output_token_details.audio_tokens": 5}

    def test_a_session_failing_midway_still_counts(self):
        for ending in ({"error": "x", "reason": "cut_stream"}, {"done": True}):
            with self.subTest(ending=ending):
                _, handler = self.serve(self.AUDIO, {"usage": self.USED}, ending)
                handler.server.marin_usage.record.assert_called_once_with(2 / 48000, self.USED)
                sent = [json.loads(frame) for frame in handler.wfile.getvalue().splitlines()]
                self.assertFalse(any("usage" in frame for frame in sent), sent)

    def test_a_session_the_relay_ends_counts_the_usage_already_sent(self):
        """The relay stops reading on these ends; the queued usage frames are still counted, once (#14837)."""
        later = {"output_tokens": 1}
        ends = {"client_closed": {"client": "gone", "close_worker": False},
                "revoked": {"deliver": False},
                "timed_out": {"close_worker": False, "clock": itertools.chain([0, 0], itertools.repeat(46))}}
        for name, how in ends.items():
            with self.subTest(end=name):
                lines, handler = self.serve(self.AUDIO, {"usage": self.USED}, {"usage": later}, **how)
                record = handler.server.marin_usage.record
                record.assert_called_once()
                self.assertEqual(record.call_args.args[1], {"output_tokens": 8, "output_token_details.audio_tokens": 5})
                self.assertRegex(lines[0], rf"^speech ended: reason={'other' if name == 'revoked' else name} ")

    def test_a_failed_count_ends_nothing(self):
        server = MagicMock()
        server.marin_usage.record.side_effect = ValueError("Unreadable usage file")
        with patch("sys.stderr") as errors:
            marin_usage.count_use(MagicMock(server=server), 96000, {})
        server.marin_usage.record.assert_called_once_with(2.0, {})
        errors.write.assert_called_once_with("speech usage not recorded: ValueError\n")

    def test_worker_sends_each_responses_usage_as_it_arrives(self):
        done = {"type": "response.done", "response": {
            "status": "completed", "usage": {"output_tokens": 3, "output_token_details": {"audio_tokens": 2}},
            "output": [{"content": [{"type": "audio", "transcript": "Other words."}]}]}}
        ws = MagicMock()
        ws.recv.side_effect = [json.dumps(event) for event in
                               [{"type": "response.output_audio.delta", "delta": "AAA="}, done] * 2]
        ours, theirs = socket.socketpair()
        with ours, patch("marin_speech.provider_connection") as connect, patch("marin_speech.threading.Thread"):
            connect.return_value.__enter__.return_value = ws
            ours.sendall(marin_speech.line({"text": "Private words."}))
            marin_speech.worker(theirs.detach())
            with ours.makefile("rb") as reader:
                for _ in range(2):  # the first try and the second, each reported once
                    self.assertEqual(json.loads(reader.readline()),
                                     {"usage": {"output_tokens": 3, "output_token_details.audio_tokens": 2}})
                self.assertEqual(json.loads(reader.readline()),
                                 {"error": marin_speech.UNAVAILABLE, "reason": "refused"})


class Route(test_mobile_gateway.GatewayHarness):
    def test_route_requires_the_signature_and_returns_the_totals(self):
        path = marin_usage.ROUTE
        self.server.marin_usage.today = lambda: datetime.date(2026, 3, 4)
        self.server.marin_usage.record(30.0, {"output_tokens": 5})
        self.assertEqual(self.request("GET", path), (401, None))
        self.enroll()
        session = self.unlock()
        self.assertEqual(self.request("GET", path, headers=self.headers(session, "/api/threads")), (401, None))
        headers = self.headers(session, path)
        totals = {"sessions": 1, "seconds": 30.0, "usage": {"output_tokens": 5}, "estimated_usd": 0.012}
        self.assertEqual(self.request("GET", path, headers=headers), (200, {
            "today": {"date": "2026-03-04", **totals}, "month": {"month": "2026-03", **totals},
            "price_per_minute_usd": 0.024, "spend_limit_usd": None, "limit_reached": False}))
        self.assertEqual(self.request("GET", path, headers=headers), (409, None))
        self.assertEqual(self.request("POST", path, headers=self.headers(session, path, "POST")), (404, None))
        (self.server.marin_usage.folder / marin_usage.LEDGER).write_text('{"version": 1, "days": {"x": 1}}')
        self.assertEqual(self.request("GET", path, headers=self.headers(session, path)), (503, None))


if __name__ == "__main__":
    unittest.main()
