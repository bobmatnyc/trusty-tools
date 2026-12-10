"""dashboard_list_memo.py: the dir-format collection reads behind Store.list_docs (#12717).

Why: GET /api/items read and parsed every item file on every poll; with 1.6k files and other server threads holding the
GIL, one request took seconds (#12717, dashboard views p95 under 2 s). dashboard_store.py sits at the SLOC cap, so the
directory reads live here.
What: plain_docs(store, coll) is the plain read, a fresh parse of every file. ListMemo(store).docs(coll) is the shared
read: a per-file parse cache keyed on each file's (mtime_ns, size, inode), so an unchanged file is not read again. The
returned doc dicts are the cache's own objects; a caller must not mutate them.
Test: tests/test_dashboard_shared_read.py
"""
import os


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

    def docs(self, coll):
        """plain_docs through the per-file parse cache; a file is read and parsed again only when its
        (mtime_ns, size, inode) moved. The stat comes BEFORE the read, so a write that lands in between leaves an older
        stamp on newer content and costs one re-read, never a stale doc. An atomic write (new inode), an in-place write
        (mtime) and a delete (name gone) all move the stamp. The docs are shared between callers: read-only."""
        cdir = os.path.join(self._store.root, coll)
        cache = self._fcache.setdefault(coll, {})
        try:
            with os.scandir(cdir) as it:
                ents = sorted((e for e in it if e.name.endswith(".json") and not e.name.startswith(".")), key=lambda e: e.name)
        except FileNotFoundError:
            cache.clear()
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
        return out
