"""Read-only HTTP routes for the document picker (#12595).

Why: the composer's folder dialog lists and reads files under the
``--doc-root`` folders. ``server.py`` sits at its size cap, so the routes
and the flag live here; the path guard is ``doc_roots.py``.
What: three GET routes, no other method, nothing that writes (the
#12602 block reads and writes are ``doc_write_routes.py``, behind the same
``refused`` check):

- ``GET /api/docs/roots`` answers ``{"roots": [{"id", "name"}]}``, empty
  when no ``--doc-root`` was given;
- ``GET /api/docs/list?root=<id>&path=<rel>`` answers
  ``{"root", "path", "entries": [{"name", "dir", "size"}]}``;
- ``GET /api/docs/read?root=<id>&path=<rel>`` answers the file's bytes, at
  most ``MAX_ATTACHMENT_BYTES`` (5 MB, the attach limit; 413 over it);
- ``GET /api/docs/locate?file=<absolute path>`` answers ``{"root", "path"}``
  for a file inside a root (``DocRoots.locate``), so ``/docs?file=`` opens
  a manuscript an assistant named by its path (#12832).

Before any of that, every docs request must name this server in ``Host``
(``origin_guard.host_allowed``: loopback with the bound port, or an
``--allow-origin`` host) and, when it sends ``Origin``, pass
``origin_guard.origin_allowed``; else 403. This stops a DNS-rebound page
from reading files (#12595). The page attaches a read file through its own
attach code, which posts it to ``<prefix>/chat/attach`` like an upload. A
refusal answers the guard's status (400 or 403) with ``{"error"}`` naming
the relative path only.
Test: ``test_doc_roots.RouteTests``, ``test_doc_roots.FlagTests``,
``test_doc_roots.LocateTests``.

All custom prototype code will be ported to Tauri and Rust.
"""

from __future__ import annotations

import argparse
import urllib.parse
from http import HTTPStatus
from typing import Any

from doc_roots import DocRootError, DocRoots
from origin_guard import host_allowed, origin_allowed
from workspace import MAX_ATTACHMENT_BYTES

ROUTES = ("/api/docs/roots", "/api/docs/list", "/api/docs/read", "/api/docs/locate")


def add_args(parser: argparse.ArgumentParser) -> None:
    parser.add_argument("--doc-root", action="append", default=[], metavar="PATH",
                        help="a folder the document picker may list and read, and the document view may create and edit .md files in; ~ is expanded (repeatable; none: off)")


def configure(parser: argparse.ArgumentParser, paths: list[str]) -> DocRoots:
    """The ``--doc-root`` folders; a missing folder is a startup error."""
    try:
        return DocRoots(paths)
    except ValueError as e:
        parser.error(str(e))
        raise  # parser.error exits; kept for the type checker


def _one(query: dict[str, list[str]], key: str) -> str:
    values = query.get(key, [])
    if len(values) != 1:
        raise DocRootError(HTTPStatus.BAD_REQUEST, f"expected one {key!r} value")
    return values[0]


def refused(handler: Any) -> bool:
    """Answer 403 unless ``Host`` names this server and any ``Origin`` is this page's; True when refused.

    Shared by the read routes here and the write routes in ``doc_write_routes.py`` (#12602).
    """
    host, origin = handler.headers.get("Host"), handler.headers.get("Origin")
    port, extra = handler.server.server_address[1], handler.server.allow_origins
    if host_allowed(host, port, extra) and origin_allowed(origin, host, port, extra):
        return False
    handler.close_connection = True  # a POST body is left unread
    handler._json(HTTPStatus.FORBIDDEN, {"error": "request is not from this page's host or origin"})  # #12595
    return True


def serve(handler: Any) -> bool:
    """Answer a ``/api/docs/...`` GET; False for any other path."""
    url = urllib.parse.urlsplit(handler.path)
    if url.path not in ROUTES:
        return False
    if refused(handler):
        return True
    roots: DocRoots = handler.server.doc_roots
    if url.path == "/api/docs/roots":
        handler._json(HTTPStatus.OK, {"roots": roots.describe()})
        return True
    query = urllib.parse.parse_qs(url.query, keep_blank_values=True)
    try:
        if url.path == "/api/docs/locate":  # #12832
            root, rel = roots.locate(_one(query, "file"))
            handler._json(HTTPStatus.OK, {"root": root, "path": rel})
            return True
        root = _one(query, "root")
        rel = _one(query, "path") if "path" in query or url.path == "/api/docs/read" else ""  # list: root folder by default
        if url.path == "/api/docs/list":
            handler._json(HTTPStatus.OK, {"root": root, "path": rel, "entries": roots.listdir(root, rel, dates=query.get("dates") == ["1"])})
        else:
            _name, data = roots.read(root, rel, MAX_ATTACHMENT_BYTES)
            handler._send_bytes(HTTPStatus.OK, data, "application/octet-stream")
    except DocRootError as e:
        handler._json(e.status, {"error": str(e)})
    return True
