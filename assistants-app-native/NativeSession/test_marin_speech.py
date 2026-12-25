"""Exercise signed speech and deterministic provider transitions without a credential."""
import base64
import contextlib
from contextlib import closing
import io
import itertools
import json
import re
import socket
import sqlite3
import threading
import time
import unicodedata
import unittest
from unittest.mock import MagicMock, patch

import marin_speech
import test_gateway


class Passages(unittest.TestCase):
    def test_split_paragraphs_sentences_and_unbroken_text(self):
        samples = ["One. Two. Three. Four. Five.", "First line.\n\nSecond paragraph.", "日本語" * 400]
        for text in samples:
            chunks = list(marin_speech.passages(text, 12))
            self.assertTrue(all(0 < len(part) <= 12 for part in chunks))
            self.assertEqual("".join("".join(chunks).split()), "".join(text.split()))
        self.assertEqual(list(marin_speech.passages("First. Second.", 9)), ["First.", "Second."])

    def test_each_passage_has_its_own_provider_response(self):
        sample = "Read me. " * 110
        passages = list(marin_speech.speech_passages(sample))
        self.assertEqual(passages[0], "Read me.")
        self.assertEqual(" ".join(passages), sample.strip())
        pcm = b"\x00\x00\x01\x00"
        events = [{"type": "session.created"}]
        for passage in passages:
            # A provider frame may bisect a sample. Client frames never do.
            events.extend([{"type": "response.output_audio.delta", "delta": base64.b64encode(piece).decode()}
                           for piece in (pcm[:1], pcm[1:])])
            events.append({"type": "response.done", "response": {"status": "completed", "output": [{"content": [{"type": "audio", "transcript": passage}]}]}})
        ws = MagicMock()
        ws.recv.side_effect = map(json.dumps, events)
        with patch.dict("os.environ", {"OPENAI_API_KEY": "fake-key"}), patch("websockets.sync.client.connect") as connect:
            connect.return_value.__enter__.return_value = ws
            frames = list(marin_speech.synthesize(sample))
        self.assertEqual([base64.b64decode(f["audio"]) for f in frames], [pcm] * len(passages))
        responses = [json.loads(call.args[0])["response"] for call in ws.send.call_args_list]
        self.assertEqual([r["input"][0]["content"][0]["text"] for r in responses], passages)
        for response in responses:
            self.assertEqual(response["audio"]["output"]["voice"], "marin")
            self.assertEqual(response["audio"]["output"]["format"], {"type": "audio/pcm", "rate": 24000})

    def test_commentary_is_discarded_before_any_audio_reaches_the_client(self):
        ws = MagicMock()
        events = []
        for pcm, transcript in [(b"xx", "I will read the passage. Hello."), (b"ok", "Hello!")]:
            events.extend([{"type": "response.output_audio.delta", "delta": base64.b64encode(pcm).decode()},
                           {"type": "response.done", "response": {"status": "completed", "output": [
                               {"content": [{"type": "output_audio", "transcript": transcript}]}]}}])
        ws.recv.side_effect = map(json.dumps, events)
        frames = list(marin_speech.render(ws, "Hello."))
        self.assertEqual([base64.b64decode(frame["audio"]) for frame in frames], [b"ok"])

    def test_missing_transcript_or_extra_signoff_never_releases_audio(self):
        ws = MagicMock()
        events = []
        for content in [[], [{"type": "audio", "transcript": "Hello. That was the passage."}]]:
            events.extend([{"type": "response.output_audio.delta", "delta": "AAA="},
                           {"type": "response.done", "response": {"status": "completed", "output": [
                               {"content": content}]}}])
        ws.recv.side_effect = map(json.dumps, events)
        with self.assertRaisesRegex(ValueError, "did not match"):
            next(marin_speech.render(ws, "Hello."))


def main_words(text):
    """A copy of the rule before #14217: the reference for what was already accepted."""
    return re.findall(r"[^\W_]+", unicodedata.normalize("NFKC", text).casefold().replace("’", "").replace("'", ""))


