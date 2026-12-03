"""Parity goldens for the share_* port (W1b): runs the frozen Architect scripts on synthetic inputs.

Usage: python3 -I -B generate.py <architect scripts dir> <output dir>
Reads share_requests.py, share_links.py and doc_sync.py from the scripts dir (imported, never written:
-B and sys.dont_write_bytecode keep __pycache__ out of it) and writes requests_cases.json,
normalise_cases.json and links_cases.json. Every input is synthetic; temp paths appear as <TMP>.
"""
import contextlib
import io
import json
import os
import shutil
import sys
import tempfile

sys.dont_write_bytecode = True
SCRIPTS, OUT = sys.argv[1], sys.argv[2]
sys.path.insert(0, SCRIPTS)
os.environ.pop("ARCHITECT_SESSION", None)
import doc_sync as base  # noqa: E402
import share_links as links  # noqa: E402
import share_requests as sr  # noqa: E402

NOW = "2026-11-01T12:00:00Z"


def read_opt(path):
    try:
        with open(path, "rb") as f:
            return f.read().decode("utf-8")
    except FileNotFoundError:
        return None


def mask(text, tmp):
    if text is None:
        return None
    return text.replace(os.path.realpath(tmp), "<TMP>").replace(tmp, "<TMP>")


def seed(tmp, files):
    for rel, content in files.items():
        p = os.path.join(tmp, rel)
        os.makedirs(os.path.dirname(p), exist_ok=True)
        with open(p, "wb") as f:
            f.write(content.replace("<TMP>", tmp).encode("utf-8"))


def listing(tmp):
    out = []
    for d, _, names in os.walk(tmp):
        out += [os.path.relpath(os.path.join(d, n), tmp) for n in names]
    return sorted(out)


# ---- share_requests ------------------------------------------------------------------------------------

def q(rid, status="queued", **kw):
    r = {"id": rid, "ts": "2026-10-30T09:00:00Z", "target": "slack", "project": "proj-a", "path": "notes/a.md",
         "mb_id": "MB0001", "title": "Sample brief", "status": status}
    r.update(kw)
    return json.dumps(r)


QUEUE = "\n".join([
    q("sr00000001"),
    "not json at all",
    "",
    q("sr00000002", target="notion", mb_id="", title="Café notes — draft"),
    q("sr00000003", status="done", url="https://example.invalid/x", ext_id="E1"),
    q("sr00000004", n=1.0, big=1e100, nested={"z": [1, 2.5, None, True]}),
]) + "\n"

REQ_CASES = [
    ("list-mixed", ["list"], QUEUE, None, "local/share-log.jsonl"),
    ("list-missing-file", ["list"], None, None, "local/share-log.jsonl"),
    ("list-missing-mb-id", ["list"], q("sr0000000a") + "\n" + json.dumps({"id": "sr0000000b", "status": "queued",
                                                                         "target": "slack"}) + "\n", None,
     "local/share-log.jsonl"),
    ("done-ok", ["done", "sr00000002", "--url", "https://example.invalid/page", "--ext-id", "P-9"], QUEUE,
     json.dumps({"ts": "2026-10-01T00:00:00Z", "path": "proj-a/old.md"}) + "\n", "local/share-log.jsonl"),
    ("done-new-log-dir", ["done", "sr00000001", "--url=https://example.invalid/c", "--ext-id", "C1"], QUEUE, None,
     "deep/dir/log.jsonl"),
    ("done-unknown", ["done", "srzzzzzzzz", "--url", "u", "--ext-id", "e"], QUEUE, None, "local/share-log.jsonl"),
    ("done-already-done", ["done", "sr00000003", "--url", "u", "--ext-id", "e"], QUEUE, None,
     "local/share-log.jsonl"),
    ("done-lacks-project", ["done", "sr0000000p", "--url", "u", "--ext-id", "e"],
     json.dumps({"id": "sr0000000p", "status": "queued", "target": "slack", "path": "p.md"}) + "\n", None,
     "local/share-log.jsonl"),
    ("fail-truncates", ["fail", "sr00000004", "--error", "x" * 290 + "é" * 20], QUEUE, None,
     "local/share-log.jsonl"),
    ("fail-ok", ["fail", "sr00000001", "--error", "slack refused"], QUEUE, None, "local/share-log.jsonl"),
    ("done-missing-opts", ["done", "sr00000001"], QUEUE, None, "local/share-log.jsonl"),
    ("fail-missing-id", ["fail", "--error", "e"], QUEUE, None, "local/share-log.jsonl"),
    ("no-command", [], QUEUE, None, "local/share-log.jsonl"),
    ("bad-command", ["bogus"], QUEUE, None, "local/share-log.jsonl"),
    ("list-extra-arg", ["list", "extra"], QUEUE, None, "local/share-log.jsonl"),
    ("help-top", ["-h"], None, None, "local/share-log.jsonl"),
    ("help-list", ["list", "-h"], None, None, "local/share-log.jsonl"),
    ("help-done", ["done", "--help"], None, None, "local/share-log.jsonl"),
    ("help-fail", ["fail", "-h"], None, None, "local/share-log.jsonl"),
]


