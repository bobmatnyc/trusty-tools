"""Root guard and read-only routes for the document picker (#12595).

Why: the picker reads files from the owner's disk, so every path must stay
inside a configured root, including through ``..`` and symlinks, and the
routes must only list and read.
What: builds a real temporary tree with escaping and non-escaping symlinks,
checks ``doc_roots.DocRoots`` directly (``GuardTests``), then the same cases
over HTTP against an in-process server (``RouteTests``; ``LocateTests`` for
the #12832 editor link by absolute path), the ``--doc-root``
flag (``FlagTests``) and the default config's reach (``HomeTests``). Every
test uses temporary directories only; HOME is pointed at a temporary fake
home where a test needs one.
Run: ``python3 -m unittest -v test_doc_roots`` from this directory.
"""

from __future__ import annotations

import http.client
import json
import os
import sys
import tempfile
import threading
import unittest
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path
from typing import Any
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))

import doc_roots  # noqa: E402
import server  # noqa: E402
from test_server import tailnet  # noqa: E402
from workspace import MAX_ATTACHMENT_BYTES  # noqa: E402

server.ChatHandler.log_message = lambda *_args: None  # keep test output to results


def make_tree(base: Path) -> dict[str, Path]:
    """Two roots and an outside dir, with escaping and in-root symlinks."""
    a, b, out = base / "root_a", base / "root_b", base / "outside"
    for d in (a / "notes" / "deep", a / ".hidden_dir", b, out):
        d.mkdir(parents=True)
    (a / "a.md").write_text("alpha")
    (a / "notes" / "b.txt").write_text("bee")
    (a / "notes" / "deep" / "c.txt").write_text("sea")
    (a / ".secret").write_text("dot")
    (a / ".hidden_dir" / "x.txt").write_text("x")
    with (a / "big.bin").open("wb") as fh:
        fh.truncate(MAX_ATTACHMENT_BYTES + 1)
    with (a / "exact.bin").open("wb") as fh:
        fh.truncate(MAX_ATTACHMENT_BYTES)
    (b / "other.txt").write_text("other")
    (out / "secret.txt").write_text("outside secret")
    os.symlink(out / "secret.txt", a / "link_out_file")  # file symlink leaving the root
    os.symlink(out, a / "link_out_dir")  # parent-dir symlink leaving the root
    os.symlink(b, a / "link_b")  # into another configured root: still outside root 0
    os.symlink(a / "notes", a / "link_in")  # stays inside: allowed
    return {"a": a, "b": b, "out": out}


