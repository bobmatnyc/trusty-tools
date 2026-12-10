"""Render one short, synthetic Trusty reply using OpenAI Realtime."""
import argparse
import base64
import json
import os
from pathlib import Path
import subprocess
import time
import tomllib
import wave

from websockets.sync.client import connect

MODEL = "gpt-realtime-2.1-mini"
TOOLS_DIR = ".trusty-tools"
SAMPLE = "Here’s what I found. The Mac build is ready. Would you like me to walk you through the changes?"


def credentials_path():
    # #13125: install_paths.py cannot be imported from an installed .app, so this
    # applies its env rung (TRUSTY_MPM_CONFIG_DIR, else the user's base directory).
    base = os.environ.get("TRUSTY_MPM_CONFIG_DIR", "").strip()
    root = Path(base).expanduser() if base else Path.home()
    return root / TOOLS_DIR / "credentials.toml"


def credential():
    key = os.environ.get("OPENAI_API_KEY")
    if key:
        return key
    store = credentials_path()
    if store.exists() and store.stat().st_mode & 0o077 == 0:
        with store.open("rb") as f:
            key = tomllib.load(f).get("keys", {}).get("openai")
        if key:
            return key
    result = subprocess.run(["/usr/bin/security", "find-generic-password",
                             "-s", "trusty-tools", "-a", "openai", "-w"],
                            capture_output=True, text=True)
    if result.returncode == 0 and result.stdout.strip():
        return result.stdout.strip()
    raise SystemExit("OpenAI API key missing. Run: tm config keys set openai")


def render(voice, key):
    started = time.monotonic()
    audio = bytearray()
    first = None
    with connect("wss://api.openai.com/v1/realtime?model=" + MODEL,
                 additional_headers={"Authorization": "Bearer " + key},
                 open_timeout=12, close_timeout=2) as socket:
        session = json.loads(socket.recv(timeout=10))
        if session.get("type") != "session.created":
            raise RuntimeError("Realtime session creation failed: " + str(session.get("error", {}).get("code")))
        socket.send(json.dumps({"type": "response.create", "response": {
            "conversation": "none", "output_modalities": ["audio"], "max_output_tokens": 600,
            "audio": {"output": {"voice": voice, "format": {"type": "audio/pcm", "rate": 24000}}},
            "instructions": "Read the supplied text exactly once, verbatim, in a relaxed conversational voice.",
            "input": [{"type": "message", "role": "user", "content": [{"type": "input_text", "text": SAMPLE}]}],
        }}))
        while True:
            remaining = 45 - (time.monotonic() - started)
            if remaining <= 0:
                raise TimeoutError("Timed out waiting for speech")
            event = json.loads(socket.recv(timeout=remaining))
            if event["type"] == "response.output_audio.delta":
                audio.extend(base64.b64decode(event["delta"], validate=True))
                if audio and first is None:
                    first = time.monotonic() - started
            elif event["type"] == "error":
                raise RuntimeError("OpenAI returned " + str(event["error"].get("code")))
            elif event["type"] == "response.done":
                if event["response"]["status"] != "completed" or not audio:
                    raise RuntimeError("OpenAI did not complete the sample")
                return audio, first


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    parser.add_argument("--voice", choices=["marin", "cedar"], default="marin")
    args = parser.parse_args()
    audio, first = render(args.voice, credential())
    with wave.open(str(args.output), "wb") as out:
        out.setparams((1, 2, 24000, 0, "NONE", ""))
        out.writeframes(audio)
    print(f"{args.voice}: {len(audio) / 48000:.1f}s of speech; first audio received in {first:.2f}s")
