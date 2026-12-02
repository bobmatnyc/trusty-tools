"""Parity goldens for W3g (#12296): doc_sync.py and dashboard_share.py on synthetic inputs.

Usage: python3 -I -B generate_w3g.py <architect scripts dir> <output dir>
Imports the frozen scripts read-only (-B and sys.dont_write_bytecode keep __pycache__ out of the checkout) and
writes doc_sync_cases.json and dashboard_share_cases.json. Every input is synthetic: placeholder projects,
example.invalid accounts, made-up Doc ids, aq- style request ids. Temp paths appear as <TMP>.
"""
import contextlib
import datetime as dt
import io
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile

sys.dont_write_bytecode = True
SCRIPTS, OUT = sys.argv[1], sys.argv[2]
sys.path.insert(0, SCRIPTS)
os.environ["COLUMNS"] = "80"
for k in ("DOC_SYNC_DIR", "SHARE_LOG", "SUPERVISOR_INBOX_DIR", "ARCHITECT_SESSION"):
    os.environ.pop(k, None)
import doc_sync as dsync  # noqa: E402
import dashboard_share as dshare  # noqa: E402
import dashboard_secrets as dsec  # noqa: E402
import dashboard_store as dstore  # noqa: E402
import share_requests as sr  # noqa: E402

NOW = "2026-11-01T12:00:00Z"


class FixedDT(dt.datetime):
    @classmethod
    def now(cls, tz=None):
        return dt.datetime(2026, 11, 1, 12, 0, 0, tzinfo=tz)


dsync.datetime = FixedDT
dsync.now_iso = lambda: NOW


# Drops a dated owner stamp (a capitalised name, a date and a UTC time in parentheses); goldens never carry one.
STAMP = re.compile(r" \([A-Z][a-z]+ \d{4}-\d{2}-\d{2} \d{2}:\d{2}Z\)")


def mask(text, tmp):
    if text is None:
        return None
    return STAMP.sub("", text.replace(tmp, "<TMP>"))


def seed(tmp, files):
    for rel, content in files.items():
        p = os.path.join(tmp, rel)
        os.makedirs(os.path.dirname(p), exist_ok=True)
        with open(p, "wb") as f:
            f.write(content.replace("<TMP>", tmp).encode("utf-8"))


def snapshot(tmp):
    out = {}
    for d, _, names in os.walk(tmp):
        for n in names:
            p = os.path.join(d, n)
            with open(p, "rb") as f:
                out[os.path.relpath(p, tmp)] = mask(f.read().decode("utf-8", "replace"), tmp)
    return dict(sorted(out.items()))


# ---- doc_sync --------------------------------------------------------------------------------------------

MASTER = """# Sample plan

Intro paragraph with **bold** text and a [link](https://example.invalid/x).

- first item
- second item

| col a | col b |
|---|---|
| 1 | 2 |

Middle paragraph that stays.

Closing paragraph.
"""

DOC_SAME = MASTER.replace("**", "").replace("[link](https://example.invalid/x)", "link")

DOC_EDITED = """# Sample plan

Intro paragraph with bold text and a link, now edited in the Doc.

- first item
- second item, refined
- third item added

| col a | col b |
|---|---|
| 1 | 3 |

Middle paragraph that stays.

A new paragraph from the Doc.

Closing paragraph.
"""

MASTER_EDITED = MASTER.replace("Closing paragraph.", "Closing paragraph, changed in the master.")

DOC_TAB = "Sample plan\nIntro paragraph with bold text and a link.\nfirst item\nsecond item\ncol a\tcol b\n1\t9\n" \
          "Middle paragraph that stays.\nClosing paragraph.\n"

COMMENTS = {"comments": [
    {"id": "c1", "author": {"displayName": "Reviewer One"}, "content": "Is this right?",
     "quotedFileContent": {"value": "Middle paragraph"}, "replies": [{"x": 1}]},
    {"id": "c2", "author": "Plain Author", "content": "Fuzzy anchor", "quoted": "Intro paragrph with bold txt"},
    {"id": "c3", "resolved": True, "content": "done"},
    {"id": "c4", "deleted": True, "content": "gone"},
    {"commentId": "c5", "status": "RESOLVED", "text": "closed"},
    {"commentId": "c6", "text": "no quote at all", "author": None},
    {"id": "c7", "content": "far away", "anchor_text": "zzzz qqqq unrelated words"},
    {"id": "", "commentId": "c8", "content": "", "text": "fallback text", "quotedFileContent": "| 1 | 2 |",
     "replies": None},
    {"id": "c9", "content": 5, "quotedFileContent": {"value": ""}, "quoted": "first item"},
]}

