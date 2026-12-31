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
        self.assertEqual((report["price_per_minute_usd"], report["spend_limit_usd"]), (0.024, 20))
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

    def test_no_settings_file_means_the_owner_limit_and_null_means_none(self):
        self.ledger.record(600000.0, {})
        report = self.ledger.report()
        self.assertEqual((report["limit_usd"], report["limit_reached"]), (20, True))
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
            "price_per_minute_usd": 0.024, "spend_limit_usd": 20, "limit_usd": 20, "limit_reached": False}))
        self.assertEqual(self.request("GET", path, headers=headers), (409, None))
        self.assertEqual(self.request("POST", path, headers=self.headers(session, path, "POST")), (404, None))
        (self.server.marin_usage.folder / marin_usage.LEDGER).write_text('{"version": 1, "days": {"x": 1}}')
        self.assertEqual(self.request("GET", path, headers=self.headers(session, path)), (503, None))


class DailyLimit(test_mobile_gateway.GatewayHarness):
    """Above the daily limit no new Marin conversation starts; a running one finishes (#14837)."""

    START = "/api/speech/conversation"

    def setUp(self):
        super().setUp()
        self.ledger, self.now = self.server.marin_usage, [1_800_000_000.0]
        self.ledger.today, self.ledger.clock = (lambda: datetime.date(2026, 3, 4)), (lambda: self.now[0])
        self.enroll()
        self.session = self.unlock()

    def limit(self, usd):
        (self.ledger.folder / marin_usage.SETTINGS).write_text(json.dumps({"spend_limit_usd": usd}))

    def start(self):
        return self.request("POST", self.START, headers=self.headers(self.session, self.START, "POST"))

    def end(self, conversation):
        path = f"{self.START}/{conversation}/end"
        return self.request("POST", path, headers=self.headers(self.session, path, "POST"))[0]

    def speak(self, conversation=None):
        """One signed speech request; the worker cannot start, so an admitted request answers 503 UNAVAILABLE."""
        body = {"text": "Hello."} | ({} if conversation is None else {"conversation": conversation})
        headers = self.headers(self.session, "/api/speech", "POST", json.dumps(body).encode())
        with patch("marin_speech.open_worker", side_effect=OSError), patch("sys.stderr"):
            return self.request("POST", "/api/speech", body, headers)

    def assertAdmitted(self, reply):
        self.assertEqual(reply, (503, {"error": marin_speech.UNAVAILABLE}))

    def assertLimited(self, reply, spent=0.024, limit=0.024):
        self.assertEqual(reply[0], 429)
        # The next local midnight after the ledger's day, in this host's zone, as the gateway computes it.
        tomorrow = self.ledger.today() + datetime.timedelta(days=1)
        resets = datetime.datetime.combine(tomorrow, datetime.time()).astimezone().isoformat(timespec="seconds")
        self.assertEqual({key: reply[1][key] for key in ("code", "spent_today_usd", "limit_usd", "resets_at")},
                         {"code": "marin_daily_limit", "spent_today_usd": spent, "limit_usd": limit,
                          "resets_at": resets})
        self.assertIsInstance(reply[1]["error"], str)

    def test_start_below_the_limit_and_refused_above_it(self):
        self.limit(0.024)
        self.assertEqual(self.ledger.today(), datetime.date(2026, 3, 4))
        self.ledger.record(30.0, {})
        status, body = self.start()
        self.assertEqual((status, body["expires_after_idle_s"]), (200, 600))
        self.assertRegex(body["id"], r"^[0-9a-f]{32}$")
        self.assertNotEqual(self.start()[1]["id"], body["id"])  # ids are never reused
        self.ledger.record(30.0, {})
        reply = self.start()
        self.assertLimited(reply)
        self.assertTrue(reply[1]["resets_at"].startswith("2026-03-05T00:00:00"), reply[1]["resets_at"])
        self.assertEqual(self.request("POST", self.START)[0], 401)

    def test_a_live_conversation_is_never_refused_for_the_limit(self):
        self.limit(0.024)
        conversation = self.start()[1]["id"]
        self.ledger.record(600.0, {})
        self.assertAdmitted(self.speak(conversation))
        self.assertLimited(self.speak(), spent=0.24)
        self.assertLimited(self.speak("0" * 32), spent=0.24)  # an unknown id is a new start, checked

    def test_a_request_without_an_id_works_below_the_limit_and_gets_429_above_it(self):
        self.limit(None)  # an explicit "no limit"
        self.ledger.record(600000.0, {})
        self.assertAdmitted(self.speak())
        self.limit(0.024)
        self.ledger.today = lambda: datetime.date(2026, 3, 5)  # a new local day starts at zero
        self.assertAdmitted(self.speak())
        self.ledger.record(60.0, {})
        reply = self.speak()
        self.assertLimited(reply)

    def test_an_ended_or_idle_conversation_is_a_new_start(self):
        self.limit(0.024)
        ended, idle = self.start()[1]["id"], self.start()[1]["id"]
        self.ledger.record(60.0, {})
        self.assertEqual(self.end(ended), 204)
        self.assertLimited(self.speak(ended))
        self.now[0] += 599
        self.assertAdmitted(self.speak(idle))  # each request restarts the idle time
        self.now[0] += 599
        self.assertAdmitted(self.speak(idle))
        self.now[0] += 600
        self.assertLimited(self.speak(idle))

    def test_a_restart_keeps_the_live_conversations(self):
        self.limit(0.024)
        conversation = self.start()[1]["id"]
        self.ledger.record(60.0, {})
        restarted = marin_usage.Ledger(self.ledger.folder, today=self.ledger.today, clock=self.ledger.clock)
        self.assertTrue(restarted.admit(conversation, test_mobile_gateway.fingerprint(self.key)))
        with self.assertRaises(marin_usage.Refused):
            restarted.admit(conversation, "another device")  # an id is bound to its device
        self.server.marin_usage = restarted
        self.assertAdmitted(self.speak(conversation))

    def test_a_damaged_count_refuses_new_conversations_only(self):
        self.limit(0.024)
        conversation = self.start()[1]["id"]
        (self.ledger.folder / marin_usage.LEDGER).write_text('{"version": 1, "days": []}')
        status, body = self.start()
        self.assertEqual((status, body["code"]), (503, "marin_usage_unavailable"))
        self.assertEqual(self.speak()[1]["code"], "marin_usage_unavailable")
        self.assertAdmitted(self.speak(conversation))

    def test_an_unsaved_count_refuses_new_requests_until_it_is_saved(self):
        """A failed save keeps the cost in memory; new requests get 503 until the next save adds it (#14837)."""
        self.limit(1)
        conversation = self.start()[1]["id"]
        self.ledger.record(30.0, {"output_tokens": 2})
        with patch("marin_usage.tempfile.mkstemp", side_effect=OSError("No space left on device")), \
                patch("sys.stderr"):
            marin_usage.count_use(MagicMock(server=self.server), 60 * 48000, {"output_tokens": 5})
            self.assertEqual(self.speak()[1]["code"], "marin_usage_unavailable")
            status, body = self.start()
            self.assertEqual((status, body["code"]), (503, "marin_usage_unavailable"))
            self.assertAdmitted(self.speak(conversation))
            self.assertEqual(self.ledger.report()["today"]["seconds"], 90.0)  # the unsaved cost is shown
        self.assertAdmitted(self.speak())  # the store took the save again
        today = self.ledger.report()["today"]
        self.assertEqual((today["sessions"], today["seconds"], today["usage"]), (2, 90.0, {"output_tokens": 7}))
        self.assertEqual(self.start()[0], 200)

    def test_a_missing_settings_file_means_20_usd_a_day(self):
        """#14837: the owner's limit holds on a host where the installer wrote no settings."""
        self.assertFalse((self.ledger.folder / marin_usage.SETTINGS).exists())
        self.assertEqual(self.start()[0], 200)
        self.ledger.record(50000.0, {})  # 50000 s at 0.024 USD a minute is 20 USD
        self.assertLimited(self.start(), spent=20.0, limit=20)
        self.assertLimited(self.speak(), spent=20.0, limit=20)

    def test_a_damaged_settings_file_refuses_new_requests_only(self):
        """Never "no limit": bad JSON, a wrong type, a negative value or an unreadable file is a 503 (#14837)."""
        conversation = self.start()[1]["id"]
        path = self.ledger.folder / marin_usage.SETTINGS
        for content, mode in (("{", 0o600), ('{"spend_limit_usd": "20"}', 0o600), ("[20]", 0o600),
                              ('{"spend_limit_usd": -1}', 0o600), ('{"spend_limit_usd": 20}', 0o000)):
            with self.subTest(content=content, mode=oct(mode)):
                path.write_text(content)
                path.chmod(mode)
                try:
                    status, body = self.start()
                    self.assertEqual((status, body["code"]), (503, "marin_usage_unavailable"))
                    self.assertEqual(self.speak()[1]["code"], "marin_usage_unavailable")
                    self.assertAdmitted(self.speak(conversation))
                finally:
                    path.chmod(0o600)

    def test_an_explicit_setting_wins(self):
        self.ledger.record(50000.0, {})
        self.limit(None)
        self.assertAdmitted(self.speak())
        self.limit(100)
        self.assertAdmitted(self.speak())
        self.limit(1)
        self.assertLimited(self.speak(), spent=20.0, limit=1)

    def test_prepare_is_not_a_conversation(self):
        self.limit(0.024)
        self.ledger.record(60.0, {})
        before = (self.ledger.folder / marin_usage.LEDGER).read_bytes()
        path = "/api/speech/prepare"
        with patch.object(self.server.prepared_voice, "prepare") as prepare:
            self.assertEqual(self.request("POST", path, headers=self.headers(self.session, path, "POST"))[0], 204)
        prepare.assert_called_once()
        self.assertEqual((self.ledger.folder / marin_usage.LEDGER).read_bytes(), before)
        self.assertEqual(json.loads(before).get("conversations", {}), {})

    def test_the_report_names_the_daily_limit(self):
        self.limit(0.024)
        self.ledger.record(60.0, {})
        report = self.ledger.report()
        self.assertEqual((report["limit_usd"], report["limit_reached"]), (0.024, True))
        self.ledger.today = lambda: datetime.date(2026, 3, 5)
        self.assertFalse(self.ledger.report()["limit_reached"])  # the month total alone is not the limit


if __name__ == "__main__":
    unittest.main()
