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

    def reloads_over_textarea(self, box, release='box.value = ""'):
        """[reloads while `box` holds text, reloads after `release`], with the page's own draft test under the shim."""
        status, body = self.call("GET", "/")
        shim = re.search(r"<script>(.*?)</script>", body.decode(), re.S).group(1)
        src = open(PAGES[0], encoding="utf-8").read()
        block = re.search(r"/\* BEGIN listSkip \*/(.*?)/\* END listSkip \*/", src, re.S).group(1)
        js = r"""
let reloads = 0;
const box = Object.assign({ tagName: "TEXTAREA", readOnly: false, getClientRects() { return this.hidden ? [] : [1]; }, classList: { contains: () => false },
  closest(s) { return s === "dialog" && this.inDialog ? { open: true } : s === "details" && this.inDetails ? { open: true } : null; } }, JSON.parse(process.argv[3]));
const reader = { hidden: false }, edit = { hidden: !!box.editHidden };
global.window = { __stashDrafts() {} };
global.location = { reload() { reloads++; } };
global.document = { hidden: false, addEventListener() {}, removeEventListener() {},
  querySelectorAll: (s) => (s === "input, textarea" || (s === "textarea" && box.tagName === "TEXTAREA") ? [box] : []),
  getElementById: (id) => (id === "reader" ? reader : id === "rd-edit" ? edit : id === box.id ? box : null) };
global.fetch = async () => ({ ok: true, status: 200, headers: { get: (k) => (k === "X-Page-Rev" ? "ffffffffffffffff" : null) }, json: async () => ({ rev: "r", docs: [] }) });
(0, eval)(require("fs").readFileSync(process.argv[2], "utf8"));
eval(require("fs").readFileSync(process.argv[1], "utf8"));
(async () => {
  const db = await window.claude.use("db");
  await db.collection("items").get();
  const held = reloads;
  eval(process.argv[4]);
  await db.collection("items").get();
  console.log(JSON.stringify([held, reloads]));
  process.exit(0);
})();"""
        tmp = os.environ.get("TMPDIR", "/tmp")
        tag = f"{os.getpid()}-{uuid.uuid4().hex[:8]}"
        base, page = os.path.join(tmp, f"shim-ta-{tag}.js"), os.path.join(tmp, f"page-ta-{tag}.js")
        for path, text in ((base, shim), (page, block)):
            with open(path, "w") as f:
                f.write(text)
            self.addCleanup(os.unlink, path)
        r = subprocess.run(["node", "-e", js, base, page, json.dumps(box), release], capture_output=True, text=True, timeout=30)
        self.assertEqual(r.returncode, 0, r.stderr)
        return json.loads(r.stdout)

    @unittest.skipUnless(shutil.which("node"), "node not installed")
    def test_reader_editor_text_holds_the_reload(self):
        self.assertEqual(self.reloads_over_textarea({"id": "rd-ta", "value": "edited markdown"}), [0, 1])

    @unittest.skipUnless(shutil.which("node"), "node not installed")
    def test_secrets_paste_box_text_holds_the_reload(self):
        self.assertEqual(self.reloads_over_textarea({"className": "sx-paste-text", "value": "KEY=pasted"}), [0, 1])

    @unittest.skipUnless(shutil.which("node"), "node not installed")
    def test_reader_text_hidden_behind_preview_holds_the_reload_until_closed_or_cleared(self):
        box = {"id": "rd-ta", "value": "edited markdown", "hidden": True}   # Preview mode hides the textarea
        self.assertEqual(self.reloads_over_textarea(box, "reader.hidden = true"), [0, 1])
        self.assertEqual(self.reloads_over_textarea(box, 'box.value = ""'), [0, 1])

    @unittest.skipUnless(shutil.which("node"), "node not installed")
    def test_reader_text_left_after_the_edit_ends_does_not_hold_the_reload(self):
        box = {"id": "rd-ta", "value": "saved markdown", "hidden": True, "editHidden": True}   # Save/Cancel hid #rd-edit, the text stays
        self.assertEqual(self.reloads_over_textarea(box), [1, 1])

    @unittest.skipUnless(shutil.which("node"), "node not installed")
    def test_settings_field_changed_in_the_open_dialog_holds_the_reload(self):
        tz = {"tagName": "INPUT", "type": "text", "id": "set-tz", "inDialog": True, "__loaded": "America/New_York"}
        self.assertEqual(self.reloads_over_textarea(dict(tz, value="Europe/Paris")), [0, 1])
        self.assertEqual(self.reloads_over_textarea(dict(tz, value="America/New_York")), [1, 1])   # the loaded value is not a draft
        t = {"tagName": "INPUT", "type": "time", "id": "set-sleep-start", "inDialog": True, "__loaded": "23:00"}
        self.assertEqual(self.reloads_over_textarea(dict(t, value="23:00")), [1, 1])
        self.assertEqual(self.reloads_over_textarea(dict(t, value="22:15")), [0, 1])

    @unittest.skipUnless(shutil.which("node"), "node not installed")
    def test_ledger_steer_text_holds_the_reload(self):
        box = {"tagName": "INPUT", "type": "text", "inDetails": True, "__loaded": "", "value": "pause after the merge"}
        self.assertEqual(self.reloads_over_textarea(box), [0, 1])

    @unittest.skipUnless(shutil.which("node"), "node not installed")
    def test_project_confirm_name_holds_the_reload(self):
        box = {"tagName": "INPUT", "type": "text", "inDetails": True, "__loaded": "", "value": "acme/web"}
        self.assertEqual(self.reloads_over_textarea(box), [0, 1])

    @unittest.skipUnless(shutil.which("node"), "node not installed")
    def test_paste_box_text_on_a_hidden_tab_holds_the_reload(self):
        box = {"className": "sx-paste-text", "hidden": True, "inDetails": True, "__loaded": "", "value": "KEY=pasted"}
        self.assertEqual(self.reloads_over_textarea(box), [0, 1])


class TestPageStashesDrafts(unittest.TestCase):
    def test_page_stashes_and_restores_drafts_across_a_reload(self):
        for page in PAGES:
            src = open(page, encoding="utf-8").read()
            self.assertIn("window.__stashDrafts = ", src)
            self.assertIn('"aq-drafts"', src)


if __name__ == "__main__":
    unittest.main()
