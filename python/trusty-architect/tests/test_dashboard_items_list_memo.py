"""#12717 criterion 1: an unchanged /api/items poll does not stat every item file.

Why: list_docs(shared=True) ran os.scandir plus one stat per file (1.6k files) on every request; with other threads holding the GIL
one request took 2-7 s.
What: pins that (a) a second unchanged call does no scandir and no file read, (b) a write through this store, a write through a second
store on the same root (the dashboard-db.py path) and a delete each show in the next call, (c) a directory that changed within the
settle window is not memoised, (d) a memo older than LIST_MAX_AGE_NS is re-scanned by a background thread, never inside the request (#12717), and an in-place hand edit shows once it ran.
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

    def test_aged_memo_is_answered_without_a_scan_and_revalidated_in_the_background(self):
        first = self.ids()   # memoised
        real_ns = time.time_ns()
        main = threading.current_thread()
        scans, real = [], os.scandir

        def spy(path):
            scans.append(threading.current_thread())
            return real(path)
        with mock.patch.object(dlm.time, "time_ns", return_value=real_ns + dlm.LIST_MAX_AGE_NS + 1), \
                mock.patch.object(dlm.os, "scandir", spy), \
                mock.patch.object(self.store, "_load", side_effect=AssertionError("file read in the request")):
            self.assertEqual(self.ids(), first)   # #12717: the request itself neither scans nor stats a file
            self.assertNotIn(main, scans)   # only the main thread's scans count here: the revalidation thread may already be scanning
            self.store._lists._reval.join(5)
        self.assertEqual(len(scans), 1)
        self.assertIsNot(scans[0], main)   # the re-scan ran in the revalidation thread

    def test_hand_edit_without_a_directory_change_shows_after_the_revalidation(self):
        self.ids()
        path = os.path.join(self.root, "items", "T2.json")
        st = os.stat(path)
        with open(path, "w") as f:   # in place: same inode, the directory mtime does not move
            f.write('{"status": "open", "title": "by hand", "version": 5}')
        os.utime(path, ns=(st.st_atime_ns, st.st_mtime_ns + 5_000_000))
        real_ns = time.time_ns()
        with mock.patch.object(dlm.time, "time_ns", return_value=real_ns + dlm.LIST_MAX_AGE_NS + 1):
            self.ids()   # starts the revalidation
            self.store._lists._reval.join(5)
            got = {d["id"]: d for d in self.store.list_docs("items", shared=True)}
        self.assertEqual(got["T2"]["data"]["title"], "by hand")

    def test_request_during_a_running_revalidation_returns_the_memo_without_waiting(self):
        first = self.ids()   # memoised
        aged = time.time_ns() + dlm.LIST_MAX_AGE_NS + 1
        inside, release, calls, real = threading.Event(), threading.Event(), [], os.scandir

        def slow(path):
            calls.append(path)
            inside.set()
            release.wait(5)
            return real(path)
        out = []
        with mock.patch.object(dlm.time, "time_ns", return_value=aged), mock.patch.object(dlm.os, "scandir", slow):
            self.ids()   # aged: starts the background revalidation
            self.assertTrue(inside.wait(5))
            t = threading.Thread(target=lambda: out.append(self.ids()))
            t.start()
            t.join(2)   # the revalidation still holds the lock: a request that waits on it cannot finish in 2 s
            blocked = t.is_alive()
            release.set()
            t.join(5)
            self.store._lists._reval.join(5)
        self.assertFalse(blocked, "the request waited for the running revalidation")
        self.assertEqual(out, [first])
        self.assertEqual(len(calls), 1)   # no second scan

    def test_failed_revalidation_keeps_the_old_memo(self):
        first = self.ids()
        aged = time.time_ns() + dlm.LIST_MAX_AGE_NS + 1
        with mock.patch.object(dlm.time, "time_ns", return_value=aged), \
                mock.patch.object(dlm.os, "scandir", side_effect=OSError("boom")):
            self.ids()
            self.store._lists._reval.join(5)
        self.assertIn("items", self.store._lists._lcache)
        with mock.patch.object(dlm.os, "scandir", side_effect=AssertionError("scan after a failed revalidation")):
            self.assertEqual(self.ids(), first)

    def test_two_aged_requests_start_one_revalidation(self):
        self.ids()
        aged = time.time_ns() + dlm.LIST_MAX_AGE_NS + 1
        release, calls, real = threading.Event(), [], os.scandir

        def slow(path):
            calls.append(path)
            release.wait(5)
            return real(path)
        with mock.patch.object(dlm.time, "time_ns", return_value=aged), mock.patch.object(dlm.os, "scandir", slow):
            bar = threading.Barrier(4)

            def req():
                bar.wait()
                self.ids()
            ts = [threading.Thread(target=req) for _ in range(4)]
            [t.start() for t in ts]
            [t.join(5) for t in ts]
            release.set()
            self.store._lists._reval.join(5)
        self.assertEqual(len(calls), 1)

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
