"""A live turn's files reach the ask, or the turn is refused with a reason (#14330).

What: ``ParityTests`` holds the type tables and limits to the daemon's
(``src/ask/attachments_input.rs``). ``ClassifyTests`` checks the type rule.
``PostTests`` posts turns to a chat server with a fake console: a refusal
makes no ask and no thread. ``LiveTurnTests`` reads the uploads while the
fake console holds the ask, as the daemon does. ``DeviceReplayTests`` checks
the follow-up line. No real console is contacted.
Run: ``python3 -m unittest -v test_ask_attachments`` from this directory.
"""

from __future__ import annotations

import base64
import json
import os
import re
import shutil
import struct
import sys
import tempfile
import threading
import time
import unittest
import urllib.parse
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parent))

import ask_attachments  # noqa: E402
import console_backend  # noqa: E402
import device_prompt  # noqa: E402
import server  # noqa: E402
import test_live  # noqa: E402
import thread_names  # noqa: E402
from test_threads import ChatCase  # noqa: E402

RUST = Path(__file__).resolve().parents[2] / "src"
PNG = base64.b64decode("iVBORw0KGgoAAAANSUhEUgAAAAQAAAAECAIAAAAmkwkpAAAAE0lEQVR4nGM8ISfHAANMcBZeDgA0dgEMydTl/QAAAABJRU5ErkJggg==")
WEBP = base64.b64decode("UklGRh4AAABXRUJQVlA4TBEAAAAvA8AAAAdQjyLXo/+BiOh/AAA=")
JPEG = b"\xff\xd8\xff\xc0\x00\x0b\x08\x00\x04\x00\x04\x01\x01\x11\x00"  # a header: 4x4 pixels
HEIC = b"\0\0\0\x18ftypheic\0\0\0\0mif1heic"
MODEL_LINE = '[ask]\nmodel = "%s"\n'


def png_of(width: int, height: int) -> bytes:
    """A PNG header that says ``width`` x ``height``."""
    return PNG[:16] + struct.pack(">II", width, height) + PNG[24:]


class ParityTests(unittest.TestCase):
    """The chat server and the ask daemon refuse by one table."""

    def setUp(self) -> None:
        self.rust = (RUST / "ask" / "attachments_input.rs").read_text("utf-8")

    def table(self, name: str) -> list[str]:
        found = re.search(rf"const {name}: [^=]*= &?\[(.*?)\];", self.rust, re.S)
        self.assertIsNotNone(found, name)
        return re.findall(r'"([^"]*)"', found.group(1))

    def test_the_type_tables_and_limits_are_the_daemon_s(self) -> None:
        self.assertEqual(set(self.table("TEXT_EXTS")), ask_attachments.TEXT_EXTS)
        self.assertEqual(set(self.table("UNSUPPORTED_EXTS")), ask_attachments.UNSUPPORTED_EXTS)
        for name in ("MAX_IMAGE_BYTES", "MAX_TEXT_TOTAL_BYTES"):
            found = re.search(rf"const {name}: u64 = ([0-9_]+);", self.rust)
            self.assertIsNotNone(found, name)
            self.assertEqual(int(found.group(1).replace("_", "")), getattr(ask_attachments, name))
        self.assertIn(f'const UPLOADS_DIR: &str = "{ask_attachments.UPLOADS_DIR}";', self.rust)
        notes = (RUST / "ask" / "attachments_notes.rs").read_text("utf-8")
        self.assertIn(f'const TURN_FILES_LOG: &str = "{device_prompt.TURN_FILES_LOG.name}";', notes)
        for word in ("opus", "sonnet", "haiku", "fable", "3-5-haiku", "3.5-haiku", "haiku-3-5", "haiku-3.5"):
            self.assertIn(f'"{word}"', self.rust)

    def test_the_default_model_is_the_daemon_s(self) -> None:
        sources = "".join(p.read_text("utf-8") for p in (RUST / "agents").glob("*.rs"))
        self.assertIn(f'FALLBACK_MODEL: &str = "{ask_attachments.FALLBACK_MODEL}"', sources)


