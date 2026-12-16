"""The shared Markdown editor on the docs page, as the server serves it (#13102).

Why: the page loads the CodeMirror bundle from ``/design/md-editor.js``. Only
that file of the component may be served, its URL must change with its bytes,
and a missing bundle must leave the page working on the textarea, not answer
500. A long document must open fast and hold a capped number of live views.
What: ``ServedBundleTests`` fetch the page and the bundle through the
prototype's HTTP handler, including from a source tree with no bundle.
``PageSourceTests`` read ``static/docs.html``. ``LongDocumentBrowserTests``
opens a 500-block file in headless Chrome and scrolls through it.
``MathAndTexBrowserTests`` checks TeX math as MathML in the read view and a
``.tex`` file opened as read-only source.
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
# The read-only .tex source view (openTex, the #doc-ask wrapper, the picker's .tex filter): +1131 B,
# recorded at the commit that added it. It loads nothing before first use either.
TEX_VIEW_BYTES = 1131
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
        self.assertLessEqual(len(self.page.encode()), BASELINE_PAGE_BYTES + EDITOR_LOADER_BYTES + TEX_VIEW_BYTES)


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


# TeX math in the read view (md-editor src/math.js, shipped in the bundle), then a .tex file,
# which opens as read-only source text: no typesetting, no edit, no Ask.
MATH_PROBE = r"""<!doctype html><html><body>
<iframe id="f" style="width:1000px;height:900px;border:0" src="/docs?root=0&amp;path=math.md"></iframe>
<pre id="out"></pre>
<script>
@GEO_IO@
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const W = () => document.getElementById("f").contentWindow;
const D = () => W().document;
const t0 = performance.now();
const until = async (f) => { while (!f() && performance.now() - t0 < 15000) await sleep(20); };
const all = (sel) => [...D().querySelectorAll(sel)];
const out = {};
addEventListener("load", async () => {
  try {
    await until(() => D().querySelectorAll("#blocks .block").length >= 3);
    geometryIO(W());
    W().dispatchEvent(new (W().Event)("focus"));
    await until(() => D().querySelectorAll("#blocks .md-read").length >= 3);
    out.inline_ns = all(".md-read p span.md-math > math").map((m) => m.namespaceURI);
    out.block = all(".md-read div.md-math-block > math[display=block]").length;
    out.block_width = out.block ? D().querySelector(".md-math-block > math").getBoundingClientRect().width : 0;
    out.errors = all(".md-read .md-math-error").map((e) => e.textContent);
    out.code = all(".md-read code").map((c) => c.textContent);
    W().location.href = "/docs?root=0&path=paper.tex";
    await until(() => { try { return !!D().querySelector("#blocks .tex-source"); } catch (e) { return false; } });
    const pre = D().querySelector("#blocks .tex-source pre");
    out.tex = pre ? pre.textContent : null;
    out.tex_font = pre ? W().getComputedStyle(pre).fontFamily : "";
    out.tex_elements = pre ? pre.querySelectorAll("*").length : -1;
    out.tex_math = all("#blocks math, #blocks .md-read").length;
    out.tex_title = D().getElementById("doc-title").textContent;
    out.ask_hidden = D().getElementById("doc-ask").hidden;
  } catch (e) { out.error = String(e && e.stack || e); }
  document.getElementById("out").textContent = JSON.stringify(out);
});
</script></body></html>"""

MATH_DOC = r"""Energy $E = mc^2$ holds.

$$
\sum_{i=1}^{n} i = \frac{n(n+1)}{2}
$$

Bad $\frac{a$ stays, and `$code$` is code.
"""
TEX_DOC = "\\documentclass{article}\n\\begin{document}\n<b>not html</b> & $x^2$\n\\end{document}\n"


class MathProbeHandler(ProbeHandler):
    def do_GET(self) -> None:  # noqa: N802
        if self.path == "/math-probe.html":
            self._send_bytes(200, MATH_PROBE.replace("@GEO_IO@", GEO_IO).encode("utf-8"), "text/html; charset=utf-8")
            return
        super().do_GET()


@unittest.skipUnless(chrome(), "Chrome is not installed")
class MathAndTexBrowserTests(unittest.TestCase):
    """TeX math renders as MathML in the read view; a .tex file opens as read-only source."""

    got: dict

    @classmethod
    def setUpClass(cls) -> None:
        tmp = tempfile.TemporaryDirectory(prefix="ta-md-math-ui-")
        cls.addClassCleanup(tmp.cleanup)
        base = Path(tmp.name)
        (base / "root").mkdir()
        (base / "root" / "math.md").write_text(MATH_DOC, encoding="utf-8")
        (base / "root" / "paper.tex").write_text(TEX_DOC, encoding="utf-8")
        cls.got = run_probe(base / "root", base / "run", "/math-probe.html", handler=MathProbeHandler)

    def test_inline_and_block_math_render_as_laid_out_mathml(self) -> None:
        self.assertNotIn("error", self.got)
        self.assertEqual(self.got["inline_ns"], ["http://www.w3.org/1998/Math/MathML"])
        self.assertEqual(self.got["block"], 1)
        self.assertGreater(self.got["block_width"], 0)

    def test_invalid_tex_shows_its_source_and_a_code_span_stays_code(self) -> None:
        self.assertEqual(self.got["errors"], ["$\\frac{a$"])
        self.assertEqual(self.got["code"], ["$code$"])

    def test_a_tex_file_opens_as_read_only_monospace_source(self) -> None:
        self.assertEqual(self.got["tex"], TEX_DOC)
        self.assertEqual(self.got["tex_elements"], 0, "the source is text, never parsed markup")
        self.assertEqual(self.got["tex_math"], 0, "no typesetting")
        self.assertIn("mono", self.got["tex_font"].lower())
        self.assertTrue(self.got["tex_title"].endswith("/ paper.tex (read-only)"), self.got["tex_title"])
        self.assertTrue(self.got["ask_hidden"])


if __name__ == "__main__":
    unittest.main(verbosity=2)
