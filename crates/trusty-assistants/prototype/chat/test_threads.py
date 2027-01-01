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
import shutil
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
import test_live  # noqa: E402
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
        self.assertEqual(thread_names.split_name("A\nthread-name:\nB"), ("A\nthread-name:\nB", None))  # #13196: not last
        self.assertEqual(thread_names.split_name("Totals\n```\n"), ("Totals\n```\n", None))  # no name: byte for byte

    def test_an_emphasised_name_line_never_shows(self) -> None:
        for line in ("**thread-name:** Weekly plan", "*thread-name:* Weekly plan", "`thread-name: Weekly plan`",
                     "- thread-name: Weekly plan", "> thread-name: Weekly plan", "**Thread-Name**: Weekly plan",
                     "> **thread-name:** Weekly plan", "**thread-name: Weekly plan**",
                     "__thread-name:__ Weekly plan"):
            self.assertEqual(thread_names.split_name("Done.\n\n" + line + "\n"), ("Done.", "Weekly plan"), line)
            for cut in range(1, len(line)):  # every split point inside the name line
                shown, name = self.run_filter(["Done.\n\n" + line[:cut], line[cut:]])
                self.assertEqual(("".join(shown), name), ("Done.", "Weekly plan"), (line, cut))

    def test_emphasis_and_bullets_without_the_tag_stay(self) -> None:
        text = "**Bold** start\n- a bullet\n> a quote\n*thread safety* matters"
        self.assertEqual(thread_names.split_name(text), (text, None))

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
        # #13159: the page's own Origin, as a browser sends; a POST with no Origin needs the owner token.
        req = urllib.request.Request(self.base + path, data=data,
                                     headers={"Content-Type": "application/json", "Origin": self.base, **(headers or {})})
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

    def test_a_user_message_is_never_parsed_for_a_name(self) -> None:
        d = self.turn("mock-a", "**thread-name:** Not a name")
        self.assertEqual((d["thread"]["name"], d["thread"]["name_source"]),
                         ("**thread-name:** Not a name", "first-message"))

    def test_an_unknown_thread_is_refused(self) -> None:
        status, _ = self.call("/api/assistants/mock-a/chat/turn", {"text": "hi", "thread_id": "thr_" + "0" * 16})
        self.assertEqual(status, 404)
        status, _ = self.call("/api/assistants/mock-a/chat/turn", {"text": "hi", "thread_id": "../../etc"})
        self.assertEqual(status, 404)


class ProjectTests(ChatCase):
    def test_deleting_one_thread_preserves_its_fork_and_survives_restart(self) -> None:
        turn = self.turn("mock-a", "fixture")
        tid = turn["thread"]["id"]
        path = f"/api/assistants/mock-a/threads/{tid}"
        self.assertEqual(self.call(path + "/delete", {})[0], 409)  # its turn is still open
        self.stream("mock-a", turn["turn_id"])
        status, child = self.call("/api/assistants/mock-a/threads", {"parent": tid, "from_turn": turn["turn_id"]})
        self.assertEqual(status, 200)
        self.assertEqual(self.call(path + "/project", {"project": "notes"})[1]["project"], "notes")
        self.assertEqual(self.call(path + "/delete", {}), (200, {"deleted": tid}))
        self.assertEqual(self.call(path + "/delete", {})[0], 404)
        self.restart()
        self.assertNotIn(tid, self.listed())
        self.assertEqual(self.call(path)[0], 404)
        self.assertEqual(self.call("/api/assistants/mock-a/threads/" + child["id"])[1]["turns"][0]["text"], "fixture")

    def test_new_thread_is_unsorted_and_the_default_is_its_first_suggestion(self) -> None:
        # #14797: a configured default is a suggestion, never a link
        self.restart({"mock-a": "Planning"})
        a = self.turn("mock-a", "hello")["thread"]
        b = self.turn("mock-b", "hello")["thread"]
        self.assertEqual((a["project"], a["project_source"]), ("Unsorted", "unsorted"))
        self.assertEqual(a["suggestion"], {"project": "Planning", "source": "assistant-default"})
        self.assertEqual((b["project"], b["project_source"], b["suggestion"]), ("Unsorted", "unsorted", None))

    def test_first_root_file_suggests_the_project(self) -> None:
        # #14797: a document-root file suggests its root and leaves the thread unlinked
        self.restart({"mock-a": "Planning"})
        upload = self.attach("mock-a", "upload.txt")
        d = self.turn("mock-a", "see this", atts=[upload])
        self.assertEqual(d["thread"]["suggestion"]["project"], "Planning")  # an upload has no root
        picked = self.attach("mock-a", "plan.md", root="0")
        d = self.turn("mock-a", "and this", thread=d["thread"]["id"], atts=[picked])
        self.assertEqual((d["thread"]["project"], d["thread"]["project_source"]), ("Unsorted", "unsorted"))
        self.assertEqual(d["thread"]["suggestion"], {"project": "notes", "source": "root"})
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