# Each number's value, digit form and spoken forms, written out by hand.
NUMBERS = [
    (("n", 0), "0", "zero"), (("n", 1), "1", "one"), (("n", 3), "3", "three"), (("n", 5), "5", "five"),
    (("n", 10), "10", "ten"), (("n", 15), "15", "fifteen"), (("n", 20), "20", "twenty"),
    (("n", 25), "25", "twenty-five", "twenty five"), (("n", 30), "30", "thirty"), (("n", 50), "50", "fifty"),
    (("n", 100), "100", "one hundred"), (("n", 105), "105", "one hundred five", "one hundred and five"),
    (("n", 1005), "1005", "one thousand five", "one thousand and five"), (("n", 1030), "1030"),
    (("n", 1995), "1995", "nineteen ninety-five", "one thousand nine hundred and ninety-five"),
    (("n", 2025), "2025", "twenty twenty-five", "twenty twenty five", "two thousand twenty-five"), (("n", 2030), "2030", "twenty thirty"),
    (("n", 0.5), "0.5", "zero point five"), (("n", 1.5), "1.5", "one point five"),
    (("n", 5.5), "5.5", "five point five"), (("%", 5), "5%", "five percent"), (("%", 15), "15%", "fifteen percent"),
    (("%", 5.5), "5.5%", "five point five percent"), (("$", 5), "$5", "five dollars"),
    (("$", 50), "$50", "fifty dollars"), (("$", 105), "$105", "one hundred five dollars",
     "one hundred and five dollars"),
    (("$", 0.5), "$0.50", "fifty cents"),
    (("$", 5.5), "$5.50", "five dollars and fifty cents", "five dollars & fifty cents",
     "five dollars fifty cents"),
    (("€", 5), "€5", "EUR 5", "five euros"), (("th", 5), "5th", "fifth"), (("th", 25), "25th", "twenty-fifth", "twenty fifth"),
    (("t", 630), "10:30", "ten thirty"), (("t", 330), "5:30", "five thirty"), (("t", 305), "5:05", "five oh five"),
    (("n", -5), "-5", "minus five"), (("n", 1 / 2), "1/2", "one half"), (("n", 1 + 1 / 2), "1 1/2", "1½"),
]
JOINTS = (" ", ", ", "-", " and ", " cups and ")
# "¢" is cents as such. "50 cents" is also "$0.50", but never a euro amount or 100 cents and more.
CENTS = [
    (("¢", 1), "1 cent", "one cent"), (("¢", 50), "50 cents", "fifty cents"),
    (("¢", 99), "99 cents", "ninety-nine cents"), (("¢", 100), "100 cents", "one hundred cents"),
    (("¢", 150), "150 cents", "one hundred fifty cents", "one hundred and fifty cents"),
    (("¢", 1200), "1200 cents", "twelve hundred cents", "one thousand two hundred cents"),
    (("$", 0.01), "$0.01", "1 cent", "one cent"), (("$", 0.5), "$0.50", "50 cents", "fifty cents"),
    (("$", 0.99), "$0.99", "99 cents", "ninety-nine cents"),
    (("€", 0.01), "€0.01"), (("€", 0.5), "€0.50"), (("€", 0.99), "€0.99"),
    (("$", 0), "$0", "zero dollars"), (("€", 0), "€0", "zero euros"), (("n", 100), "100", "one hundred"),
    (("$", 1), "$1", "one dollar"), (("€", 1), "€1", "one euro"),
    (("$", 1.5), "$1.50", "one dollar and fifty cents", "one dollar and 50 cents",
     "one dollar 50 cents", "one dollar fifty cents"),
    (("€", 1.5), "€1.50", "one euro and fifty cents", "one euro and 50 cents",
     "one euro fifty cents", "one euro 50 cents"),
    (("$", 1.01), "$1.01", "one dollar and one cent", "one dollar and 1 cent",
     "one dollar one cent", "one dollar 1 cent"),
    (("€", 1.01), "€1.01", "one euro and one cent", "one euro and 1 cent",
     "one euro one cent", "one euro 1 cent"),
    (("$", 1.99), "$1.99", "one dollar and ninety-nine cents", "one dollar and 99 cents",
     "one dollar ninety-nine cents", "one dollar 99 cents"),
    (("€", 1.99), "€1.99", "one euro and ninety-nine cents", "one euro and 99 cents",
     "one euro ninety-nine cents", "one euro 99 cents"),
    (("$", 12), "$12", "twelve dollars"), (("€", 12), "€12", "twelve euros"),
]


