"""Exercise signed speech and deterministic provider transitions without a credential."""
import base64
from contextlib import closing
import json
import socket
import threading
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