LONG = "word " * 70
BIG_MASTER = "# Big\n\n" + "".join(f"Paragraph number {n}.\n\n" for n in range(130)) + f"Long {LONG}\n\n" + "ab" * 120 + "xyz\n"
BIG_DOC = BIG_MASTER.replace("Paragraph number 7.", "Paragraph number seven.").replace(
    "Paragraph number 90.", "Paragraph ninety.")


def reg_args(doc="d1", master="root/plan.md", title="Sample plan"):
    return ["register", doc, "--master", master, "--gdoc", "gdoc-0001", "--account", "user@example.invalid",
            "--title", title]


PUBLISH = [reg_args(), ["prepare-publish", "d1"],
           ["record-publish", "d1", "--drive-version", "7", "--export", "<TMP>/exp/base.txt", "--at",
            "2026-10-21T09:20:31Z"]]
BASE_FILES = {"root/plan.md": MASTER, "exp/base.txt": DOC_SAME}

DS_CASES = [
    ("help-top", {}, [["-h"]]),
    ("help-register", {}, [["register", "-h"]]),
    ("help-status", {}, [["status", "--help"]]),
    ("help-prepare", {}, [["prepare-publish", "-h"]]),
    ("help-record", {}, [["record-publish", "-h"]]),
    ("help-pull", {}, [["pull", "-h"]]),
    ("no-command", {}, [[]]),
    ("bad-command", {}, [["publish"]]),
    ("register-missing-opts", {}, [["register", "d1"]]),
    ("pull-missing-id-export", {}, [["pull"]]),
    ("record-missing-opts", {}, [["record-publish", "d1", "--export", "x"]]),
    ("status-extra-arg", {}, [["status", "d1", "extra"]]),
    ("register-ok-then-dup", {"root/plan.md": MASTER}, [reg_args(), reg_args()]),
    ("register-missing-master", {}, [reg_args()]),
    ("register-abs-master", {"elsewhere/m.md": MASTER},
     [reg_args("d2", "<TMP>/elsewhere/m.md", "Café — plan"), ["status", "d2"]]),
    ("register-non-ascii-id", {"root/plan.md": MASTER}, [reg_args("dé"), ["status", "dé"]]),
    ("status-unknown", {}, [["status", "nope"]]),
    ("status-unpublished", {"root/plan.md": MASTER}, [reg_args(), ["status", "d1", "--export", "<TMP>/x"]]),
    ("status-published-same", BASE_FILES,
     PUBLISH + [["status", "d1"], ["status", "d1", "--export", "<TMP>/exp/base.txt"]]),
    ("status-changed", dict(BASE_FILES, **{"exp/doc.txt": DOC_EDITED}),
     PUBLISH + [{"write": {"root/plan.md": MASTER_EDITED}}, ["status", "d1", "--export", "<TMP>/exp/doc.txt"]]),
    ("status-missing-export", BASE_FILES, PUBLISH + [["status", "d1", "--export", "<TMP>/exp/none.txt"]]),
    ("status-missing-master", BASE_FILES, PUBLISH + [{"remove": ["root/plan.md"]}, ["status", "d1"]]),
    ("prepare-unpublished", {"root/plan.md": MASTER}, [reg_args(), ["prepare-publish", "d1"]]),
    ("prepare-needs-export", BASE_FILES, PUBLISH + [["prepare-publish", "d1"]]),
    ("prepare-unpulled", dict(BASE_FILES, **{"exp/doc.txt": DOC_EDITED}),
     PUBLISH + [["prepare-publish", "d1", "--export", "<TMP>/exp/doc.txt"]]),
    ("prepare-same-export", dict(BASE_FILES, **{"exp/doc.txt": DOC_SAME.replace("\n", "\r\n")}),
     PUBLISH + [["prepare-publish", "d1", "--export", "<TMP>/exp/doc.txt"]]),
    ("prepare-force", dict(BASE_FILES, **{"exp/doc.txt": DOC_EDITED}),
     PUBLISH + [["prepare-publish", "d1", "--force"]]),
    ("prepare-run-ok", {"root/plan.md": MASTER}, [reg_args(), ["prepare-publish", "d1", "--run"]]),
    ("prepare-run-fails", {"root/plan.md": MASTER}, [reg_args(), ["prepare-publish", "d1", "--run"]]),
    ("prepare-run-missing", {"root/plan.md": MASTER}, [reg_args(), ["prepare-publish", "d1", "--run"]]),
    ("record-warns", BASE_FILES,
     [reg_args(), ["prepare-publish", "d1"], {"write": {"root/plan.md": MASTER_EDITED}},
      ["record-publish", "d1", "--drive-version", "8", "--export", "<TMP>/exp/base.txt"]]),
    ("record-missing-export", {"root/plan.md": MASTER},
     [reg_args(), ["record-publish", "d1", "--drive-version", "1", "--export", "<TMP>/exp/none.txt", "--at",
                   "2026-10-22T00:00:00Z"]]),
    ("record-empty-at", BASE_FILES,
     [reg_args(), ["record-publish", "d1", "--drive-version", "2", "--export", "<TMP>/exp/base.txt", "--at", ""]]),
    ("registry-corrupt", {"data/registry.json": "{not json"}, [["status", "d1"]]),
    ("pull-unpublished", {"root/plan.md": MASTER}, [reg_args(), ["pull", "d1", "--export", "<TMP>/x"]]),
    ("pull-no-changes", BASE_FILES, PUBLISH + [["pull", "d1", "--export", "<TMP>/exp/base.txt"]]),
    ("pull-dry-run", dict(BASE_FILES, **{"exp/doc.txt": DOC_EDITED}),
     PUBLISH + [{"write": {"root/plan.md": MASTER_EDITED}}, ["pull", "d1", "--export", "<TMP>/exp/doc.txt"]]),
    ("pull-apply", dict(BASE_FILES, **{"exp/doc.txt": DOC_EDITED}),
     PUBLISH + [["pull", "d1", "--export", "<TMP>/exp/doc.txt", "--apply"],
                ["status", "d1", "--export", "<TMP>/exp/doc.txt"]]),
    ("pull-apply-conflicts", dict(BASE_FILES, **{"exp/doc.txt": DOC_EDITED.replace(
        "Closing paragraph.", "Closing paragraph, changed in the master.")}),
     PUBLISH + [{"write": {"root/plan.md": MASTER_EDITED.replace("Middle paragraph that stays.",
                                                                  "Middle paragraph, master edit.")}},
                ["pull", "d1", "--export", "<TMP>/exp/doc.txt", "--apply"]]),
    ("pull-already", dict(BASE_FILES, **{"exp/doc.txt": DOC_SAME.replace(
        "Closing paragraph.", "Closing paragraph, changed in the master.").replace(
        "Middle paragraph that stays.\n", "Middle paragraph that stays.\n\nShared new paragraph.\n")}),
     PUBLISH + [{"write": {"root/plan.md": MASTER_EDITED.replace(
         "Middle paragraph that stays.\n", "Middle paragraph that stays.\n\nShared new paragraph.\n")}},
                ["pull", "d1", "--export", "<TMP>/exp/doc.txt", "--apply"]]),
    ("pull-tab-table", dict(BASE_FILES, **{"exp/doc.txt": DOC_TAB}),
     PUBLISH + [["pull", "d1", "--export", "<TMP>/exp/doc.txt", "--apply"]]),
    ("pull-insert-top-and-delete", dict(BASE_FILES, **{"exp/doc.txt": "Preface line.\n\n" + DOC_SAME.replace(
        "- second item\n", "").replace("Middle paragraph that stays.\n", "")}),
     PUBLISH + [["pull", "d1", "--export", "<TMP>/exp/doc.txt", "--apply"]]),
    ("pull-comments", dict(BASE_FILES, **{"exp/doc.txt": DOC_EDITED, "exp/comments.json": json.dumps(COMMENTS)}),
     PUBLISH + [["pull", "d1", "--export", "<TMP>/exp/doc.txt", "--comments", "<TMP>/exp/comments.json"]]),
    ("pull-comments-list", dict(BASE_FILES, **{"exp/c.json": json.dumps(COMMENTS["comments"][:3])}),
     PUBLISH + [["pull", "d1", "--export", "<TMP>/exp/base.txt", "--comments", "<TMP>/exp/c.json"]]),
    ("pull-comments-items", dict(BASE_FILES, **{"exp/c.json": json.dumps({"items": COMMENTS["comments"][1:2]})}),
     PUBLISH + [["pull", "d1", "--export", "<TMP>/exp/base.txt", "--comments", "<TMP>/exp/c.json"]]),
    ("pull-comments-bad-json", dict(BASE_FILES, **{"exp/c.json": "[1,"}),
     PUBLISH + [["pull", "d1", "--export", "<TMP>/exp/base.txt", "--comments", "<TMP>/exp/c.json"]]),
    ("pull-comments-bad-quote", dict(BASE_FILES, **{"exp/c.json": json.dumps([{"id": "c", "quoted": 7}])}),
     PUBLISH + [["pull", "d1", "--export", "<TMP>/exp/base.txt", "--comments", "<TMP>/exp/c.json"]]),
    ("pull-comments-bad-replies", dict(BASE_FILES, **{"exp/c.json": json.dumps([{"id": "c", "replies": 3}])}),
     PUBLISH + [["pull", "d1", "--export", "<TMP>/exp/base.txt", "--comments", "<TMP>/exp/c.json"]]),
    ("pull-comments-not-dict", dict(BASE_FILES, **{"exp/c.json": json.dumps(["c1"])}),
     PUBLISH + [["pull", "d1", "--export", "<TMP>/exp/base.txt", "--comments", "<TMP>/exp/c.json"]]),
    ("pull-big-autojunk", {"root/plan.md": BIG_MASTER, "exp/base.txt": BIG_MASTER, "exp/doc.txt": BIG_DOC,
                           "exp/c.json": json.dumps([{"id": "cb", "quoted": "Lng " + LONG[:220]},
                                                       {"id": "cj", "quoted": "x" + "ab" * 110}])},
     PUBLISH + [["pull", "d1", "--export", "<TMP>/exp/doc.txt", "--comments", "<TMP>/exp/c.json", "--apply"]]),
    ("pull-formfeed", {"root/plan.md": "# T\n\nAlpha\x0cBeta line.\n\nGamma.\n", "exp/base.txt": "T\nAlpha\nBeta line.\nGamma.\n",
                       "exp/doc.txt": "T\nAlpha\nBeta line.\nGamma, edited.\n"},
     PUBLISH + [["pull", "d1", "--export", "<TMP>/exp/doc.txt", "--apply"]]),
]