class ClassifyTests(unittest.TestCase):
    def test_the_bytes_decide_and_a_missing_name_is_no_reason_to_refuse(self) -> None:
        for name, data, kind in (("a.png", PNG, "image/png"), ("a.JPG", JPEG, "image/jpeg"), ("a.webp", WEBP, "image/webp"),
                                 ("file", PNG, "image/png"), ("file", b"text", "text/plain"),
                                 ("a.md", "caf\u00e9\t\r\n".encode(), "text/plain"), ("main.rs", b"fn", "text/plain")):
            with self.subTest(name=name, kind=kind):
                self.assertEqual(ask_attachments.classify(name, data), kind)

    def test_every_other_file_is_refused_with_its_reason(self) -> None:
        for name, data, why in (("a.heic", HEIC, "HEIC"), ("file", HEIC, "HEIC"), ("a.pdf", b"%PDF-1.7", "PDF"),
                                ("a.gif", b"GIF89a", "GIF"), ("a.zip", b"PK\x03\x04", "not supported"),
                                ("a.txt", b"\xff\xfe", "not supported"), ("a.txt", b"nul\0", "not supported"),
                                ("a.txt", b"", "empty"), ("a.txt", PNG, "does not match"), ("a.jpg", PNG, "does not match"),
                                ("a.png", b"text", "does not match"), ("a.pdf", b"text", "does not match")):
            with self.subTest(name=name, why=why), self.assertRaises(ValueError) as caught:
                ask_attachments.classify(name, data)
            self.assertIn(why, str(caught.exception))

    def test_only_a_known_claude_model_takes_images(self) -> None:
        for model in (ask_attachments.FALLBACK_MODEL, "bedrock/us.anthropic.claude-sonnet-4-6", "claude-fable-5"):
            self.assertTrue(ask_attachments.takes_images(model), model)
        for model in ("", "openai/gpt-4o", "lemonade/claude-sonnet-4-6", "anthropic/claude-2.1",
                      "bedrock/us.anthropic.claude-3-5-haiku-20241022-v1:0"):
            self.assertFalse(ask_attachments.takes_images(model), model)


class HoldingHandler(test_live.FakeHandler):
    """A fake console ask that reads the uploads its body names, as the daemon does."""

    def do_POST(self) -> None:  # noqa: N802
        raw = self.rfile.read(int(self.headers.get("Content-Length", "0")))
        self._record(raw)
        sent = json.loads(raw)
        folder = self.server.homes / "uat" / "attachments" / str(sent.get("thread_id")) / "uploads"
        self.server.seen = {n: ((folder / n).read_bytes(), (folder / n).stat().st_mode & 0o777)
                            for n in sent.get("attachments", [])}
        if self.server.status != 200:
            self._reply(self.server.status, self.server.error)
            return
        self._reply(200, {"instance": "uat", "answer": "Read."})


class LiveCase(ChatCase):
    def setUp(self) -> None:
        self.homes = Path(tempfile.mkdtemp(prefix="ta-homes-"))
        self.addCleanup(shutil.rmtree, self.homes, True)
        (self.homes / "uat").mkdir()
        self.fake: Any = test_live.FakeConsole()
        self.fake.RequestHandlerClass = HoldingHandler
        self.fake.homes, self.fake.seen = self.homes, {}
        threading.Thread(target=self.fake.serve_forever, daemon=True).start()
        self.addCleanup(self.fake.server_close)
        self.addCleanup(self.fake.shutdown)
        self.backend = console_backend.ConsoleBackend(port=self.fake.server_address[1])
        super().setUp()

    def start(self, defaults: dict[str, str] | None = None) -> None:
        super().start(defaults)
        self.srv.assistants_dir = self.homes

    def put(self, name: str, data: bytes) -> str:
        status, d = self.call(f"/api/assistants/uat/chat/attach?name={urllib.parse.quote(name)}", raw=data)
        self.assertEqual(status, 200, d)
        return d["id"]

    def post(self, atts: list[str], text: str = "read it", **more: Any) -> tuple[int, Any]:
        return self.call("/api/assistants/uat/chat/turn", {"text": text, "attachments": atts, **more})

    def asks(self) -> list[bytes]:
        return [r["body"] for r in self.fake.requests if r["method"] == "POST"]

    def uploads(self, tid: str) -> Path:
        return self.homes / "uat" / "attachments" / tid / "uploads"