def generated_texts():
    """Map each text of 1 to 3 numbers to every list of values it can mean."""
    texts = {}
    forms = [(number[0], form) for number in NUMBERS for form in number[1:]]
    few = [(value, form) for value, form in forms if form in (
        "1", "one", "5", "five", "0.5", "1.5", "one point five", "100", "one hundred", "105", "one hundred and five",
        "$5", "five dollars", "$0.50", "fifty cents", "$5.50", "five dollars and fifty cents")]
    cents = [(number[0], form) for number in CENTS for form in number[1:]]
    for value, form in forms + cents:
        texts.setdefault(form, set()).add((value,))
        texts.setdefault("an octave is " + form, set()).add((value,))
    for size, items, joints in ((2, forms, JOINTS), (3, few, (", ", " and ")), (2, cents, (" ", " and "))):
        for parts in itertools.product(items, repeat=size):
            if any(value[0] == "€" for value, _ in parts) and any(
                    value[0] == "$" and value[1] < 1 and "cent" in form for value, form in parts):
                continue  # beside a euro amount, "50 cents" is not "$0.50"
            for joint in joints:
                texts.setdefault(joint.join(form for _, form in parts), set()).add(tuple(value for value, _ in parts))
    return texts


def new_accepts(texts):
    """Every ordered pair that `same_speech` accepts and the old rule refuses.

    A new accept needs an equal simple form, so grouping by that form covers all pairs. A fixed
    sample is also compared pair by pair, without the grouping.
    """
    singles = [form for number in NUMBERS + CENTS for form in number[1:]]
    groups = {None: singles + sorted(texts)[::500]}
    for text in texts:
        with contextlib.suppress(Exception):
            groups.setdefault(repr(marin_speech.simple_form(text)), []).append(text)
    pairs = {pair for group in groups.values() for pair in itertools.permutations(group, 2)}
    return sorted(pair for pair in pairs if main_words(pair[0]) != main_words(pair[1])
                  and marin_speech.same_speech(*pair))


