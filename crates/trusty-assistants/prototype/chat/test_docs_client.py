"""Page-side checks for the document picker dialog (#12595).

Why: a file picked from a configured root must attach through the composer's
one attach path (``attachFiles``, #12594), keep its 5 MB refusal, and the
picker must stay out of sight when no root is configured.
What: ``MarkupTests`` reads the declared markup. ``PickerClientTests`` runs
the page's own script under Node against the stand-in DOM of
``test_composer_client.py``; fetch answers from a test-only table of roots
and folders and records every read and attach upload. One run has two roots,
one has none.
Limits: no layout; ``test_layout.py`` opens the dialog in Chrome.
Skipped when ``node`` is not installed.
Run: ``python3 -m unittest -v test_docs_client`` from this directory.
"""

from __future__ import annotations

import json
import re
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

PAGE = Path(__file__).resolve().parent / "static" / "index.html"
BIG = 6 * 1024 * 1024

HARNESS = r"""
const fs = require("fs");
const html = fs.readFileSync(process.argv[2], "utf8");
const withRoots = process.argv[3] === "roots";
const code = html.slice(html.lastIndexOf("<script>") + 8, html.lastIndexOf("</script>"));
function node(tag) {
  const t = { tagName: String(tag).toLowerCase(), children: [], attrs: {}, dataset: {}, style: {}, l: {},
    hidden: false, value: "", disabled: false, checked: false, className: "", _text: "", scrollHeight: 32, open: false };
  const p = new Proxy(t, { get(o, k) { if (k in o) return o[k]; if (typeof k === "symbol") return undefined; return () => node("x"); } });
  t.append = (...xs) => xs.forEach((x) => t.children.push(typeof x === "string" ? text(x) : x));
  t.replaceChildren = (...xs) => { t.children = []; t.append(...xs); };
  t.setAttribute = (k, v) => { t.attrs[k] = String(v); };
  t.addEventListener = (k, f) => { t.l[k] = f; };
  t.showModal = () => { t.open = true; };
  t.close = () => { t.open = false; };
  t.classList = { add(c) { t.className = (t.className + " " + c).trim(); },
    remove(c) { t.className = t.className.split(" ").filter((x) => x && x !== c).join(" "); } };
  Object.defineProperty(t, "textContent", {
    get() { return t._text + t.children.map((c) => c.textContent).join(""); },
    set(v) { t.children = []; t._text = String(v); said.push(t._text); } });
  return p;
}
const said = []; // every textContent ever set, so an overwritten status line is still seen
const text = (s) => ({ tagName: "#text", children: [], textContent: String(s) });
const byId = {};
global.document = { getElementById: (id) => (byId[id] = byId[id] || node("div")),
  createElement: (tag) => node(tag), createElementNS: (ns, tag) => node(tag), createTextNode: text };
global.window = global;
global.EventSource = function () { this.addEventListener = () => {}; this.close = () => {}; };
const BIG = %BIG%;
const FOLDERS = {
  "0:": [{ name: "notes", dir: true, size: null }, { name: "a.md", dir: false, size: 5 }, { name: "big.pdf", dir: false, size: BIG }],
  "0:notes": [{ name: "b.txt", dir: false, size: 3 }],
  "1:": [{ name: "c.txt", dir: false, size: 4 }],
};
const uploads = [], reads = [], lists = [];
global.fetch = async (url, opts) => {
  const q = (k) => decodeURIComponent((new RegExp("[?&]" + k + "=([^&]*)").exec(url) || [])[1] || "");
  const m = /\/chat\/attach\?name=([^&]+)$/.exec(url);
  let body = { mode: "console", backend: "fixture", default: "uat", assistants: [{ id: "uat", name: "uat", instructions: "", answering: 0 }] };
  let blob = null;
  if (/chat\/history$/.test(url)) body = { backend: "fixture", turns: [] };
  if (url === "/api/docs/roots") body = { roots: withRoots ? [{ id: "0", name: "personal" }, { id: "1", name: "cto" }] : [] };
  if (url.startsWith("/api/docs/list")) { lists.push(q("root") + ":" + q("path")); body = { root: q("root"), path: q("path"), entries: FOLDERS[q("root") + ":" + q("path")] || [] }; }
  if (url.startsWith("/api/docs/read")) { reads.push(q("root") + ":" + q("path")); blob = new Blob(["x".repeat(q("path").length)]); }
  if (m) { uploads.push({ name: decodeURIComponent(m[1]), size: opts.body.size }); body = { id: "att" + uploads.length, name: decodeURIComponent(m[1]), size: opts.body.size }; }
  if (/chat\/turn$/.test(url)) body = { turn_id: "T1", attachments: [] };
  return { ok: true, status: 200, json: async () => body, blob: async () => blob };
};
const tick = () => new Promise((r) => setTimeout(r, 30));
const rows = () => byId["docs-list"].children;
const row = (name) => rows().find((r) => r.dataset.name === name);
const names = () => rows().map((r) => r.dataset.name + (r.dataset.kind === "dir" ? "/" : ""));
const pick = (name) => { const cb = row(name).children[0]; cb.checked = true; cb.onchange(); };
const out = {};
(async () => {
  new Function(code)();
  await tick();
  out.btn_hidden = byId["docs-btn"].hidden;
  byId["docs-btn"].onclick && byId["docs-btn"].onclick();
  await tick();
  out.open = document.getElementById("docs-dialog").open; // the no-roots page never touches it
  out.lists = lists.slice();
  if (withRoots) {
    out.root_options = byId["docs-root"].children.map((o) => o.value + "=" + o.textContent);
    out.top = names();
    out.attach_disabled_empty = byId["docs-attach"].disabled;
    pick("a.md"); pick("big.pdf");
    row("notes").children[0].onclick(); await tick();
    out.nested = names(); out.path = byId["docs-path"].textContent;
    pick("b.txt");
    byId["docs-up"].onclick(); await tick();
    out.up = names(); out.kept = row("a.md").children[0].checked;
    byId["docs-root"].value = "1"; byId["docs-root"].onchange(); await tick();
    out.other_root = names();
    out.count = byId["docs-count"].textContent;
    out.attach_disabled = byId["docs-attach"].disabled;
    byId["docs-attach"].onclick(); await tick(); await tick();
    out.closed = !byId["docs-dialog"].open;
    out.reads = reads; out.uploads = uploads; out.pending = byId.pending.children.length;
    out.status = byId.status.textContent;
    out.said = said;
    byId.text.value = "question"; byId.compose.onsubmit({ preventDefault() {} }); await tick();
    out.busy = byId["docs-btn"].disabled;
  }
  console.log(JSON.stringify(out));
})().catch((e) => { console.error(e); process.exit(1); });
""".replace("%BIG%", str(BIG))