class TreeCase(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory(prefix="ta-docs-")
        self.base = Path(self._tmp.name)
        self.tree = make_tree(self.base)
        self.roots = doc_roots.DocRoots([self.tree["a"], self.tree["b"]])

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def refused(self, status: int, root: str, rel: str) -> doc_roots.DocRootError:
        with self.assertRaises(doc_roots.DocRootError) as cm:
            self.roots.resolve(root, rel)
        self.assertEqual(cm.exception.status, status, (root, rel))
        return cm.exception


class GuardTests(TreeCase):
    def test_describes_several_roots_by_id_and_name_only(self) -> None:
        self.assertEqual(self.roots.describe(), [{"id": "0", "name": "root_a"}, {"id": "1", "name": "root_b"}])

    def test_resolves_inside_paths_to_their_realpath(self) -> None:
        got = self.roots.resolve("0", "notes/deep/c.txt")
        self.assertEqual(got, Path(os.path.realpath(self.tree["a"] / "notes" / "deep" / "c.txt")))
        self.assertEqual(self.roots.resolve("1", "other.txt").read_text(), "other")
        self.assertEqual(self.roots.resolve("0", "link_in/b.txt").read_text(), "bee")

    def test_refuses_dotdot_segments(self) -> None:
        for rel in ("..", "../outside/secret.txt", "notes/../../outside/secret.txt", "notes/.."):
            self.refused(400, "0", rel)

    def test_refuses_absolute_paths(self) -> None:
        inside = str(self.tree["a"] / "a.md")
        for rel in ("/etc/hosts", inside, os.path.realpath(inside)):
            self.refused(400, "0", rel)

    def test_refuses_nul_bytes(self) -> None:
        self.refused(400, "0", "a.md\x00.txt")
        self.refused(400, "0\x00", "a.md")

    def test_refuses_unconfigured_root_ids_and_root_paths(self) -> None:
        for root in ("2", "-1", "x", "", "00", " 0", str(self.tree["a"]), os.path.realpath(self.tree["a"])):
            self.refused(400, root, "a.md")

    def test_refuses_file_symlink_leaving_the_root(self) -> None:
        self.refused(403, "0", "link_out_file")

    def test_refuses_parent_directory_symlink_leaving_the_root(self) -> None:
        self.refused(403, "0", "link_out_dir/secret.txt")
        self.refused(403, "0", "link_out_dir")
        self.refused(403, "0", "link_b/other.txt")  # another root is still outside this one

    def test_refuses_hidden_segments(self) -> None:
        self.refused(403, "0", ".secret")
        self.refused(403, "0", ".hidden_dir/x.txt")

    def test_refusal_messages_name_only_the_relative_path(self) -> None:
        for status, rel in ((403, "link_out_dir/secret.txt"), (400, "../outside/secret.txt"), (403, "link_out_file")):
            msg = str(self.refused(status, "0", rel))
            self.assertNotIn(str(self.base), msg)
            self.assertNotIn(os.path.realpath(self.base), msg)

    def test_lists_a_folder_with_names_kind_and_size_and_no_dotfiles_or_escapes(self) -> None:
        listed = self.roots.listdir("0", "")
        names = [e["name"] for e in listed]
        self.assertEqual(names, ["link_in", "notes", "a.md", "big.bin", "exact.bin"])
        by = {e["name"]: e for e in listed}
        self.assertEqual(by["notes"], {"name": "notes", "dir": True, "size": None})
        self.assertEqual(by["a.md"], {"name": "a.md", "dir": False, "size": 5})
        dated = {e["name"]: e for e in self.roots.listdir("0", dates=True)}
        self.assertEqual(dated.keys(), by.keys())
        self.assertGreater(dated["a.md"]["modified"], 0)
        self.assertNotIn("created", dated["notes"])

    def test_lists_a_nested_folder(self) -> None:
        self.assertEqual(
            self.roots.listdir("0", "notes"),
            [{"name": "deep", "dir": True, "size": None}, {"name": "b.txt", "dir": False, "size": 3}],
        )
        self.assertEqual(self.roots.listdir("0", "notes/deep"), [{"name": "c.txt", "dir": False, "size": 3}])

    def test_read_returns_name_and_bytes_and_keeps_the_5_mb_limit(self) -> None:
        self.assertEqual(self.roots.read("0", "notes/b.txt", MAX_ATTACHMENT_BYTES), ("b.txt", b"bee"))
        name, data = self.roots.read("0", "exact.bin", MAX_ATTACHMENT_BYTES)
        self.assertEqual((name, len(data)), ("exact.bin", MAX_ATTACHMENT_BYTES))
        with self.assertRaises(doc_roots.DocRootError) as cm:
            self.roots.read("0", "big.bin", MAX_ATTACHMENT_BYTES)
        self.assertEqual(cm.exception.status, 413)

    def test_read_refuses_a_folder_and_answers_404_for_a_missing_file(self) -> None:
        for rel, status in (("notes", 400), ("nope.txt", 404)):
            with self.assertRaises(doc_roots.DocRootError) as cm:
                self.roots.read("0", rel, MAX_ATTACHMENT_BYTES)
            self.assertEqual(cm.exception.status, status, rel)

    def test_no_roots_lists_nothing_and_refuses_every_id(self) -> None:
        empty = doc_roots.DocRoots([])
        self.assertEqual(empty.describe(), [])
        with self.assertRaises(doc_roots.DocRootError) as cm:
            empty.resolve("0", "")
        self.assertEqual(cm.exception.status, 400)

    def test_a_root_that_is_not_a_folder_is_a_config_error(self) -> None:
        for bad in (self.base / "missing", self.tree["a"] / "a.md"):
            with self.assertRaises(ValueError):
                doc_roots.DocRoots([bad])


class HiddenLinkTests(unittest.TestCase):
    """A visible symlink to a hidden folder or file is still hidden (#12595)."""

    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory(prefix="ta-docs-hid-")
        self.root = Path(self._tmp.name) / "root"
        (self.root / ".hid").mkdir(parents=True)
        (self.root / ".hid" / "cfg").write_text("hidden config")
        (self.root / "plain.txt").write_text("plain")
        os.symlink(self.root / ".hid", self.root / "vis")
        os.symlink(self.root / ".hid" / "cfg", self.root / "cfg_link")
        self.roots = doc_roots.DocRoots([self.root])
        self.addCleanup(self._tmp.cleanup)

    def status(self, call: Any, *args: Any) -> int:
        with self.assertRaises(doc_roots.DocRootError) as cm:
            call(*args)
        return cm.exception.status

    def test_a_link_to_a_hidden_folder_is_not_listed_or_read(self) -> None:
        self.assertEqual([e["name"] for e in self.roots.listdir("0", "")], ["plain.txt"])
        self.assertEqual(self.status(self.roots.listdir, "0", "vis"), 403)
        self.assertEqual(self.status(self.roots.read, "0", "vis/cfg", MAX_ATTACHMENT_BYTES), 403)
        self.assertEqual(self.status(self.roots.read, "0", "cfg_link", MAX_ATTACHMENT_BYTES), 403)
        self.assertEqual(self.status(self.roots.resolve, "0", "vis/cfg"), 403)


class WalkTests(TreeCase):
    """The open walks the tree by fd, so a resolve() verdict cannot be raced (#12595)."""

    def approve(self, rel: str) -> Any:
        """Patch ``resolve`` to approve ``rel`` unresolved, as a raced check would."""
        unresolved = Path(os.path.realpath(self.tree["a"])) / rel
        return mock.patch.object(self.roots, "resolve", return_value=unresolved)

    def test_a_parent_symlink_out_is_refused_when_resolve_is_bypassed(self) -> None:
        with self.approve("link_out_dir/secret.txt"), self.assertRaises(doc_roots.DocRootError) as cm:
            self.roots.read("0", "link_out_dir/secret.txt", MAX_ATTACHMENT_BYTES)
        self.assertEqual(cm.exception.status, 403)
        self.assertNotIn("outside", str(cm.exception).replace("link_out_dir", ""))
        # an in-root symlink still reads: the walk follows resolve()'s realpath, not the request
        self.assertEqual(self.roots.read("0", "link_in/deep/c.txt", MAX_ATTACHMENT_BYTES), ("c.txt", b"sea"))
        self.assertEqual([e["name"] for e in self.roots.listdir("0", "link_in")], ["deep", "b.txt"])
        with self.approve("link_out_dir"), self.assertRaises(doc_roots.DocRootError) as cm:
            self.roots.listdir("0", "link_out_dir")
        self.assertEqual(cm.exception.status, 403)

    def test_a_parent_swapped_for_a_symlink_after_resolve_is_refused(self) -> None:
        a, out = self.tree["a"], self.tree["out"]
        (out / "b.txt").write_text("outside bee")
        real_resolve = self.roots.resolve

        def racing(root_id: str, rel: str) -> Path:
            got = real_resolve(root_id, rel)
            os.rename(a / "notes", a / "notes_moved")  # the swap lands between check and open
            os.symlink(out, a / "notes")
            return got

        with mock.patch.object(self.roots, "resolve", side_effect=racing), \
                self.assertRaises(doc_roots.DocRootError) as cm:
            self.roots.read("0", "notes/b.txt", MAX_ATTACHMENT_BYTES)
        self.assertEqual(cm.exception.status, 403)


def snapshot(base: Path) -> dict[str, Any]:
    """Every path under ``base`` with its size and mtime, symlinks not followed."""
    out: dict[str, Any] = {}
    for dirpath, dirnames, filenames in os.walk(base):
        for n in dirnames + filenames:
            st = os.lstat(os.path.join(dirpath, n))
            out[os.path.join(dirpath, n)] = (st.st_size, st.st_mtime_ns)
    return out


class ServedTree(TreeCase):
    """The tree served by an in-process server; ``RouteTests`` and ``LocateTests`` share it."""

    def setUp(self) -> None:
        super().setUp()
        self.srv = server.make_server(port=0, delay=0.0)
        self.srv.doc_roots = self.roots
        self.port = self.srv.server_address[1]
        self.base_url = "http://127.0.0.1:%d" % self.port
        threading.Thread(target=self.srv.serve_forever, daemon=True).start()

    def tearDown(self) -> None:
        self.srv.shutdown()
        self.srv.server_close()
        super().tearDown()

    def get(self, path: str, method: str = "GET", data: bytes | None = None) -> tuple[int, bytes]:
        req = urllib.request.Request(self.base_url + path, data=data, method=method)
        try:
            with urllib.request.urlopen(req, timeout=10) as r:
                return r.status, r.read()
        except urllib.error.HTTPError as e:
            with e:
                return e.code, e.read()

    def docs(self, kind: str, root: str, rel: str) -> tuple[int, bytes]:
        return self.get(f"/api/docs/{kind}?" + urllib.parse.urlencode({"root": root, "path": rel}))


class RouteTests(ServedTree):
    def test_roots_route_lists_several_roots_without_paths(self) -> None:
        status, raw = self.get("/api/docs/roots")
        self.assertEqual(status, 200)
        self.assertEqual(json.loads(raw), {"roots": [{"id": "0", "name": "root_a"}, {"id": "1", "name": "root_b"}]})
        self.assertNotIn(os.path.realpath(self.base).encode(), raw)

    def test_list_route_lists_a_nested_folder_in_either_root(self) -> None:
        status, raw = self.docs("list", "0", "notes")
        self.assertEqual(status, 200, raw)
        body = json.loads(raw)
        self.assertEqual((body["root"], body["path"]), ("0", "notes"))
        self.assertEqual([e["name"] for e in body["entries"]], ["deep", "b.txt"])
        status, raw = self.docs("list", "1", "")
        self.assertEqual([e["name"] for e in json.loads(raw)["entries"]], ["other.txt"])

    def test_every_refusal_is_400_or_403_and_discloses_no_absolute_path(self) -> None:
        cases = [
            ("0", "../outside/secret.txt", 400),
            ("0", "notes/../../outside/secret.txt", 400),
            ("0", "/etc/hosts", 400),
            ("0", str(self.tree["a"] / "a.md"), 400),
            ("0", "a.md\x00.txt", 400),
            ("2", "a.md", 400),
            (str(self.tree["a"]), "a.md", 400),
            ("0", "link_out_file", 403),
            ("0", "link_out_dir/secret.txt", 403),
            ("0", "link_b/other.txt", 403),
            ("0", ".secret", 403),
        ]
        for kind in ("list", "read"):
            for root, rel, want in cases:
                status, raw = self.docs(kind, root, rel)
                self.assertEqual(status, want, (kind, root, rel, raw))
                self.assertNotIn(b"outside secret", raw)
                for p in (str(self.base), os.path.realpath(self.base)):
                    if p not in rel and p not in root:
                        self.assertNotIn(p.encode(), raw, (kind, root, rel))

    def test_repeated_or_missing_query_values_are_refused(self) -> None:
        self.assertEqual(self.get("/api/docs/list?root=0&root=1&path=")[0], 400)
        self.assertEqual(self.get("/api/docs/read?path=a.md")[0], 400)

    def test_read_route_answers_the_bytes_and_refuses_over_5_mb(self) -> None:
        self.assertEqual(self.docs("read", "0", "notes/deep/c.txt"), (200, b"sea"))
        self.assertEqual(self.docs("read", "0", "big.bin")[0], 413)

    def test_a_picked_file_attaches_through_the_shared_attach_route(self) -> None:
        status, data = self.docs("read", "0", "a.md")
        self.assertEqual(status, 200)
        req = urllib.request.Request(self.base_url + "/api/chat/attach?name=a.md", data=data, method="POST",
                                     headers={"Origin": self.base_url})  # #13159: the page's Origin
        with urllib.request.urlopen(req, timeout=10) as r:
            att = json.load(r)
        self.assertEqual((att["name"], att["size"]), ("a.md", 5))
        self.assertEqual(self.srv.workspace.attachment_meta([att["id"]]), [att])

    def test_routes_are_read_only(self) -> None:
        before = snapshot(self.base)
        for method in ("POST", "PUT", "DELETE", "PATCH"):
            for kind in ("list", "read", "roots", "write", "move", "delete"):
                status, _ = self.get(f"/api/docs/{kind}?root=0&path=a.md", method, b"x" if method != "DELETE" else None)
                self.assertNotEqual(status, 200, (method, kind))
        for kind in ("write", "move", "delete", "mkdir"):
            self.assertEqual(self.docs(kind, "0", "a.md")[0], 404, kind)
        self.assertEqual(snapshot(self.base), before)

    def raw(self, path: str, headers: dict[str, str]) -> tuple[int, bytes]:
        """GET with exact headers; ``Host`` is sent as given (#12595 rebinding)."""
        conn = http.client.HTTPConnection("127.0.0.1", self.srv.server_address[1], timeout=10)
        try:
            conn.putrequest("GET", path, skip_host=True)
            for k, v in headers.items():
                conn.putheader(k, v)
            conn.endheaders()
            r = conn.getresponse()
            return r.status, r.read()
        finally:
            conn.close()

    def doc_paths(self) -> list[str]:
        return ["/api/docs/roots", "/api/docs/list?root=0&path=", "/api/docs/read?root=0&path=a.md"]

    def test_a_foreign_host_is_refused_on_every_docs_route(self) -> None:
        for path in self.doc_paths():
            for host in ("evil.example.com", f"evil.example.com:{self.port}", tailnet("box"), ""):
                status, raw = self.raw(path, {"Host": host})
                self.assertEqual(status, 403, (path, host, raw))
                self.assertNotIn(b"alpha", raw)
            status, raw = self.raw(path, {})  # no Host header at all
            self.assertEqual(status, 403, (path, raw))

    def test_a_foreign_origin_is_refused_even_with_a_good_host(self) -> None:
        good = f"127.0.0.1:{self.port}"
        for path in self.doc_paths():
            for origin in ("http://evil.example.com", f"http://evil.example.com:{self.port}", "null"):
                status, raw = self.raw(path, {"Host": good, "Origin": origin})
                self.assertEqual(status, 403, (path, origin, raw))
                self.assertNotIn(b"alpha", raw)

    def test_a_loopback_host_without_origin_passes_and_another_port_does_not(self) -> None:
        for host in (f"127.0.0.1:{self.port}", f"localhost:{self.port}", f"LOCALHOST:{self.port}"):
            self.assertEqual(self.raw("/api/docs/read?root=0&path=a.md", {"Host": host}), (200, b"alpha"), host)
        same = {"Host": f"127.0.0.1:{self.port}", "Origin": f"http://127.0.0.1:{self.port}"}
        self.assertEqual(self.raw("/api/docs/read?root=0&path=a.md", same), (200, b"alpha"))
        self.assertEqual(self.raw("/api/docs/read?root=0&path=a.md", {"Host": f"localhost:{self.port + 1}"})[0], 403)

    def test_only_an_allow_origin_tailnet_host_passes(self) -> None:
        self.srv.allow_origins = ("https://" + tailnet("box"),)
        ok = self.raw("/api/docs/read?root=0&path=a.md", {"Host": tailnet("box")})
        self.assertEqual(ok, (200, b"alpha"))
        both = {"Host": tailnet("box"), "Origin": "https://" + tailnet("box")}
        self.assertEqual(self.raw("/api/docs/read?root=0&path=a.md", both), (200, b"alpha"))
        other = self.raw("/api/docs/read?root=0&path=a.md", {"Host": tailnet("other")})
        self.assertEqual(other[0], 403)  # a bare *.ts.net Host is not enough on the docs routes


class LocateTests(ServedTree):
    """#12832: an editor link names a manuscript by its absolute path; the editor opens that file."""

    def test_an_assistant_editor_link_opens_the_named_manuscript(self) -> None:
        draft = self.tree["a"] / "notes" / "Copper Bell + Ferry.md"
        draft.write_text("# The Copper Bell Ferry\n\nThe last ferry carried one copper bell.\n")
        # The link as the assistant writes it: the path, percent-encoded except letters, digits and -._~/.
        link = "/docs?file=" + urllib.parse.quote(os.path.realpath(draft), safe="/-._~")
        file = urllib.parse.parse_qs(urllib.parse.urlsplit(link).query)["file"][0]
        status, raw = self.get("/api/docs/locate?" + urllib.parse.urlencode({"file": file}))
        self.assertEqual(status, 200, raw)
        body = json.loads(raw)
        self.assertEqual(body, {"root": "0", "path": "notes/Copper Bell + Ferry.md"})
        status, raw = self.docs("blocks", body["root"], body["path"])
        self.assertEqual(status, 200, raw)
        self.assertEqual(json.loads(raw)["blocks"][0]["text"], "# The Copper Bell Ferry")

    def test_a_file_titled_unlike_its_name_opens_from_its_editor_link(self) -> None:
        # #12832: the by-title answer links the original file, whose front matter title differs from its name.
        source = self.tree["a"] / "sources" / "zebra-notes.md"
        source.parent.mkdir()
        source.write_text("---\ntitle: Quarterly Ocean Report\n---\n\n# Tide Tables\n\nThe harbour log lists twelve tides.\n")
        link = "/docs?file=" + urllib.parse.quote(os.path.realpath(source), safe="/-._~")
        file = urllib.parse.parse_qs(urllib.parse.urlsplit(link).query)["file"][0]
        status, raw = self.get("/api/docs/locate?" + urllib.parse.urlencode({"file": file}))
        self.assertEqual(status, 200, raw)
        body = json.loads(raw)
        self.assertEqual(body, {"root": "0", "path": "sources/zebra-notes.md"})
        status, raw = self.docs("read", body["root"], body["path"])
        self.assertEqual(status, 200, raw)
        self.assertIn("title: Quarterly Ocean Report", raw.decode())
        self.assertIn("The harbour log lists twelve tides.", raw.decode())
        status, raw = self.docs("blocks", body["root"], body["path"])
        self.assertEqual(status, 200, raw)
        texts = [b["text"] for b in json.loads(raw)["blocks"]]
        self.assertIn("# Tide Tables", texts)

    def test_a_path_outside_every_root_or_hidden_is_refused_without_naming_it(self) -> None:
        a = self.tree["a"]
        cases = [
            (str(self.tree["out"] / "secret.txt"), 404),
            (str(a / "link_out_file"), 404),  # its realpath leaves the root
            (str(a / "missing.md"), 404),
            (str(a), 404),  # the root itself is not a file
            (str(a / ".secret"), 403),
            ("notes/b.txt", 400),  # not absolute
        ]
        for file, want in cases:
            status, raw = self.get("/api/docs/locate?" + urllib.parse.urlencode({"file": file}))
            self.assertEqual(status, want, (file, raw))
            self.assertNotIn(str(self.base).encode(), raw)
            self.assertNotIn(os.path.realpath(self.base).encode(), raw)
        self.assertEqual(self.get("/api/docs/locate")[0], 400)


class NoRootsTests(unittest.TestCase):
    def test_default_server_has_no_roots_and_the_list_route_says_so(self) -> None:
        srv = server.make_server(port=0, delay=0.0)
        threading.Thread(target=srv.serve_forever, daemon=True).start()
        base = "http://127.0.0.1:%d" % srv.server_address[1]
        try:
            with urllib.request.urlopen(base + "/api/docs/roots", timeout=10) as r:
                self.assertEqual(json.load(r), {"roots": []})
            with self.assertRaises(urllib.error.HTTPError) as cm:
                urllib.request.urlopen(base + "/api/docs/list?root=0&path=", timeout=10)
            cm.exception.close()
            self.assertEqual(cm.exception.code, 400)
        finally:
            srv.shutdown()
            srv.server_close()


class FakeHome(unittest.TestCase):
    """HOME points at a temporary home holding Documents and Desktop."""

    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory(prefix="ta-home-")
        self.home = Path(self._tmp.name)
        for d in ("Documents", "Desktop"):
            (self.home / d).mkdir()
            (self.home / d / "private.txt").write_text("private")
        self.run_dir = self.home / "run"
        env = mock.patch.dict(os.environ, {"HOME": str(self.home)})
        env.start()
        self.addCleanup(env.stop)

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def build(self, *argv: str) -> server.ChatServer:
        srv, _pid = server.build(["--port", "0", "--delay", "0", "--run-dir", str(self.run_dir), *argv])
        self.addCleanup(srv.server_close)
        return srv


class FlagTests(FakeHome):
    def test_doc_root_is_repeatable_and_expands_tilde(self) -> None:
        (self.home / "work").mkdir()
        srv = self.build("--doc-root", "~/work", "--doc-root", "~/Documents")
        self.assertEqual(srv.doc_roots.describe(), [{"id": "0", "name": "work"}, {"id": "1", "name": "Documents"}])
        self.assertEqual(srv.doc_roots.read("1", "private.txt", MAX_ATTACHMENT_BYTES), ("private.txt", b"private"))

    def test_no_doc_root_means_no_roots(self) -> None:
        self.assertEqual(self.build().doc_roots.describe(), [])

    def test_a_missing_doc_root_is_refused_at_startup(self) -> None:
        with mock.patch("sys.stderr"), self.assertRaises(SystemExit):
            self.build("--doc-root", "~/no-such-folder")


class HomeTests(FakeHome):
    def test_default_config_never_touches_documents_or_desktop(self) -> None:
        touched: list[str] = []

        def spy(real: Any) -> Any:
            def call(path: Any, *a: Any, **k: Any) -> Any:
                touched.append(os.fsdecode(path) if isinstance(path, (str, bytes, os.PathLike)) else str(path))
                return real(path, *a, **k)
            return call

        patches = [mock.patch.object(os, n, spy(getattr(os, n))) for n in ("scandir", "open", "stat", "listdir", "lstat")]
        for p in patches:
            p.start()
            self.addCleanup(p.stop)
        srv = self.build()
        threading.Thread(target=srv.serve_forever, daemon=True).start()
        self.addCleanup(srv.shutdown)
        base = "http://127.0.0.1:%d" % srv.server_address[1]
        with urllib.request.urlopen(base + "/api/docs/roots", timeout=10) as r:
            self.assertEqual(json.load(r), {"roots": []})
        for path in ("/api/docs/list?root=0&path=", "/api/docs/read?root=0&path=Documents/private.txt",
                     "/api/docs/list?root=0&path=Desktop"):
            with self.assertRaises(urllib.error.HTTPError) as cm:
                urllib.request.urlopen(base + path, timeout=10)
            cm.exception.close()
            self.assertEqual(cm.exception.code, 400, path)
        hit = [p for p in touched if "Documents" in p or "Desktop" in p]
        self.assertEqual(hit, [])


if __name__ == "__main__":
    unittest.main(verbosity=2)