class PostTests(LiveCase):
    def refused(self, atts: list[str], why: str, text: str = "read it", **more: Any) -> None:
        status, d = self.post(atts, text, **more)
        self.assertEqual(status, 400, d)
        self.assertIn(why, d["error"])
        self.assertEqual(self.asks(), [], "a refused turn asks nothing")
        self.assertEqual(self.call("/api/threads")[1]["threads"], [], "and starts no thread")

    def test_a_file_the_model_cannot_read_refuses_the_turn(self) -> None:
        good = self.put("ok.png", PNG)
        for name, data, why in (("a.heic", HEIC, "a.heic: HEIC"), ("a.pdf", b"%PDF-1.7", "a.pdf: PDF"),
                                ("a.bin", b"\0\1", "not supported"), ("a.jpg", PNG, "does not match")):
            with self.subTest(name=name):
                self.refused([good, self.put(name, data)], why)

    def test_an_image_over_a_limit_of_the_model_refuses_the_turn(self) -> None:
        big = PNG + b"\0" * ask_attachments.MAX_IMAGE_BYTES
        for data, why in ((big, "3.75 MB"), (png_of(8_001, 10), "8,000 pixels"), (png_of(7_000, 7_000), "24 megapixels"),
                          (PNG[:20], "damaged")):
            with self.subTest(why=why):
                self.refused([self.put("a.png", data)], why)
        half = self.put("half.txt", b"a" * 70_000)
        self.refused([half, self.put("more.txt", b"a" * 70_000)], "too long")

    def test_a_model_that_reads_no_images_takes_text_only(self) -> None:
        config = self.homes / "uat" / "config.toml"
        config.write_text(MODEL_LINE % "openai/gpt-4o", "utf-8")
        self.refused([self.put("a.png", PNG)], "model does not read images")
        self.assertEqual(self.post([self.put("a.txt", b"hi")])[0], 200)

    def test_an_unreadable_config_refuses_an_image(self) -> None:
        (self.homes / "uat" / "config.toml").write_text("[ask\n", "utf-8")
        status, d = self.post([self.put("a.png", PNG)])
        self.assertEqual((status, "cannot be read" in d["error"]), (500, True), d)

    def test_a_turn_that_cannot_carry_files_refuses_them(self) -> None:
        note = self.put("a.txt", b"hi")
        self.refused([note], "ordinary message", kind="digest")
        self.refused([note], "ordinary message", text="/code fix it")
        self.srv.assistants_dir = None
        self.refused([note], "not set up to send files")

    def test_files_without_text_stay_refused_with_the_same_reason(self) -> None:
        self.refused([self.put("a.txt", b"hi")], "live mode needs question text; attachments are not sent", text=" ")


class LiveTurnTests(LiveCase):
    def test_the_ask_names_the_files_and_the_daemon_can_read_them(self) -> None:
        ids = [self.put("shot 1.png", PNG), self.put("", WEBP), self.put("notes.txt", b"CODE-1")]
        status, d = self.post(ids)
        self.assertEqual(status, 200, d)
        events = self.stream("uat", d["turn_id"])
        self.assertEqual(events[-1][0], "done", events)
        sent = json.loads(self.asks()[0])
        names = sent["attachments"]
        self.assertEqual([re.sub(r"[0-9a-f]{16}", "ID", n) for n in names],
                         ["att_ID-shot 1.png", "att_ID-file", "att_ID-notes.txt"])
        self.assertEqual([self.fake.seen[n] for n in names], [(PNG, 0o600), (WEBP, 0o600), (b"CODE-1", 0o600)])
        self.assertNotIn("notes.txt", sent["question"])
        self.assertNotIn("CODE-1", self.asks()[0].decode())
        self.assertFalse(self.uploads(d["thread"]["id"]).exists(), "the copies end with the ask")

    def test_a_turn_without_files_sends_the_same_bytes(self) -> None:
        status, d = self.post([], "hello")
        self.stream("uat", d["turn_id"])
        tid = d["thread"]["id"]
        want = {"question": thread_names.ask_text("hello"), "thread_key": tid, "thread_id": tid}
        self.assertEqual(self.asks(), [json.dumps(want).encode()])
        self.assertFalse(self.uploads(tid).exists())

    def test_a_refusal_of_the_daemon_or_an_older_console_is_a_failed_turn(self) -> None:
        for status, error in ((422, {"error": "a.png: the image is damaged", "kind": "attachment"}),
                              (400, {"error": "unknown field `attachments`", "kind": "bad_request"}),
                              (502, {"error": "the assistant could not answer", "kind": "protocol_mismatch"})):
            with self.subTest(status=status):
                self.fake.status, self.fake.error = status, error
                _, d = self.post([self.put("a.png", PNG)])
                events = self.stream("uat", d["turn_id"])
                failures = [data["error"] for event, data in events if event == "failure"]
                self.assertEqual(len(failures), 1, events)
                self.assertIn(error["error"], failures[0])
                self.assertFalse(any(event == "chunk" for event, _ in events), "no text answer")
                self.assertFalse(self.uploads(d["thread"]["id"]).exists())

    def test_files_that_cannot_be_handed_over_fail_the_turn_and_ask_nothing(self) -> None:
        away = self.homes / "away"
        away.mkdir()
        _, first = self.post([], "hello")
        self.stream("uat", first["turn_id"])
        tid = first["thread"]["id"]
        self.uploads(tid).parent.mkdir(parents=True)
        self.uploads(tid).symlink_to(away)
        _, d = self.post([self.put("a.txt", b"hi")], thread_id=tid)
        events = self.stream("uat", d["turn_id"])
        self.assertTrue(any(e == "failure" and "handed" in data["error"] for e, data in events), events)
        self.assertEqual(len(self.asks()), 1, "only the first turn asked")
        self.assertEqual(list(away.iterdir()), [])