class SpokenNumbers(unittest.TestCase):
    """The simple comparison: the usual spoken numbers and nothing that changes a value (#14217)."""

    ACCEPTED = """
        It costs $5. | it costs five dollars
        $1 now | one dollar now
        $5.50 | five dollars and fifty cents
        $5.50 | five dollars fifty cents
        $0.50 | fifty cents
        €5 | five euros
        EUR 20 each | twenty euros each
        15% off | fifteen percent off
        2.5% | two point five per cent
        9999 | nine thousand nine hundred ninety-nine
        105 people | one hundred and five people
        In 1995, yes | in nineteen ninety-five yes
        1995 | one thousand nine hundred ninety five
        2005 | two thousand and five
        2026 | twenty twenty-six
        1905 | nineteen oh five
        3.14 | three point one four
        the 21st day | the twenty-first day
        at 5:30 pm | at five thirty p.m.
        5:30pm | five thirty pm
        9:00 am | nine a.m.
        9:00 | nine o'clock
        9:05 | nine oh five
        salt & pepper | salt and pepper
        2 + 3 | two plus three
        5 & 6 | five and six
        a well-known 5 | a well known five
    """
    REFUSED = """
        $5 | fifty dollars
        15 | fifty
        1 1/2 cups | one half cups
        1 1/2 cups | 1/2 cups
        1½ cups | one half cups
        1, 0.5 | 1.5
        1, 0.5 | one point five
        $5, $0.50 | $5.50
        $5, $0.50 | five dollars fifty cents
        $5 and $0.50 | five dollars and fifty cents
        20-30 people | 2030 people
        20-30 | twenty thirty
        20 5 | twenty five
        5, 6 | five, six
        May 5, 2026 | May five, twenty twenty-six
        20, 5 and 3 | twenty five and three
        100 $5 | one hundred five dollars
        100 and 5 | one hundred and five
        one hundred & five | 105
        twenty, five | 25
        10/12 | ten twelve
        May 5, 2026 | May five twenty twenty six
        May 20, 26 | may twenty twenty six
        $5-10 | five to ten dollars
        -5 | five
        -5 | minus five
        5² | fifty two
        1030 | ten thirty
        10:30 | 1030
        10:30 | ten thirty five
        $5 million | five million dollars
        1 million, 5 | one million five
        €1 is 100 cents | one euro is one dollar
        an octave is 1200 cents | an octave is twelve dollars
        50 cents | zero dollars and fifty cents
        $0.50 | zero dollars and fifty cents
        150 cents | $1.50
        €0.50 | fifty cents
        $0.50 | fifty euro cents
        €1 is 50 cents | one euro is $0.50
        €1 and 50 cents | one euro and $0.50
        1,250 | one thousand two hundred fifty
        5.0 | five
        5' | five
        (5) | five
        $5 | five euros
        5% | five
        21st | twenty one
        $5.5 | five dollars fifty cents
        007 | seven
        C++ 5 | c plus plus five
        5 + -3 | five plus three
        14:00 | fourteen
        $5 bill | five dollar bill
        $5 | $50
        $450 - 3 nights | $450 three nights
        5 0.5% | 5.5%
        2, 0.25 and 3 | 2.25 and 3
        2 1/2 cups | 212 cups
        1,000, 5 | 1005
        .5 | five
    """
    # The old rule accepts these, whatever the simple rule says.
    KEPT = """
        Hello, world. | hello world
        $450 - 3 nights | $450, 3 nights
        $10 - 5 users | $10, 5 users
        20-30 people | 20 30 people
        1 1/2 cups | 1 1 2 cups
        3/4 | 3-4
        million & 5 | million 5
    """

    @staticmethod
    def cases(table):
        """Every row of `table` in both directions."""
        rows = [tuple(row.strip().split(" | ")) for row in table.strip().splitlines()]
        return rows + [(spoken, text) for text, spoken in rows]

    def test_listed_cases(self):
        for pair in self.cases(self.ACCEPTED):
            with self.subTest(pair=pair):
                self.assertNotEqual(*map(main_words, pair))
                self.assertTrue(marin_speech.same_speech(*pair))

    def test_other_values_and_unlisted_forms_are_refused(self):
        for pair in self.cases(self.REFUSED):
            with self.subTest(pair=pair):
                self.assertFalse(marin_speech.same_speech(*pair))

    def test_old_accepts_stay_accepted(self):
        for pair in self.cases(self.KEPT):
            with self.subTest(pair=pair):
                self.assertEqual(*map(main_words, pair))
                self.assertTrue(marin_speech.same_speech(*pair))

    def test_new_accepts_have_equal_values(self):
        texts = generated_texts()
        accepted = new_accepts(texts)
        self.assertGreater(len(accepted), 1000)
        wrong = [pair for pair in accepted if not texts[pair[0]] & texts[pair[1]]]
        self.assertEqual(wrong[:10], [])

    def test_exception_is_not_equal(self):
        with patch("marin_speech.simple_form", side_effect=RuntimeError):
            self.assertFalse(marin_speech.same_speech("$5", "five dollars"))
            self.assertTrue(marin_speech.same_speech("Hello.", "hello"))

    def test_render_releases_only_matching_numbers(self):
        def events(transcript):
            return [{"type": "response.output_audio.delta", "delta": "AAA="},
                    {"type": "response.done", "response": {"status": "completed", "output": [
                        {"content": [{"type": "audio", "transcript": transcript}]}]}}]

        ws = MagicMock()
        ws.recv.side_effect = map(json.dumps, events("It costs five dollars."))
        self.assertEqual(list(marin_speech.render(ws, "It costs $5.")), [{"audio": "AAA="}])
        ws.recv.side_effect = map(json.dumps, events("It costs fifty dollars.") * 2)
        with self.assertRaises(marin_speech.SpeechRefused):
            list(marin_speech.render(ws, "It costs $5."))


