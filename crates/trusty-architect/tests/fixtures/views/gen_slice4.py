"""Slice 4 of the view goldens (#12299): brief_views.py and dashboard_media.py.

Run by gen.py (exec'd into its namespace after gen_slice3.py, so it uses gen.py's NOW, sj and CALLS). The frozen
modules are imported inside the calls only, so the earlier goldens' `source` records stay as they were.

Every call takes `projects` as [name, root] pairs and `archive` as the briefs archive root, set through
ARCHITECT_BRIEFS_ARCHIVE for the call (brief_views.archive_root reads nothing else when it is set). The deny rule
passed as `denied` is DENIED below; the Rust test spells the same rule.

briefs (`call.kind`): `parse` runs parse_brief on each of `paths` with a cleared cache, each answer `{"ok": ...}`
or `{"raised": "<Class>: <message>"}`; `mark` runs mark_for_owner_and_replaced(rows, read_registry(registry)) and,
when `items` is given, mark_for_you(rows, items, pinned) and answers the rows; `roots` answers project_roots for
each [project, rel] of `queries`; `archived` answers archived_files sorted (its order is the directory's).
media: `resolve` answers resolve_media for each [project, segs, md]; `list` answers media_rows(None, ...);
`store` runs `op` (`rows`: media_rows, `brief_rows`, `archive`: archive_media with _stamp fixed) against a dir
store at $ROOT/oq with a fixed clock (`no_store` passes None), and answers `{result, docs, tree}`: the op's answer
(or `{"raised": ...}`), the media documents after it, and every file path under the root (dot names left out).
No real home, archive root, store or clock is touched.
"""
import copy

STAMP_ISO = "2025-12-02T18:26:40Z"   # the store clock: time.strftime of int(NOW)
STAMP = "20251202T182640Z"           # dashboard_media._stamp, fixed
OLD = 1764000000                     # a fixed mtime: 2025-11-24


def DENIED(segs, name):
    return any(x.startswith(".") or x in ("node_modules", "target") for x in segs) or "secret" in name.lower()


def _proj4(c):
    return dict((k, v) for k, v in c["projects"])


def _arch4(c, f):
    old = os.environ.get("ARCHITECT_BRIEFS_ARCHIVE")
    os.environ["ARCHITECT_BRIEFS_ARCHIVE"] = c["archive"]
    try:
        return f()
    finally:
        if old is None:
            os.environ.pop("ARCHITECT_BRIEFS_ARCHIVE", None)
        else:
            os.environ["ARCHITECT_BRIEFS_ARCHIVE"] = old


def _caught4(f):
    try:
        return {"ok": f()}
    except Exception as e:  # noqa: BLE001 - recorded as the answer
        return {"raised": f"{type(e).__name__}: {e}"}


def call_briefs(c, root):
    bv = importlib.import_module("brief_views")
    bi = importlib.import_module("brief_ids")
    bv._PARSED.clear()
    k = c["kind"]
    if k == "parse":
        return [_caught4(lambda p=p: bv.parse_brief(p)) for p in c["paths"]]
    if k == "mark":
        rows = copy.deepcopy(c["rows"])
        bv.mark_for_owner_and_replaced(rows, bi.read_registry(c["registry"]))
        if "items" in c:
            bv.mark_for_you(rows, c["items"], {tuple(p) for p in c["pinned"]})
        return rows
    if k == "roots":
        return _arch4(c, lambda: [bv.project_roots(_proj4(c), p, tuple(rel)) for p, rel in c["queries"]])
    return _arch4(c, lambda: sorted(bv.archived_files(_proj4(c))))


def _tree4(root):
    out = []
    for dirpath, dirs, files in os.walk(root):
        dirs[:] = [d for d in dirs if not d.startswith(".")]
        out += [os.path.relpath(os.path.join(dirpath, n), root) for n in files if not n.startswith(".")]
    return sorted(out)


