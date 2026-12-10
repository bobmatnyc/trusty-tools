"""The shared Markdown editor on the docs page, as the server serves it (#13102).

Why: the page loads the CodeMirror bundle from ``/design/md-editor.js``. Only
that file of the component may be served, its URL must change with its bytes,
and a missing bundle must leave the page working on the textarea, not answer
500. A long document must open fast and hold a capped number of live views.
What: ``ServedBundleTests`` fetch the page and the bundle through the
prototype's HTTP handler, including from a source tree with no bundle.
``PageSourceTests`` read ``static/docs.html``. ``LongDocumentBrowserTests``
opens a 500-block file in headless Chrome and scrolls through it.
Limits: headless Chrome here draws no frames, so the browser test uses the
layout-based observer ``test_longform_browser.GEO_IO``, not the browser's own.
Run: ``python3 -m unittest -v test_md_editor`` from this directory.
"""

from __future__ import annotations

import hashlib
import re
import sys
import tempfile
import unittest
import urllib.error
import urllib.request
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import design_assets  # noqa: E402
import doc_write_routes  # noqa: E402
from test_assistants import MockCase  # noqa: E402
from test_layout import chrome  # noqa: E402
from test_longform_browser import GEO_IO, ProbeHandler, run_probe  # noqa: E402

URL = "/design/md-editor.js"
BUNDLE = design_assets.REPO_ROOT / design_assets.MD_EDITOR
# #13102 AC7 "initial page weight matches a recorded baseline". Recorded at d248440abf, the
# commit before the editor: docs.html was 20718 bytes and requested these three /design/
# assets. AC7 guards against loading the editor before first use; +3520 B is the recorded
# inline loader and textarea fallback, so the page may not exceed their sum (a ceiling).
# A change to any of these numbers is a decision: record the new value in the same commit.
BASELINE_ASSETS = {"/design/favicon.svg", "/design/tokens.css", "/design/foundry.css"}
BASELINE_PAGE_BYTES = 20718
EDITOR_LOADER_BYTES = 3520
LIVE_CAP = 40  # the cap docs.html passes to createLazyViews
OPEN_BOUND_MS = 5000  # 500 blocks rendered and the first read views mounted


def fetch(base: str, url: str) -> tuple[int, bytes, str]:
    try:
        with urllib.request.urlopen(base + url, timeout=5) as r:
            return r.status, r.read(), r.headers["Content-Type"]
    except urllib.error.HTTPError as e:
        with e:
            return e.code, e.read(), e.headers["Content-Type"]


class ServedBundleTests(MockCase):
    def test_the_page_names_the_bundle_with_its_content_hash_and_it_is_served(self) -> None:
        v = hashlib.sha256(BUNDLE.read_bytes()).hexdigest()[:12]
        status, page, _ = fetch(self.base, "/docs")
        self.assertEqual(status, 200)
        self.assertIn(f'content="{URL}?v={v}"'.encode(), page)
        status, body, ctype = fetch(self.base, f"{URL}?v={v}")
        self.assertEqual((status, ctype), (200, "text/javascript; charset=utf-8"))
        self.assertEqual(body, BUNDLE.read_bytes())

    def test_only_the_bundle_is_served_from_the_component(self) -> None:
        for url in (
            "/design/md-editor/package.json",
            "/design/components/md-editor/src/mdEditor.js",
            "/design/components/md-editor/bundle/md-editor.js",
            "/design/md-editor.js/../tokens.css",
            "/design/node_modules/@codemirror/view/dist/index.js",
        ):
            self.assertEqual(fetch(self.base, url)[0], 404, url)

    def test_a_missing_bundle_is_404_and_the_page_still_loads(self) -> None:
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            for url, (rel, _) in design_assets.ASSETS.items():
                if url != URL:
                    (root / rel).parent.mkdir(parents=True, exist_ok=True)
                    (root / rel).write_bytes(b"/* fixture */")
            saved = design_assets.REPO_ROOT
            design_assets.REPO_ROOT = root
            try:
                status, page, _ = fetch(self.base, "/docs")
                self.assertEqual(status, 200)
                self.assertIn(f'content="{URL}"'.encode(), page)
                self.assertEqual(fetch(self.base, URL)[0], 404)
            finally:
                design_assets.REPO_ROOT = saved


