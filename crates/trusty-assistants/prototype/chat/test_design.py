"""Headless tests for the stylesheets the chat page loads, as the server serves them.

Why: the page on a remote host showed unstyled because the tokens.css opening comment held
the path ``crates/*/ui/...``; its ``*/`` closed the comment early and the
rest swallowed the first ``:root`` rule (#12453, MB1796).
What: each test fetches the page and the CSS through the prototype's HTTP
handler. It checks that every comment closes where intended, that the light
and dark token rules exist and define every ``var(--...)`` the page uses,
that stylesheet URLs carry a content version and /design/* is not cached,
and that nothing is loaded from another origin.
No browser runs here: a visual check at tablet and phone widths is not done.

Run: ``python3 -m unittest -v test_design`` from this directory.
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
from test_assistants import MockCase  # noqa: E402

COMMENT_RE = re.compile(r"/\*.*?\*/", re.S)
RULE_RE = re.compile(r"([^{}]+)\{([^{}]*)\}")
CSS_URLS = [u for u, (_, ctype) in design_assets.ASSETS.items() if ctype.startswith("text/css")]


def strip_comments(css: str) -> str:
    return COMMENT_RE.sub("", css)


def declared(block: str) -> set[str]:
    return set(re.findall(r"(--[\w-]+)\s*:", block))


class ServedStylesheetTests(MockCase):
    def get(self, url: str) -> tuple[str, dict[str, str]]:
        with urllib.request.urlopen(self.base + url, timeout=5) as r:
            return r.read().decode("utf-8"), dict(r.headers)

    def test_every_comment_closes_where_intended(self) -> None:
        self.assertEqual(CSS_URLS, ["/design/tokens.css", "/design/foundry.css"])
        for url in CSS_URLS:
            css, _ = self.get(url)
            for body in COMMENT_RE.findall(css):
                self.assertNotIn("/*", body[2:], f"{url}: comment body holds '/*' (a glob?)")
            rest = strip_comments(css)
            self.assertNotIn("*/", rest, f"{url}: a comment closed early, text left outside it")
            self.assertNotIn("/*", rest, f"{url}: an unclosed comment")
            self.assertEqual(rest.count("{"), rest.count("}"), url)

    def test_light_and_dark_rules_define_every_token_the_page_uses(self) -> None:
        rules = [(sel.strip(), body) for sel, body in RULE_RE.findall(strip_comments(self.get("/design/tokens.css")[0]))]
        self.assertEqual(rules[0][0], ":root", "first rule is not :root")
        light = declared(rules[0][1])
        self.assertIn("--trusty-sidebar-bg", light)
        dark = [declared(b) for s, b in rules if "[data-theme='dark']" in s]
        self.assertEqual(len(dark), 1, "no Night Shift rule")
        self.assertIn("--trusty-sidebar-bg", dark[0])
        self.assertLessEqual(dark[0], light, "dark defines a token light lacks")
        page = self.get("/")[0]
        foundry = strip_comments(self.get("/design/foundry.css")[0])
        used = set(re.findall(r"var\((--[\w-]+)", page + foundry))
        self.assertGreater(len(used), 10)
        self.assertEqual(used - light - declared(page) - declared(foundry), set(), "undefined var()")
        self.assertIn("@media (max-width: 640px)", page)

    def test_stylesheet_urls_are_versioned_and_design_is_not_cached(self) -> None:
        page = self.get("/")[0]
        for url in CSS_URLS:
            rel = design_assets.ASSETS[url][0]
            v = hashlib.sha256((design_assets.REPO_ROOT / rel).read_bytes()).hexdigest()[:12]
            self.assertIn(f'href="{url}?v={v}"', page)
            body, headers = self.get(f"{url}?v={v}")
            self.assertEqual(body, (design_assets.REPO_ROOT / rel).read_text(encoding="utf-8"))
            self.assertIn(headers["Cache-Control"], ("no-store", "no-cache"))
        self.assertIn(self.get("/design/favicon.svg")[1]["Cache-Control"], ("no-store", "no-cache"))

    def test_page_and_stylesheets_load_nothing_from_another_origin(self) -> None:
        outside = (
            r"@import[^;]*https?://",
            r"url\(\s*['\"]?\s*(https?:)?//",
            r"<link[^>]+href=\"(https?:)?//",
            r"<script[^>]+src=\"(https?:)?//",
        )
        for url in ["/", *CSS_URLS]:
            text = self.get(url)[0]
            for pat in outside:
                self.assertIsNone(re.search(pat, text, re.I), f"{url}: {pat}")
            self.assertNotIn("fonts.googleapis", text, url)
            self.assertNotIn("fonts.gstatic", text, url)


class ServedFontTests(MockCase):
    """#12615: a font is served from a temp source tree; a font the tree lacks is 404, not 500."""

    def setUp(self) -> None:
        super().setUp()
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        root = Path(self.tmp.name)
        for rel, _ in design_assets.ASSETS.values():
            (root / rel).parent.mkdir(parents=True, exist_ok=True)
            (root / rel).write_bytes(b"wOF2 neutral fixture " + rel.encode())
        self._root = design_assets.REPO_ROOT
        design_assets.REPO_ROOT = root
        self.addCleanup(setattr, design_assets, "REPO_ROOT", self._root)
        self.root = root

    def fetch(self, url: str) -> tuple[int, bytes, str]:
        try:
            with urllib.request.urlopen(self.base + url, timeout=5) as r:
                return r.status, r.read(), r.headers["Content-Type"]
        except urllib.error.HTTPError as e:
            with e:
                return e.code, e.read(), e.headers["Content-Type"]

    def test_font_is_served_as_woff2_and_a_missing_one_is_404(self) -> None:
        fonts = [u for u in design_assets.ASSETS if u.startswith("/design/fonts/")]
        self.assertEqual(len(fonts), 7)
        for url in fonts:
            status, body, ctype = self.fetch(url)
            self.assertEqual((status, ctype), (200, "font/woff2"), url)
            self.assertEqual(body, (self.root / design_assets.ASSETS[url][0]).read_bytes(), url)
        (self.root / design_assets.ASSETS[fonts[0]][0]).unlink()
        status, _, _ = self.fetch(fonts[0])
        self.assertEqual(status, 404, "a font missing from the source tree is 404, not 500")
        self.assertEqual(self.fetch(fonts[1])[0], 200)


class ServedTreeTests(unittest.TestCase):
    """#13227: the deploy copies ``served_trees()``; every served asset must lie in one."""

    CHAT = "crates/trusty-assistants/prototype/chat"

    def test_every_asset_lies_in_one_disjoint_served_tree(self) -> None:
        trees = design_assets.served_trees()
        for t in trees:
            self.assertFalse(t.startswith("/") or ".." in t.split("/"), t)
            for other in (*trees, self.CHAT):
                if other != t:
                    self.assertFalse(f"{other}/".startswith(f"{t}/") or f"{t}/".startswith(f"{other}/"), (t, other))

    def test_an_asset_outside_every_served_tree_is_refused(self) -> None:
        self.addCleanup(setattr, design_assets, "ASSETS", design_assets.ASSETS)
        design_assets.ASSETS = {**design_assets.ASSETS, "/design/x.css": ("docs/other/x.css", "text/css")}
        with self.assertRaisesRegex(ValueError, "docs/other/x.css"):
            design_assets.served_trees()


if __name__ == "__main__":
    unittest.main(verbosity=2)
