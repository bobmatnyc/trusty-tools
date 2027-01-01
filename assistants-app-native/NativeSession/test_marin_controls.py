"""The voice controls of POST /api/speech, against a scripted provider: no credential, no connection."""
import base64
import io
import json
import socket
import unittest
from unittest.mock import MagicMock, patch

import marin_speech

TEXT = "Good morning. Your first meeting is at half past nine. After that, the afternoon is free."
VOICE = b"\x01\x00"
# Recorded from the service before it had controls: the provider messages for TEXT, byte for byte.
TODAY = [
    '{"type": "response.create", "response": {"conversation": "none", "output_modalities": ["audio"], '
    '"max_output_tokens": 4096, "audio": {"output": {"voice": "marin", "format": {"type": "audio/pcm", '
    '"rate": 24000}}}, "instructions": "Speak exactly the supplied text, from its first word to its last.", '
    '"input": [{"type": "message", "role": "user", "content": [{"type": "input_text", "text": "' + part + '"}]}]}}'
    for part in ("Good morning.", "Your first meeting is at half past nine. After that, the afternoon is free.")]
INSTRUCTIONS = "Speak exactly the supplied text, from its first word to its last."


class Provider:
    """Speaks each requested text; the passages in `wrong` are spoken with other words, that many times."""

    def __init__(self, wrong=None):
        self.sent, self.events, self.wrong = [], [], dict(wrong or {})

    def send(self, message):
        self.sent.append(message)
        self.answer(json.loads(message))

    def answer(self, value):
        text = value["response"]["input"][0]["content"][0]["text"]
        if self.wrong.get(text):
            self.wrong[text] -= 1
            text = "Something else."
        self.events += [{"type": "response.output_audio.delta", "delta": base64.b64encode(VOICE).decode()},
                        {"type": "response.done", "response": {"status": "completed", "output": [
                            {"content": [{"type": "audio", "transcript": text}]}]}}]

    def recv(self, timeout=None):
        return json.dumps(self.events.pop(0))

    def requests(self):
        """(text, instructions) of every response asked for."""
        asked = [value["response"] for value in map(json.loads, self.sent) if value["type"] == "response.create"]
        return [(value["input"][0]["content"][0]["text"], value["instructions"]) for value in asked]


def heard(frames):
    """The stream as a list: "voice", the bytes of silence in a row, or the skipped count."""
    found = []
    for frame in frames:
        if "audio" not in frame:
            found.append(frame)
            continue
        pcm = base64.b64decode(frame["audio"])
        if pcm == VOICE:
            found.append("voice")
        elif pcm.strip(b"\0"):
            raise AssertionError("Neither voice nor silence")
        elif found and isinstance(found[-1], int):
            found[-1] += len(pcm)
        else:
            found.append(len(pcm))
    return found


class Today(unittest.TestCase):
    """A request without controls, or with every control at its default, is today's request."""

    def test_messages_and_stream_are_the_recorded_ones(self):
        ws = Provider()
        frames = list(marin_speech.render(ws, TEXT))
        self.assertEqual(ws.sent, TODAY)
        self.assertEqual(frames, [{"audio": "AQA="}] * 2)

    def test_worker_request_is_the_recorded_one(self):
        self.assertEqual(relayed({"text": TEXT}), marin_speech.line({"text": TEXT}))
        self.assertEqual(relayed({"text": TEXT, "speed": 9, "fillers": True}), marin_speech.line({"text": TEXT}))


def relayed(value):
    """The bytes `serve` hands to the worker for the request `value`."""
    ours, theirs = socket.socketpair()
    relay, peer = socket.socketpair()
    handler = MagicMock(connection=ours, wfile=io.BytesIO())
    handler.server.prepared_voice.take.return_value = (relay, MagicMock())
    with ours, theirs, relay, peer:
        peer.settimeout(2)  # a refused request never reaches the worker
        peer.sendall(marin_speech.line({"audio": "AAA="}) + marin_speech.line({"done": True}))
        # The scripted answer ends the request; sending is first in line because the socket is writable.
        marin_speech.serve(handler, json.dumps(value).encode())
        return peer.recv(65536)


