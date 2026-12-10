"""Store.list_docs(shared=True), the items list route and the GIL switch interval (#12717, carried from the Architect's dashboard store).

Why: GET /api/items read and parsed every item file on every poll. The cache is keyed on each file's (mtime_ns, size, inode),
so every write path (atomic rename, in-place write, create, delete) must show on the next read.
What: the shared read equals the plain read; each write path shows; an unchanged file is not parsed again; a plain read
never hands out the shared objects; the route serves writes on the next GET; the switch interval only shortens.
Upstream has no ETag on /api/items, so the source's "a 304 builds no body" case is not carried.
Test: tests/test_dashboard_shared_read.py
"""
import importlib.util
import json
import os
import sys
import tempfile
import threading
import unittest
import urllib.request
from unittest import mock

HERE = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "scripts")   # shipped layout: scripts/ beside tests/
sys.path.insert(0, HERE)
import dashboard_store as ds  # noqa: E402

spec = importlib.util.spec_from_file_location("dashboard_serve_shared_read", os.path.join(HERE, "dashboard-serve.py"))
serve = importlib.util.module_from_spec(spec)
spec.loader.exec_module(serve)


def versions(store, coll="items"):
    return {d["id"]: (d["version"], d["data"].get("title")) for d in store.list_docs(coll, shared=True)}


class TestSharedRead(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        self.store = ds.Store(os.path.join(self._tmp.name, "oq"), fmt="dir")
        for i in range(3):
            self.store.set("items", f"D0{i}", {"title": f"t{i}"})

    def path(self, doc_id):
        return os.path.join(self.store.root, "items", doc_id + ".json")

    def test_shared_read_equals_the_plain_read(self):
        self.assertEqual(self.store.list_docs("items", shared=True), self.store.list_docs("items"))

    def test_every_write_path_shows_on_the_next_shared_read(self):
        self.assertEqual(versions(self.store)["D00"], (1, "t0"))
        self.store.update("items", "D00", {"title": "atomic"})            # the store's own write: rename, new inode
        self.assertEqual(versions(self.store)["D00"], (2, "atomic"))
        with open(self.path("D01"), "w") as f:                            # a foreign in-place write of the same size: only mtime moves
            json.dump({"version": 7, "title": "t9"}, f)
        st = os.stat(self.path("D01"))
        os.utime(self.path("D01"), ns=(st.st_atime_ns, st.st_mtime_ns + 1_000_000))
        self.assertEqual(versions(self.store)["D01"], (7, "t9"))
        self.store.set("items", "D09", {"title": "new"})                  # a created file
        self.assertEqual(versions(self.store)["D09"], (1, "new"))
        self.store.delete("items", "D02")                                 # a deleted file
        self.assertNotIn("D02", versions(self.store))
        self.assertEqual(sorted(versions(self.store)), ["D00", "D01", "D09"])

    def test_an_unchanged_file_is_not_parsed_again(self):
        versions(self.store)
        real = self.store._load
        with mock.patch.object(self.store, "_load", side_effect=real) as load:
            versions(self.store)
            self.assertEqual(load.call_count, 0)
        self.store.update("items", "D01", {"title": "x"})
        with mock.patch.object(self.store, "_load", side_effect=real) as load:
            versions(self.store)
            self.assertEqual(load.call_count, 1)   # only the written file

    def test_a_plain_read_never_returns_the_shared_objects(self):
        shared = self.store.list_docs("items", shared=True)
        plain = self.store.list_docs("items")
        plain[0]["data"]["title"] = "mutated by a caller"
        self.assertEqual(shared[0]["data"]["title"], "t0")
        self.assertIsNot(plain[0], shared[0])

    def test_a_missing_collection_is_empty_and_an_unreadable_file_still_raises(self):
        self.assertEqual(self.store.list_docs("nothing", shared=True), [])
        with open(self.path("D01"), "w") as f:
            f.write("{not json")
        with self.assertRaises(ds.StoreError):
            self.store.list_docs("items", shared=True)


class TestItemsRoute(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        self.store = ds.Store(os.path.join(self._tmp.name, "oq"), fmt="dir")
        page = os.path.join(self._tmp.name, "index.html")
        with open(page, "w") as f:
            f.write("<html><body></body></html>")
        self.store.set("items", "D01", {"status": "open", "kind": "decision", "title": "Q"})
        self.srv = serve.DashboardServer(0, self.store, page)
        self.port = self.srv.server_address[1]
        threading.Thread(target=self.srv.serve_forever, daemon=True).start()
        self.addCleanup(self.srv.server_close)
        self.addCleanup(self.srv.shutdown)

    def docs(self, path="/api/items"):
        with urllib.request.urlopen(f"http://127.0.0.1:{self.port}{path}", timeout=5) as r:
            return json.loads(r.read())["docs"]

    def test_the_route_reads_shared_and_each_write_shows_on_the_next_get(self):
        with mock.patch.object(self.store, "list_docs", wraps=self.store.list_docs) as ld:
            self.assertEqual([d["id"] for d in self.docs()], ["D01"])
        self.assertTrue(ld.call_args.kwargs.get("shared"))
        self.store.update("items", "D01", {"title": "changed"})
        self.assertEqual(self.docs()[0]["data"]["title"], "changed")
        self.store.set("items", "D02", {"status": "open", "kind": "decision", "title": "second"})
        self.assertEqual(sorted(d["id"] for d in self.docs()), ["D01", "D02"])
        self.store.update("items", "D01", {"status": "done"})
        self.assertEqual([d["id"] for d in self.docs("/api/items?status=open")], ["D02"])


class TestGilSwitch(unittest.TestCase):
    def test_the_switch_interval_is_shortened_and_never_lengthened(self):
        old = sys.getswitchinterval()
        self.addCleanup(sys.setswitchinterval, old)
        sys.setswitchinterval(0.005)
        serve.shorten_gil_switch()
        self.assertAlmostEqual(sys.getswitchinterval(), serve.GIL_SWITCH_S, places=6)
        sys.setswitchinterval(0.0002)
        serve.shorten_gil_switch()
        self.assertAlmostEqual(sys.getswitchinterval(), 0.0002, places=6)


if __name__ == "__main__":
    unittest.main()