def call_media(c, root):
    dm = importlib.import_module("dashboard_media")
    k = c["kind"]
    if k == "resolve":
        return _arch4(c, lambda: [dm.resolve_media(_proj4(c), p, segs, DENIED, md=md) for p, segs, md in c["queries"]])
    if k == "list":
        return _arch4(c, lambda: dm.media_rows(None, _proj4(c), set(c["types"]), DENIED, c["briefs"]))
    ds_ = importlib.import_module("dashboard_store")
    store = None if c.get("no_store") else ds_.Store(os.path.join(root, "oq"), fmt="dir", actor="views-test",
                                                     schema_mode="off", clock=lambda: STAMP_ISO)
    dm._stamp = lambda: STAMP
    op = c["op"]

    def run():
        if op == "rows":
            return dm.media_rows(store, _proj4(c), set(c["types"]), DENIED, c["briefs"])
        if op == "brief_rows":
            return dm.brief_rows(store, _proj4(c), copy.deepcopy(c["briefs"]), DENIED)
        return dm.archive_media(store, _proj4(c), c["id"], DENIED)

    res = _caught4(lambda: _arch4(c, run))
    docs = store.list_docs("media") if store is not None else []
    return {"result": res.get("ok", res), "docs": docs, "tree": _tree4(root)}


CALLS["briefs"] = call_briefs
CALLS["media"] = call_media


def F(text, mtime=OLD):
    """A file with a fixed mtime."""
    return {"repeat": text, "count": 1, "mtime": mtime}


ARCH = "$ROOT/arch"
ARCHIVE = "$ROOT/archive"

# ---------------------------------------------------------------- briefs: parse

PARSE_FILES = {
    "b/plain.md": "# Plain title\n\nsome words here\n",
    "b/front.md": ("---\ntitle: x\n---\n<!-- brief-id: MB0a1f -->\n<!-- for-owner -->\n"
                   "<!-- replaces: MB0001, B0002 MB0003 -->\n# MB0a1f: Fronted title  \n\nBody text with words.\n"),
    "b/h1id.md": "# B00ff:   Id in heading\nwords\n",
    "b/blank-h1.md": "#\n\n  Next line title  \t\nmore\n",
    "b/noh1.md": "no heading here\n## sub\n#nospace\n",
    "b/crlf.md": "# CRLF title\r\nline two\rline three\r\n<!-- for-owner -->\r\n",
    "b/late-marks.md": "".join("filler %d\n" % i for i in range(8)) + "<!-- for-owner -->\n<!-- replaces: MB0009 -->\n",
    "b/bad-utf8.md": {"hex": "2320436166c30a776f72647320f09f9841edb080420ac3"},
    "b/unicode-ws.md": "# Em space title　\none two three\n",
    "b/eof-space.md": "#  ",
    "b/open-front.md": "---\nno close\n# Title after an open front\n",
    "b/replaces-mixed.md": "<!-- replaces: xB0001 MB00ff -->\n<!--replaces:-->\n<!-- replaces: MB0002 --> trailing\n"
                           "<!-- for-owner --> x\n<!--  REPLACES: MB0004 -->\n",
    "b/marker-only.md": "<!-- brief-id: B1234 -->\nno heading\n",
    # #12294: base-34 brief ids (MB000g is one past MBffff) and an MR request id, at the 2b2096bf06 freeze.
    "b/base34.md": ("<!-- brief-id: MB000g -->\n<!-- replaces: MB00ff, MB000h MR0001 xMB000j MBzzzz MB00lo -->\n"
                    "# MB000g: Base 34 title\nwords\n"),
    "b/request.md": "# MR000z: A request\nwords\n",
    "b/empty.md": "",
    "b/dir.md": {"dir": True},
    "b/locked.md": {"repeat": "# x\n", "count": 1, "mode": 0},
}
PARSE_PATHS = ["$ROOT/b/" + n for n in ["plain.md", "front.md", "h1id.md", "blank-h1.md", "noh1.md", "crlf.md",
                                        "late-marks.md", "bad-utf8.md", "unicode-ws.md", "eof-space.md",
                                        "open-front.md", "replaces-mixed.md", "marker-only.md", "empty.md",
                                        "missing.md", "dir.md", "locked.md", "base34.md", "request.md"]]

# ---------------------------------------------------------------- briefs: mark


def row(path, mtime, brief_id=None, title="T", replaces=(), for_owner=False, project="architect", **kw):
    return dict({"project": project, "path": path, "title": title, "brief_id": brief_id, "date": "2025-12-01",
                 "size": 10, "words": 2, "mtime": mtime, "for_owner": for_owner, "replaces": list(replaces)}, **kw)