class FakeRun:
    def __init__(self, mode):
        self.mode = mode

    def __call__(self, cmd, check=False):
        if self.mode == "missing":
            raise FileNotFoundError(2, "No such file or directory", cmd[0])
        code = 0 if self.mode == "ok" else 3
        if check and code:
            raise subprocess.CalledProcessError(code, cmd)
        return subprocess.CompletedProcess(cmd, code)


def pandoc_mode(name):
    return {"prepare-run-fails": "fails", "prepare-run-missing": "missing"}.get(name, "ok")


def run_ds():
    sys.argv[0] = "doc_sync.py"
    cases = []
    for name, files, steps in DS_CASES:
        tmp = os.path.realpath(tempfile.mkdtemp())
        seed(tmp, files)
        dsync.ROOT = tmp
        os.environ["DOC_SYNC_DIR"] = os.path.join(tmp, "data")
        dsync.subprocess.run = FakeRun(pandoc_mode(name))
        out_steps = []
        for st in steps:
            if isinstance(st, dict):
                seed(tmp, st.get("write", {}))
                for rel in st.get("remove", []):
                    os.remove(os.path.join(tmp, rel))
                out_steps.append(st)
                continue
            argv = [a.replace("<TMP>", tmp) for a in st]
            out, err = io.StringIO(), io.StringIO()
            exc = None
            with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
                try:
                    dsync.main(argv)
                    code = 0
                except SystemExit as e:
                    if isinstance(e.code, str):
                        err.write(e.code + "\n")
                        code = 1
                    else:
                        code = e.code
                except Exception as e:  # noqa: BLE001 - recorded as the traceback's last line
                    exc = f"{type(e).__name__}: {e}"
                    code = 1
            out_steps.append({"argv": st, "stdout": mask(out.getvalue(), tmp), "stderr": mask(err.getvalue(), tmp),
                              "code": code, "exc": mask(exc, tmp)})
        cases.append({"name": name, "before": files, "pandoc": pandoc_mode(name), "steps": out_steps,
                      "after": snapshot(tmp)})
        shutil.rmtree(tmp)
    return cases