def run_harness(mode: str) -> dict:
    with tempfile.TemporaryDirectory() as d:
        script = Path(d) / "harness.js"
        script.write_text(HARNESS)
        run = subprocess.run(["node", str(script), str(PAGE), mode], capture_output=True, text=True, timeout=60, check=False)
    assert run.returncode == 0, run.stderr
    return json.loads(run.stdout.strip().splitlines()[-1])


class MarkupTests(unittest.TestCase):
    def test_folder_button_sits_beside_attach_and_opens_a_labelled_dialog(self) -> None:
        page = PAGE.read_text(encoding="utf-8")
        boxed = re.search(r'<div id="compose-box">(.*?)</div>', page, re.S).group(1)
        btn = re.search(r'<button[^>]*id="docs-btn"[^>]*>', boxed)
        self.assertIsNotNone(btn, "no docs-btn in the composer box")
        self.assertIn('aria-label="Attach from documents"', btn.group(0))
        self.assertIn(" hidden", btn.group(0), "hidden until the server lists a root")
        ids = re.findall(r'<(?:button|textarea)[^>]*id="([^"]+)"', boxed)
        self.assertEqual(ids[:2], ["attach-btn", "docs-btn"])
        dialog = re.search(r'<dialog[^>]*id="docs-dialog"[^>]*>(.*?)</dialog>', page, re.S)
        self.assertIsNotNone(dialog, "no <dialog id=docs-dialog>")
        self.assertIn("Attach from documents", dialog.group(0))
        for part in ("docs-root", "docs-up", "docs-path", "docs-list", "docs-count", "docs-attach", "docs-cancel"):
            self.assertIn(f'id="{part}"', dialog.group(1), part)
        self.assertRegex(page, r"#docs-btn\[hidden\]\s*\{[^}]*display:\s*none")

    def test_more_menu_has_one_artifacts_entry_opening_the_docs_editor(self) -> None:
        """#12453: the header's More menu opens the one /docs editor as "Artifacts", hidden until a root is listed."""
        page = PAGE.read_text(encoding="utf-8")
        more = re.search(r'<div id="more"[^>]*>(.*?)\n  </div>\n</header>', page, re.S)
        self.assertIsNotNone(more, "no More popover in the header")
        links = re.findall(r'<a\b([^>]*)>([^<]*)</a>', more.group(1))
        self.assertEqual([text for _, text in links], ["Artifacts"])
        attrs = links[0][0]
        self.assertIn('href="/docs"', attrs)
        self.assertIn('id="docs-link"', attrs)
        self.assertRegex(attrs, r"\shidden\b")
        self.assertNotIn(">documents<", page)