def run_requests():
    sr._now = lambda: NOW
    sys.argv[0] = "share_requests.py"
    cases = []
    for name, argv, queue, log, log_rel in REQ_CASES:
        tmp = tempfile.mkdtemp()
        inbox = os.path.join(tmp, "inbox")
        files = {}
        if queue is not None:
            files["inbox/share-requests.jsonl"] = queue
        if log is not None:
            files[log_rel] = log
        seed(tmp, files)
        os.environ["SUPERVISOR_INBOX_DIR"] = inbox
        os.environ["SHARE_LOG"] = os.path.join(tmp, log_rel)
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            try:
                code = sr.main(argv)
            except SystemExit as e:
                code = e.code
        cases.append({"name": name, "argv": argv, "log_rel": log_rel, "before": files,
                      "stdout": out.getvalue(), "stderr": err.getvalue(), "code": code,
                      "files": listing(tmp),
                      "requests_after": read_opt(os.path.join(inbox, "share-requests.jsonl")),
                      "log_after": read_opt(os.path.join(tmp, log_rel))})
        shutil.rmtree(tmp)
    return cases


# ---- doc_sync normalisation ----------------------------------------------------------------------------

LINES = [
    "# Heading one", "  ## Indented heading  ", "#nospace", "- item", "* star item", "+ plus item", "1. first",
    "12) twelfth", "٣. arabic digit", "> quoted", ">no space quote", ">  two spaces", "| a | b |",
    "|---|:-:|", "| --- | |", "|  |  |", "| # | x |", "a\tb\tc", "[link](http://x.invalid/y)",
    "![img](pic.png) and [two](a) [three](b)", "[a [b](c)", "[unclosed](no end", "<https://x.invalid/a>",
    "<http://>", "<b>bold</b> <br/> < notatag>", "<a href='x'>t</a", "\\*not em\\* \\\\ back \\q",
    "**bold** __u__ ~~s~~ `code`", "a_b _x_ *y* snake_case_name", "_", "***", "---", "===", "- - -", "* * *",
    "‘single’ “double” – — …", "nb sp zero​width ﻿bom",
    "• bullet − minus", "  many   spaces　ideo  ", "", "   ", "```rust", "x * y * z", "*a*b*",
    "line\r", "_emph_.", "(_x_)", "é_é", "#", "# ", "1.", "1. ", "-", "- ", "trailing \\",
    "\\# not heading", "[x]: http://ref", "a | b", "\x1c sep", "1.5 is a number",
]

TEXTS = [
    "# Title\n\nPara one.\n\n```\ncode line\n```\n- a\n- b\n",
    "line one\r\nline two\rline three line four\x0bfive",
    "", "\n\n\n", "| h1 | h2 |\n|----|----|\n| c1 | c2 |\n",
    "---\ntitle: front\n---\n# Body\n",
]


def run_normalise():
    return {"lines": [[ln, base.normalise_line(ln)] for ln in LINES],
            "texts": [{"text": t, "blocks": [[b[0], b[1], b[2]] for b in base.blocks(t)],
                       "content_hash": links.content_hash(t)} for t in TEXTS]}