# ---- dashboard_share ------------------------------------------------------------------------------------

BRIEF = "<!-- brief-id: MB0abc -->\n# MB0abc: Plan the thing\n\nBody.\n"
NOMARK = "# A plain brief\r\n\r\nNo marker here.\r\n"


class Srv:
    def __init__(self, tmp, mode, store):
        self.config = {"mode": mode}
        self.inbox = os.path.join(tmp, "inbox")
        self.store = store
        self.server_address = ("127.0.0.1", 8765)
        self.secrets = type("T", (), {"token": "t0"})()


class Handler:
    def __init__(self, srv, tmp, method, query, body):
        self.server, self.command = srv, method
        self.path = "/api/share" + (("?" + query) if query is not None else "")
        self.headers = {"Content-Length": str(len(body))}
        self.rfile = io.BytesIO(body)
        self.tmp = tmp
        self.reply = None

    def _resolve(self, project, path):
        root = os.path.join(self.tmp, "projects", project)
        segs = path.split("/")
        if any(s in ("", ".", "..") for s in segs) or not segs[-1].endswith(".md"):
            return None
        p = os.path.join(root, *segs)
        return p if os.path.isfile(p) else None

    def _send(self, status, payload):
        self.reply = (status, json.dumps(payload))

    def _err(self, status, code, message):
        self._send(status, {"error": message, "code": code})


