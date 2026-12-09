"""The id of the build this chat server serves, fixed when it starts (#12453).

Why: the owner asked that an open page learn of a rebuild and ask before it
reloads. The page compares the id stamped into it with the one the server
answers now; a deploy or restart that changed the files changes the id.
What: ``compute(folder)`` is the first 12 hex digits of a SHA-256 over every
file under ``static/`` and every ``*.py`` module beside it, test files
excepted, each as its relative name, its length and its bytes, in name order.
``stamp(page, build)`` writes the id into the page's
``<meta id="ta-build" content="">``.
Test: ``test_reload.BuildIdTests``.

All custom prototype code will be ported to Tauri and Rust.
"""

from __future__ import annotations

import hashlib
from pathlib import Path

EMPTY_META = b'id="ta-build" content=""'


def _served(folder: Path) -> list[Path]:
    static = [p for p in (folder / "static").rglob("*") if p.is_file()]
    modules = [p for p in folder.glob("*.py") if not p.name.startswith("test_")]
    return sorted(static + modules, key=lambda p: p.relative_to(folder).as_posix())


def compute(folder: Path) -> str:
    """The build id of the files under ``folder``; same files, same id."""
    h = hashlib.sha256()
    for p in _served(folder):
        data = p.read_bytes()
        h.update(p.relative_to(folder).as_posix().encode("utf-8") + b"\0" + str(len(data)).encode() + b"\0" + data)
    return h.hexdigest()[:12]


def stamp(page: bytes, build: str) -> bytes:
    """``page`` with ``build`` in its ``ta-build`` meta tag."""
    return page.replace(EMPTY_META, b'id="ta-build" content="' + build.encode("ascii") + b'"', 1)