# ---- share_links ---------------------------------------------------------------------------------------

def rec(aid, master="root/masters/a.md", **kw):
    r = {"artifact_id": aid, "master_path": master, "master_commit": None, "mode": "linked",
         "owner_session": "tm-architect", "targets": [links.new_target("notion_page", "page-" + aid)]}
    r.update(kw)
    return r


def line(r):
    return json.dumps(r)


GOOD = line(rec("alpha", "<TMP>/root/masters/a.md"))
BAD_LINES = {
    "not-json": "{oops",
    "not-object": "[1, 2]",
    "lacks": json.dumps({"artifact_id": "b1", "mode": "linked"}),
    "empty-id": line(rec("")),
    "int-id": line(rec("x", artifact_id=7)),
    "bad-mode": line(rec("b2", mode="shared")),
    "bad-mode-int": line(rec("b2i", mode=3)),
    "no-targets": line(rec("b3", targets=[])),
    "target-lacks": line(rec("b4", targets=[{"kind": "gdoc"}])),
    "bad-kind": line(rec("b5", targets=[dict(links.new_target("notion_page", "p"), kind="email")])),
    "bad-seen": line(rec("b6", targets=[dict(links.new_target("gdoc", "g"), seen_comment_ids="c1")])),
}
MALFORMED_ID = {"lacks": "b1", "empty-id": "", "bad-mode": "b2", "bad-mode-int": "b2i", "no-targets": "b3",
                "target-lacks": "b4", "bad-kind": "b5", "bad-seen": "b6"}
STORE = "\n".join([GOOD, "", "   ", BAD_LINES["not-json"], line(rec("beta", "root/masters/b.md")),
                   BAD_LINES["bad-mode"], line(rec("alpha", "root/dup.md"))]) + "\n"

NOTION = json.dumps({
    "n-one": {"master": "masters/a.md", "page_id": "pg-1", "url": "https://example.invalid/pg-1",
              "skip_patterns": ["^private"], "last_sync": "2026-10-02T00:00:00Z", "last_edited_time": "2026-10-03T00:00:00Z",
              "master_commit": "abc1234"},
    "n-two": {"master": "<TMP>/root/masters/c.md", "page_id": "pg-2", "published_at": "2026-10-04T00:00:00Z"},
    "n-skip": {"master": "masters/x.md"},
    "a-nondict": "ignored",
})
REGISTRY = json.dumps({
    "r-one": {"master": "masters/a.md", "gdoc_id": "doc-1", "account": "acct-a",
              "last_publish": {"at": "2026-10-05T00:00:00Z", "base_snapshot": "snaps/doc-1.txt",
                               "master_sha256": "f" * 64}},
    "r-two": {"master": "masters/d.md", "gdoc_id": "doc-2",
              "last_publish": {"at": "2026-10-06T00:00:00Z", "base_snapshot": "<TMP>/root/snaps/missing.txt"}},
    "r-never": {"master": "masters/e.md", "gdoc_id": "doc-3", "last_publish": None},
    "r-empty": {},
})
LEGACY = {"data/notion-shares.json": NOTION, "data/registry.json": REGISTRY,
          "root/snaps/doc-1.txt": "# Doc one\n\nBody “quoted” text.\n", "root/masters/a.md": "# A\n",
          "root/masters/c.md": "# C\n"}