SETTINGS_SET = {"notion_share_parent": "page-0001"}
SETTINGS_BLANK = {"notion_share_parent": "  "}

REQ_SEED = "\n".join(json.dumps(r) for r in [
    {"id": "aq00000001", "ts": "2026-10-30T09:00:00Z", "target": "slack", "project": "proj-a",
     "path": "docs/a.md", "mb_id": "MB0abc", "title": "Plan the thing", "status": "done"},
    {"id": "aq00000002", "ts": "2026-10-30T09:01:00Z", "target": "notion", "project": "proj-a",
     "path": "docs/a.md", "mb_id": "MB0abc", "title": "Plan the thing", "status": "failed"},
    {"id": "aq00000003", "ts": "2026-10-30T09:02:00Z", "target": "slack", "project": "proj-a",
     "path": "docs/a.md", "mb_id": "MB0abc", "title": "Plan the thing", "status": "queued"},
    {"id": "aq00000004", "ts": "2026-10-30T09:03:00Z", "target": "slack", "project": "proj-a",
     "path": "docs/other.md", "mb_id": "", "title": "Other", "status": "queued"},
] + [{"id": f"aq0000001{n}", "ts": "2026-10-30T10:00:00Z", "target": "slack", "project": "proj-a",
      "path": "docs/a.md", "mb_id": "", "title": "Plan the thing", "status": "done"} for n in range(4)]) + "\n"
LOG_SEED = "\n".join(json.dumps(r) for r in [
    {"ts": "2026-10-30T09:00:00Z", "target": "slack", "path": "proj-a/docs/a.md", "url": "https://example.invalid/s1",
     "ext_id": "S1"},
    {"ts": "2026-10-31T09:00:00Z", "target": "notion", "path": "proj-a/docs/a.md",
     "url": "https://example.invalid/n1", "ext_id": "N1"},
    {"ts": "2026-10-31T10:00:00Z", "target": "slack", "path": "proj-a/docs/a.md", "url": "https://example.invalid/s2"},
]) + "\n"

POST = "POST"
DS_FILES = {"projects/proj-a/docs/a.md": BRIEF, "projects/proj-a/docs/plain.md": NOMARK,
            "projects/proj-a/docs/b.txt": "x"}


def body(o):
    return json.dumps(o).encode()


