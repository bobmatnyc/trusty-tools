"""Browser check for the document view (#12602), in headless Chrome.

Why: the acceptance criteria are about what the owner does on the page:
click a block, edit it, Esc to cancel, ask the assistant about one block,
accept or undo the reply, settle a conflict, and see another app's edit on
return to the window. Only a real browser runs that script end to end.
What: an in-process mock server with one temp ``--doc-root``; a test-only
handler also serves ``/probe.html`` from the same origin, which loads
``/docs?file=<absolute path of notes/plan.md>`` in an iframe (#12832: the
editor link an assistant gives, located through ``/api/docs/locate``) and
drives it through the DOM. Steps: edit block 3 and save; open block 1 and press Esc; open block 4,
change it on disk through the write route (a stand-in for another app),
then save, see the conflict panel and keep the typed text; ask on block 5,
accept the before/after diff, then undo it; change block 0 through the
route and fire ``focus`` on the window. The test reads the probe's record
and the file on disk after Chrome exits. A second probe loads bare
``/docs``, as the chat page's Artifacts entry does (#12453), and reads the
Open picker's listing, then picks a file and reads its blocks.
Limits: one width; layout is not measured here. Skipped when Chrome is not
installed.
Run: ``python3 -m unittest -v test_longform_browser`` from this directory.
"""

from __future__ import annotations

import html
import json
import os
import re
import subprocess
import sys
import tempfile
import threading
import unittest
import urllib.parse
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import doc_roots  # noqa: E402
import md_blocks  # noqa: E402
import server  # noqa: E402
from test_layout import chrome  # noqa: E402
from test_longform import DOC  # noqa: E402

server.ChatHandler.log_message = lambda *_args: None

PROBE = r"""<!doctype html><html><body>
<iframe id="f" style="width:1000px;height:900px;border:0" src="@SRC@"></iframe>
<pre id="out"></pre>
<script>
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const W = () => document.getElementById("f").contentWindow;
const D = () => W().document;
const blk = (i) => D().querySelector('.block[data-index="' + i + '"]');
const texts = () => [...D().querySelectorAll(".block .block-body")].map((b) => b.textContent);
const disk = async () => (await (await fetch("/api/docs/read?root=0&path=notes/plan.md")).text());
const loaded = async () => (await (await fetch("/api/docs/blocks?root=0&path=notes/plan.md")).json());
async function external(index, text) {
  const d = await loaded(), b = d.blocks[index];
  await fetch("/api/docs/block", { method: "POST", headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ root: "0", path: "notes/plan.md", file_hash: d.file_hash, block_hash: b.hash, index, text }) });
}
const out = {};
addEventListener("load", async () => {
  try {
    await sleep(800);
    out.first = texts();
    blk(3).querySelector(".block-body").click(); await sleep(100);
    out.edit_value = blk(3).querySelector("textarea.block-edit").value;
    blk(3).querySelector("textarea.block-edit").value = "Second, edited in the page.";
    blk(3).querySelector(".block-save").click(); await sleep(600);
    out.after_save = await disk();
    blk(1).querySelector(".block-body").click(); await sleep(100);
    const ta = blk(1).querySelector("textarea.block-edit");
    ta.value = "should be dropped";
    ta.dispatchEvent(new (W().KeyboardEvent)("keydown", { key: "Escape", bubbles: true }));
    await sleep(200);
    out.esc_editor_gone = !blk(1).querySelector("textarea.block-edit");
    out.after_esc = await disk();
    blk(4).querySelector(".block-body").click(); await sleep(100);
    blk(4).querySelector("textarea.block-edit").value = "Third, typed in the page.";
    await external(4, "Third, from another app.");
    blk(4).querySelector(".block-save").click(); await sleep(600);
    const c = D().querySelector(".conflict");
    out.conflict = c ? { disk: c.querySelector(".conflict-disk").textContent, mine: c.querySelector(".conflict-mine").textContent } : null;
    if (c) { c.querySelector(".conflict-keep-mine").click(); await sleep(600); }
    out.after_conflict = await disk();
    blk(5).querySelector(".block-ask").click(); await sleep(100);
    blk(5).querySelector(".ask-text").value = "make it formal";
    blk(5).querySelector(".ask-send").click(); await sleep(800);
    const diff = blk(5).querySelector(".diff");
    out.diff = diff ? { del: [...diff.querySelectorAll(".diff-del")].map((x) => x.textContent),
                        add: [...diff.querySelectorAll(".diff-add")].map((x) => x.textContent) } : null;
    out.before_accept = await disk();
    blk(5).querySelector(".ask-accept").click(); await sleep(600);
    out.after_accept = await disk();
    D().querySelector(".ask-undo").click(); await sleep(600);
    out.after_undo = await disk();
    await external(0, "# Heading, renamed elsewhere");
    W().dispatchEvent(new (W().Event)("focus")); await sleep(600);
    out.after_focus = texts();
  } catch (e) { out.error = String(e && e.stack || e); }
  document.getElementById("out").textContent = JSON.stringify(out);
});
</script></body></html>"""


