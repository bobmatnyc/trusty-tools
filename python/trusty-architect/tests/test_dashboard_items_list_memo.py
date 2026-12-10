"""#12717 criterion 1: an unchanged /api/items poll does not stat every item file.

Why: list_docs(shared=True) ran os.scandir plus one stat per file (1.6k files) on every request; with other threads holding the GIL
one request took 2-7 s.
What: pins that (a) a second unchanged call does no scandir and no file read, (b) a write through this store, a write through a second
store on the same root (the dashboard-db.py path) and a delete each show in the next call, (c) a directory that changed within the
settle window is not memoised, (d) a memo older than LIST_MAX_AGE_NS is rescanned (the bound on a hand edit going unseen).
Calls are counted, never timed. Synthetic data in a temporary directory only.

Carried from the Architect's dashboard store (#12717); the memo lives in dashboard_list_memo.py.
Test: tests/test_dashboard_items_list_memo.py
"""
import os
import sys
import tempfile
import threading
import time
import unittest
from unittest import mock

HERE = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "scripts")   # shipped layout: scripts/ beside tests/
sys.path.insert(0, HERE)
import dashboard_list_memo as dlm  # noqa: E402
import dashboard_store as ds  # noqa: E402


def settle(root, coll="items", secs=10):
    """Age the directory mtime so the next scan may be memoised."""
    old = time.time() - secs
    os.utime(os.path.join(root, coll), (old, old))


class ListMemo(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.root = os.path.join(self._tmp.name, "oq")
        self.store = ds.Store(self.root, fmt="dir")
        for i in range(5):
            self.store.set("items", "T%d" % i, {"status": "open", "title": "t%d" % i})
        settle(self.root)

    def tearDown(self):
        self._tmp.cleanup()

    def ids(self, store=None):
        return [d["id"] for d in (store or self.store).list_docs("items", shared=True)]

    def test_unchanged_second_call_scans_and_reads_nothing(self):
        first = self.ids()   # scans, memoises (directory is settled)
        with mock.patch.object(dlm.os, "scandir", side_effect=AssertionError("scandir on an unchanged list")) as sc, \
                mock.patch.object(self.store, "_load", side_effect=AssertionError("file read on an unchanged list")):
            self.assertEqual(self.ids(), first)
            self.assertEqual(self.ids(), first)
        self.assertEqual(sc.call_count, 0)

    def test_writes_invalidate(self):
        self.ids()
        settle(self.root)
        self.assertEqual(self.ids(), ["T0", "T1", "T2", "T3", "T4"])   # memoised
        self.store.set("items", "T9", {"status": "open", "title": "new"})   # same store: dropped at once
        self.assertIn("T9", self.ids())
        settle(self.root)
        self.ids()   # memoise again
        other = ds.Store(self.root, fmt="dir")   # a second process (dashboard-db.py) writing the same root
        other.update("items", "T1", {"title": "changed"})
        got = {d["id"]: d for d in self.store.list_docs("items", shared=True)}
        self.assertEqual(got["T1"]["data"]["title"], "changed")
        self.assertEqual(got["T1"]["version"], 2)
        settle(self.root)
        self.ids()
        ds.Store(self.root, fmt="dir").delete("items", "T0")
        self.assertNotIn("T0", self.ids())

    def test_recently_changed_directory_is_not_memoised(self):
        self.store.set("items", "T7", {"status": "open"})   # directory mtime is now: inside the settle window
        self.ids()
        with mock.patch.object(dlm.os, "scandir", wraps=os.scandir) as sc:
            self.ids()
        self.assertEqual(sc.call_count, 1)

    def test_memo_expires(self):
        self.ids()
        real = time.time_ns()
        with mock.patch.object(dlm.time, "time_ns", return_value=real + dlm.LIST_MAX_AGE_NS + 1), \
                mock.patch.object(dlm.os, "scandir", wraps=os.scandir) as sc:
            self.ids()
        self.assertEqual(sc.call_count, 1)

    def test_aged_memo_during_a_running_scan_is_served_not_rescanned(self):
        self.ids()   # memoised
        real = time.time_ns()
        self.store._lists._llock.acquire()   # another request is rescanning
        try:
            with mock.patch.object(dlm.time, "time_ns", return_value=real + dlm.LIST_MAX_AGE_NS + 1), \
                    mock.patch.object(dlm.os, "scandir", side_effect=AssertionError("second scan while one is running")):
                self.assertEqual(self.ids(), ["T0", "T1", "T2", "T3", "T4"])
        finally:
            self.store._lists._llock.release()

    def test_concurrent_requests_after_a_change_scan_once(self):
        self.ids()
        ds.Store(self.root, fmt="dir").set("items", "T8", {"status": "open"})   # another process writes
        settle(self.root)
        calls, real = [], os.scandir

        def slow(path):
            calls.append(path)
            time.sleep(0.3)
            return real(path)
        out, bar = [], threading.Barrier(4)

        def worker():
            bar.wait()
            out.append(self.ids())
        with mock.patch.object(dlm.os, "scandir", slow):
            ts = [threading.Thread(target=worker) for _ in range(4)]
            [t.start() for t in ts]
            [t.join() for t in ts]
        self.assertEqual(len(calls), 1)
        self.assertTrue(all("T8" in o for o in out))   # a changed directory is never answered from the old list


if __name__ == "__main__":
    unittest.main()