@unittest.skipUnless(shutil.which("node"), "node is not installed")
class PickerClientTests(unittest.TestCase):
    got: dict
    bare: dict

    @classmethod
    def setUpClass(cls) -> None:
        cls.got = run_harness("roots")
        cls.bare = run_harness("none")

    def test_no_roots_keeps_the_button_hidden_and_lists_nothing(self) -> None:
        self.assertTrue(self.bare["btn_hidden"])
        self.assertFalse(self.bare["open"])
        self.assertEqual(self.bare["lists"], [])

    def test_opens_on_the_first_root_and_offers_every_root_by_id(self) -> None:
        self.assertFalse(self.got["btn_hidden"])
        self.assertTrue(self.got["open"])
        self.assertEqual(self.got["root_options"], ["0=personal", "1=cto"])
        self.assertEqual(self.got["top"], ["notes/", "a.md", "big.pdf"])
        self.assertTrue(self.got["attach_disabled_empty"])

    def test_navigates_into_a_folder_and_back_keeping_picks(self) -> None:
        self.assertEqual(self.got["nested"], ["b.txt"])
        self.assertIn("notes", self.got["path"])
        self.assertEqual(self.got["up"], ["notes/", "a.md", "big.pdf"])
        self.assertTrue(self.got["kept"], "a pick survives folder navigation")
        self.assertEqual(self.got["other_root"], ["c.txt"])
        self.assertIn("3", self.got["count"])
        self.assertFalse(self.got["attach_disabled"])

    def test_picks_attach_through_the_shared_attach_path(self) -> None:
        self.assertTrue(self.got["closed"])
        self.assertEqual(sorted(self.got["reads"]), ["0:a.md", "0:notes/b.txt"])
        self.assertEqual(sorted(u["name"] for u in self.got["uploads"]), ["a.md", "b.txt"])
        self.assertEqual(self.got["pending"], 2, "each pick shows as a pending chip")

    def test_a_pick_over_5_mb_is_refused_and_never_read(self) -> None:
        self.assertNotIn("0:big.pdf", self.got["reads"])
        self.assertNotIn("big.pdf", [u["name"] for u in self.got["uploads"]])
        self.assertIn("attach refused: big.pdf is over 5 MB", self.got["said"])

    def test_the_button_is_disabled_while_a_turn_runs(self) -> None:
        self.assertTrue(self.got["busy"])


if __name__ == "__main__":
    unittest.main(verbosity=2)
