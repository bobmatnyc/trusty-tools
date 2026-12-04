"""Thread names, automatic projects and thread persistence (#12617).

Why: a thread names itself from the reply's last line, which must never show,
also mid-stream; it lands in a project with no input, a manual choice is
kept, and all of it survives a restart of the chat server and of the console.
What: ``NameFilterTests`` feeds split chunks to ``thread_names.NameFilter``.
The other classes start ``server.py`` in-process on a free loopback port over
a temp run dir (mock stream, or live against a fake console) and read the
SSE stream, ``/api/threads`` and the thread files.
Run: ``python3 -m unittest -v test_threads`` from this directory.
"""

from __future__ import annotations

import json
import sys
import tempfile
import threading
import unittest
import urllib.error
import urllib.request
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parent))

import console_backend  # noqa: E402
import mock_stream  # noqa: E402
import server  # noqa: E402
import thread_names  # noqa: E402
import threads  # noqa: E402
from test_live import FakeConsole  # noqa: E402
from test_server import parse_sse  # noqa: E402

server.ChatHandler.log_message = lambda *_args: None


class NameFilterTests(unittest.TestCase):
    def run_filter(self, chunks: list[str]) -> tuple[list[str], Any]:
        f = thread_names.NameFilter()
        out = [f.feed(c) for c in chunks]
        tail, name = f.finish()
        return [c for c in out + [tail] if c], name

    def test_a_name_split_over_chunks_never_shows(self) -> None:
        for split in (["Done.\n\nthread-", "name: Weekly plan"], ["Done.\n\nt", "hread-na", "me: Weekly plan\n"],
                      ["Done.", "\n", "\nthread-name: Weekly plan"], ["Done.\n\n`thread-name: Weekly plan`"]):
            shown, name = self.run_filter(split)
            self.assertEqual("".join(shown), "Done.", split)
            self.assertEqual(name, "Weekly plan", split)
            self.assertFalse(any("thread" in c or "name:" in c for c in shown), split)

    def test_a_reply_without_a_name_keeps_its_text(self) -> None:
        shown, name = self.run_filter(["The thread", " is long.\nThread safety ", "matters."])
        self.assertEqual("".join(shown), "The thread is long.\nThread safety matters.")
        self.assertIsNone(name)

    def test_whole_answer_split(self) -> None:
        self.assertEqual(thread_names.split_name("Answer.\n\nthread-name: Fixture plan"), ("Answer.", "Fixture plan"))
        self.assertEqual(thread_names.split_name("Answer only."), ("Answer only.", None))
        self.assertEqual(thread_names.split_name("A\nthread-name:\nB"), ("A\nB", None))  # empty name: dropped, kept
        self.assertEqual(thread_names.split_name("Totals\n```\n"), ("Totals\n```\n", None))  # no name: byte for byte

    def test_the_request_is_stripped_from_a_logged_question(self) -> None:
        self.assertEqual(thread_names.strip_request(thread_names.ask_text("what is on?")), "what is on?")


class ChatCase(unittest.TestCase):
    backend: Any = None

    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory(prefix="ta-threads-")
        self.addCleanup(self.tmp.cleanup)
        self.run_dir = Path(self.tmp.name) / "state"
        self.doc = Path(self.tmp.name) / "notes"
        self.doc.mkdir()
        self.start()

    def start(self, defaults: dict[str, str] | None = None) -> None:
        self.srv = server.make_server(port=0, delay=0.0, run_dir=self.run_dir, backend=self.backend)
        self.srv.doc_roots = server.doc_routes.DocRoots([self.doc])
        self.srv.default_projects = defaults or {}
        self.base = "http://127.0.0.1:%d" % self.srv.server_address[1]
        threading.Thread(target=self.srv.serve_forever, daemon=True).start()
        self.addCleanup(self.stop, self.srv)

    @staticmethod
    def stop(srv: server.ChatServer) -> None:
        srv.shutdown()
        srv.server_close()

    def restart(self, defaults: dict[str, str] | None = None) -> None:
        self.stop(self.srv)
        self.start(defaults)

    def call(self, path: str, body: Any = None, raw: bytes | None = None, headers: dict[str, str] | None = None) -> tuple[int, Any]:
        data = raw if raw is not None else (None if body is None else json.dumps(body).encode())
        req = urllib.request.Request(self.base + path, data=data, headers={"Content-Type": "application/json", **(headers or {})})
        try:
            with urllib.request.urlopen(req, timeout=10) as r:
                return r.status, json.loads(r.read())
        except urllib.error.HTTPError as e:
            return e.code, json.loads(e.read())

    def turn(self, aid: str, text: str, thread: str | None = None, atts: list[str] = ()) -> dict[str, Any]:
        body: dict[str, Any] = {"text": text, "attachments": list(atts)}
        if thread:
            body["thread_id"] = thread
        status, d = self.call(f"/api/assistants/{aid}/chat/turn", body)
        self.assertEqual(status, 200, d)
        return d

    def stream(self, aid: str, turn_id: str) -> list[tuple[str, dict]]:
        with urllib.request.urlopen(f"{self.base}/api/assistants/{aid}/chat/stream/{turn_id}", timeout=10) as r:
            return parse_sse(r.read().decode())

    def attach(self, aid: str, name: str, root: str | None = None) -> str:
        status, d = self.call(f"/api/assistants/{aid}/chat/attach?name={name}", raw=b"fixture bytes",
                              headers={"X-Doc-Root": root} if root is not None else None)
        self.assertEqual(status, 200, d)
        return d["id"]

    def listed(self, assistant: str | None = None) -> dict[str, dict[str, Any]]:
        q = f"?assistant={assistant}" if assistant else ""
        status, d = self.call("/api/threads" + q)
        self.assertEqual(status, 200, d)
        return {t["id"]: t for t in d["threads"]}