class Controls(unittest.TestCase):
    def test_defaults_are_todays_request(self):
        for controls in ({}, {"tone": "today"}, {"pause_ms": 0}, {"tone": "today", "pause_ms": 0}):
            with self.subTest(controls=controls):
                self.assertEqual(relayed({"text": TEXT, "controls": controls}), marin_speech.line({"text": TEXT}))

    def test_set_controls_reach_the_worker_and_render(self):
        controls = {"pause_ms": 500, "tone": "warm"}
        request = relayed({"text": TEXT, "controls": controls})
        self.assertEqual(json.loads(request), {"text": TEXT, "controls": controls})
        ours, theirs = socket.socketpair()
        with ours, patch("marin_speech.provider_connection") as connect, patch("marin_speech.threading.Thread"), \
                patch("marin_speech.render", return_value=[]) as render:
            ours.sendall(request)
            marin_speech.worker(theirs.detach())
        # #14837: render reads the provider socket through the usage tally, which passes every event on.
        render.assert_called_once()
        tally, text, passed = render.call_args.args
        self.assertIsInstance(tally, marin_speech.UsageTally)
        self.assertIs(tally.ws, connect.return_value.__enter__.return_value)
        self.assertEqual((text, passed), (TEXT, controls))

    def refused(self, body):
        handler = MagicMock(wfile=io.BytesIO())
        with patch("sys.stderr", io.StringIO()) as errors, patch("marin_speech.start_worker") as start, \
                patch("marin_speech.provider_connection") as connect:
            marin_speech.serve(handler, body)
        start.assert_not_called()
        connect.assert_not_called()
        handler.server.prepared_voice.take.assert_not_called()
        handler.send_response.assert_called_once_with(400)
        self.assertEqual(json.loads(handler.wfile.getvalue()), {"error": "Unknown or invalid voice setting."})
        self.assertEqual(errors.getvalue(), "speech ended: reason=bad_controls status=400 ms=0 "
                                            f"characters={len(TEXT)} frames=0 audio_bytes=0\n")

    BAD = ('null', 'true', '1', '"warm"', '[]', '{"fillers": true}', '{"fillers": null, "tone": "warm"}',
           '{"tone": "angry-7f3a"}', '{"tone": "Warm"}', '{"tone": ""}', '{"tone": null}', '{"tone": ["warm"]}',
           '{"tone": {}}', '{"tone": 1}', '{"pause_ms": true}', '{"pause_ms": false}', '{"pause_ms": NaN}',
           '{"pause_ms": Infinity}', '{"pause_ms": "500"}', '{"pause_ms": null}', '{"pause_ms": -250}',
           '{"pause_ms": 300}', '{"pause_ms": 1250}', '{"pause_ms": [500]}', '{"instructions": "Shout."}',
           '{"pace": true}', '{"pace": NaN}', '{"pace": Infinity}', '{"pace": -Infinity}', '{"pace": "1.1"}',
           '{"pace": null}', '{"pace": 0.79}', '{"pace": 0.75}', '{"pace": 1.21}', '{"pace": 1.25}', '{"pace": 1.12}',
           '{"pace": 0}', '{"pace": -1}', '{"pace": 1e999}', '{"pace": 1' + "0" * 400 + '}', '{"pace": [1.1]}')

    def test_invalid_controls_are_refused_before_any_worker(self):
        for controls in self.BAD:
            with self.subTest(controls=controls):
                self.refused(f'{{"text": {json.dumps(TEXT)}, "controls": {controls}}}'.encode())


class PaceProvider(Provider):
    """Answers a session update with `answers`, or by confirming it."""

    def __init__(self, answers=None):
        super().__init__()
        self.answers = answers

    def answer(self, value):
        if value["type"] == "session.update":
            self.events += [{"type": "session.updated", "session": value["session"]}] if self.answers is None else self.answers
        else:
            super().answer(value)


