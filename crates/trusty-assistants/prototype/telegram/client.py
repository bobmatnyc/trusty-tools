"""Private process connection to the shared Rust Telegram client."""

import base64
import json
import subprocess
from pathlib import Path

import voice


class Client:
    def __init__(self, token):
        binary = (
            Path(__file__).resolve().parent / "target/release/ta-telegram-transport"
        )
        self.proc = subprocess.Popen(
            [binary],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            text=True,
            stderr=subprocess.DEVNULL,
        )
        self.proc.stdin.write(token + "\n")
        self.proc.stdin.flush()

    def call(self, method, **body):
        self.proc.stdin.write(json.dumps(dict(method=method, body=body)) + "\n")
        self.proc.stdin.flush()
        reply = json.loads(self.proc.stdout.readline())
        if reply.get("conflict"):
            raise SystemExit("Bot already in use. Polling stopped.")
        result = reply["result"]
        if result is None:
            raise RuntimeError("Telegram unavailable")
        return result

    def audio(self, note):
        if (
            not 0 < note["duration"] <= voice.MAX_SECONDS
            or note.get("file_size", 0) > voice.MAX_BYTES
        ):
            raise ValueError("Voice note too long")
        return base64.b64decode(
            self.call("voice", file_id=note["file_id"]), validate=True
        )

    def speak(self, chat_id, answer):
        audio = voice.speak(answer)
        self.call("sendVoice", chat_id=chat_id, voice=base64.b64encode(audio).decode())
