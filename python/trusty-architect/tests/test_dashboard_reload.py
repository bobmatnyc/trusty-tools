"""A stale dashboard tab reloads itself once when the served index.html changes (owner 2026-10-09).

The server puts the page's content hash in an X-Page-Rev header on every API response and embeds the hash the
page was served with; the shim reloads once when they differ, after the page stashed its unsent drafts.
Test: scripts/test_dashboard_reload.py
"""
import json
import os
import re
import shutil
import subprocess
import sys
import unittest
import uuid

sys.path.insert(0, os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "scripts"))
from test_dashboard_store import ServerCase  # noqa: E402
from test_dashboard_progress import PAGES  # noqa: E402


class TestPageRev(ServerCase):
    def rev(self, path="/api/items"):
        import urllib.request
        with urllib.request.urlopen(f"http://127.0.0.1:{self.port}{path}", timeout=5) as r:
            return r.headers.get("X-Page-Rev")

    def test_header_is_the_page_hash_and_changes_with_the_file(self):
        a = self.rev()
        self.assertRegex(a or "", r"^[0-9a-f]{16}$")
        self.assertEqual(self.rev("/api/meta/state"), a)
        with open(self.page, "a") as f:
            f.write("<!-- edited -->")
        os.utime(self.page, (1, 1e9 + 5))   # defeat an mtime cache on a coarse clock
        self.assertNotEqual(self.rev(), a)

    def test_served_page_embeds_the_rev_it_was_served_with(self):
        status, body = self.call("GET", "/")
        self.assertIn(f'var PAGE_REV = "{self.rev()}"', body.decode())

    @unittest.skipUnless(shutil.which("node"), "node not installed")
    def test_shim_stashes_drafts_and_reloads_once_on_a_changed_rev(self):
        status, body = self.call("GET", "/")
        shim = re.search(r"<script>(.*?)</script>", body.decode(), re.S).group(1)
        rev = re.search(r'var PAGE_REV = "([0-9a-f]+)"', shim).group(1)
        js = r"""
let reloads = 0, stashed = 0, cur = process.argv[2];
global.window = { __stashDrafts() { stashed++; } };
global.location = { reload() { reloads++; } };
global.document = { hidden: false, addEventListener() {}, removeEventListener() {} };
global.fetch = async () => ({ ok: true, status: 200, headers: { get: (k) => (k === "X-Page-Rev" ? cur : null) }, json: async () => ({ rev: "r", docs: [] }) });
eval(require("fs").readFileSync(process.argv[1], "utf8"));
(async () => {
  const db = await window.claude.use("db");
  await db.collection("items").get(); await db.collection("items").get();
  const same = [reloads, stashed];
  cur = "ffffffffffffffff";
  await db.collection("items").get(); await db.collection("items").get();
  console.log(JSON.stringify([same, reloads, stashed]));
  process.exit(0);
})();"""
        base = os.path.join(os.environ.get("TMPDIR", "/tmp"), f"shim-{os.getpid()}.js")
        with open(base, "w") as f:
            f.write(shim)
        self.addCleanup(os.unlink, base)
        r = subprocess.run(["node", "-e", js, base, rev], capture_output=True, text=True, timeout=30)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(json.loads(r.stdout), [[0, 0], 1, 1])

    @unittest.skipUnless(shutil.which("node"), "node not installed")
    def test_shim_waits_to_reload_while_a_text_field_holds_a_draft(self):
        status, body = self.call("GET", "/")
        shim = re.search(r"<script>(.*?)</script>", body.decode(), re.S).group(1)
        js = r"""
let reloads = 0;
const box = { tagName: "TEXTAREA", type: "textarea", value: "half-typed answer" };
global.window = { __stashDrafts() {} };
global.location = { reload() { reloads++; } };
global.document = { hidden: false, addEventListener() {}, removeEventListener() {}, querySelectorAll: () => [box] };
global.fetch = async () => ({ ok: true, status: 200, headers: { get: (k) => (k === "X-Page-Rev" ? "ffffffffffffffff" : null) }, json: async () => ({ rev: "r", docs: [] }) });
eval(require("fs").readFileSync(process.argv[1], "utf8"));
(async () => {
  const db = await window.claude.use("db");
  await db.collection("items").get(); await db.collection("items").get();
  const held = reloads;
  box.value = "";
  await db.collection("items").get();
  console.log(JSON.stringify([held, reloads]));
  process.exit(0);
})();"""
        base = os.path.join(os.environ.get("TMPDIR", "/tmp"), f"shim-draft-{os.getpid()}.js")
        with open(base, "w") as f:
            f.write(shim)
        self.addCleanup(os.unlink, base)
        r = subprocess.run(["node", "-e", js, base], capture_output=True, text=True, timeout=30)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(json.loads(r.stdout), [0, 1])   # no reload over a draft; one reload once it is empty

    @unittest.skipUnless(shutil.which("node"), "node not installed")
    def test_shim_reloads_when_only_a_filter_box_holds_text(self):
        status, body = self.call("GET", "/")
        shim = re.search(r"<script>(.*?)</script>", body.decode(), re.S).group(1)
        js = r"""
let reloads = 0;
const filters = [{ tagName: "INPUT", type: "search", className: "pf-input", value: "decisions" }, { tagName: "INPUT", type: "text", id: "pj-find", value: "acme" }];
global.window = { __stashDrafts() {} };
global.location = { reload() { reloads++; } };
global.document = { hidden: false, addEventListener() {}, removeEventListener() {}, querySelectorAll: (s) => (s.indexOf("form") >= 0 ? [] : filters) };
global.fetch = async () => ({ ok: true, status: 200, headers: { get: (k) => (k === "X-Page-Rev" ? "ffffffffffffffff" : null) }, json: async () => ({ rev: "r", docs: [] }) });
eval(require("fs").readFileSync(process.argv[1], "utf8"));
(async () => {
  const db = await window.claude.use("db");
  await db.collection("items").get();
  console.log(JSON.stringify(reloads));
  process.exit(0);
})();"""
        base = os.path.join(os.environ.get("TMPDIR", "/tmp"), f"shim-filter-{os.getpid()}.js")
        with open(base, "w") as f:
            f.write(shim)
        self.addCleanup(os.unlink, base)
        r = subprocess.run(["node", "-e", js, base], capture_output=True, text=True, timeout=30)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(json.loads(r.stdout), 1)   # a saved filter is not a draft: the reload still fires

    def rule(self, fields, steps):
        """Reloads after each step, with the shim's checkRev reading the page's own draft rule (listSkip block).

        `fields` are element props; `steps` are JS snippets run in order, each followed by one API call.
        Helpers: type(el, v) is a trusted input event, write(el, v) is a page write plus an untrusted input event.
        """
        status, body = self.call("GET", "/")
        shim = re.search(r"<script>(.*?)</script>", body.decode(), re.S).group(1)
        src = open(PAGES[0], encoding="utf-8").read()
        block = re.search(r"/\* BEGIN listSkip \*/(.*?)/\* END listSkip \*/", src, re.S).group(1)
        js = r"""
let reloads = 0;
const listeners = [];
const mk = (o) => Object.assign({ tagName: "INPUT", type: "text", id: "", value: "", readOnly: false,
  classList: { contains: (c) => (o.cls || []).indexOf(c) >= 0 }, getClientRects: () => [1], closest: () => null }, o);
const els = JSON.parse(process.argv[3]).map(mk), box = els[0];
const fire = (el, isTrusted) => listeners.filter((l) => l[0] === "input").forEach((l) => l[1]({ type: "input", isTrusted, target: el }));
const type = (el, v) => { el.value = v; fire(el, true); };
const write = (el, v) => { el.value = v; fire(el, false); };
global.window = { __stashDrafts() {} };
global.location = { reload() { reloads++; } };
global.document = { hidden: false, addEventListener(t, f) { listeners.push([t, f]); }, removeEventListener() {},
  querySelectorAll: (s) => (s === "input, textarea" ? els : []) };
global.fetch = async () => ({ ok: true, status: 200, headers: { get: (k) => (k === "X-Page-Rev" ? "ffffffffffffffff" : null) }, json: async () => ({ rev: "r", docs: [] }) });
(0, eval)(require("fs").readFileSync(process.argv[2], "utf8"));
eval(require("fs").readFileSync(process.argv[1], "utf8"));
(async () => {
  const db = await window.claude.use("db"), out = [];
  for (const step of JSON.parse(process.argv[4])) { eval(step); await db.collection("items").get(); out.push(reloads); }
  console.log(JSON.stringify(out));
  process.exit(0);
})();"""
        tmp = os.environ.get("TMPDIR", "/tmp")
        tag = f"{os.getpid()}-{uuid.uuid4().hex[:8]}"
        base, page = os.path.join(tmp, f"shim-rule-{tag}.js"), os.path.join(tmp, f"page-rule-{tag}.js")
        for path, text in ((base, shim), (page, block)):
            with open(path, "w") as f:
                f.write(text)
            self.addCleanup(os.unlink, path)
        r = subprocess.run(["node", "-e", js, base, page, json.dumps(fields), json.dumps(steps)], capture_output=True, text=True, timeout=30)
        self.assertEqual(r.returncode, 0, r.stderr)
        return json.loads(r.stdout)

    @unittest.skipUnless(shutil.which("node"), "node not installed")
    def test_typed_text_in_every_editor_holds_the_reload_until_cleared(self):
        for name, el in EDITORS:
            with self.subTest(editor=name):
                self.assertEqual(self.rule([el], ['type(box, "typed by the viewer")', 'type(box, "")']), [0, 1])

    @unittest.skipUnless(shutil.which("node"), "node not installed")
    def test_page_written_text_in_every_editor_does_not_hold_the_reload(self):
        for name, el in EDITORS:
            with self.subTest(editor=name, how="prefilled"):
                self.assertEqual(self.rule([dict(el, value="filled by the page")], [""]), [1])
            with self.subTest(editor=name, how="page write after typing"):   # an untrusted input event never records
                self.assertEqual(self.rule([el], ['type(box, "typed")', 'write(box, "written by the page")']), [0, 1])

    @unittest.skipUnless(shutil.which("node"), "node not installed")
    def test_typed_text_in_a_search_or_filter_box_does_not_hold_the_reload(self):
        for el in FILTERS:
            with self.subTest(field=el):
                self.assertEqual(self.rule([el], ['type(box, "decisions")']), [1])

    @unittest.skipUnless(shutil.which("node"), "node not installed")
    def test_read_only_text_does_not_hold_the_reload(self):
        self.assertEqual(self.rule([{"tagName": "TEXTAREA", "readOnly": True}], ['type(box, "copied")']), [1])

    @unittest.skipUnless(shutil.which("node"), "node not installed")
    def test_settings_repaint_leaves_no_stale_draft(self):
        tz = {"id": "set-tz", "value": "America/New_York"}
        # The viewer types a zone; change saves it; the repaint writes the saved zone back through fillField.
        self.assertEqual(self.rule([tz], ['type(box, "Europe/Paris")', 'fillField(box, "Europe/Paris")']), [0, 1])
        # A repaint that writes another zone ends the draft too.
        self.assertEqual(self.rule([tz], ['type(box, "Europe/Paris")', 'fillField(box, "America/New_York")']), [0, 1])

    def test_page_writes_settings_and_ends_reader_edits_without_a_typed_mark(self):
        src = open(PAGES[0], encoding="utf-8").read()
        paint = re.search(r"\n  function paintSettings\(\) \{(.*?)\n  \}\n", src, re.S).group(1)
        for name in ("tz", "s0", "bt"):
            self.assertRegex(paint, r"fillField\(%s, " % name)
            self.assertNotRegex(paint, r"\b%s\.value = " % name)
        end = re.search(r"\n  function editEnd\(\) \{(.*?)\n  \}\n", src, re.S).group(1)
        self.assertIn('delete $("rd-ta").__typed', end)
        for gone in ("typedTextarea", "readerDraft", "openEdit", "__loaded", "focusin"):
            self.assertNotIn(gone, re.search(r"/\* BEGIN listSkip \*/(.*?)/\* END listSkip \*/", src, re.S).group(1))