class Pace(unittest.TestCase):
    def test_pace_is_set_once_before_the_first_passage(self):
        ws = PaceProvider()
        self.assertEqual(heard(marin_speech.render(ws, TEXT, {"pace": 1.1})), ["voice", "voice"])
        self.assertEqual(json.loads(ws.sent[0]), {
            "type": "session.update", "session": {"type": "realtime", "audio": {"output": {"speed": 1.1}}}})
        self.assertEqual(ws.sent[1:], TODAY)

    def test_an_unconfirmed_pace_is_never_spoken(self):
        def updated(output):
            return {"type": "session.updated", "session": {"audio": {"output": output}}}

        for answer in ({"type": "error", "error": {"message": "x"}}, updated({"speed": 1.0}), updated({}),
                       updated({"speed": None}), updated(None), {"type": "session.updated"}):
            with self.subTest(answer=answer):
                ws = PaceProvider([{"type": "other.event"}, answer])
                with self.assertRaises(marin_speech.SpeechFailure) as failure:
                    list(marin_speech.render(ws, TEXT, {"pace": 0.8}))
                self.assertEqual(failure.exception.reason, "pace_refused")
                self.assertEqual(ws.requests(), [])
        self.assertEqual(marin_speech.WorkerError("pace_refused").reason, "pace_refused")

    def test_steps_reach_the_worker_and_the_default_does_not(self):
        for sent, kept in ((0.8, 0.8), (1.2, 1.2), (0.95, 0.95), (1.1500000000000001, 1.15), (1.2000000000000002, 1.2)):
            self.assertEqual(json.loads(relayed({"text": TEXT, "controls": {"pace": sent}}))["controls"], {"pace": kept})
        for default in (1, 1.0):
            self.assertEqual(relayed({"text": TEXT, "controls": {"pace": default}}), marin_speech.line({"text": TEXT}))


class Tone(unittest.TestCase):
    def test_a_tone_adds_one_fixed_sentence(self):
        said = set()
        for tone in ("warm", "calm", "cheerful", "serious"):
            ws = Provider()
            self.assertEqual(heard(marin_speech.render(ws, TEXT, {"tone": tone})), ["voice", "voice"])
            self.assertEqual([text for text, _ in ws.requests()], list(marin_speech.speech_passages(TEXT)))
            instructions = {asked for _, asked in ws.requests()}
            self.assertEqual(len(instructions), 1)
            self.assertTrue(instructions.copy().pop().startswith(INSTRUCTIONS + " "))
            said |= instructions
        self.assertEqual(len(said), 4)

    def test_second_try_uses_todays_instructions(self):
        ws = Provider({"Good morning.": 1})
        self.assertEqual(heard(marin_speech.render(ws, TEXT, {"tone": "calm"})), ["voice", "voice"])
        first, second, third = ws.requests()
        self.assertEqual((first[0], second), ("Good morning.", ("Good morning.", INSTRUCTIONS)))
        self.assertNotEqual(first[1], INSTRUCTIONS)
        self.assertEqual(third[1], first[1])


