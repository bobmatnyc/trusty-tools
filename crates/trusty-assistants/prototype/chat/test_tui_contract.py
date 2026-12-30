"""The chat contract the terminal chat (``ta tui``) reads, checked against the server (#12453 I6).

Why: the web page and ``ta tui`` render from the same server JSON: the thread
list, one thread with its turns, the project list and the turn's event
stream. One captured fixture, ``tests/fixtures/chat_contract.json`` in the
crate, is read by this test and by the Rust test of the terminal view model
(``tests/tui_contract.rs``), so a change to the server's output shape fails
here until the fixture is captured again, and the Rust test then shows what
the terminal makes of it.
What: ``scenario`` drives the real routes of a mock-mode server: a turn on
``mock-a`` with a file from a document root (the root suggests the project),
its stream, the owner accepting that suggestion (#14797), a branched child thread, a turn on ``mock-b`` that produces an
image, a manual project choice, then the list, both threads and the
projects. ``ContractTests`` runs it on an in-process server and compares the
JSON shape (keys and value types, never values) with the fixture's.
``python3 test_tui_contract.py --write`` captures the fixture again from
``server.py`` run as its own process in mock mode, on a free loopback port
with a temp run dir, a temp document root and a temp ``HOME`` (so no real
project registry is read, #12453), stopped by its pid.
Run: ``python3 -m unittest -v test_tui_contract`` from this directory.
"""

from __future__ import annotations

import json
import os
import socket
import subprocess
import sys
import tempfile
import time
import unittest
import urllib.error
import urllib.request
from pathlib import Path
from typing import Any, Callable

import mock_stream
import turn_files
from test_server import parse_sse
from test_threads import ChatCase

HERE = Path(__file__).resolve().parent
FIXTURE = HERE.parents[1] / "tests" / "fixtures" / "chat_contract.json"
ROOT_NAME = "notes"  # the temp document root's folder name; ChatCase uses the same

Call = Callable[[str, Any], tuple[int, Any]]
Stream = Callable[[str, str], list[tuple[str, dict]]]
Attach = Callable[[str, str, bytes, str], tuple[int, Any]]


def scenario(call: Call, stream: Stream, attach: Attach) -> dict[str, Any]:
    """Every response ``ta tui`` reads, from one fixed sequence of requests."""
    def ok(status: int, body: Any) -> Any:
        if status != 200:
            raise AssertionError(f"{status}: {body}")
        return body

    att = ok(*attach("mock-a", "agenda.md", b"# Agenda (synthetic)\n- placeholder\n", "0"))
    turn_a = ok(*call("/api/assistants/mock-a/chat/turn", {"text": "What is on this week?", "attachments": [att["id"]]}))
    tid_a = turn_a["thread"]["id"]
    stream_a = stream("mock-a", turn_a["turn_id"])
    ok(*call(f"/api/assistants/mock-a/threads/{tid_a}/project/accept", {}))  # #14797: a root only suggests
    child = ok(*call("/api/assistants/mock-a/threads", {"parent": tid_a, "from_turn": turn_a["turn_id"]}))
    turn_b = ok(*call("/api/assistants/mock-b/chat/turn", {"text": "Show the board", "attachments": []}))
    tid_b = turn_b["thread"]["id"]
    stream_b = stream("mock-b", turn_b["turn_id"])
    moved = ok(*call(f"/api/assistants/mock-b/threads/{tid_b}/project", {"project": ROOT_NAME}))
    return {
        "_about": "Captured from the chat prototype's real routes in mock mode by "
                  "prototype/chat/test_tui_contract.py --write. Read by test_tui_contract.py "
                  "and tests/tui_contract.rs. Synthetic content only.",
        "assistants": ok(*call("/api/assistants", None)),
        "turn_started": turn_a,
        "stream_a": [{"event": e, "data": d} for e, d in stream_a],
        "stream_b": [{"event": e, "data": d} for e, d in stream_b],
        "child": child,
        "project_set": moved,
        "threads": ok(*call("/api/threads", None)),
        "thread_a": ok(*call(f"/api/assistants/mock-a/threads/{tid_a}", None)),
        "thread_b": ok(*call(f"/api/assistants/mock-b/threads/{tid_b}", None)),
        "projects": ok(*call("/api/assistants/mock-a/projects", None)),
    }


def shape(value: Any) -> Any:
    """The JSON shape: a dict's keys with their shapes, a list's distinct element shapes, a type name."""
    if isinstance(value, dict):
        return {k: shape(v) for k, v in sorted(value.items()) if k != "_about"}
    if isinstance(value, list):
        return sorted({json.dumps(shape(v), sort_keys=True) for v in value})
    if isinstance(value, bool):
        return "bool"
    if isinstance(value, (int, float)):
        return "number"
    return "null" if value is None else type(value).__name__


