"""#12717 criterion 1: an unchanged /api/items poll does not stat every item file.

Why: list_docs(shared=True) ran os.scandir plus one stat per file (1.6k files) on every request; with other threads holding the GIL
one request took 2-7 s.
What: pins that (a) a second unchanged call does no scandir and no file read, (b) a write through this store, a write through a second
store on the same root (the dashboard-db.py path) and a delete each show in the next call, (c) a directory that changed within the
settle window is not memoised, (d) a memo older than LIST_MAX_AGE_NS is re-scanned by a background thread, never inside the request (#12717), and an in-place hand edit shows once it ran.
Upstream difference: a scan holds the store's shared read lock (#10679), so a Store write cannot land mid-scan; the two "own write
during a scan" cases use an announced write (file written, then Store.invalidate()), the path a write by another Store or a child
process takes. Upstream has no POST /api/updates/check route, so that handler case is replaced by the Store.invalidate() contract.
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


def announced_write(store, doc_id):
    """A write outside the store's lock, then Store.invalidate(): what a server does after a child process writes (#12717)."""
    with open(os.path.join(store.root, "items", doc_id + ".json"), "w") as f:
        f.write('{"status": "open", "version": 1}')
    store.invalidate()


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

    def after_scan(self):
        """The list once the background scan the last request started has finished (the join waits for it; it never races)."""
        t = self.store._lists._reval
        if t is not None:
            t.join(5)
        return self.ids()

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
        self.ids()   # #12717: this request answers from the memo and starts the background scan
        self.after_scan()
        got = {d["id"]: d for d in self.store.list_docs("items", shared=True)}
        self.assertEqual(got["T1"]["data"]["title"], "changed")
        self.assertEqual(got["T1"]["version"], 2)
        settle(self.root)
        self.ids()
        ds.Store(self.root, fmt="dir").delete("items", "T0")
        self.ids()
        self.assertNotIn("T0", self.after_scan())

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

    def test_concurrent_requests_after_a_foreign_write_serve_the_old_list_and_scan_once(self):
        old = self.ids()
        ds.Store(self.root, fmt="dir").set("items", "T8", {"status": "open"})   # another process writes
        settle(self.root)
        calls, real, release = [], os.scandir, threading.Event()

        def slow(path):
            calls.append(threading.current_thread())
            release.wait(5)
            return real(path)
        out, bar = [], threading.Barrier(4)

        def worker():
            bar.wait()
            out.append(self.ids())
        with mock.patch.object(dlm.os, "scandir", slow):
            ts = [threading.Thread(target=worker) for _ in range(4)]
            [t.start() for t in ts]
            [t.join(5) for t in ts]   # all four return while the scan is still held: none waits for it
            self.assertEqual(len(out), 4)
            release.set()
            self.store._lists._reval.join(5)
        self.assertEqual(out, [old] * 4)   # #12717: the previous list, not a wait
        self.assertEqual(len(calls), 1)    # one background scan
        self.assertIn("T8", self.ids())

    def test_foreign_write_is_answered_from_the_memo_with_no_scan_in_the_request(self):
        old = self.ids()
        main = threading.current_thread()
        ds.Store(self.root, fmt="dir").set("items", "T6", {"status": "open"})
        settle(self.root)
        scans, real = [], os.scandir

        def spy(path):
            scans.append(threading.current_thread())
            return real(path)
        with mock.patch.object(dlm.os, "scandir", spy):
            self.assertEqual(self.ids(), old)
            self.assertNotIn(main, scans)   # the request did not scan
            self.store._lists._reval.join(5)
        self.assertEqual(len(scans), 1)
        self.assertIn("T6", self.ids())

    def test_own_write_shows_on_the_next_request_even_with_a_background_scan_in_flight(self):
        self.ids()
        ds.Store(self.root, fmt="dir").set("items", "T6", {"status": "open"})   # a foreign write starts a background scan on the next request
        settle(self.root)
        inside, release, real = threading.Event(), threading.Event(), os.scandir

        class Held:   # lists the directory NOW, hands it over only when released: the list it builds predates the own write below
            def __init__(self, path):
                self.ents = list(real(path))
                inside.set()
                release.wait(5)

            def __enter__(self):
                return iter(self.ents)

            def __exit__(self, *a):
                return False
        with mock.patch.object(dlm.os, "scandir", Held):
            self.ids()
            self.assertTrue(inside.wait(5))
            announced_write(self.store, "T7")   # an announced write, while that scan is held
            release.set()
            self.store._lists._reval.join(5)
        self.assertIn("T7", self.ids())   # the scan that began before the write must not leave a list without it

    def test_own_write_between_the_scan_check_and_its_store_is_not_overwritten(self):
        self.ids()
        ds.Store(self.root, fmt="dir").set("items", "T6", {"status": "open"})   # a foreign write: the next request starts a background scan
        settle(self.root)
        at_store, go, cleared = threading.Event(), threading.Event(), threading.Event()

        class Gated(dict):   # pauses the scan exactly when it stores its list, and reports when the write's clear ran
            armed = True

            def __setitem__(self, k, v):
                if Gated.armed:
                    Gated.armed = False
                    at_store.set()
                    go.wait(5)
                dict.__setitem__(self, k, v)

            def clear(self):
                dict.clear(self)
                cleared.set()
        self.store._lists._lcache = Gated(self.store._lists._lcache)
        self.ids()   # starts the scan; its listing predates the own write below
        self.assertTrue(at_store.wait(5))
        w = threading.Thread(target=lambda: announced_write(self.store, "T7"))
        w.start()
        cleared.wait(1)   # without the mutex the write clears now; with it the write waits for the scan's store (the bound is the only wait)
        go.set()
        w.join(5)
        self.store._lists._reval.join(5)
        self.assertIn("T7", self.ids())   # a scan list that predates the write must not be the memo after the write

    def test_failed_background_scan_keeps_the_old_list_and_logs(self):
        import io
        from contextlib import redirect_stderr
        old = self.ids()
        ds.Store(self.root, fmt="dir").set("items", "T6", {"status": "open"})
        buf = io.StringIO()
        with mock.patch.object(dlm.os, "scandir", side_effect=OSError("boom")), redirect_stderr(buf):
            self.assertEqual(self.ids(), old)
            self.store._lists._reval.join(5)
            self.assertEqual(self.ids(), old)   # still the old list, no synchronous scan to fail
            self.store._lists._reval.join(5)           # the thread that second request started, before the patch ends
        self.assertIn("boom", buf.getvalue())


class InvalidateAfterAnotherStoreWrites(unittest.TestCase):
    """A write through a second Store (dashboard_updates.ingest's path), then Store.invalidate(): the very next list shows it (#12717)."""

    def test_the_next_list_after_invalidate_has_the_write_with_no_background_scan(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = os.path.join(tmp.name, "oq")
        store = ds.Store(root, fmt="dir")
        store.set("items", "Ta8", {"kind": "task", "status": "open", "title": "t"}, if_version=0)
        settle(root)
        self.assertNotIn("updates", store.list_docs("items", shared=True)[0]["data"])   # memoised: the directory is settled
        ds.Store(root, fmt="dir", actor="poller").update("items", "Ta8", {"updates": [{"text": "progress made"}]})
        settle(root)   # the stamp moved but looks settled; without invalidate the next list answers from the memo
        store.invalidate()
        self.assertEqual(len(store.list_docs("items", shared=True)[0]["data"]["updates"]), 1)
        self.assertIsNone(store._lists._reval)   # answered by a scan in the request, no background scan started


if __name__ == "__main__":
    unittest.main()