class SpokenTurnStoreTests(ChatCase):
    """#14811: the thread file keeps the marker."""

    def spoken_turn(self) -> tuple[str, str]:
        status, d = self.call("/api/assistants/mock-a/chat/turn", {"text": "yes", "spoken": True})
        self.assertEqual(status, 200, d)
        return d["thread"]["id"], d["turn_id"]

    def stored(self, tid: str) -> list[dict[str, Any]]:
        status, item = self.call(f"/api/assistants/mock-a/threads/{tid}")
        self.assertEqual(status, 200, item)
        return item["turns"]

    def test_the_thread_file_stores_the_marker(self) -> None:
        tid, _ = self.spoken_turn()
        typed = self.turn("mock-a", "typed", thread=tid)
        path = self.run_dir / "mock-a" / "threads" / f"{tid}.json"
        turns = json.loads(path.read_text())["turns"]
        self.assertIs(turns[0].get("spoken"), True)
        self.assertEqual(turns[1]["turn_id"], typed["turn_id"])
        self.assertNotIn("spoken", turns[1])

    def test_a_finished_spoken_turn_is_not_asked_again_after_a_restart(self) -> None:
        tid, turn_id = self.spoken_turn()
        self.stream("mock-a", turn_id)
        self.restart()
        self.assertIs(self.stored(tid)[0].get("spoken"), True)  # opening the thread re-enters the turn
        with self.assertRaises(urllib.error.HTTPError) as caught:
            self.stream("mock-a", turn_id)
        self.assertEqual(caught.exception.code, 410)
        caught.exception.close()

    def test_a_branch_copy_keeps_the_marker(self) -> None:
        tid, turn_id = self.spoken_turn()
        self.stream("mock-a", turn_id)
        for part in ("message", "reply"):
            with self.subTest(part=part):
                status, child = self.call("/api/assistants/mock-a/threads",
                                          {"parent": tid, "from_turn": turn_id, "from_part": part})
                self.assertEqual(status, 200, child)
                self.assertIs(self.stored(child["id"])[0].get("spoken"), True)


class SaveFailureTests(ChatCase):
    """A turn is kept only once its thread file is written (#12617)."""

    def folder(self) -> Path:
        return self.run_dir / "mock-a" / "threads"

    def read_only(self) -> None:
        self.folder().chmod(0o500)  # the next thread write fails with PermissionError
        self.addCleanup(self.folder().chmod, 0o700)

    def test_a_refused_root_makes_no_thread_and_no_turn(self) -> None:
        long_root = Path(self.tmp.name) / ("n" * (threads.MAX_PROJECT + 1))
        long_root.mkdir()
        self.srv.doc_roots = server.doc_routes.DocRoots([long_root])
        picked = self.attach("mock-a", "plan.md", root="0")
        status, _ = self.call("/api/assistants/mock-a/chat/turn", {"text": "see this", "attachments": [picked]})
        self.assertEqual(status, 400)
        self.assertEqual(self.listed(), {})  # no empty thread left behind
        self.assertEqual(self.srv.assistants.get("mock-a").chat_log(), [])  # no orphan turn
        tid = self.turn("mock-a", "hello")["thread"]["id"]
        status, _ = self.call("/api/assistants/mock-a/chat/turn",
                              {"text": "see this", "attachments": [picked], "thread_id": tid})
        self.assertEqual(status, 400)
        self.assertEqual(self.listed()[tid]["turn_count"], 1)
        self.assertEqual(len(self.srv.assistants.get("mock-a").chat_log()), 1)

    def test_a_failed_write_answers_500_and_keeps_memory_unchanged(self) -> None:
        tid = self.turn("mock-a", "hello")["thread"]["id"]
        self.read_only()
        status, d = self.call("/api/assistants/mock-a/chat/turn", {"text": "again", "thread_id": tid})
        self.assertEqual(status, 500, d)
        self.assertEqual(self.listed()[tid]["turn_count"], 1)
        self.assertEqual(len(self.srv.assistants.get("mock-a").chat_log()), 1)

    def test_a_reply_that_cannot_be_saved_ends_in_a_failure_event(self) -> None:
        d = self.turn("mock-a", "hello")
        (self.folder() / "files" / d["thread"]["id"]).mkdir(parents=True)  # produced files still save
        self.read_only()
        events = self.stream("mock-a", d["turn_id"])
        names = [e[0] for e in events]
        self.assertIn("failure", names)
        self.assertIn("not saved", [e[1] for e in events if e[0] == "failure"][0]["error"])
        self.assertEqual(names[-1], "done")

    def test_store_keeps_memory_when_the_write_fails(self) -> None:
        store = threads.ThreadStore(Path(self.tmp.name) / "unit", "mock-a")
        tid = store.create()["id"]
        store.folder.chmod(0o500)
        self.addCleanup(store.folder.chmod, 0o700)
        with self.assertRaises(threads.ThreadError):
            store.add_turn(tid, "turn_1", "hello", [])
        self.assertEqual((store.get(tid)["turns"], store.summary(tid)["name"]), ([], "New thread"))

    def test_finishing_an_unknown_turn_is_an_error(self) -> None:
        store = threads.ThreadStore(Path(self.tmp.name) / "unit", "mock-a")
        tid = store.create()["id"]
        with self.assertRaises(threads.ThreadError):
            store.finish_turn(tid, "turn_missing", "a reply", None)


