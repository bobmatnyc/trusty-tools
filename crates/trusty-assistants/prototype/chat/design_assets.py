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
the page makes no request to a font CDN.
Test: ``test_assistants.DesignTests``.

All custom prototype code will be ported to Tauri and Rust.
"""

from __future__ import annotations

import hashlib
from pathlib import Path
from typing import Optional

# chat -> prototype -> trusty-assistants -> crates -> repo root
REPO_ROOT = Path(__file__).resolve().parents[4]
DESIGN_DIR = "docs/design/UI/design-system"
FONT_DIR = "crates/trusty-code-gui/ui/public/fonts"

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
    **{f"/design/fonts/{n}": (f"{FONT_DIR}/{n}", "font/woff2") for n in _FONTS},
}


def read_asset(url_path: str) -> Optional[tuple[bytes, str]]:
    """Return ``(bytes, content type)`` for an allow-listed URL, else None.

    Raises ``FileNotFoundError`` when an allow-listed repo file is missing,
    so a moved token file is a visible 500, not a silently unstyled page.
    """
    entry = ASSETS.get(url_path.split("?", 1)[0])  # #12453: ?v=<hash> busts caches
    if entry is None:
        return None
    rel, ctype = entry
    return (REPO_ROOT / rel).read_bytes(), ctype


def versioned_page(html: bytes) -> bytes:
    """Return the page with each stylesheet URL carrying ``?v=<content hash>``.

    Why: a browser that cached a broken tokens.css must fetch the fixed one
    (#12453). What: the hash is the first 12 hex digits of the file's SHA-256,
    read at request time, so a token change gives a new URL on the next load.
    Test: ``test_design.ServedStylesheetTests``.
    """
    for url, (rel, ctype) in ASSETS.items():
        if ctype.startswith("text/css"):
            v = hashlib.sha256((REPO_ROOT / rel).read_bytes()).hexdigest()[:12]
            html = html.replace(f'href="{url}"'.encode(), f'href="{url}?v={v}"'.encode())
    return html