ROWS = [
    row("notes/briefs/new.md", 300, "MB0010", "Newest", ["MB0011"]),
    row("notes/briefs/old.md", 200, "MB0011", "Old"),
    row("notes/briefs/mid.md", 250, "MB0012", "Mid", ["MB0011", "MB0fff"]),
    row("notes/briefs/c1.md", 100, "MB0020", "Cycle one", ["MB0021"]),
    row("notes/briefs/c2.md", 90, "MB0021", "Cycle two", ["MB0020"]),
    row("notes/briefs/noid.md", 400, None, "No id", ["MB0010"]),
    row("notes/briefs/self.md", 80, "MB0030", "Self", ["MB0030"]),
    row("notes/briefs/2025-12-01-morning-brief.md", 70),
    row("notes/briefs/reg.md", 60, "MB0040", "Registry", ["MB0041"]),
    row("notes/briefs/reg2.md", 50, "MB0041", "Registry two"),
    row("notes/briefs/dict.md", 40, "MB0042", "Dict replaces"),
    row("local/briefs/owner.md", 30, "B0050", "Owner flag yes-string"),
    row("notes/briefs/sub/linked.md", 20, None, "Linked by path"),
    row("notes/briefs/pinned.md", 10, None, "Pinned", project="beta"),
    row("notes/briefs/tie-b.md", 5, "MB0060", "Tie b", ["MB0061"]),
    row("notes/briefs/tie-a.md", 5, "MB0062", "Tie a", ["MB0061"]),
    row("notes/briefs/tie-old.md", 1, "MB0061", "Tie old"),
]
REGISTRY = "\n".join(json.dumps(r) for r in [
    {"id": "MB0040", "for_owner": True, "replaces": "MB0041"},
    {"id": "B0050", "for_owner": "yes"},
    {"id": 7},
    {"path": "x"},
    {"id": "MB0042", "replaces": {"MB0012": 1}},
    {"id": "MB0011", "replaces": ["MB0012 junk", 5, None]},
    {"id": "not-an-id", "for_owner": True},
]) + "\n\n"
ITEMS = [{"title": "see MB0011 and briefs/2025-11-30-plan.md.", "n": 3},
         {"detail": "ref notes/briefs/sub/linked.md: done", "list": ["B0050"]},
         {"title": "café MB0042x and (MB0021)"}]