LINK_CASES = [
    ("get-good", {"data/share-links.jsonl": STORE}, ("get", "alpha")),
    ("get-beta", {"data/share-links.jsonl": STORE}, ("get", "beta")),
    ("get-absent", {"data/share-links.jsonl": STORE}, ("get", "gamma")),
    ("get-no-file", {}, ("get", "alpha")),
    ("load-links", {"data/share-links.jsonl": STORE}, ("load_links",)),
    ("upsert-replace", {"data/share-links.jsonl": STORE}, ("upsert", rec("alpha", "root/new.md", master_commit="c0ffee1"))),
    ("upsert-append", {"data/share-links.jsonl": STORE}, ("upsert", rec("delta", owner_session="séss"))),
    ("upsert-fresh", {}, ("upsert", rec("first"))),
    ("upsert-invalid", {"data/share-links.jsonl": STORE}, ("upsert", rec("bad", mode="x"))),
    ("update-target", {"data/share-links.jsonl": STORE},
     ("update_target", "beta", "notion_page", "page-beta", {"state": "ok", "base_hash": "h1", "extra": [1, 2.0]})),
    ("update-target-dup", {"data/share-links.jsonl": STORE},
     ("update_target", "alpha", "notion_page", "page-alpha", {"last_error": "eé"})),
    ("update-target-absent", {"data/share-links.jsonl": STORE},
     ("update_target", "beta", "gdoc", "page-beta", {"state": "ok"})),
    ("update-target-malformed", {"data/share-links.jsonl": STORE},
     ("update_target", "b2", "notion_page", "page-b2", {"state": "ok"})),
    ("update-target-invalid", {"data/share-links.jsonl": STORE},
     ("update_target", "beta", "notion_page", "page-beta", {"state": "weird"})),
    ("set-master-commit", {"data/share-links.jsonl": STORE}, ("set_master_commit", "beta", "1234567")),
    ("legacy-records", LEGACY, ("legacy_records",)),
    ("import-legacy", dict(LEGACY, **{"data/share-links.jsonl": line(rec("r-two", "root/masters/d.md")) + "\n"}),
     ("import_legacy",)),
    ("ensure-legacy", LEGACY, ("ensure", "n-one")),
    ("ensure-absent", LEGACY, ("ensure", "nope")),
    ("ensure-malformed", dict(LEGACY, **{"data/share-links.jsonl": BAD_LINES["bad-mode"] + "\n"}), ("ensure", "b2")),
    ("find-link", dict(LEGACY, **{"data/share-links.jsonl": STORE}), ("find", "root/masters/a.md")),
    ("find-legacy", LEGACY, ("find", "root/masters/c.md")),
    ("find-none", LEGACY, ("find", "root/masters/zzz.md")),
] + [(f"get-malformed-{k}", {"data/share-links.jsonl": v + "\n"}, ("get", MALFORMED_ID.get(k, "x")))
     for k, v in BAD_LINES.items()]


def run_links():
    cases = []
    for name, files, op in LINK_CASES:
        tmp = tempfile.mkdtemp()
        seed(tmp, files)
        os.environ["DOC_SYNC_DIR"] = os.path.join(tmp, "data")
        base.ROOT = os.path.join(tmp, "root")
        result = error = None
        try:
            fn = op[0]
            if fn == "get":
                result = json.dumps(links.get(op[1]), sort_keys=True)
            elif fn == "load_links":
                result = [json.dumps(r, sort_keys=True) for r in links.load_links()]
            elif fn == "upsert":
                result = json.dumps(links.upsert(json.loads(json.dumps(op[1]).replace("<TMP>", tmp))), sort_keys=True)
            elif fn == "update_target":
                result = json.dumps(links.update_target(op[1], op[2], op[3], **op[4]), sort_keys=True)
            elif fn == "set_master_commit":
                result = json.dumps(links.set_master_commit(op[1], op[2]), sort_keys=True)
            elif fn == "legacy_records":
                result = [json.dumps(r) for r in links.legacy_records()]
            elif fn == "import_legacy":
                result = links.import_legacy()
            elif fn == "ensure":
                result = json.dumps(links.ensure(op[1]), sort_keys=True)
            elif fn == "find":
                result = links.find(os.path.join(tmp, op[1]))
        except links.LinkError as e:
            error = str(e)
        data = os.path.join(tmp, "data", "share-links.jsonl")
        cases.append({"name": name, "before": files, "op": list(op), "result": result, "error": error,
                      "store_after": mask(read_opt(data), tmp), "files": listing(tmp)})
        cases[-1]["result"] = json.loads(mask(json.dumps(result), tmp))
        shutil.rmtree(tmp)
    return cases


def dump(name, value):
    with open(os.path.join(OUT, name), "w", encoding="utf-8") as f:
        json.dump(value, f, indent=1, ensure_ascii=False)
        f.write("\n")


dump("requests_cases.json", run_requests())
dump("normalise_cases.json", run_normalise())
dump("links_cases.json", run_links())