class StreamNameTests(ChatCase):
    def test_the_name_line_never_streams_and_names_the_thread(self) -> None:
        d = self.turn("mock-a", "what is on this week for the team offsite planning?")
        self.assertEqual(d["thread"]["name"], "what is on this week for the team offsite planning?")
        self.assertEqual(d["thread"]["name_source"], "first-message")
        events = self.stream("mock-a", d["turn_id"])
        shown = "".join(e[1]["text"] for e in events if e[0] == "chunk")
        self.assertNotIn("thread-name", shown)
        self.assertNotIn(mock_stream.SCRIPT_NAME, shown)
        self.assertEqual(shown, "".join(mock_stream.text_chunks()))
        renamed = [e[1] for e in events if e[0] == "thread"]
        self.assertEqual(renamed, [{"id": d["thread"]["id"], "name": mock_stream.SCRIPT_NAME,
                                    "project": "Unsorted", "project_source": "unsorted"}])
        self.assertEqual([e[0] for e in events][-2:], ["thread", "done"])
        self.assertEqual(self.listed()[d["thread"]["id"]]["name"], mock_stream.SCRIPT_NAME)

    def test_reply_without_a_name_keeps_the_current_name(self) -> None:
        d = self.turn("mock-a", "what is on?")
        self.stream("mock-a", d["turn_id"])
        tid = d["thread"]["id"]
        again = self.turn("mock-a", "show it as a chart", thread=tid)  # the viz answer carries no name
        events = self.stream("mock-a", again["turn_id"])
        self.assertNotIn("thread", [e[0] for e in events])
        self.assertEqual(self.listed()[tid]["name"], mock_stream.SCRIPT_NAME)
        self.assertEqual(self.listed()[tid]["turn_count"], 2)

    def test_first_message_names_the_thread_until_a_model_name(self) -> None:
        long = "a long first message " * 6
        d = self.turn("mock-b", long)
        self.assertTrue(d["thread"]["name"].endswith("…"))
        self.assertTrue(long.startswith(d["thread"]["name"][:-1]))
        self.assertLessEqual(len(d["thread"]["name"]), threads.MAX_TITLE_START)
        self.stream("mock-b", d["turn_id"])
        self.assertEqual(self.listed("mock-b")[d["thread"]["id"]]["name"], mock_stream.SCRIPT_B_NAME)

    def test_an_unknown_thread_is_refused(self) -> None:
        status, _ = self.call("/api/assistants/mock-a/chat/turn", {"text": "hi", "thread_id": "thr_" + "0" * 16})
        self.assertEqual(status, 404)
        status, _ = self.call("/api/assistants/mock-a/chat/turn", {"text": "hi", "thread_id": "../../etc"})
        self.assertEqual(status, 404)