def _http(base: str) -> tuple[Call, Stream, Attach]:
    def call(path: str, body: Any) -> tuple[int, Any]:
        data = None if body is None else json.dumps(body).encode()
        # #13159: a POST with no Origin needs the owner token; this shape check sends the page's Origin.
        req = urllib.request.Request(base + path, data=data, headers={"Content-Type": "application/json", "Origin": base})
        try:
            with urllib.request.urlopen(req, timeout=10) as r:
                return r.status, json.loads(r.read())
        except urllib.error.HTTPError as e:
            return e.code, json.loads(e.read())

    def stream(aid: str, turn_id: str) -> list[tuple[str, dict]]:
        with urllib.request.urlopen(f"{base}/api/assistants/{aid}/chat/stream/{turn_id}", timeout=10) as r:
            return parse_sse(r.read().decode())

    def attach(aid: str, name: str, data: bytes, root: str) -> tuple[int, Any]:
        req = urllib.request.Request(f"{base}/api/assistants/{aid}/chat/attach?name={name}", data=data,
                                     headers={"X-Doc-Root": root, "Origin": base})
        with urllib.request.urlopen(req, timeout=10) as r:
            return r.status, json.loads(r.read())

    return call, stream, attach


class ContractTests(ChatCase):
    def test_the_server_answers_the_shape_the_fixture_holds(self) -> None:
        live = scenario(*_http(self.base))
        fixture = json.loads(FIXTURE.read_text(encoding="utf-8"))
        for key in fixture:
            self.assertEqual(shape(live.get(key)), shape(fixture[key]),
                             f"{key}: the server's shape left the fixture; capture it again with --write")
        self.assertEqual(sorted(live), sorted(fixture))

    def test_the_fixture_covers_what_the_terminal_reads(self) -> None:
        fixture = json.loads(FIXTURE.read_text(encoding="utf-8"))
        events = {x["event"] for x in fixture["stream_a"] + fixture["stream_b"]}
        self.assertLessEqual({"chunk", "tool", "file", "thread", "done"}, events)
        text = "".join(x["data"].get("text", "") for x in fixture["stream_a"] if x["event"] == "chunk")
        self.assertNotIn("thread-name", text)  # the server strips it; the terminal never sees it
        image = fixture["thread_b"]["turns"][0]["files"][0]
        self.assertEqual((image["kind"], image["width"], image["height"]), ("image", 24, 16))
        self.assertEqual(fixture["thread_a"]["project_source"], "accepted")  # #14797
        self.assertEqual(fixture["thread_b"]["project_source"], "manual")
        self.assertEqual(fixture["child"]["parent"], fixture["thread_a"]["id"])

    def test_shape_tells_a_missing_key_and_a_changed_type(self) -> None:
        self.assertNotEqual(shape({"a": 1}), shape({"a": "1"}))
        self.assertNotEqual(shape({"a": 1}), shape({"a": 1, "b": None}))
        self.assertEqual(shape([{"a": 1}, {"a": 2.5}]), shape([{"a": 3}]))


class ImageSizeTests(unittest.TestCase):
    def test_the_header_gives_the_size(self) -> None:
        self.assertEqual(turn_files.image_size(mock_stream.BOARD_FILE[1]), (24, 16))
        self.assertEqual(turn_files.image_size(b"GIF89a\x05\x00\x07\x00"), (5, 7))
        jpeg = b"\xff\xd8\xff\xe0\x00\x10" + b"J" * 14 + b"\xff\xc0\x00\x11\x08\x00\x20\x00\x40" + b"\x00" * 8
        self.assertEqual(turn_files.image_size(jpeg), (64, 32))
        webp = b"RIFF\x00\x00\x00\x00WEBPVP8X\x0a\x00\x00\x00" + b"\x00" * 4 + b"\x09\x00\x00\x04\x00\x00"
        self.assertEqual(turn_files.image_size(webp), (10, 5))
        self.assertIsNone(turn_files.image_size(b"not an image"))


def _free_port() -> int:
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def write_fixture() -> None:
    """Capture the fixture from ``server.py`` run alone in mock mode; stop it by its pid."""
    with tempfile.TemporaryDirectory(prefix="ta-contract-") as tmp:
        doc = Path(tmp) / ROOT_NAME
        doc.mkdir()
        port = _free_port()
        proc = subprocess.Popen([sys.executable, str(HERE / "server.py"), "--backend", "mock", "--port", str(port),
                                 "--delay", "0", "--run-dir", str(Path(tmp) / "state"), "--doc-root", str(doc)],
                                cwd=HERE, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                                env={**os.environ, "HOME": tmp})  # #12453: no real project registry
        try:
            base = f"http://127.0.0.1:{port}"
            for _ in range(100):
                try:
                    urllib.request.urlopen(base + "/api/assistants", timeout=1).close()
                    break
                except OSError:
                    time.sleep(0.1)
            out = scenario(*_http(base))
        finally:
            proc.terminate()  # this process's own pid only
            proc.wait(timeout=10)
    FIXTURE.parent.mkdir(parents=True, exist_ok=True)
    FIXTURE.write_text(json.dumps(out, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    print(f"wrote {FIXTURE}")


if __name__ == "__main__":
    if sys.argv[1:] == ["--write"]:
        write_fixture()
    else:
        unittest.main()