SH_CASES = [
    # name, mode, settings, method, query, body bytes, guard, extra files, parts
    ("get-status", "architect", SETTINGS_SET, "GET", "project=proj-a&path=docs%2Fa.md", b"", None,
     {"inbox/share-requests.jsonl": REQ_SEED, "share-log.jsonl": LOG_SEED}, []),
    ("get-status-empty", "architect", None, "HEAD", "project=proj-a&path=docs/a.md", b"", None, {}, []),
    ("get-status-blank-parent", "architect", SETTINGS_BLANK, "GET", "path=docs/a.md&project=&project=proj-a", b"",
     None, {}, []),
    ("get-missing-path", "architect", None, "GET", "project=proj-a", b"", None, {}, []),
    ("get-unreadable", "architect", None, "GET", "project=proj-a&path=docs/b.txt", b"", None, {}, []),
    ("get-no-query", "architect", None, "GET", None, b"", None, {}, []),
    ("not-architect", "viewer", None, "GET", "project=proj-a&path=docs/a.md", b"", None, {}, []),
    ("extra-parts", "architect", None, "POST", None, body({}), None, {}, ["x"]),
    ("post-guard-refuses", "architect", None, POST, None, body({"project": "proj-a"}),
     (403, "permission_denied", "missing or wrong CSRF token"), {}, []),
    ("post-bad-json", "architect", None, POST, None, b"{oops", None, {}, []),
    ("post-not-object", "architect", None, POST, None, b"[1]", None, {}, []),
    ("post-empty-body", "architect", None, POST, None, b"", None, {}, []),
    ("post-bad-target", "architect", None, POST, None, body({"project": "proj-a", "path": "docs/a.md",
                                                             "target": "email"}), None, {}, []),
    ("post-target-not-str", "architect", None, POST, None, body({"project": "proj-a", "path": "docs/a.md",
                                                                 "target": ["slack"]}), None, {}, []),
    ("post-no-doc", "architect", None, POST, None, body({"project": "proj-a", "path": "docs/zz.md",
                                                         "target": "slack"}), None, {}, []),
    ("post-dot-segment", "architect", None, POST, None, body({"project": "proj-a", "path": "../a.md",
                                                              "target": "slack"}), None, {}, []),
    ("post-project-number", "architect", None, POST, None, body({"project": 0, "path": "docs/a.md",
                                                                 "target": "slack"}), None, {}, []),
    ("post-notion-unset", "architect", None, POST, None, body({"project": "proj-a", "path": "docs/a.md",
                                                               "target": "notion"}), None, {}, []),
    ("post-notion-blank", "architect", SETTINGS_BLANK, POST, None, body({"project": "proj-a", "path": "docs/a.md",
                                                                         "target": "notion"}), None, {}, []),
    ("post-notion-ok", "architect", SETTINGS_SET, POST, None, body({"project": "proj-a", "path": "docs/a.md",
                                                                    "target": "notion"}), None, {}, []),
    ("post-slack-new", "architect", None, POST, None, body({"project": "proj-a", "path": "docs/plain.md",
                                                            "target": "slack"}), None,
     {"inbox/share-requests.jsonl": REQ_SEED}, []),
    ("post-slack-repeat", "architect", None, POST, None, body({"project": "proj-a", "path": "docs/a.md",
                                                               "target": "slack"}), None,
     {"inbox/share-requests.jsonl": REQ_SEED}, []),
]


def run_share():
    cases = []
    sr._now = lambda: NOW
    for name, mode, settings, method, query, raw, guard, extra, parts in SH_CASES:
        tmp = os.path.realpath(tempfile.mkdtemp())
        seed(tmp, dict(DS_FILES, **extra))
        store = dstore.Store(os.path.join(tmp, "q"), fmt="dir", actor="test", schema_mode="off",
                             clock=lambda: NOW)
        if settings is not None:
            store.set("meta", "settings", settings)
        before = snapshot(tmp)
        os.environ["SHARE_LOG"] = os.path.join(tmp, "share-log.jsonl")
        srv = Srv(tmp, mode, store)
        h = Handler(srv, tmp, method, query, raw)
        sr.uuid = type("U", (), {"uuid4": staticmethod(lambda: type("V", (), {"hex": "0a1b2c3d" + "0" * 24})())})
        orig_refusal = dsec.refusal
        dsec.refusal = lambda *a, **k: guard
        try:
            dshare.handle(h, parts, None, None)
        finally:
            dsec.refusal = orig_refusal
        cases.append({"name": name, "mode": mode, "method": method, "query": query or "",
                      "body": raw.decode("utf-8"), "guard": list(guard) if guard else None, "parts": parts,
                      "before": before, "status": h.reply[0], "reply": mask(h.reply[1], tmp),
                      "after": snapshot(tmp)})
        shutil.rmtree(tmp)
    return cases


if __name__ == "__main__":
    for fname, data in (("doc_sync_cases.json", run_ds()), ("dashboard_share_cases.json", run_share())):
        with open(os.path.join(OUT, fname), "w", encoding="utf-8") as f:
            json.dump(data, f, indent=1, ensure_ascii=False)
            f.write("\n")