class ProjectTests(ChatCase):
    def test_new_thread_takes_the_assistant_default_else_unsorted(self) -> None:
        self.restart({"mock-a": "Planning"})
        a = self.turn("mock-a", "hello")["thread"]
        b = self.turn("mock-b", "hello")["thread"]
        self.assertEqual((a["project"], a["project_source"]), ("Planning", "assistant-default"))
        self.assertEqual((b["project"], b["project_source"]), ("Unsorted", "unsorted"))

    def test_first_root_file_sets_the_project(self) -> None:
        self.restart({"mock-a": "Planning"})
        upload = self.attach("mock-a", "upload.txt")
        d = self.turn("mock-a", "see this", atts=[upload])
        self.assertEqual(d["thread"]["project"], "Planning")  # an upload has no root
        picked = self.attach("mock-a", "plan.md", root="0")
        d = self.turn("mock-a", "and this", thread=d["thread"]["id"], atts=[picked])
        self.assertEqual((d["thread"]["project"], d["thread"]["project_source"]), ("notes", "root"))
        status, _ = self.call("/api/assistants/mock-a/chat/attach?name=x.md", raw=b"x", headers={"X-Doc-Root": "7"})
        self.assertEqual(status, 400)

    def test_manual_choice_survives_a_later_root_file(self) -> None:
        tid = self.turn("mock-a", "hello")["thread"]["id"]
        status, d = self.call("/api/assistants/mock-a/projects")
        self.assertEqual((status, d["projects"]), (200, ["notes", "Unsorted"]))
        status, d = self.call(f"/api/assistants/mock-a/threads/{tid}/project", {"project": "notes"})
        self.assertEqual((status, d["project"], d["project_source"]), (200, "notes", "manual"))
        status, d = self.call(f"/api/assistants/mock-a/threads/{tid}/project", {"project": "Unsorted"})
        self.assertEqual((d["project"], d["project_source"]), ("Unsorted", "manual"))
        picked = self.attach("mock-a", "plan.md", root="0")
        d = self.turn("mock-a", "and this", thread=tid, atts=[picked])
        self.assertEqual((d["thread"]["project"], d["thread"]["project_source"]), ("Unsorted", "manual"))
        self.assertEqual(self.listed()[tid]["project"], "Unsorted")

    def test_a_project_outside_the_list_is_refused(self) -> None:
        tid = self.turn("mock-a", "hello")["thread"]["id"]
        for bad in ("Elsewhere", "", "a\nb", 7):
            status, _ = self.call(f"/api/assistants/mock-a/threads/{tid}/project", {"project": bad})
            self.assertEqual(status, 400, bad)
        status, _ = self.call("/api/assistants/mock-a/threads/thr_nothere/project", {"project": "notes"})
        self.assertEqual(status, 404)


class PersistenceTests(ChatCase):
    def test_threads_names_and_projects_survive_a_chat_server_restart(self) -> None:
        d = self.turn("mock-a", "hello")
        self.stream("mock-a", d["turn_id"])
        tid = d["thread"]["id"]
        self.call(f"/api/assistants/mock-a/threads/{tid}/project", {"project": "notes"})
        self.restart()
        got = self.listed()[tid]
        self.assertEqual((got["name"], got["name_source"]), (mock_stream.SCRIPT_NAME, "model"))
        self.assertEqual((got["project"], got["project_source"]), ("notes", "manual"))
        files = list((self.run_dir / "mock-a" / "threads").glob("thr_*.json"))
        self.assertEqual([f.stem for f in files], [tid])
        self.assertFalse(any(self.doc.rglob("*")))  # nothing under the document root

    def test_an_unreadable_thread_file_is_moved_aside(self) -> None:
        folder = self.run_dir / "mock-a" / "threads"
        folder.mkdir(parents=True)
        (folder / ("thr_" + "a" * 16 + ".json")).write_text("{not json", encoding="utf-8")
        self.restart()
        self.assertEqual(self.listed(), {})
        self.assertTrue((folder / ("thr_" + "a" * 16 + ".json.bad")).exists())

    def test_run_dir_under_a_document_root_is_refused(self) -> None:
        with self.assertRaises(SystemExit):
            server.build(["--run-dir", str(self.doc / "state"), "--doc-root", str(self.doc), "--port", "0"])


class LiveNameTests(ChatCase):
    def setUp(self) -> None:
        self.fake = FakeConsole()
        threading.Thread(target=self.fake.serve_forever, daemon=True).start()
        self.addCleanup(self.fake.server_close)
        self.addCleanup(self.fake.shutdown)
        self.backend = console_backend.ConsoleBackend(port=self.fake.server_address[1])
        super().setUp()

    def test_live_answer_names_the_thread_and_hides_the_line(self) -> None:
        import test_live
        old = test_live.FAKE_ANSWER
        test_live.FAKE_ANSWER = "Answer for the fixture.\n\nthread-name: Fixture plan"
        self.addCleanup(setattr, test_live, "FAKE_ANSWER", old)
        d = self.turn("uat", "plan the fixture")
        events = self.stream("uat", d["turn_id"])
        self.assertEqual([e[0] for e in events], ["chunk", "thread", "done"])
        self.assertEqual(events[0][1], {"text": "Answer for the fixture."})
        self.assertEqual(events[1][1]["name"], "Fixture plan")
        asked = json.loads(self.fake.requests[-1]["body"])["question"]
        self.assertEqual(asked, thread_names.ask_text("plan the fixture"))

    def test_threads_survive_a_console_restart(self) -> None:
        d = self.turn("uat", "plan the fixture")
        self.stream("uat", d["turn_id"])
        tid = d["thread"]["id"]
        self.fake.shutdown()
        self.fake.server_close()  # the console is gone
        self.assertIn(tid, self.listed())
        self.restart()  # and the chat server restarts while it is gone
        self.assertEqual(self.listed()[tid]["turn_count"], 1)


if __name__ == "__main__":
    unittest.main(verbosity=2)
