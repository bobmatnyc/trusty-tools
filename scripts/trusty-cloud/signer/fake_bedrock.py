# #14140: fake Bedrock for the trusty-cloud rehearsal; stdlib only, loopback only, no AWS call.
"""A stand-in for Bedrock Converse and ConverseStream, so the signer's stops can run live with no AWS.

Why: the deadline, the spend cap and the tunnel drop must be rehearsed on the node before the paid run, and
`--model mock` opens no tunnel and no signer.
What: one HTTP server on 127.0.0.1. `POST /model/<id>/converse` answers a Converse JSON reply and
`/converse-stream` an AWS event stream (messageStart, contentBlockDelta, contentBlockStop, messageStop, metadata),
both with a `usage` block the signer prices: inputTokens = body bytes / 4 (at least 1), outputTokens =
`--output-tokens` capped by the request's maxTokens. `--delay-s` holds each reply first (a slow or hung model).
Every other request gets 404. It checks no signature. One JSON line per event on stdout: `start` (port, pid),
then `call` (op, bytes, tokens): no prompt or reply text.
`--print-credentials` prints a fake process-credential JSON for the signer's stdin and exits; it is not a key.
Usage: python3 -I fake_bedrock.py --port 8790 [--delay-s 0] [--output-tokens 200]
       python3 -I fake_bedrock.py --print-credentials | python3 -I tc_signer.py --upstream http://127.0.0.1:8790 ...
Test: tests/test_tc_signer.py `FakeUpstreamTests`.
"""
from __future__ import annotations

import argparse
import binascii
import http.server
import json
import os
import re
import struct
import sys
import threading
import time

PATH = re.compile(r"/model/([A-Za-z0-9._:-]+)/(converse|converse-stream)")
TEXT = "fake-upstream reply: no model was called."
FAKE_CREDENTIAL = {"Version": 1, "AccessKeyId": "AKIAFAKEUPSTREAM0000", "SecretAccessKey": "fake-upstream-not-a-key"}


def frame(headers: dict[str, str], payload: bytes) -> bytes:
    """One AWS event-stream frame with string headers (type 7)."""
    h = b"".join(bytes([len(k)]) + k.encode() + bytes([7]) + struct.pack(">H", len(v)) + v.encode()
                 for k, v in headers.items())
    prelude = struct.pack(">II", 12 + len(h) + len(payload) + 4, len(h))
    prelude += struct.pack(">I", binascii.crc32(prelude))
    msg = prelude + h + payload
    return msg + struct.pack(">I", binascii.crc32(msg))


def event(kind: str, body: dict) -> bytes:
    return frame({":message-type": "event", ":event-type": kind, ":content-type": "application/json"},
                 json.dumps(body).encode())


class Handler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    server: "FakeBedrock"

    def log_message(self, format: str, *args: object) -> None:  # noqa: A002 - the base class name
        return

    def _send(self, status: int, ctype: str, data: bytes) -> None:
        self.send_response(status)
        self.send_header("content-type", ctype)
        self.send_header("content-length", str(len(data)))
        self.send_header("x-amzn-requestid", "fake-upstream-0000")
        self.end_headers()
        self.wfile.write(data)

    def do_POST(self) -> None:
        m = PATH.fullmatch(self.path)
        size = int(self.headers.get("content-length") or 0)
        raw = self.rfile.read(size)
        if not m:
            return self._send(404, "application/json", b'{"message":"fake-upstream: not a Converse path"}')
        try:
            cap = (json.loads(raw).get("inferenceConfig") or {}).get("maxTokens")
        except (ValueError, AttributeError):
            cap = None
        out = min(self.server.output_tokens, cap) if isinstance(cap, int) and cap > 0 else self.server.output_tokens
        usage = {"inputTokens": max(1, len(raw) // 4), "outputTokens": out}
        usage["totalTokens"] = usage["inputTokens"] + out
        op = m.group(2)
        self.server.note(op=op, model=m.group(1), bytes=len(raw), **usage)
        time.sleep(self.server.delay_s)
        if op == "converse":
            body = {"output": {"message": {"role": "assistant", "content": [{"text": TEXT}]}},
                    "stopReason": "end_turn", "usage": usage, "metrics": {"latencyMs": 1}}
            return self._send(200, "application/json", json.dumps(body).encode())
        frames = (event("messageStart", {"role": "assistant"})
                  + event("contentBlockDelta", {"contentBlockIndex": 0, "delta": {"text": TEXT}})
                  + event("contentBlockStop", {"contentBlockIndex": 0})
                  + event("messageStop", {"stopReason": "end_turn"})
                  + event("metadata", {"usage": usage, "metrics": {"latencyMs": 1}}))
        self._send(200, "application/vnd.amazon.eventstream", frames)

    def do_GET(self) -> None:
        self._send(404, "application/json", b'{"message":"fake-upstream: POST only"}')


class FakeBedrock(http.server.ThreadingHTTPServer):
    daemon_threads = True

    def __init__(self, port: int, delay_s: float, output_tokens: int) -> None:
        super().__init__(("127.0.0.1", port), Handler)
        self.delay_s, self.output_tokens, self.lock = delay_s, output_tokens, threading.Lock()

    def note(self, **fields: object) -> None:
        with self.lock:
            print(json.dumps({"event": "call", **fields}), flush=True)


def main(argv: list[str]) -> int:
    p = argparse.ArgumentParser(prog="fake_bedrock.py", description="loopback fake Bedrock (rehearsal only)")
    p.add_argument("--port", type=int, default=8790)
    p.add_argument("--delay-s", type=float, default=0.0)
    p.add_argument("--output-tokens", type=int, default=200)
    p.add_argument("--print-credentials", action="store_true")
    a = p.parse_args(argv)
    if a.print_credentials:
        print(json.dumps(FAKE_CREDENTIAL))
        return 0
    server = FakeBedrock(a.port, a.delay_s, a.output_tokens)
    print(json.dumps({"event": "start", "port": server.server_address[1], "pid": os.getpid()}), flush=True)
    try:
        server.serve_forever(0.1)
    except KeyboardInterrupt:
        pass
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
