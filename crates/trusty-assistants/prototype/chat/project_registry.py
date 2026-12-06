"""Formal project titles and home folders from the ``ta`` project registry (#12453).

Why: the owner asked for each project in the chat's project lists to show a
formal title and its home folder. The chat keeps a project only as a label on
its threads; the Architect ruled that no new store is made and that the
existing registry ``~/.trusty-agents/projects.json`` (written by the Rust
``ProjectRegistry``, ``src/registry/``) supplies both, read-only.
What: ``entries(names, folders, home)`` answers ``[{"name", "title", "path"}]``,
one per project label, in the given order. A label is joined to a registry
entry that is not ``removed``: a document-root label by the root's realpath,
any other label (``Unsorted`` never) by the entry folder's own name when
exactly one entry has it. A joined label takes the entry's ``name`` as its
title and the entry's ``path`` as its folder, shown as ``~/...`` under
``home`` (the absolute path is never sent); an unjoined label keeps itself as
title and has no path. A missing registry is no entries; an unreadable or
malformed one is one stderr line and no entries. Nothing here writes.
``entries(..., every=True)`` (the Projects tab, #12453) then adds one entry
per live registry project none of the labels joined, so a project with no
thread yet is listed too: named by its folder's name, or by its shown path
when that name is taken, shared or ``Unsorted``; ordered by title.
Test: ``test_header_projects.RegistryTests``.

All custom prototype code will be ported to Tauri and Rust.
"""

from __future__ import annotations

import json
import os
import sys
from pathlib import Path
from collections import Counter
from typing import Any, Iterable, Optional

from threads import UNSORTED  # never joined to a folder

REGISTRY = Path(".trusty-agents") / "projects.json"  # under the home folder; see src/registry/store.rs


def load(home: Path) -> list[dict[str, str]]:
    """The registry's live entries as ``{"name", "path"}``; ``[]`` when there is no registry."""
    path = home / REGISTRY
    try:
        raw = json.loads(path.read_text(encoding="utf-8"))
    except FileNotFoundError:
        return []
    except (OSError, ValueError) as e:  # ValueError covers JSON and UTF-8 decode errors
        sys.stderr.write(f"project registry {path} unreadable ({e}); projects show their labels only\n")
        return []
    if not isinstance(raw, dict):
        sys.stderr.write(f"project registry {path} is not a map; projects show their labels only\n")
        return []
    out = []
    for item in raw.values():
        if (isinstance(item, dict) and item.get("status") != "removed"
                and isinstance(item.get("path"), str) and isinstance(item.get("name"), str)):
            out.append({"name": item["name"].strip() or os.path.basename(item["path"]), "path": item["path"]})
    return out


def shown_path(path: str, home: Path) -> str:
    """``path`` as ``~/...`` when it sits under ``home``, else as it is."""
    try:
        rel = Path(path).relative_to(home)
    except ValueError:
        return path
    return "~" if str(rel) == "." else "~/" + rel.as_posix()


def _join(name: str, folder: Optional[str], live: list[dict[str, str]]) -> Optional[dict[str, str]]:
    if folder is not None:
        return next((e for e in live if os.path.realpath(e["path"]) == folder), None)
    if name == UNSORTED:
        return None
    named = [e for e in live if os.path.basename(e["path"].rstrip("/")) == name]
    return named[0] if len(named) == 1 else None  # two folders with one name: no guess


def _folder(path: str) -> str:
    return os.path.basename(path.rstrip("/"))


def entries(names: Iterable[str], folders: Iterable[tuple[str, str]], home: Optional[Path],
            every: bool = False) -> list[dict[str, Any]]:
    """One ``{"name", "title", "path"}`` per label; ``every`` adds the registry's other projects.

    ``home`` None reads no registry. Test: ``RegistryTests.test_every_adds_each_unjoined_registry_project``.
    """
    live = load(home) if home is not None else []
    roots: dict[str, str] = {}
    for root_name, real in folders:
        roots.setdefault(root_name, real)
    out, joined = [], set()
    for name in dict.fromkeys(names):
        found = _join(name, roots.get(name), live) if live else None
        joined.update([found["path"]] if found else [])
        out.append({"name": name, "title": found["name"] if found else name,
                    "path": shown_path(found["path"], home) if found and home is not None else None})
    if not every or home is None:
        return out
    rest = [e for e in live if e["path"] not in joined]
    taken, shared = {e["name"] for e in out} | {UNSORTED}, Counter(_folder(e["path"]) for e in rest)
    for e in sorted(rest, key=lambda e: e["name"].casefold()):  # #12453: projects with no thread yet
        shown, folder = shown_path(e["path"], home), _folder(e["path"])
        name = folder if folder and folder not in taken and shared[folder] == 1 else shown
        out.append({"name": name, "title": e["name"], "path": shown})
    return out