MARK_CALL = {"kind": "mark", "rows": ROWS, "registry": "$ROOT/reg.jsonl"}
B34_ROWS = [
    row("notes/briefs/next.md", 50, "MB000h", "Next", ["MB000g"]),
    row("notes/briefs/first.md", 40, "MB000g", "First base 34"),
    row("notes/briefs/hex.md", 30, "MB0010", "Hex sixteen"),
    row("notes/briefs/ask.md", 20, "MR0010", "Request"),
    row("notes/briefs/old.md", 10, "B0011", "Legacy"),
]
B34_REGISTRY = "\n".join(json.dumps(r) for r in [
    {"id": "MB000g", "for_owner": True, "replaces": "MB0010 MR0010"},
    {"id": "MR0010", "for_owner": True},
    {"id": "MBffff"},
]) + "\n"
B34_ITEMS = [{"title": "see MB000h and MR0010"}, {"title": "xMB0011 B0011"}]
BRIEFS = [
    {"name": "parse-variants", "files": PARSE_FILES, "call": {"kind": "parse", "paths": PARSE_PATHS}},
    {"name": "mark-replaced", "files": {"reg.jsonl": REGISTRY}, "call": MARK_CALL},
    {"name": "mark-for-you", "files": {"reg.jsonl": REGISTRY},
     "call": dict(MARK_CALL, items=ITEMS, pinned=[["beta", "notes/briefs/pinned.md"], ["architect", "notes/briefs/old.md"]])},
    {"name": "mark-no-registry", "files": {}, "call": dict(MARK_CALL, rows=ROWS[:3], items=[], pinned=[])},
    {"name": "mark-empty", "files": {}, "call": dict(MARK_CALL, rows=[])},
    {"name": "mark-registry-row-not-object", "files": {"reg.jsonl": '{"id": "MB0001"}\n5\n'}, "call": MARK_CALL},
    {"name": "mark-registry-not-json", "files": {"reg.jsonl": "{bad\n"}, "call": MARK_CALL},
    {"name": "mark-registry-replaces-int", "files": {"reg.jsonl": json.dumps({"id": "MB0010", "replaces": 5}) + "\n"},
     "call": MARK_CALL},
    {"name": "mark-id-not-hex", "files": {}, "call": dict(MARK_CALL, rows=[row("notes/briefs/x.md", 1, "custom-id")])},
    {"name": "mark-id-int", "files": {}, "call": dict(MARK_CALL, rows=[row("notes/briefs/x.md", 1, 7)])},
    {"name": "mark-id-loose-hex", "files": {},
     "call": dict(MARK_CALL, rows=[row("notes/briefs/x.md", 2, "id-0x1f", replaces=["MB001f"]),
                                   row("notes/briefs/y.md", 1, "MB001f")])},
    # #12294: MB000g (number 65552) must not collide with MB0010 (16), nor MR0010 with either.
    {"name": "mark-base34", "files": {"reg.jsonl": B34_REGISTRY},
     "call": dict(MARK_CALL, rows=B34_ROWS, items=B34_ITEMS, pinned=[])},
    {"name": "mark-missing-mtime", "files": {},
     "call": dict(MARK_CALL, rows=[{"project": "architect", "path": "notes/briefs/x.md", "brief_id": None}])},
    {"name": "mark-missing-path", "files": {},
     "call": dict(MARK_CALL, rows=[{"project": "architect", "brief_id": None, "mtime": 1}])},
    {"name": "mark-row-not-object", "files": {}, "call": dict(MARK_CALL, rows=[["not", "a", "row"]])},
    {"name": "roots", "files": {"arch/x": "x", "archive/alpha/local/briefs/old.md": "x", "beta/x": "x"},
     "call": {"kind": "roots", "archive": ARCHIVE,
              "projects": [["alpha", ARCH], ["beta", "$ROOT/beta"], ["empty", ""]],
              "queries": [["alpha", ["local", "briefs", "x.md"]], ["alpha", ["docs", "x.md"]],
                          ["alpha", ["local"]], ["alpha", ["local", "briefs"]], ["beta", ["local", "briefs"]],
                          ["empty", ["local", "briefs"]], ["nope", ["docs"]]]}},
    {"name": "archived", "call": {"kind": "archived", "archive": ARCHIVE,
                                  "projects": [["alpha", ARCH], ["beta", "$ROOT/beta"], ["gamma", "$ROOT/g"]]},
     "files": {"archive/alpha/local/briefs/a.md": "x", "archive/alpha/local/briefs/sub/b.md": "x",
               "archive/alpha/local/briefs/.hidden/c.md": "x", "archive/alpha/local/briefs/notes.txt": "x",
               "archive/alpha/local/briefs/link.md": {"symlink": "$ROOT/archive/alpha/local/briefs/a.md"},
               "archive/alpha/local/briefs/dirlink": {"symlink": "$ROOT/archive/alpha/local/briefs/sub"},
               "archive/alpha/local/briefs/dangling.md": {"symlink": "$ROOT/nowhere.md"},
               "archive/alpha/local/briefs/deep/x/y.md": "x", "archive/alpha/local/briefs/dir.md/z.md": "x",
               "archive/alpha/docs/not-briefs.md": "x", "archive/beta/local/briefs/z.md": "x"}},
]

# ---------------------------------------------------------------- media: resolve

RESOLVE_FILES = {
    "arch/docs/a.png": "png", "arch/docs/d.MMD": "graph", "arch/docs/n.md": "# n\n",
    "arch/docs/big.png": {"repeat": "x", "count": 10 * 1024 * 1024 + 1},
    "arch/docs/huge.md": {"repeat": "x", "count": (1 << 20) + 1},
    "arch/docs/.hid/x.png": "x", "arch/docs/x-secret-y.png": "x", "arch/docs/dir.png/inner": "x",
    "arch/local/briefs/b.svg": "<svg/>", "arch/src/c.png": "x",
    "arch/docs/link.png": {"symlink": "$ROOT/arch/src/c.png"},
    "arch/docs/esc.png": {"symlink": "$ROOT/beta/docs/e.png"},
    "arch/docs/alias.png": {"symlink": "$ROOT/arch/docs/alias-SECRET.png"}, "arch/docs/alias-SECRET.png": "x",
    "arch/docs/ext.png": {"symlink": "$ROOT/arch/docs/real.jpg"}, "arch/docs/real.jpg": "x",
    "arch/docs/to-docs.png": {"symlink": "$ROOT/arch/docs/a.png"},
    "beta/docs/e.png": "x", "beta/local/briefs/l.png": "x",
    "archive/beta/local/briefs/moved.png": "x", "archive/architect/docs/no.png": "x",
}
Q = [["architect", ["docs", "a.png"], False], ["architect", ["docs", "d.MMD"], False],
     ["architect", ["docs", "n.md"], True], ["architect", ["docs", "n.md"], False], ["architect", ["docs", "a.png"], True],
     ["architect", ["docs", "big.png"], False], ["architect", ["docs", "huge.md"], True],
     ["architect", ["docs", ".hid", "x.png"], False], ["architect", ["docs", "x-secret-y.png"], False],
     ["architect", ["docs", "dir.png"], False], ["architect", ["local", "briefs", "b.svg"], False],
     ["architect", ["src", "c.png"], False], ["architect", ["docs", "link.png"], False],
     ["architect", ["docs", "esc.png"], False], ["architect", ["docs", "alias.png"], False],
     ["architect", ["docs", "ext.png"], False], ["architect", ["docs", "to-docs.png"], False],
     ["beta", ["local", "briefs", "moved.png"], False], ["architect", ["docs", "no.png"], False],
     ["architect", ["docs", ".."], False], ["architect", ["docs", ""], False], ["architect", ["docs", "a/b.png"], False],
     ["architect", ["docs", "a\\b.png"], False], ["architect", ["docs", "x\u0000.png"], False],
     ["architect", ["docs", ".png"], False], ["architect", [], False], ["nope", ["docs", "a.png"], False],
     ["beta", ["docs", "e.png"], False], ["beta", ["local", "briefs", "l.png"], False], ["empty", ["docs", "a.png"], False]]
