"""Long-form Markdown writing: block model, conditional writes and routes (#12602).

Why: the owner writes long documents in TA and keeps them as his own
Markdown files under a ``--doc-root``, so Obsidian sees the same file. An
edit must change one block's bytes and nothing else, a stale edit must not
overwrite another app's change, and a failed save must leave the file whole.
What: ``BlockTests`` checks the split rules and the byte splice;
``StoreTests`` drives ``doc_store.DocStore`` on a temp tree (conflicts, path
escapes, the atomic save, create, undo, the recent list);
``RouteTests`` drives the HTTP routes against an in-process mock server,
one test per acceptance criterion of #12602; ``LiveAskTests`` checks the
console question for a block prompt against a fake console.
Every test uses temporary directories only.
Run: ``python3 -m unittest -v test_longform`` from this directory.
"""

from __future__ import annotations

import hashlib
import http.client
import json
import os
import stat
import sys
import tempfile
import threading
import unittest
from pathlib import Path
from typing import Any, Optional
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))

import console_backend  # noqa: E402
import doc_roots  # noqa: E402
import doc_store  # noqa: E402
import md_blocks  # noqa: E402
import server  # noqa: E402
from test_live import FAKE_ANSWER, FakeConsole  # noqa: E402

server.ChatHandler.log_message = lambda *_args: None

SAMPLE = (
    b"---\n"
    b"title: Plan\n"
    b"\n"
    b"tags: [a]\n"
    b"---\n"
    b"# Title\n"
    b"Intro line one\n"
    b"intro line two\n"
    b"\n"
    b"- item one\n"
    b"\n"
    b"- item two\n"
    b"  continued\n"
    b"\n"
    b"| a | b |\n"
    b"|---|---|\n"
    b"| 1 | 2 |\n"
    b"\n"
    b"```py\n"
    b"x = 1\n"
    b"\n"
    b"y = 2\n"
    b"```\n"
    b"\n"
    b"Last para\n"
)

DOC = b"# Heading\n\nFirst paragraph.\n\n## Part two\n\nSecond paragraph,\nwith two lines.\n\nThird paragraph.\n"