# The user editors that can hold a draft: [name, element props].
EDITORS = [
    ("reader editor", {"tagName": "TEXTAREA", "id": "rd-ta"}),
    ("reader editor behind Preview", {"tagName": "TEXTAREA", "id": "rd-ta", "hidden": True}),
    ("secrets paste box", {"tagName": "TEXTAREA", "cls": ["sx-paste-text"]}),
    ("settings time zone", {"id": "set-tz"}),
    ("settings sleep start", {"type": "time", "id": "set-sleep-start"}),
    ("settings brief time", {"type": "time", "id": "set-brief-time"}),
    ("ledger steer box", {"id": "steer-T01"}),
    ("project confirm box", {"id": "pj-confirm-acme"}),
    ("row answer", {"id": "other-D01"}),
    ("row note", {"id": "note-D01"}),
    ("cancel note", {"id": "cancel-note-T01"}),
]
FILTERS = [
    {"type": "search", "id": "q-qa"},
    {"type": "search", "id": "nav-search"},
    {"type": "search"},
    {"type": "search", "cls": ["pf-input"]},
    {"id": "pj-find"},
    {"id": "lib-filter"},
]


class TestPageStashesDrafts(unittest.TestCase):
    def test_page_stashes_and_restores_drafts_across_a_reload(self):
        for page in PAGES:
            src = open(page, encoding="utf-8").read()
            self.assertIn("window.__stashDrafts = ", src)
            self.assertIn('"aq-drafts"', src)


if __name__ == "__main__":
    unittest.main()
