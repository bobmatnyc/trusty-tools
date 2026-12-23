"""Short Telegram voice notes. Only local codecs, offline ASR and macOS speech."""

from functools import lru_cache
from pathlib import Path
import subprocess
import tempfile
import wave

MAX_BYTES = 8 * 1024 * 1024
MAX_SECONDS = 120


@lru_cache(maxsize=1)
def recognizer():
    from faster_whisper import WhisperModel

    return WhisperModel(
        "small.en",
        device="cpu",
        compute_type="int8",
        cpu_threads=3,
        local_files_only=True,
    )


def transcribe(data):
    if not 0 < len(data) <= MAX_BYTES:
        raise ValueError("Invalid voice size")
    with tempfile.TemporaryDirectory() as folder:
        path = Path(folder) / "note.wav"
        subprocess.run(
            [
                "ffmpeg",
                "-v",
                "error",
                "-protocol_whitelist",
                "pipe",
                "-f",
                "ogg",
                "-i",
                "pipe:0",
                "-vn",
                "-t",
                str(MAX_SECONDS + 1),
                "-ar",
                "16000",
                "-ac",
                "1",
                str(path),
            ],
            input=data,
            check=True,
            timeout=20,
            stderr=subprocess.DEVNULL,
        )
        with wave.open(str(path)) as note:
            if not 0 < note.getnframes() <= MAX_SECONDS * note.getframerate():
                raise ValueError("Invalid voice duration")
            import numpy as np

            pcm = (
                np.frombuffer(note.readframes(note.getnframes()), dtype="<i2").astype(
                    "float32"
                )
                / 32768
            )
        segments, _ = recognizer().transcribe(
            pcm,
            language="en",
            beam_size=3,
            vad_filter=True,
            condition_on_previous_text=False,
        )
        text = " ".join(s.text.strip() for s in segments).strip()
        if not text or len(text) > 3500:
            raise ValueError("No short transcript")
        return text


def speak(text):
    with tempfile.TemporaryDirectory() as folder:
        path = Path(folder) / "reply.aiff"
        subprocess.run(
            ["/usr/bin/say", "-o", str(path)],
            input=text[:900].replace("[[", "").encode(),
            timeout=40,
            check=True,
        )
        return subprocess.check_output(
            [
                "ffmpeg",
                "-v",
                "error",
                "-i",
                str(path),
                "-ac",
                "1",
                "-c:a",
                "libopus",
                "-b:a",
                "32k",
                "-f",
                "ogg",
                "pipe:1",
            ],
            timeout=20,
        )