class Pause(unittest.TestCase):
    def test_silence_is_ordinary_audio_between_sentences(self):
        for pause in (250, 500, 750, 1000):
            ws = Provider()
            frames = list(marin_speech.render(ws, TEXT, {"pause_ms": pause}))
            self.assertEqual(heard(frames), ["voice", pause * 48, "voice", pause * 48, "voice"])
            self.assertTrue(all(set(frame) == {"audio"} for frame in frames))
            self.assertTrue(all(0 < len(base64.b64decode(frame["audio"])) <= 8192 for frame in frames))
            self.assertEqual(ws.requests(), [(text, INSTRUCTIONS) for text in (
                "Good morning.", "Your first meeting is at half past nine.", "After that, the afternoon is free.")])

    PLACES = """
        We walk home. Then we eat. | We walk home. / Then we eat.
        Are you ready? Then we start. | Are you ready? / Then we start.
        “We walk home.” Then he left early. Now rest. | “We walk home.” Then he left early. / Now rest.
        He said "yes" again. Then he left. | He said "yes" again. / Then he left.
        It isn't the boys' house. Then whose? | It isn't the boys' house. / Then whose?
        (“Yes”) he said again. Then he left. | (“Yes”) he said again. / Then he left.
        One part\n\nand another\n \nend. | One part / and another / end.
        Ask the prof.\n\nthen we ate.\n\n5 people left. | Ask the prof. / then we ate. / 5 people left.
    """
    NO_PLACES = """
        It costs 3.50 today and 1,250. Then more
        We met in 2025. Then we left.
        See No. Five and vol. Two and St. Mary and Mr. Smith and J. R. Smith
        Ask Prof. Smith and Capt. Jones and Messrs. Brown and Thos. Hardy
        We met in Sept. Then in the U.S. Army
        See Acme Corp. Then go
        Read example.word. Then more
        Read trusty-7.word. Then more
        He uses Yahoo! Finance daily
        We walk home. then we eat.
        We walk home. 5 people eat.
        We walk home... Then we eat.
        We walk home.Then we eat.
        We walk home. "Then we eat."
        He said "We walk home. Then we eat." once
        He said “We walk home. Then we eat.” once
        He said ‘We walk home. Then we eat.’ once
        He said 'We walk home. Then we eat.' once
        He said 'The boys' house is home. Then we eat.' once
        He said “We walk home. Then we eat.
        He said "We walk home.\n\nThen we eat." once
        A 5" pipe is here. He said "We walk home. Then we eat." once
        „We walk home. Then we eat.“ he said
        «We walk home. Then we eat.» he said
        ‹We walk home. Then we eat.› he said
        ›We walk home. Then we eat.‹ he said
        ‚We walk home. Then we eat.‘ he said
        ‚We walk home.\n\nThen we eat.’ he said
        「We walk home. Then we eat.」 he said
        『We walk home. Then we eat.』 he said
        Ask Revd. Smith and Proc. Royal and Mgmt. Board and Phys. Review and Suppl. Notes
        Back in the '90s we walked home. Then we ate.
    """

    @staticmethod
    def rows(table):
        return [row.strip() for row in table.strip().split("\n        ")]

    def test_safe_places(self):
        for row in self.rows(self.PLACES):
            text, parts = row.split(" | ")
            with self.subTest(text=text):
                self.assertEqual(marin_speech.pause_parts(text), parts.split(" / "))

    def test_no_pause_in_doubt(self):
        for text in self.rows(self.NO_PLACES):
            with self.subTest(text=text):
                self.assertEqual(marin_speech.pause_parts(text), [text])

    def test_every_word_is_kept_in_order(self):
        text = "\n\n" + (TEXT + "\n\n* * *\n\nNow “read. This” and go home. ") * 40
        ws = Provider()
        list(marin_speech.render(ws, text, {"pause_ms": 250}))
        self.assertEqual(marin_speech.spoken_words(" ".join(part for part, _ in ws.requests())),
                         marin_speech.spoken_words(text))

    def test_the_number_of_pauses_is_bounded_and_nothing_is_lost(self):
        for text in ("a\n\n" * 21845, "Then we walk. " * 4681):
            with self.subTest(text=text[:12]):
                today, ws = Provider(), Provider()
                list(marin_speech.render(today, text))
                stream = heard(marin_speech.render(ws, text, {"pause_ms": 1000}))
                self.assertEqual([part for part in stream if part != "voice"], [48000] * 200)
                self.assertLessEqual(len(ws.sent), len(today.sent) + 200)
                self.assertLess(len(ws.sent), 600)
                self.assertEqual(marin_speech.spoken_words(" ".join(part for part, _ in ws.requests())),
                                 marin_speech.spoken_words(text))

    def test_a_part_without_words_makes_no_second_pause(self):
        self.assertEqual(heard(marin_speech.render(Provider(), "One.\n\n***\n\nTwo.", {"pause_ms": 250})),
                         ["voice", 12000, "voice"])

    def test_no_silence_before_the_first_or_after_the_last_voice(self):
        for wrong, expected in (("Good morning.", [{"skipped": 1}, "voice"]),
                                ("Then we eat.", ["voice", {"skipped": 1}])):
            stream = marin_speech.render(Provider({wrong: 2}), "Good morning. Then we eat.", {"pause_ms": 1000})
            frames = []
            with self.assertRaises(marin_speech.SpeechRefused):
                for frame in stream:
                    frames.append(frame)
            self.assertEqual(heard(frames), expected)

    def test_a_long_part_has_no_pause_inside(self):
        part = "we walk along the river and look at boats, " * 12 + "and go home."
        self.assertEqual(heard(marin_speech.render(Provider(), "Yes.\n\n" + part, {"pause_ms": 250})),
                         ["voice", 12000, "voice", "voice", "voice"])


class Comparison(unittest.TestCase):
    """No setting weakens the comparison of the spoken words with the text."""

    def test_other_words_are_refused_with_every_setting(self):
        for controls in ({}, {"tone": "cheerful"}, {"pause_ms": 1000}, {"pause_ms": 250, "tone": "warm"},
                         {"pace": 0.8}, {"pace": 1.2, "pause_ms": 250, "tone": "warm"}):
            for text in ("It costs $5.", "Ask Catherine first."):
                with self.subTest(controls=controls, text=text):
                    ws = PaceProvider()
                    ws.wrong = {text: 2}
                    with self.assertRaises(marin_speech.SpeechRefused):
                        self.assertEqual(list(marin_speech.render(ws, text, controls)), [])
                    self.assertEqual(len(ws.requests()), 2)


if __name__ == "__main__":
    unittest.main()