PROJ = [["architect", ARCH], ["beta", "$ROOT/beta"], ["empty", ""]]

# ---------------------------------------------------------------- media: list

LIST_FILES = {
    "arch/docs/a.png": F("png"), "arch/docs/b.svg": F("<svg/>"), "arch/docs/c.mmd": F("graph TD"),
    "arch/docs/d.mermaid": F("graph LR"), "arch/docs/e.json": F("{}"),
    "arch/docs/f.md": F("---\ntitle: front\n---\n# MB0001: Flow chart  \n\n```  mermaid\ngraph\n```\n"),
    "arch/docs/g.md": F("# No diagram\n```mermaidx\n```\n"),
    "arch/docs/h.md": F("text\n```\nmermaid\n```\n"),
    "arch/docs/2025-11-01-dated.png": F("x"), "arch/docs/node_modules/x.png": F("x"), "arch/docs/target/y.png": F("x"),
    "arch/docs/.git/z.png": F("x"), "arch/docs/archive/old.png": F("x"), "arch/docs/sub/archive/kept.png": F("x"),
    "arch/docs/sub/deeper/p.JPG": F("x", 1700000000), "arch/docs/x-secret.png": F("x"), "arch/docs/notes.txt": F("x"),
    "arch/docs/linkdir": {"symlink": "$ROOT/arch/src"}, "arch/src/s.png": F("x"),
    "arch/local/briefs/m.mmd": F("x"), "arch/local/briefs/2025-12-01-brief.md": F("# B\n"),
    "beta/docs/b1.png": F("x", 1764600000), "beta/local/briefs/no.png": F("x"),
}
LIST_CALL = {"kind": "list", "projects": [["architect", ARCH], ["beta", "$ROOT/beta"]], "archive": ARCHIVE,
             "types": ["diagram", "image", "file"], "briefs": []}

# ---------------------------------------------------------------- media: store

STORE_FILES = {
    "arch/docs/a.png": F("png"), "arch/docs/b.svg": F("<svg/>"), "arch/docs/c.png": F("x"),
    "arch/docs/n.png": F("x"), "arch/local/briefs/m.mmd": F("x"),
    "briefs/registry.jsonl": json.dumps({"id": "MB0030", "path": "local/briefs/x.md"}) + "\n",
    "oq/media/B0001.json": sj({"project": "architect", "path": "docs/a.png", "status": "open",
                               "accessed": "2025-12-01T10:00:00Z", "created": "2025-11-01T00:00:00Z",
                               "updated": "2025-11-01T00:00:00Z", "version": 3}),
    "oq/media/B0002.json": sj({"project": "architect", "path": "docs/gone.png", "status": "open", "version": 1}),
    "oq/media/B0005.json": sj({"project": "architect", "path": "docs/b.svg", "status": "done",
                               "done_at": "2025-11-02T00:00:00Z", "pinned": True, "version": 2}),
    "oq/media/B1f.json": sj({"project": "architect", "path": "docs/c.png", "status": "open", "version": 1}),
    "oq/media/B20.json": sj({"project": "architect", "path": "docs/old.png", "status": "open", "version": 1}),
    "oq/media/B0020.json": sj({"project": "beta", "path": "docs/x.png", "status": "done", "version": 4}),
}
BRIEF_ROWS = [{"project": "architect", "path": "local/briefs/2025-12-01-x.md", "title": "X", "brief_id": "MB0030"},
              {"project": "architect", "path": "docs/b.svg", "title": "Svg brief", "brief_id": None},
              {"project": "architect", "path": "local/briefs/new.md", "title": "New", "brief_id": ""}]