class LoadTests(ChatCase):
    """Only a malformed thread file is moved aside; a read error is not a bad file (#12617)."""

    def test_a_read_error_propagates_and_keeps_the_file(self) -> None:
        store = threads.ThreadStore(Path(self.tmp.name) / "unit", "mock-a")
        path = store.folder / (store.create()["id"] + ".json")
        path.chmod(0)
        self.addCleanup(path.chmod, 0o600)
        with self.assertRaises(OSError):
            threads.ThreadStore(store.folder, "mock-a")
        self.assertTrue(path.exists())
        self.assertEqual(list(store.folder.glob("*.bad")), [])

    def test_a_record_missing_a_key_is_moved_aside_and_the_rest_list(self) -> None:
        good = self.turn("mock-a", "hello")["thread"]["id"]
        other = self.turn("mock-a", "again")["thread"]["id"]
        path = self.run_dir / "mock-a" / "threads" / f"{other}.json"
        record = json.loads(path.read_text(encoding="utf-8"))
        del record["updated"]
        path.write_text(json.dumps(record), encoding="utf-8")
        self.restart()
        self.assertEqual(list(self.listed()), [good])
        self.assertTrue(path.with_suffix(".json.bad").exists())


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


ARTICLE = b"# Article\n\nSaved by the ask.\n"


class SavingHandler(test_live.FakeHandler):
    """A fake console ask that saves ``article.md`` for the body's ``thread_id``, as the daemon does."""

    def do_POST(self) -> None:  # noqa: N802
        raw = self.rfile.read(int(self.headers.get("Content-Length", "0")))
        self._record(raw)
        tid = json.loads(raw).get("thread_id")
        files = []
        if tid is not None:
            folder = self.server.assistants_dir / "uat" / "attachments" / tid
            folder.mkdir(parents=True, exist_ok=True)
            (folder / "article.md").write_bytes(ARTICLE)
            files = ["article.md"]
        self._reply(200, {"instance": "uat", "answer": "Saved.", "files": files})


class AskFilesTests(ChatCase):
    """#12832 Dc4: a live ask names its thread, and the files it saved there are the turn's."""

    def setUp(self) -> None:
        self.homes = Path(tempfile.mkdtemp(prefix="ta-homes-"))
        self.addCleanup(shutil.rmtree, self.homes, True)
        self.fake = FakeConsole()
        self.fake.RequestHandlerClass = SavingHandler
        self.fake.assistants_dir = self.homes
        threading.Thread(target=self.fake.serve_forever, daemon=True).start()
        self.addCleanup(self.fake.server_close)
        self.addCleanup(self.fake.shutdown)
        self.backend = console_backend.ConsoleBackend(port=self.fake.server_address[1])
        super().setUp()

    def start(self, defaults: dict[str, str] | None = None) -> None:
        super().start(defaults)
        self.srv.assistants_dir = self.homes

    def fetch(self, url: str) -> tuple[int, bytes]:
        try:
            with urllib.request.urlopen(self.base + url, timeout=10) as r:
                return r.status, r.read()
        except urllib.error.HTTPError as e:
            with e:
                return e.code, e.read()

    def test_the_ask_carries_the_turn_thread_id(self) -> None:
        d = self.turn("uat", "save it")
        self.stream("uat", d["turn_id"])
        sent = json.loads(self.fake.requests[-1]["body"])
        self.assertEqual(sent["thread_id"], d["thread"]["id"])

    def test_the_files_an_ask_saved_join_the_turn(self) -> None:
        d = self.turn("uat", "save it")
        self.stream("uat", d["turn_id"])
        tid = d["thread"]["id"]
        turn = self.call(f"/api/assistants/uat/threads/{tid}")[1]["turns"][0]
        self.assertEqual(turn["files"], [{
            "name": "article.md", "size": len(ARTICLE), "kind": "text",
            "url": f"/api/assistants/uat/threads/{tid}/files/article.md",
            "preview": ARTICLE.decode().rstrip("\n"),
        }])

    def test_a_file_the_ask_saved_is_served_from_its_thread(self) -> None:
        d = self.turn("uat", "hello")
        self.stream("uat", d["turn_id"])
        tid = d["thread"]["id"]
        folder = self.homes / "uat" / "attachments" / tid
        folder.mkdir(parents=True, exist_ok=True)
        (folder / "notes.md").write_bytes(ARTICLE)
        self.assertEqual(self.fetch(f"/api/assistants/uat/threads/{tid}/files/notes.md"), (200, ARTICLE))
        other = "thr_" + "0" * 16  # another thread's folder holds no such file
        self.assertEqual(self.fetch(f"/api/assistants/uat/threads/{other}/files/notes.md")[0], 404)


if __name__ == "__main__":
    unittest.main(verbosity=2)