class PreparedVoiceTests(unittest.TestCase):
    def test_one_shot_and_late_timer_cannot_close_next_worker(self):
        prepared = marin_speech.PreparedVoice()
        first, peer1 = socket.socketpair()
        second, peer2 = socket.socketpair()
        worker = MagicMock()
        worker.poll.return_value = None
        with first, peer1, second, peer2, patch("marin_speech.open_worker",
                side_effect=[(first, worker), (second, worker)]) as start:
            prepared.prepare()
            prepared.prepare()
            start.assert_called_once()
            used = prepared.take()
            self.assertIs(used[0], first)
            self.assertIsNone(prepared.take())
            prepared.prepare()
            prepared.expire(used)
            self.assertIs(prepared.take()[0], second)


class EndLog(unittest.TestCase):
    """One stderr line per request that ends without complete audio, and never its text."""

    SECRET = "Private words cost $5."
    AUDIO = {"audio": "AAA="}

    def serve(self, *frames, text=SECRET, client=None, deliver=True, close_worker=True, clock=None):
        """Run `serve` against a scripted worker; returns (log lines, handler)."""
        ours, theirs = socket.socketpair()
        relay, peer = socket.socketpair()
        handler = MagicMock()
        handler.connection, handler.may_deliver.side_effect = ours, itertools.repeat(deliver)
        handler.wfile = client or io.BytesIO()
        for frame in frames:
            peer.sendall(marin_speech.line(frame))
        if close_worker:
            peer.shutdown(socket.SHUT_WR)
        if client == "gone":
            handler.wfile = io.BytesIO()
            theirs.shutdown(socket.SHUT_WR)
        handler.server.prepared_voice.take.return_value = (relay, MagicMock())
        errors = io.StringIO()
        with ours, theirs, relay, peer, patch("sys.stderr", errors), \
                patch("marin_speech.time.monotonic", side_effect=clock or time.monotonic):
            marin_speech.serve(handler, json.dumps({"text": text}).encode())
        self.assertNotIn("Private", errors.getvalue())
        return errors.getvalue().splitlines(), handler

    def assertEnded(self, lines, reason, status, frames=0):
        self.assertEqual(len(lines), 1, lines)
        self.assertRegex(lines[0], rf"^speech ended: reason={reason} status={status} ms=\d+ "
                                   rf"characters=\d+ frames={frames} audio_bytes={frames * 2}$")

    def test_complete_audio_writes_no_line(self):
        self.assertEqual(self.serve(self.AUDIO, {"done": True})[0], [])

    def test_refused_by_comparison(self):
        lines, _ = self.serve({"error": self.SECRET, "reason": "refused"})
        self.assertEnded(lines, "refused", 503)
        self.assertIn(f"characters={len(self.SECRET)} ", lines[0])

    def test_refused_after_audio_started_keeps_status_200(self):
        self.assertEnded(self.serve(self.AUDIO, {"error": "x", "reason": "refused"})[0], "refused", 200, frames=1)

    def test_worker_failure_and_unknown_reason(self):
        self.assertEnded(self.serve()[0], "worker_failed", 503)
        self.assertEnded(self.serve({"error": "x", "reason": self.SECRET})[0], "worker_failed", 503)

    def test_timeouts(self):
        self.assertEnded(self.serve({"error": "x", "reason": "timed_out"})[0], "timed_out", 503)
        clock = itertools.chain([0, 0], itertools.repeat(46))
        self.assertEnded(self.serve(close_worker=False, clock=clock)[0], "timed_out", 503)

    def test_client_close_is_not_a_server_fault(self):
        lines, handler = self.serve(client="gone", close_worker=False)
        self.assertEnded(lines, "client_closed", "-")
        handler.send_response.assert_not_called()
        broken = MagicMock()
        broken.write.side_effect = BrokenPipeError
        self.assertEnded(self.serve(self.AUDIO, client=broken)[0], "client_closed", "-")

    def test_failing_session_check_after_client_close_logs_other(self):
        with patch.object(marin_speech, "log_end", wraps=marin_speech.log_end) as log:
            lines, handler = self.serve(client="gone", close_worker=False,
                                        deliver=sqlite3.OperationalError("store detail 7f3a"))
        handler.may_deliver.assert_called_once()
        log.assert_called_once()
        self.assertEnded(lines, "other", "-")
        self.assertNotIn("7f3a", lines[0])

    def test_ended_session_and_empty_text_are_other(self):
        self.assertEnded(self.serve(client="gone", close_worker=False, deliver=False)[0], "other", "-")
        self.assertEnded(self.serve(text=" ")[0], "other", 400)

    def test_worker_names_the_reason_without_the_text(self):
        for error, reason in [(marin_speech.SpeechRefused(self.SECRET), "refused"),
                              (TimeoutError(self.SECRET), "timed_out"), (ValueError(self.SECRET), "worker_failed")]:
            ours, theirs = socket.socketpair()
            # Without the peer watcher: its real os._exit would end the test run.
            with ours, patch("marin_speech.provider_connection"), patch("marin_speech.threading.Thread"), \
                    patch("marin_speech.render", side_effect=error):
                ours.sendall(marin_speech.line({"text": self.SECRET}))
                marin_speech.worker(theirs.detach())
                with ours.makefile("rb") as reader:
                    self.assertEqual(json.loads(reader.readline()),
                                     {"error": marin_speech.UNAVAILABLE, "reason": reason})

    def test_worker_reports_a_real_comparison_failure_as_refused(self):
        ws = MagicMock()
        ws.recv.side_effect = [json.dumps(event) for event in [
            {"type": "response.output_audio.delta", "delta": "AAA="},
            {"type": "response.done", "response": {"status": "completed", "output": [
                {"content": [{"type": "audio", "transcript": "Other words."}]}]}}] * 2]
        ours, theirs = socket.socketpair()
        with ours, patch("marin_speech.provider_connection") as connect, patch("marin_speech.threading.Thread"):
            connect.return_value.__enter__.return_value = ws
            ours.sendall(marin_speech.line({"text": "Private words."}))
            marin_speech.worker(theirs.detach())
            with ours.makefile("rb") as reader:
                self.assertEqual(json.loads(reader.readline()),
                                 {"error": marin_speech.UNAVAILABLE, "reason": "refused"})