def sha(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


class BlockTests(unittest.TestCase):
    def test_split_keeps_front_matter_lists_tables_and_fences_whole(self) -> None:
        got = [(b.kind, b.start_line, b.end_line) for b in md_blocks.split(SAMPLE)]
        self.assertEqual(got, [
            ("front_matter", 1, 5), ("heading", 6, 6), ("paragraph", 7, 8), ("list", 10, 13),
            ("table", 15, 17), ("code", 19, 23), ("paragraph", 25, 25),
        ])

    def test_each_block_is_its_byte_range_and_hash(self) -> None:
        for b in md_blocks.split(SAMPLE):
            self.assertEqual(SAMPLE[b.start:b.end].decode("utf-8"), b.text)
            self.assertEqual(b.hash, sha(SAMPLE[b.start:b.end]))
            self.assertFalse(b.text.endswith("\n"), "the line ending after a block is not part of it")

    def test_a_heading_is_its_own_block_even_next_to_text(self) -> None:
        blocks = md_blocks.split(b"intro\n## Next\nbody\n")
        self.assertEqual([(b.kind, b.text) for b in blocks], [("paragraph", "intro"), ("heading", "## Next"), ("paragraph", "body")])

    def test_a_list_ends_at_a_blank_line_before_plain_text(self) -> None:
        blocks = md_blocks.split(b"1. one\n2. two\n\nafter\n")
        self.assertEqual([(b.kind, b.text) for b in blocks], [("list", "1. one\n2. two"), ("paragraph", "after")])

    def test_an_unclosed_fence_runs_to_the_end(self) -> None:
        blocks = md_blocks.split(b"text\n\n~~~\na\n\nb\n")
        self.assertEqual([(b.kind, b.start_line, b.end_line) for b in blocks], [("paragraph", 1, 1), ("code", 3, 6)])

    def test_non_utf8_is_refused(self) -> None:
        with self.assertRaises(ValueError):
            md_blocks.split(b"\xff\xfe bad")

    def test_splice_leaves_every_other_byte_crlf_and_missing_final_newline_alone(self) -> None:
        data = b"# A\r\n\r\nfirst para\r\n\r\nsecond para"
        blocks = md_blocks.split(data)
        target = blocks[1]
        out = md_blocks.splice(data, target, "new\ntext\n")
        self.assertEqual(out, b"# A\r\n\r\nnew\r\ntext\r\n\r\nsecond para")
        self.assertEqual(out[:target.start], data[:target.start])
        self.assertEqual(out[-len(data[target.end:]):], data[target.end:])

    def test_splice_keeps_mixed_line_endings_outside_the_block(self) -> None:
        data = b"one\r\n\r\ntwo\n\nthree\r\n"
        blocks = md_blocks.split(data)
        out = md_blocks.splice(data, blocks[1], "TWO")
        self.assertEqual(out, b"one\r\n\r\nTWO\n\nthree\r\n")

    def test_splice_refuses_empty_text(self) -> None:
        with self.assertRaises(ValueError):
            md_blocks.splice(DOC, md_blocks.split(DOC)[0], "  \n")


def make_tree(base: Path) -> dict[str, Path]:
    """One root with a doc and escaping symlinks, plus an app-support dir outside it."""
    root, out, app = base / "root", base / "outside", base / "app"
    for d in (root / "notes", out, app):
        d.mkdir(parents=True)
    (root / "notes" / "plan.md").write_bytes(DOC)
    (root / "notes" / "notes.txt").write_text("not markdown")
    (out / "x.md").write_bytes(b"# outside\n")
    os.symlink(out, root / "link_out_dir")
    os.symlink(out / "x.md", root / "link_out.md")
    return {"root": root, "out": out, "app": app}


def snapshot(base: Path, skip: Optional[Path] = None) -> dict[str, bytes]:
    found: dict[str, bytes] = {}
    for dirpath, _dirs, files in os.walk(base):
        if skip is not None and Path(dirpath).resolve().is_relative_to(skip.resolve()):
            continue
        for f in files:
            p = Path(dirpath) / f
            found[str(p.relative_to(base))] = b"" if p.is_symlink() else p.read_bytes()
    return found


class StoreCase(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory(prefix="ta-longform-")
        self.base = Path(self._tmp.name)
        self.tree = make_tree(self.base)
        self.doc = self.tree["root"] / "notes" / "plan.md"
        self.store = doc_store.DocStore(doc_roots.DocRoots([self.tree["root"]]), self.tree["app"])

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def block(self, loaded: dict[str, Any], index: int) -> dict[str, Any]:
        return loaded["blocks"][index]

    def write(self, index: int, text: str, loaded: Optional[dict[str, Any]] = None) -> dict[str, Any]:
        loaded = loaded or self.store.load("0", "notes/plan.md")
        b = self.block(loaded, index)
        return self.store.write_block("0", "notes/plan.md", file_hash=loaded["file_hash"],
                                      block_hash=b["hash"], index=index, text=text)

    def refused(self, status: int, fn: Any, *args: Any, **kw: Any) -> doc_roots.DocRootError:
        with self.assertRaises(doc_roots.DocRootError) as cm:
            fn(*args, **kw)
        self.assertEqual(cm.exception.status, status, (args, kw, str(cm.exception)))
        return cm.exception


class StoreTests(StoreCase):
    def test_load_lists_blocks_with_hashes_and_the_file_hash(self) -> None:
        got = self.store.load("0", "notes/plan.md")
        self.assertEqual(got["file_hash"], sha(DOC))
        self.assertEqual([b["kind"] for b in got["blocks"]], ["heading", "paragraph", "heading", "paragraph", "paragraph"])
        self.assertEqual(got["blocks"][3]["text"], "Second paragraph,\nwith two lines.")

    def test_a_write_changes_only_that_block_on_disk(self) -> None:
        loaded = self.store.load("0", "notes/plan.md")
        target = md_blocks.split(DOC)[3]
        self.write(3, "Rewritten.", loaded)
        self.assertEqual(self.doc.read_bytes(), DOC[:target.start] + b"Rewritten." + DOC[target.end:])

    def test_a_changed_target_block_is_a_409_with_the_disk_text(self) -> None:
        loaded = self.store.load("0", "notes/plan.md")
        self.doc.write_bytes(DOC.replace(b"Third paragraph.", b"Third, edited in another app."))
        err = self.refused(409, self.write, 4, "mine", loaded)
        self.assertEqual(err.body["disk_block"]["text"], "Third, edited in another app.")
        self.assertEqual(err.body["mine"], "mine")
        self.assertEqual(err.body["doc"]["file_hash"], sha(self.doc.read_bytes()))
        self.assertIn(b"edited in another app", self.doc.read_bytes())

    def test_a_moved_but_unchanged_block_is_spliced_into_the_current_file(self) -> None:
        loaded = self.store.load("0", "notes/plan.md")
        changed = DOC.replace(b"# Heading\n\n", b"# Heading\n\nInserted elsewhere.\n\n")
        self.doc.write_bytes(changed)
        self.write(4, "Third, mine.", loaded)
        self.assertEqual(self.doc.read_bytes(), changed.replace(b"Third paragraph.", b"Third, mine."))

    def test_a_write_keeps_the_file_mode(self) -> None:
        os.chmod(self.doc, 0o600)
        self.write(1, "First, edited.")
        self.assertEqual(stat.S_IMODE(os.stat(self.doc).st_mode), 0o600)

    def test_a_failure_before_replace_leaves_the_original_and_no_temp_file(self) -> None:
        before = sorted(os.listdir(self.doc.parent))
        for name in ("replace", "fsync"):
            with self.subTest(name), mock.patch.object(doc_store.os, name, side_effect=OSError("disk full")):
                self.refused(500, self.write, 1, "never saved")
            self.assertEqual(self.doc.read_bytes(), DOC)
            self.assertEqual(sorted(os.listdir(self.doc.parent)), before)

    def test_a_write_outside_the_root_is_refused_and_nothing_changes(self) -> None:
        outside = snapshot(self.tree["out"])
        for status, rel in ((403, "link_out_dir/x.md"), (403, "link_out.md"), (400, "../outside/x.md"),
                            (400, str(self.tree["out"] / "x.md")), (403, ".hidden.md")):
            self.refused(status, self.store.write_block, "0", rel, file_hash="0" * 64,
                         block_hash="0" * 64, index=0, text="escaped")
        self.assertEqual(snapshot(self.tree["out"]), outside)

    def test_only_markdown_files_are_opened(self) -> None:
        self.refused(400, self.store.load, "0", "notes/notes.txt")

    def test_create_writes_one_stub_and_refuses_to_overwrite(self) -> None:
        got = self.store.create("0", "notes", "draft.md")
        self.assertEqual((got["root"], got["path"]), ("0", "notes/draft.md"))
        self.assertEqual((self.tree["root"] / "notes" / "draft.md").read_bytes(), b"# draft\n")
        self.refused(409, self.store.create, "0", "notes", "draft.md")
        self.refused(409, self.store.create, "0", "notes", "plan.md")
        self.assertEqual(self.doc.read_bytes(), DOC)

    def test_create_refuses_bad_names_and_folders_outside_the_root(self) -> None:
        outside = snapshot(self.tree["out"])
        for status, folder, name in ((400, "notes", "draft.txt"), (400, "notes", "a/b.md"), (400, "notes", "../b.md"),
                                     (403, "notes", ".hidden.md"), (400, "notes", ".md"), (403, "link_out_dir", "x2.md"),
                                     (400, "..", "y.md"), (404, "missing", "z.md")):
            self.refused(status, self.store.create, "0", folder, name)
        self.assertEqual(snapshot(self.tree["out"]), outside)

    def test_undo_restores_the_block_and_its_stack_lives_in_the_app_dir(self) -> None:
        self.write(1, "First, edited.")
        self.assertEqual(sorted(os.listdir(self.doc.parent)), ["notes.txt", "plan.md"], "nothing beside the document")
        self.assertTrue(any(self.tree["app"].rglob("*.json")), "the undo stack is in the app dir")
        self.store.undo("0", "notes/plan.md")
        self.assertEqual(self.doc.read_bytes(), DOC)
        self.refused(409, self.store.undo, "0", "notes/plan.md")  # nothing left to undo

    def test_undo_is_refused_when_the_block_changed_since(self) -> None:
        self.write(1, "First, edited.")
        self.doc.write_bytes(self.doc.read_bytes().replace(b"First, edited.", b"First, changed elsewhere."))
        self.refused(409, self.store.undo, "0", "notes/plan.md")
        self.assertIn(b"changed elsewhere", self.doc.read_bytes())

    def test_append_adds_blocks_at_the_end_and_undo_removes_them(self) -> None:
        loaded = self.store.load("0", "notes/plan.md")
        self.store.append("0", "notes/plan.md", file_hash=loaded["file_hash"], text="New closing para.")
        self.assertEqual(self.doc.read_bytes(), DOC + b"\nNew closing para.\n")
        self.store.undo("0", "notes/plan.md")
        self.assertEqual(self.doc.read_bytes(), DOC)

    def test_recent_keeps_root_id_and_relative_path_only(self) -> None:
        self.store.create("0", "notes", "draft.md")
        self.store.load("0", "notes/plan.md")
        self.assertEqual(self.store.recent(), [{"root": "0", "path": "notes/plan.md"}, {"root": "0", "path": "notes/draft.md"}])
        raw = b"".join(p.read_bytes() for p in self.tree["app"].rglob("recent*.json"))
        self.assertNotIn(str(self.base).encode(), raw)
        self.assertNotIn(os.path.realpath(self.base).encode(), raw)


class RouteCase(unittest.TestCase):
    backend: Optional[console_backend.ConsoleBackend] = None
    allow: Optional[list[str]] = None

    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory(prefix="ta-longform-")
        self.base = Path(self._tmp.name)
        self.tree = make_tree(self.base)
        self.run_dir = self.base / "run"
        self.doc = self.tree["root"] / "notes" / "plan.md"
        self.start()

    def start(self) -> None:
        self.srv = server.make_server(port=0, delay=0.0, run_dir=self.run_dir, backend=self.backend, allow=self.allow)
        self.srv.doc_roots = doc_roots.DocRoots([self.tree["root"]])
        self.port = self.srv.server_address[1]
        threading.Thread(target=self.srv.serve_forever, daemon=True).start()

    def stop(self) -> None:
        self.srv.shutdown()
        self.srv.server_close()

    def tearDown(self) -> None:
        self.stop()
        self._tmp.cleanup()

    def req(self, method: str, path: str, body: Any = None, headers: Optional[dict[str, str]] = None) -> tuple[int, Any]:
        """One request; ``Host`` defaults to this server, ``Origin`` to the page's on a POST."""
        conn = http.client.HTTPConnection("127.0.0.1", self.port, timeout=30)
        page = {"Origin": f"http://127.0.0.1:{self.port}"} if method == "POST" else {}  # #13159: the page's Origin
        hdrs = {"Host": f"127.0.0.1:{self.port}", **page, **(headers or {})}
        data = None if body is None else json.dumps(body).encode("utf-8")
        if data is not None:
            hdrs["Content-Type"] = "application/json"
            hdrs["Content-Length"] = str(len(data))
        try:
            conn.putrequest(method, path, skip_host=True)
            for k, v in hdrs.items():
                conn.putheader(k, v)
            conn.endheaders(data)
            r = conn.getresponse()
            raw = r.read()
        finally:
            conn.close()
        try:
            return r.status, json.loads(raw)
        except ValueError:
            return r.status, raw

    def blocks(self, rel: str = "notes/plan.md") -> dict[str, Any]:
        status, body = self.req("GET", f"/api/docs/blocks?root=0&path={rel}")
        self.assertEqual(status, 200, body)
        return body

    def put_block(self, loaded: dict[str, Any], index: int, text: str) -> tuple[int, Any]:
        b = loaded["blocks"][index]
        return self.req("POST", "/api/docs/block", {"root": "0", "path": loaded["path"], "file_hash": loaded["file_hash"],
                                                    "block_hash": b["hash"], "index": index, "text": text})


class RouteTests(RouteCase):
    def test_ac1_created_document_is_one_file_and_is_listed_after_reopening(self) -> None:
        status, body = self.req("POST", "/api/docs/create", {"root": "0", "folder": "notes", "name": "chapter.md"})
        self.assertEqual(status, 200, body)
        self.assertEqual(sorted(os.listdir(self.doc.parent)), ["chapter.md", "notes.txt", "plan.md"])
        self.assertEqual(self.req("POST", "/api/docs/create", {"root": "0", "folder": "notes", "name": "chapter.md"})[0], 409)
        self.stop()
        self.start()  # TA reopened on the same app dir
        status, body = self.req("GET", "/api/docs/recent")
        self.assertEqual((status, body["recent"][0]), (200, {"root": "0", "path": "notes/chapter.md"}))
        self.assertEqual(self.blocks("notes/chapter.md")["blocks"][0]["text"], "# chapter")

    def test_create_at_a_root_top_level_with_an_empty_or_dot_folder(self) -> None:
        # #12602: the page sends folder "" at a root's top level
        for folder, name in (("", "top.md"), (".", "dot.md"), ("notes", "nested.md")):
            status, body = self.req("POST", "/api/docs/create", {"root": "0", "folder": folder, "name": name})
            self.assertEqual(status, 200, (folder, body))
        root = self.tree["root"]
        self.assertEqual(((root / "top.md").read_bytes(), (root / "dot.md").read_bytes()), (b"# top\n", b"# dot\n"))
        self.assertTrue((root / "notes" / "nested.md").is_file())
        outside = snapshot(self.tree["out"])
        for folder in (str(self.tree["out"]), "/", "..", "notes/../.."):
            status, _ = self.req("POST", "/api/docs/create", {"root": "0", "folder": folder, "name": "esc.md"})
            self.assertEqual(status, 400, folder)
        self.assertEqual(snapshot(self.tree["out"]), outside)

    def test_ac2_a_direct_edit_changes_only_that_block_on_disk(self) -> None:
        loaded = self.blocks()
        target = md_blocks.split(DOC)[3]
        status, body = self.put_block(loaded, 3, "Second, edited directly.")
        self.assertEqual(status, 200, body)
        self.assertEqual(self.doc.read_bytes(), DOC[:target.start] + b"Second, edited directly." + DOC[target.end:])
        self.assertEqual(body["blocks"][3]["text"], "Second, edited directly.")

    def test_ac3_a_block_prompt_rewrites_that_block_only_and_can_be_undone(self) -> None:
        loaded = self.blocks()
        b = loaded["blocks"][1]
        status, reply = self.req("POST", "/api/docs/ask", {"root": "0", "path": "notes/plan.md", "file_hash": loaded["file_hash"],
                                                           "block_hash": b["hash"], "index": 1, "prompt": "make it formal"})
        self.assertEqual(status, 200, reply)
        self.assertEqual(reply["before"], "First paragraph.")
        self.assertNotEqual(reply["after"], reply["before"])
        self.assertEqual(self.doc.read_bytes(), DOC, "a reply is not written until it is accepted")
        status, body = self.put_block(loaded, 1, reply["after"])
        self.assertEqual(status, 200, body)
        target = md_blocks.split(DOC)[1]
        self.assertEqual(self.doc.read_bytes(), DOC[:target.start] + reply["after"].encode() + DOC[target.end:])
        status, body = self.req("POST", "/api/docs/undo", {"root": "0", "path": "notes/plan.md"})
        self.assertEqual(status, 200, body)
        self.assertEqual(self.doc.read_bytes(), DOC)

    def test_ac3_a_document_prompt_appends_new_blocks_at_the_end(self) -> None:
        loaded = self.blocks()
        status, reply = self.req("POST", "/api/docs/ask", {"root": "0", "path": "notes/plan.md", "scope": "document",
                                                           "file_hash": loaded["file_hash"], "prompt": "add a closing line"})
        self.assertEqual((status, reply["before"]), (200, ""), reply)
        status, body = self.req("POST", "/api/docs/append", {"root": "0", "path": "notes/plan.md",
                                                             "file_hash": loaded["file_hash"], "text": reply["after"]})
        self.assertEqual(status, 200, body)
        self.assertTrue(self.doc.read_bytes().startswith(DOC))
        self.assertTrue(self.doc.read_bytes().endswith(reply["after"].encode() + b"\n"))

    def test_ac4_another_apps_edit_shows_on_reload_and_no_copy_is_kept(self) -> None:
        self.blocks()
        self.doc.write_bytes(DOC.replace(b"Third paragraph.", b"Typed in Obsidian."))
        self.assertEqual(self.blocks()["blocks"][4]["text"], "Typed in Obsidian.")
        for rel, data in snapshot(self.base, skip=self.tree["root"]).items():
            self.assertNotIn(b"Obsidian", data, rel)
            self.assertNotIn(b"Second paragraph", data, rel)
        self.assertEqual(sorted(os.listdir(self.doc.parent)), ["notes.txt", "plan.md"])

    def test_a_stale_write_answers_409_with_the_disk_text_and_writes_nothing(self) -> None:
        loaded = self.blocks()
        self.doc.write_bytes(DOC.replace(b"First paragraph.", b"First, from Obsidian."))
        status, body = self.put_block(loaded, 1, "mine")
        self.assertEqual(status, 409, body)
        self.assertEqual((body["disk_block"]["text"], body["mine"]), ("First, from Obsidian.", "mine"))
        self.assertIn(b"First, from Obsidian.", self.doc.read_bytes())

    def test_write_routes_refuse_a_foreign_origin_or_host_and_write_nothing(self) -> None:
        loaded = self.blocks()
        b = loaded["blocks"][1]
        bodies = {
            "/api/docs/block": {"root": "0", "path": "notes/plan.md", "file_hash": loaded["file_hash"],
                                "block_hash": b["hash"], "index": 1, "text": "evil"},
            "/api/docs/append": {"root": "0", "path": "notes/plan.md", "file_hash": loaded["file_hash"], "text": "evil"},
            "/api/docs/create": {"root": "0", "folder": "notes", "name": "evil.md"},
            "/api/docs/undo": {"root": "0", "path": "notes/plan.md"},
            "/api/docs/ask": {"root": "0", "path": "notes/plan.md", "file_hash": loaded["file_hash"],
                              "block_hash": b["hash"], "index": 1, "prompt": "x"},
        }
        before = snapshot(self.base)
        good_host = f"127.0.0.1:{self.port}"
        for path, body in bodies.items():
            for headers in ({"Origin": "http://evil.example.com"}, {"Host": "evil.example.com"},
                            {"Host": f"evil.example.com:{self.port}", "Origin": f"http://127.0.0.1:{self.port}"},
                            {"Host": good_host, "Origin": "null"}):
                status, _ = self.req("POST", path, body, headers)
                self.assertEqual(status, 403, (path, headers))
        self.assertEqual(snapshot(self.base), before)

    def test_write_routes_refuse_a_path_escape(self) -> None:
        before = snapshot(self.tree["out"])
        for rel in ("link_out_dir/x.md", "link_out.md", "../outside/x.md"):
            status, _ = self.req("POST", "/api/docs/block", {"root": "0", "path": rel, "file_hash": "0" * 64,
                                                             "block_hash": "0" * 64, "index": 0, "text": "escaped"})
            self.assertIn(status, (400, 403), rel)
        status, _ = self.req("POST", "/api/docs/create", {"root": "0", "folder": "link_out_dir", "name": "new.md"})
        self.assertEqual(status, 403)
        self.assertEqual(snapshot(self.tree["out"]), before)

    def test_the_docs_page_is_served(self) -> None:
        status, page = self.req("GET", "/docs")
        self.assertEqual(status, 200)
        self.assertIn(b'id="blocks"', page)
        self.assertIn(b"<title>Artifacts (prototype)</title>", page)  # #12453: named after the menu entry
        self.assertIn(b'<h1 class="display">Artifacts</h1>', page)


class LiveAskTests(RouteCase):
    allow = ["writing-assistant", "uat"]

    def setUp(self) -> None:
        self.fake = FakeConsole()
        threading.Thread(target=self.fake.serve_forever, daemon=True).start()
        self.backend = console_backend.ConsoleBackend(port=self.fake.server_address[1])
        super().setUp()

    def tearDown(self) -> None:
        super().tearDown()
        self.fake.shutdown()
        self.fake.server_close()

    def ask(self, **extra: Any) -> tuple[int, Any]:
        loaded = self.blocks()
        b = loaded["blocks"][3]
        return self.req("POST", "/api/docs/ask", {"root": "0", "path": "notes/plan.md", "file_hash": loaded["file_hash"],
                                                  "block_hash": b["hash"], "index": 3, "prompt": "tighten it", **extra})

    def test_a_block_prompt_asks_the_writing_assistant_with_outline_and_neighbours(self) -> None:
        status, reply = self.ask()
        self.assertEqual(status, 200, reply)
        self.assertEqual((reply["assistant"], reply["after"]), ("writing-assistant", FAKE_ANSWER))
        sent = self.fake.requests[-1]
        self.assertEqual(sent["path"], "/api/console/assistants/writing-assistant/ask")
        question = json.loads(sent["body"])["question"]
        for part in ("tighten it", "# Heading", "## Part two", "Second paragraph,\nwith two lines.", "## Part two", "Third paragraph."):
            self.assertIn(part, question)
        self.assertNotIn("First paragraph.", question, "only the neighbouring blocks go as context")
        self.assertEqual(self.doc.read_bytes(), DOC)

    def test_an_assistant_outside_the_allowlist_is_404_with_no_console_request(self) -> None:
        status, _ = self.ask(assistant="other")
        self.assertEqual(status, 404)
        self.assertEqual([r for r in self.fake.requests if r["method"] == "POST"], [])


if __name__ == "__main__":
    unittest.main(verbosity=2)
