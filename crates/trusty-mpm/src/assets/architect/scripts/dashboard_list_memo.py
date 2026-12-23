"""dashboard_list_memo.py: the dir-format collection reads behind Store.list_docs (#12717).

Why: GET /api/items read and parsed every item file on every poll; with 1.6k files and other server threads holding the
GIL, one request took seconds (#12717, dashboard views p95 under 2 s). dashboard_store.py sits at the SLOC cap, so the
directory reads live here.
What: plain_docs(store, coll) is the plain read, a fresh parse of every file. ListMemo(store).docs(coll) is the shared
read: a per-file parse cache keyed on each file's (mtime_ns, size, inode), so an unchanged file is not read again. The
returned doc dicts are the cache's own objects; a caller must not mutate them. The whole list is also memoised against
the collection directory's (mtime_ns, inode), so an unchanged poll costs one stat; invalidate() drops the memo,
and the Store calls it on each of its own writes.
Test: tests/test_dashboard_shared_read.py, tests/test_dashboard_items_list_memo.py
"""
import os
import sys
import threading
import time

LIST_SETTLE_NS = 2_000_000_000     # a listing is memoised only when the directory had been quiet this long when the scan began
LIST_MAX_AGE_NS = 30_000_000_000   # and for at most this long, the bound on how stale a hand edit (no directory mtime change) can be


def plain_docs(store, coll):
    """Every document of a dir-format collection, each file read and parsed now (empty when the directory is absent)."""
    cdir = os.path.join(store.root, coll)
    try:
        names = sorted(n for n in os.listdir(cdir) if n.endswith(".json") and not n.startswith("."))
    except FileNotFoundError:
        return []
    out = []
    for n in names:
        found = store._load(os.path.join(cdir, n))
        if found is not None:
            out.append({"id": n[:-5], "version": found[0], "data": found[1]})
    return out