# #12453: the Artifacts menu entry opens bare /docs; the page lists the root and a pick renders the file.
LIST_PROBE = r"""<!doctype html><html><body>
<iframe id="f" style="width:1000px;height:900px;border:0" src="/docs"></iframe>
<pre id="out"></pre>
<script>
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const D = () => document.getElementById("f").contentWindow.document;
const out = {};
addEventListener("load", async () => {
  try {
    await sleep(800);
    out.dialog_open = D().getElementById("pick-dialog").open;
    const items = [...D().querySelectorAll("#pick-list button")];
    out.listed = items.map((b) => b.textContent);
    const md = items.find((b) => b.textContent === "a.md");
    if (md) { md.click(); await sleep(600); }
    out.closed = !D().getElementById("pick-dialog").open;
    out.title = D().getElementById("doc-title").textContent;
    out.blocks = [...D().querySelectorAll(".block .block-body")].map((b) => b.textContent);
  } catch (e) { out.error = String(e && e.stack || e); }
  document.getElementById("out").textContent = JSON.stringify(out);
});
</script></body></html>"""


class ProbeHandler(server.ChatHandler):
    src = ""  # the iframe's document URL, set per run

    def do_GET(self) -> None:  # noqa: N802
        if self.path in ("/probe.html", "/list-probe.html"):
            probe = PROBE.replace("@SRC@", html.escape(self.src)) if self.path == "/probe.html" else LIST_PROBE
            self._send_bytes(200, probe.encode("utf-8"), "text/html; charset=utf-8")
            return
        super().do_GET()


def run_probe(root: Path, run: Path, probe: str, src: str = "") -> dict:
    """Serve ``root`` as the only doc root, load ``probe`` in headless Chrome, answer its JSON record.

    ``src`` is the iframe URL ``/probe.html`` loads (#12832); ``/list-probe.html`` fixes its own.
    """
    srv = server.make_server(port=0, delay=0.0, run_dir=run)
    srv.RequestHandlerClass = ProbeHandler
    ProbeHandler.src = src
    srv.doc_roots = doc_roots.DocRoots([root])
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    try:
        url = "http://127.0.0.1:%d%s" % (srv.server_address[1], probe)
        with tempfile.TemporaryDirectory() as d:
            done = subprocess.run(
                [chrome(), "--headless=new", "--disable-gpu", "--no-first-run", "--no-default-browser-check",
                 "--use-mock-keychain", "--password-store=basic", "--disable-extensions", f"--user-data-dir={d}/profile",
                 "--window-size=1200,1000", "--virtual-time-budget=20000", "--dump-dom", url],
                capture_output=True, text=True, timeout=120, check=False,
            )
    finally:
        srv.shutdown()
        srv.server_close()
    m = re.search(r'<pre id="out">([^<]*)</pre>', done.stdout)
    assert m and m.group(1), f"no probe output; stderr: {done.stderr[-500:]}"
    return json.loads(html.unescape(m.group(1)))


