"""HTTP routes for threads and projects (#12617).

Why: ``server.py`` sits near its size cap; the thread routes, the
``--default-project`` flag and the binding of a turn to its thread live here.
What:

- ``POST <prefix>/chat/turn`` (through ``start_turn``) takes an optional
  ``thread_id``; without one a new thread is made, its project chosen with no
  input. The answer adds ``thread``, the thread's summary.
- ``POST <prefix>/chat/attach?name=..`` with header ``X-Doc-Root: <id>``:
  ``root_name`` turns the document root id of a picked file into the root's
  name (400 when unknown).
- ``GET /api/threads[?assistant=<id>]`` lists every registered assistant's
  threads, newest first, without turns.
- ``GET <prefix>/projects`` answers the projects a thread may be moved to:
  each document root's name, the assistant's default, ``Unsorted`` and every
  project the assistant's threads already use.
- ``POST <prefix>/threads/<id>/project`` ``{"project"}`` is the owner's
  choice, one of those projects; it is recorded as ``manual``.

Test: ``test_threads.RouteTests``.

All custom prototype code will be ported to Tauri and Rust.
"""

from __future__ import annotations

import argparse
import re
import urllib.parse
from http import HTTPStatus
from typing import Any, Optional

from app_dirs import check_assistant_id
from threads import UNSORTED, ThreadError, check_project

PROJECT_RE = re.compile(r"^/api/threads/([A-Za-z0-9_]{1,64})/project$")


def add_args(parser: argparse.ArgumentParser) -> None:
    parser.add_argument("--default-project", action="append", default=[], metavar="ID=NAME",
                        help="an assistant's default project for its new threads (repeatable)")


def configure(parser: argparse.ArgumentParser, pairs: list[str]) -> dict[str, str]:
    """``--default-project id=name`` pairs as a dict; a malformed pair is a startup error."""
    out: dict[str, str] = {}
    for pair in pairs:
        aid, sep, name = pair.partition("=")
        try:
            if not sep:
                raise ValueError("expected ID=NAME")
            out[check_assistant_id(aid)] = check_project(name)
        except (ValueError, ThreadError) as e:
            parser.error(f"--default-project {pair!r}: {e}")
    return out


def check_state_dir(parser: argparse.ArgumentParser, roots: Any, run_dir: Any) -> None:
    """Refuse a run dir that holds, or sits inside, a document root: threads never go under a root."""
    if roots.contains(run_dir):
        parser.error(f"run dir {run_dir} overlaps a --doc-root; thread state never goes under a document root")


def _defaults(server: Any) -> dict[str, str]:
    return getattr(server, "default_projects", {})


def root_name(server: Any, root_id: Optional[str]) -> Optional[str]:
    """The name of the document root a picked file came from (header ``X-Doc-Root``); None for an upload."""
    if root_id is None:
        return None
    for root in server.doc_roots.describe():
        if root["id"] == root_id:
            return root["name"]
    raise ThreadError(HTTPStatus.BAD_REQUEST, "unknown document root")


def start_turn(server: Any, assistant: Any, body: dict[str, Any], text: str, atts: list[dict[str, Any]]) -> dict[str, Any]:
    """Bind a new turn to its thread, making the thread when the page names none.

    Why: every turn lands in one persisted thread (#12617).
    What: an unknown ``thread_id`` answers 404 before any turn is made.
    Test: ``test_threads.RouteTests.test_a_turn_without_a_thread_makes_one``.
    """
    tid = body.get("thread_id")
    if tid:
        assistant.threads.summary(tid)  # 404 for an unknown thread
    else:
        tid = assistant.threads.create(_defaults(server).get(assistant.id))["id"]
    turn_id = assistant.new_turn(text, atts, thread_id=tid)
    return {"turn_id": turn_id, "attachments": atts, "thread": assistant.threads.add_turn(tid, turn_id, text, atts)}


def projects(server: Any, assistant: Any) -> list[str]:
    """The projects the owner may pick for one of ``assistant``'s threads."""
    names = [r["name"] for r in server.doc_roots.describe()]
    default = _defaults(server).get(assistant.id)
    names += ([default] if default else []) + [UNSORTED] + assistant.threads.projects()
    return list(dict.fromkeys(names))


def serve_global(handler: Any) -> bool:
    """``GET /api/threads``: every registered assistant's threads; False for any other path."""
    url = urllib.parse.urlsplit(handler.path)
    if url.path != "/api/threads":
        return False
    want = urllib.parse.parse_qs(url.query).get("assistant", [None])[0]
    listed = [a for a in handler.server.assistants.refresh_quiet() if want in (None, a.id)]
    items = [t for a in listed for t in a.threads.summaries()]
    items.sort(key=lambda t: t["updated"], reverse=True)
    handler._json(HTTPStatus.OK, {"threads": items, "assistants": [a.id for a in listed]})
    return True


def serve_get(handler: Any, assistant: Any, path: str) -> bool:
    """A per-assistant thread GET; False when ``path`` is not one."""
    if path == "/api/projects":
        handler._json(HTTPStatus.OK, {"projects": projects(handler.server, assistant)})
        return True
    return False


def serve_post(handler: Any, assistant: Any, path: str) -> bool:
    """A per-assistant thread POST; False when ``path`` is not one. Raises ``ThreadError``."""
    m = PROJECT_RE.match(path)
    if m is None:
        return False
    body = handler._read_json()
    choice = check_project(body.get("project"))
    if choice not in projects(handler.server, assistant):
        raise ThreadError(HTTPStatus.BAD_REQUEST, "not a project of this assistant")
    handler._json(HTTPStatus.OK, assistant.threads.set_project(m.group(1), choice))  # #12617: manual, kept
    return True