class PageSourceTests(unittest.TestCase):
    page = doc_write_routes.PAGE.read_text(encoding="utf-8")

    def test_no_html_sinks_in_the_page(self) -> None:
        self.assertIsNone(re.search(r"innerHTML|outerHTML|insertAdjacentHTML", self.page))

    def test_the_editor_loads_on_first_use_and_the_page_keeps_its_baseline_weight(self) -> None:
        self.assertNotIn("<script src", self.page)
        self.assertNotIn('rel="modulepreload"', self.page)
        self.assertEqual(self.page.count("import("), 1, "one dynamic import, behind md()")
        loaded = set(re.findall(r'(?:href|src)="(/design/[^"]+)"', self.page))
        self.assertEqual(loaded, BASELINE_ASSETS, "no request added before the first view or edit")
        self.assertLessEqual(len(self.page.encode()), BASELINE_PAGE_BYTES + EDITOR_LOADER_BYTES)


LONG_PROBE = r"""<!doctype html><html><body>
<iframe id="f" style="width:1000px;height:900px;border:0" src="/docs?root=0&amp;path=long.md"></iframe>
<pre id="out"></pre>
<script>
@GEO_IO@
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const W = () => document.getElementById("f").contentWindow;
const D = () => W().document;
const live = () => D().querySelectorAll("#blocks .block.has-view").length;
const t0 = performance.now();
const out = { live: [] };
addEventListener("load", async () => {
  try {
    while (D().querySelectorAll("#blocks .block").length < 500 && performance.now() - t0 < 10000) await sleep(20);
    geometryIO(W());
    W().dispatchEvent(new (W().Event)("focus"));
    while (!live() && performance.now() - t0 < 10000) await sleep(20);
    out.open_ms = performance.now() - t0;
    out.blocks = D().querySelectorAll("#blocks .block").length;
    const h = D().documentElement.scrollHeight;
    for (const f of [0, 0.25, 0.5, 0.75, 1, 0.1]) {
      W().scrollTo(0, f * h); W().__ioCheck(); await sleep(50);
      out.live.push(live());
      if (f === 1) out.last_mounted = !!D().querySelector('#blocks .block[data-index="499"].has-view');
    }
  } catch (e) { out.error = String(e && e.stack || e); }
  document.getElementById("out").textContent = JSON.stringify(out);
});
</script></body></html>"""


class LongProbeHandler(ProbeHandler):
    def do_GET(self) -> None:  # noqa: N802
        if self.path == "/long-probe.html":
            self._send_bytes(200, LONG_PROBE.replace("@GEO_IO@", GEO_IO).encode("utf-8"), "text/html; charset=utf-8")
            return
        super().do_GET()


@unittest.skipUnless(chrome(), "Chrome is not installed")
class LongDocumentBrowserTests(unittest.TestCase):
    """#13102 AC10: 500 blocks open within OPEN_BOUND_MS and never hold more than LIVE_CAP read views."""

    got: dict

    @classmethod
    def setUpClass(cls) -> None:
        tmp = tempfile.TemporaryDirectory(prefix="ta-md-editor-ui-")
        cls.addClassCleanup(tmp.cleanup)
        base = Path(tmp.name)
        (base / "root").mkdir()
        text = "".join(f"Paragraph {i} with **bold** and `code`.\n\n" for i in range(500))
        (base / "root" / "long.md").write_text(text, encoding="utf-8")
        cls.got = run_probe(base / "root", base / "run", "/long-probe.html", handler=LongProbeHandler)

    def test_500_blocks_open_within_the_bound(self) -> None:
        self.assertNotIn("error", self.got)
        self.assertEqual(self.got["blocks"], 500)
        self.assertLess(self.got["open_ms"], OPEN_BOUND_MS)

    def test_live_read_views_stay_capped_while_scrolling(self) -> None:
        self.assertTrue(all(0 < n <= LIVE_CAP for n in self.got["live"]), self.got["live"])
        self.assertTrue(self.got["last_mounted"], "the view at the end mounted on scroll")


if __name__ == "__main__":
    unittest.main(verbosity=2)