class SpeechRoute(unittest.TestCase):
    # Reuse the signed-session fixture without inheriting its unrelated tests.
    setUp = test_gateway.SessionRequests.setUp
    headers = test_gateway.SessionRequests.headers

    def request(self, value, sign=True):
        body = json.dumps(value).encode()
        client = test_gateway.Client(*self.server.server_address, timeout=3)
        try:
            headers = self.headers("POST", "/api/speech", body) if sign else {}
            client.request("POST", "/api/speech", body, headers=headers)
            response = client.getresponse()
            return response.status, response.getheader("Content-Type"), response.read()
        finally:
            client.close()

    def test_requires_signature_and_nonempty_text(self):
        with patch("marin_speech.start_worker") as start:
            self.assertEqual(self.request({"text": "Hello"}, sign=False)[0], 401)
            self.assertEqual(self.request({"text": " "})[0], 400)
            self.assertEqual(self.request({"text": 77})[0], 400)
            with closing(test_gateway.Client(*self.server.server_address, timeout=3)) as client:
                client.request("POST", "/api/speech", headers={"Content-Length": str(1024 * 1024 + 1)})
                self.assertEqual(client.getresponse().status, 413)
            start.assert_not_called()

    def test_stream_failures_have_safe_errors_before_and_after_headers(self):
        for sends_audio in (False, True):
            def start(sock):
                peer = sock.dup()
                def respond():
                    with peer, peer.makefile("rb") as reader:
                        self.assertEqual(json.loads(reader.readline())["text"], "Sample.")
                        if sends_audio:
                            peer.sendall(marin_speech.line({"audio": "AAA="}))
                        peer.sendall(marin_speech.line({"error": "provider detail for internal use"}))
                threading.Thread(target=respond, daemon=True).start()
                return MagicMock()

            with patch("marin_speech.start_worker", start):
                status, kind, data = self.request({"text": "Sample."})
            frames = [json.loads(record) for record in data.splitlines()]
            if sends_audio:
                self.assertEqual((status, kind), (200, "application/x-ndjson"))
                self.assertEqual(frames, [{"audio": "AAA="}, {"error": marin_speech.INTERRUPTED}])
            else:
                self.assertEqual((status, kind), (503, "application/json"))
                self.assertEqual(frames, [{"error": marin_speech.UNAVAILABLE}])