STORE_CALL = {"kind": "store", "op": "rows", "projects": [["architect", ARCH]], "archive": ARCHIVE,
              "types": ["diagram", "image"], "briefs": BRIEF_ROWS}
ARCHIVE_FILES = {
    "arch/docs/a.png": F("png"), "arch/docs/archive/a.png": F("old"),
    "arch/docs/archive/a-" + STAMP + ".png": F("older"),
    "beta/docs/y.png": F("y"), "beta/local/briefs/x.png": {"symlink": "$ROOT/beta/docs/y.png"},
    "oq/media/B0001.json": sj({"project": "architect", "path": "docs/a.png", "status": "open", "version": 2}),
    "oq/media/B0003.json": sj({"project": "architect", "path": "docs/gone.png", "status": "open", "version": 1}),
    "oq/media/B0004.json": sj({"project": "beta", "path": "local/briefs/x.png", "status": "open", "version": 1}),
    "oq/media/B0006.json": sj({"project": 5, "path": "docs/a.png", "version": 1}),
}
ARCHIVE_CALL = {"kind": "store", "op": "archive", "projects": [["architect", ARCH], ["beta", "$ROOT/beta"]],
                "archive": ARCHIVE, "id": "B0001"}

MEDIA = [
    {"name": "resolve-gate", "files": RESOLVE_FILES,
     "call": {"kind": "resolve", "projects": PROJ, "archive": ARCHIVE, "queries": Q}},
    {"name": "list-all", "files": LIST_FILES, "call": LIST_CALL},
    {"name": "list-images-only", "files": LIST_FILES, "call": dict(LIST_CALL, types=["image"])},
    {"name": "list-empty", "files": {"arch/x": "x"}, "call": LIST_CALL},
    {"name": "list-md-unreadable", "files": {"arch/docs/u.md": {"repeat": "x", "count": 1, "mode": 0}},
     "call": LIST_CALL},
    {"name": "store-rows-fresh", "files": {k: v for k, v in STORE_FILES.items() if not k.startswith("oq/")},
     "call": STORE_CALL},
    {"name": "store-rows-existing", "files": STORE_FILES, "call": STORE_CALL},
    {"name": "store-rows-no-store", "files": STORE_FILES, "call": dict(STORE_CALL, no_store=True)},
    {"name": "store-brief-rows", "files": STORE_FILES, "call": dict(STORE_CALL, op="brief_rows")},
    {"name": "store-brief-rows-no-store", "files": STORE_FILES, "call": dict(STORE_CALL, op="brief_rows", no_store=True)},
    {"name": "store-brief-row-no-path", "files": STORE_FILES,
     "call": dict(STORE_CALL, op="brief_rows", briefs=[{"project": "architect"}])},
    {"name": "store-registry-row-no-id", "files": dict(STORE_FILES, **{"briefs/registry.jsonl": '{"path": "x"}\n'}),
     "call": STORE_CALL},
    {"name": "archive-clash", "files": ARCHIVE_FILES, "call": ARCHIVE_CALL},
    {"name": "archive-plain", "files": {k: v for k, v in ARCHIVE_FILES.items() if "/archive/" not in k},
     "call": ARCHIVE_CALL},
    {"name": "archive-unknown-id", "files": ARCHIVE_FILES, "call": dict(ARCHIVE_CALL, id="B0999")},
    {"name": "archive-file-gone", "files": ARCHIVE_FILES, "call": dict(ARCHIVE_CALL, id="B0003")},
    {"name": "archive-outside-media-roots", "files": ARCHIVE_FILES, "call": dict(ARCHIVE_CALL, id="B0004")},
    {"name": "archive-project-not-text", "files": ARCHIVE_FILES, "call": dict(ARCHIVE_CALL, id="B0006")},
    {"name": "archive-bad-id", "files": ARCHIVE_FILES, "call": dict(ARCHIVE_CALL, id="../x")},
]
