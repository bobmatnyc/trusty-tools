"""Trusty design-system files for the chat prototype, read from the repo.

Why: the third iteration of MB1796 (#12453) styles the page with the shared
Foundry tokens and assets, not the page's own colours or type
(``docs/design/UI/README.md``). Reading the repo files at request time keeps
one source: a change to the tokens shows on the next page load, and there is
no copy to drift.
What: ``ASSETS`` maps each URL the page may load to a repo-relative path and
a content type. ``read_asset`` answers the bytes of an allow-listed URL and
None for anything else, so no request path ever reaches the filesystem.
Fonts are the self-hosted woff2 files ``trusty-code-gui`` already ships, so
the page makes no request to a font CDN. ``/design/md-editor.js`` is the
committed CodeMirror bundle of the shared Markdown editor (#13102); it is the
only file of that component served, never its source or ``node_modules``.
Test: ``test_assistants.DesignTests``.

All custom prototype code will be ported to Tauri and Rust.
"""

from __future__ import annotations

import hashlib
import sys
from pathlib import Path
from typing import Optional

# chat -> prototype -> trusty-assistants -> crates -> repo root
REPO_ROOT = Path(__file__).resolve().parents[4]
DESIGN_DIR = "docs/design/UI/design-system"
FONT_DIR = "crates/trusty-code-gui/ui/public/fonts"
MD_EDITOR = f"{DESIGN_DIR}/components/md-editor/bundle/md-editor.js"
# #13227: the repo trees ASSETS reads from; scripts/deploy-ta-chat.sh copies each
# with the chat folder, at one commit, so a deployed src-root serves them all.
SERVED_TREES = (DESIGN_DIR, FONT_DIR)
# #13227: first line of `--served-trees`; a file with no such output (pre-#13227) is refused.
SERVED_TREES_HEADER = "served-trees v1"
# #13102: these may be absent from a deployed tree; the page then degrades (404, not 500).
OPTIONAL_TYPES = ("font/woff2", "text/javascript; charset=utf-8")

_FONTS = (
    "chakra-petch-500.woff2",
    "chakra-petch-600.woff2",
    "chakra-petch-700.woff2",
    "ibm-plex-sans-var.woff2",
    "ibm-plex-mono-400.woff2",
    "ibm-plex-mono-500.woff2",
    "ibm-plex-mono-600.woff2",
)

ASSETS: dict[str, tuple[str, str]] = {
    "/design/tokens.css": (f"{DESIGN_DIR}/tokens.css", "text/css; charset=utf-8"),
    "/design/foundry.css": (f"{DESIGN_DIR}/foundry.css", "text/css; charset=utf-8"),
    "/design/favicon.svg": (f"{DESIGN_DIR}/icons/favicon.svg", "image/svg+xml"),
    "/design/md-editor.js": (MD_EDITOR, "text/javascript; charset=utf-8"),
    **{f"/design/fonts/{n}": (f"{FONT_DIR}/{n}", "font/woff2") for n in _FONTS},
}


def read_asset(url_path: str) -> Optional[tuple[bytes, str]]:
    """Return ``(bytes, content type)`` for an allow-listed URL, else None.

    Why: a font absent from the source tree (a deployed copy without
    ``FONT_DIR``) answered 500, which reads as a server fault (#12615).
    What: a missing stylesheet or favicon raises ``FileNotFoundError``, so a
    moved token file is a visible 500, not a silently unstyled page. A missing
    font or editor bundle is None (404) and one stderr line naming the path;
    the page then uses its fallback font, or plain text and the textarea.
    Test: ``test_design.ServedFontTests.test_font_is_served_as_woff2_and_a_missing_one_is_404``,
    ``test_md_editor.ServedBundleTests``.
    """
    entry = ASSETS.get(url_path.split("?", 1)[0])  # #12453: ?v=<hash> busts caches
    if entry is None:
        return None
    rel, ctype = entry
    try:
        return (REPO_ROOT / rel).read_bytes(), ctype
    except FileNotFoundError:
        if ctype not in OPTIONAL_TYPES:
            raise
        sys.stderr.write(f"design: asset missing from the source tree: {REPO_ROOT / rel}\n")  # #12615, #13102: 404, not 500
        return None


def versioned_page(html: bytes) -> bytes:
    """Return the page with each stylesheet and script URL carrying ``?v=<content hash>``.

    Why: a browser that cached a broken tokens.css, or an old editor bundle,
    must fetch the fixed one (#12453, #13102).
    What: each quoted occurrence of a CSS or JS asset URL gets ``?v=`` with the
    first 12 hex digits of the file's SHA-256, read at request time. A missing
    editor bundle leaves its URL bare; the import then fails and the page
    keeps its textarea.
    Test: ``test_design.ServedStylesheetTests``, ``test_md_editor.ServedBundleTests``.
    """
    for url, (rel, ctype) in ASSETS.items():
        if ctype.startswith(("text/css", "text/javascript")):
            try:
                v = hashlib.sha256((REPO_ROOT / rel).read_bytes()).hexdigest()[:12]
            except FileNotFoundError:
                if ctype not in OPTIONAL_TYPES:
                    raise
                continue
            html = html.replace(f'"{url}"'.encode(), f'"{url}?v={v}"'.encode())
    return html


def served_trees() -> tuple[str, ...]:
    """Return the repo-relative trees, besides the chat folder, that ``ASSETS`` reads.

    Why: a deploy that copied only the chat folder left these trees at an older
    commit while ``SOURCE_SHA`` named the new one (#13227).
    What: ``SERVED_TREES``, after checking that every ``ASSETS`` path lies under
    exactly one of them; an asset outside them raises ``ValueError``, so the
    deploy refuses instead of shipping a tree it does not copy.
    Test: ``test_design.ServedTreeTests``, ``scripts/deploy-ta-chat_selftest.sh``.
    """
    for rel, _ in ASSETS.values():
        owners = [t for t in SERVED_TREES if rel.startswith(f"{t}/")]
        if len(owners) != 1:
            raise ValueError(f"asset {rel} lies under {len(owners)} of SERVED_TREES, want 1")
    return SERVED_TREES


if __name__ == "__main__":
    # #13227: `python3 -I design_assets.py --served-trees` is how the deploy reads the list.
    if sys.argv[1:] != ["--served-trees"]:
        sys.exit("usage: design_assets.py --served-trees")
    print("\n".join((SERVED_TREES_HEADER, *served_trees())))