class ListMemo:
    """The shared list reads of one Store. Reads go through store._load, so a file is parsed the same way as a plain read."""

    def __init__(self, store):
        self._store = store
        self._fcache = {}    # coll -> {file name: ((mtime_ns, size, inode), doc or None)}
        self._llock = threading.Lock()   # one directory scan at a time per store (single-flight)
        self._reval = None   # the background scan thread (#12717), one at a time (it holds _llock)
        self._wgen = 0       # bumped by invalidate(): a scan that began before one does not store its list
        self._mlock = threading.Lock()   # makes a scan's check-and-store and invalidate's bump-and-clear mutually exclusive
        self._lcache = {}    # coll -> ((dir mtime_ns, dir inode), doc list, scan start ns, settled)

    def docs(self, coll):
        """plain_docs through the per-file parse cache; a file is read and parsed again only when its
        (mtime_ns, size, inode) moved. The stat comes BEFORE the read, so a write that lands in between leaves an older
        stamp on newer content and costs one re-read, never a stale doc. An atomic write (new inode), an in-place write
        (mtime) and a delete (name gone) all move the stamp.
        The scan stats every file (3 ms idle, 2-7 s when other threads hold the GIL, 1.6k files). So the whole list is
        memoised against the directory's (mtime_ns, inode): every store write is an atomic replace or an unlink in that
        directory, which moves its mtime. The memo is kept only when the directory had been quiet for LIST_SETTLE_NS when the
        scan began (a write inside the same clock tick would otherwise be missed) and is used for at most LIST_MAX_AGE_NS (an
        in-place hand edit does not move the directory mtime; it shows up after at most that long, plus one scan).
        #12717: once a memo exists a request answers from it and never scans: a write by another process, an aged memo and a
        memo taken inside the settle window are re-scanned by one background thread (the list is up to one scan old). The
        store's own writes call invalidate(), so the next request scans and shows them. The docs are shared: read-only."""
        cdir = os.path.join(self._store.root, coll)
        cache = self._fcache.setdefault(coll, {})
        try:
            dst = os.stat(cdir)
        except FileNotFoundError:
            cache.clear()
            self._lcache.pop(coll, None)
            return []
        stamp = (dst.st_mtime_ns, dst.st_ino)
        begin = time.time_ns()
        memo = self._lcache.get(coll)
        if memo is not None:
            # #12717: a memo is always answered from, never waited past. A background scan picks up what changed: another
            # process wrote (stamp differs), the memo is aged (a hand edit moves no directory mtime), or it was taken inside the
            # settle window and that window is over. The store's own writes drop the memo, so they never meet an old list.
            if (memo[0] != stamp or begin - memo[2] >= LIST_MAX_AGE_NS
                    or (not memo[3] and begin - dst.st_mtime_ns > LIST_SETTLE_NS)):
                self._revalidate_soon(coll)
            return list(memo[1])
        # no memo (first call, or this store just wrote): scan here, one scan at a time
        self._llock.acquire()
        try:
            return self._scan(coll, cdir, cache, stamp, dst, background=False)
        finally:
            self._llock.release()

    def _revalidate_soon(self, coll):
        """Start the background re-scan. The claim is a non-blocking acquire of _llock: it fails while any scan runs (that scan
        refreshes the memo), so at most one thread exists and no request waits. The thread releases the lock."""
        if not self._llock.acquire(blocking=False):
            return
        try:
            self._reval = threading.Thread(target=self._revalidate, args=(coll,), name="store-revalidate", daemon=True)
            self._reval.start()
        except BaseException:
            self._llock.release()
            raise

    def _revalidate(self, coll):
        """Runs holding _llock (taken by _revalidate_soon). The old memo stays in place until the new list is complete. The scan
        holds the store's shared read lock, as a request's read does, so it never lists between the files of one batch (#10679)."""
        cdir = os.path.join(self._store.root, coll)
        try:
            with self._store._read_lock():
                dst = os.stat(cdir)
                self._scan(coll, cdir, self._fcache.setdefault(coll, {}), (dst.st_mtime_ns, dst.st_ino), dst, background=True)
        except Exception as e:  # noqa: BLE001 - the old memo survives; log, and retry on a later request
            sys.stderr.write(f"dashboard_list_memo: revalidating {coll} failed: {type(e).__name__}: {e}\n")
        finally:
            self._llock.release()

    def _scan(self, coll, cdir, cache, stamp, dst, background):
        """The scan half of docs(); runs under _llock. Re-checks the memo first: a scan that finished while this thread
        waited has already answered for this directory state. A background scan always stores its result (settled or not);
        one in a request stores it only when settled, so a request that follows an own write inside the settle window keeps
        scanning and sees an in-place edit at once. A scan during which invalidate() ran (_wgen moved) stores nothing."""
        begin = time.time_ns()
        memo = self._lcache.get(coll)
        if memo is not None and memo[3] and memo[0] == stamp and begin - memo[2] < LIST_MAX_AGE_NS:
            return list(memo[1])
        gen = self._wgen
        try:   # the old memo stays until the new list is complete (#12717): a request that arrives mid-scan still answers from it
            with os.scandir(cdir) as it:
                ents = sorted((e for e in it if e.name.endswith(".json") and not e.name.startswith(".")), key=lambda e: e.name)
        except FileNotFoundError:
            cache.clear()
            self._lcache.pop(coll, None)
            return []
        out, seen = [], set()
        for e in ents:
            try:
                st = e.stat()
            except FileNotFoundError:
                continue
            sig = (st.st_mtime_ns, st.st_size, st.st_ino)
            hit = cache.get(e.name)
            if hit is None or hit[0] != sig:
                found = self._store._load(e.path)
                hit = (sig, None if found is None else {"id": e.name[:-5], "version": found[0], "data": found[1]})
                cache[e.name] = hit
            seen.add(e.name)
            if hit[1] is not None:
                out.append(hit[1])
        for n in list(cache):
            if n not in seen:
                cache.pop(n, None)
        settled = begin - dst.st_mtime_ns > LIST_SETTLE_NS
        with self._mlock:   # check and store as one step against invalidate's bump and clear
            if self._wgen == gen and (settled or background):
                self._lcache[coll] = (stamp, list(out), begin, settled)
            elif self._wgen == gen:
                self._lcache.pop(coll, None)
        return out

    def invalidate(self):
        """Drop every memoised list: the next shared read scans. The Store calls it on each of its own writes; a caller that
        wrote through another Store or a child process calls Store.invalidate() so its next request does not answer from
        the old list."""
        with self._mlock:
            self._wgen += 1
            self._lcache.clear()