@unittest.skipUnless(chrome(), "Chrome is not installed")
class DocumentViewBrowserTests(unittest.TestCase):
    got: dict
    disk: bytes

    @classmethod
    def setUpClass(cls) -> None:
        tmp = tempfile.TemporaryDirectory(prefix="ta-longform-ui-")
        cls.addClassCleanup(tmp.cleanup)
        base = Path(tmp.name)
        (base / "root" / "notes").mkdir(parents=True)
        doc = base / "root" / "notes" / "plan.md"
        doc.write_bytes(DOC + b"\nFourth paragraph.\n")
        # #12832: open the document as an assistant's editor link names it, by absolute path.
        src = "/docs?file=" + urllib.parse.quote(os.path.realpath(doc), safe="/-._~")
        cls.got = run_probe(base / "root", base / "run", "/probe.html", src)
        cls.disk = doc.read_bytes()
        cls.start = DOC + b"\nFourth paragraph.\n"

    def test_the_page_renders_one_element_per_block(self) -> None:
        self.assertNotIn("error", self.got)
        self.assertEqual(len(self.got["first"]), len(md_blocks.split(self.start)))

    def test_a_click_opens_the_blocks_markdown_and_save_writes_only_that_block(self) -> None:
        self.assertEqual(self.got["edit_value"], "Second paragraph,\nwith two lines.")
        target = md_blocks.split(self.start)[3]
        want = self.start[:target.start] + b"Second, edited in the page." + self.start[target.end:]
        self.assertEqual(self.got["after_save"], want.decode())

    def test_esc_cancels_without_a_write(self) -> None:
        self.assertTrue(self.got["esc_editor_gone"])
        self.assertEqual(self.got["after_esc"], self.got["after_save"])

    def test_a_conflict_shows_disk_against_mine_and_keep_mine_writes_mine(self) -> None:
        self.assertEqual(self.got["conflict"], {"disk": "Third, from another app.", "mine": "Third, typed in the page."})
        self.assertIn("Third, typed in the page.", self.got["after_conflict"])
        self.assertNotIn("from another app", self.got["after_conflict"])

    def test_a_block_prompt_shows_a_diff_then_accept_writes_and_undo_restores(self) -> None:
        self.assertEqual(self.got["diff"]["del"], ["Fourth paragraph."])
        self.assertTrue(self.got["diff"]["add"])
        self.assertEqual(self.got["before_accept"], self.got["after_conflict"])
        self.assertIn(self.got["diff"]["add"][0], self.got["after_accept"])
        self.assertNotIn("Fourth paragraph.", self.got["after_accept"])
        self.assertEqual(self.got["after_undo"], self.got["after_conflict"])

    def test_window_focus_reloads_another_apps_edit(self) -> None:
        self.assertEqual(self.got["after_focus"][0], "# Heading, renamed elsewhere")
        self.assertTrue(self.disk.startswith(b"# Heading, renamed elsewhere\n"))


@unittest.skipUnless(chrome(), "Chrome is not installed")
class ArtifactsListBrowserTests(unittest.TestCase):
    """#12453: bare ``/docs`` with one root lists that folder's folders and ``.md`` files, and a pick renders."""

    got: dict

    @classmethod
    def setUpClass(cls) -> None:
        tmp = tempfile.TemporaryDirectory(prefix="ta-artifacts-ui-")
        cls.addClassCleanup(tmp.cleanup)
        base = Path(tmp.name)
        root = base / "root"
        (root / "notes").mkdir(parents=True)
        (root / "a.md").write_bytes(b"# A\n\nFirst paragraph.\n")
        (root / "b.txt").write_bytes(b"not markdown\n")
        (root / ".hidden.md").write_bytes(b"# hidden\n")
        cls.got = run_probe(root, base / "run", "/list-probe.html")

    def test_bare_docs_opens_the_picker_on_the_roots_folders_and_md_files(self) -> None:
        self.assertNotIn("error", self.got)
        self.assertTrue(self.got["dialog_open"])
        self.assertEqual(self.got["listed"], ["notes/", "a.md"])

    def test_picking_a_file_renders_its_blocks(self) -> None:
        self.assertTrue(self.got["closed"])
        self.assertTrue(self.got["title"].endswith("/ a.md"), self.got["title"])
        self.assertEqual(self.got["blocks"], ["# A", "First paragraph."])


if __name__ == "__main__":
    unittest.main(verbosity=2)