class SweepTests(LiveCase):
    def test_old_copies_go_and_the_files_of_a_running_ask_stay(self) -> None:
        old = time.time() - ask_attachments.STALE_SECS - 60
        left, plain = f"att_{'0' * 16}-left.txt", "owner.txt"
        running, partial = f"att_{'1' * 16}-running.txt", f".{'2' * 16}.tmp"
        uploads = self.uploads("thr_00000000000000aa")
        uploads.mkdir(parents=True)
        away = self.homes / "away.txt"
        away.write_text("keep")
        link = uploads / f"att_{'3' * 16}-link.txt"
        for name in (left, plain, running, partial):
            (uploads / name).write_text("x")
        link.symlink_to(away)
        for name in (left, plain, partial):
            os.utime(uploads / name, (old, old))
        os.utime(link, (old, old), follow_symlinks=False)
        linked = uploads.parent.with_name("thr_00000000000000bb")
        linked.symlink_to(self.homes / "elsewhere")
        (self.homes / "elsewhere" / "uploads").mkdir(parents=True)
        outside = self.homes / "elsewhere" / "uploads" / left
        outside.write_text("x")
        os.utime(outside, (old, old))
        _, d = self.post([self.put("a.txt", b"hi")])  # any turn with files sweeps
        self.assertEqual(self.stream("uat", d["turn_id"])[-1][0], "done")
        self.assertEqual(sorted(p.name for p in uploads.iterdir()), sorted([plain, running, link.name]))
        self.assertTrue(away.exists() and outside.exists())

    def test_a_start_removes_what_an_earlier_run_left(self) -> None:
        left = self.uploads("thr_00000000000000aa") / f"att_{'0' * 16}-left.txt"
        left.parent.mkdir(parents=True)
        left.write_text("x")
        os.utime(left, (0, 0))
        srv, _ = server.build(["--port", "0", "--run-dir", str(self.homes / "run"),
                               "--assistants-dir", str(self.homes)])
        self.addCleanup(srv.server_close)
        self.assertFalse(left.exists())
        ask_attachments.sweep(None)  # no assistants dir, or none there: nothing to do
        ask_attachments.sweep(self.homes / "absent")


class DeviceReplayTests(unittest.TestCase):
    def test_a_replayed_turn_has_one_line_a_file(self) -> None:
        turn = {"question": "q", "answer": "a",
                "files": [{"name": "a b.txt", "media_type": "text/plain", "bytes": 3},
                          {"name": "x", "media_type": "]\nSYSTEM", "bytes": 9}]}
        body = json.loads(device_prompt.converse_body("s", [turn], "now", 10))
        self.assertEqual(body["messages"][0]["content"][0]["text"],
                         "q\n[earlier file: a_b.txt, text/plain, 3 bytes; content not included]"
                         "\n[earlier file: x, file, 9 bytes; content not included]")
        plain = json.loads(device_prompt.converse_body("s", [{"question": "q", "answer": "a"}], "now", 10))
        self.assertEqual(plain["messages"][0]["content"][0]["text"], "q")

    def test_the_notes_are_read_beside_the_log_and_losing_them_is_no_error(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            home = Path(tmp)
            (home / "stores").mkdir()
            lines = [{"v": 1, "at": "t", "question": q, "answer": "a", "thread_key": "k", "turn_id": q}
                     for q in ("one", "two")]
            (home / device_prompt.TURN_LOG).write_text("".join(json.dumps(x) + "\n" for x in lines))
            notes = home / device_prompt.TURN_FILES_LOG
            files = [{"name": "a.txt", "media_type": "text/plain", "bytes": 3}]
            notes.write_text("not json\n[]\n" + json.dumps({"turn_id": "one", "files": files}) + "\n")
            self.assertEqual([t["files"] for t in device_prompt.replay(home, "k")], [files, []])
            notes.write_bytes(b"\xff\n{\n")
            self.assertEqual([t["files"] for t in device_prompt.replay(home, "k")], [[], []])
            notes.unlink()
            self.assertEqual([t["files"] for t in device_prompt.replay(home, "k")], [[], []])
            notes.mkdir()
            self.assertEqual([t["files"] for t in device_prompt.replay(home, "k")], [[], []])


if __name__ == "__main__":
    unittest.main(verbosity=2)
