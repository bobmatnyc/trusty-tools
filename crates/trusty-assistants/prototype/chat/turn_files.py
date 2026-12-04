"""Files a turn produced, and attachment previews (#12615).

Why: a turn's result leads with the files it produced, each a link with an
inline preview, and the owner's message shows thumbnails of its attachments.
Both need a read route, and produced files need a home that is neither a
document root nor the repo.
What: ``save_produced`` writes a produced file to
``<app support>/<assistant>/threads/files/<thread id>/<name>`` (atomically;
the name passes ``safe_filename`` and the path must be a direct child of
that folder) and answers ``{"name", "size", "kind", "url", "preview"?}``:
``kind`` is ``image``, ``text`` or ``file``; a text file's ``preview`` is its
first ``PREVIEW_LINES`` lines. Two GET routes read them back:

- ``<prefix>/threads/<thread id>/files/<name>``: a produced file;
- ``<prefix>/chat/attachments/<attachment id>``: an attachment, found again
  on disk after a restart.

Both answer 404 for an unknown thread, name or id, a name that is not
already safe, a symlink, or a path outside its folder. They open with
``O_NOFOLLOW`` and send ``X-Content-Type-Options: nosniff`` and a sandbox
CSP; only PNG, JPEG, GIF and WebP are served as images and only text kinds
as ``text/plain``, everything else as ``application/octet-stream``.
Test: ``test_transcript.py``.

All custom prototype code will be ported to Tauri and Rust.
"""

from __future__ import annotations

import os
import re
import secrets
import stat
import urllib.parse
from http import HTTPStatus
from pathlib import Path
from typing import Any, Optional

from threads import ThreadError, check_thread_id
from workspace import safe_filename

IMAGE_TYPES = {".png": "image/png", ".jpg": "image/jpeg", ".jpeg": "image/jpeg", ".gif": "image/gif", ".webp": "image/webp"}
TEXT_EXTS = {".md", ".txt", ".csv", ".json", ".log"}
PREVIEW_LINES = 6
PREVIEW_CHARS = 600
MAX_PRODUCED = 5 * 1024 * 1024
FILE_RE = re.compile(r"^/api/threads/([^/]{1,80})/files/([^/]{1,200})$")
ATT_RE = re.compile(r"^/api/chat/attachments/([^/]{1,80})$")


def kind_of(name: str) -> str:
    ext = os.path.splitext(name)[1].lower()
    return "image" if ext in IMAGE_TYPES else "text" if ext in TEXT_EXTS else "file"


def content_type(name: str) -> str:
    ext = os.path.splitext(name)[1].lower()
    if ext in IMAGE_TYPES:
        return IMAGE_TYPES[ext]
    return "text/plain; charset=utf-8" if ext in TEXT_EXTS else "application/octet-stream"


def files_dir(assistant: Any, tid: str) -> Path:
    return Path(assistant.threads.folder) / "files" / check_thread_id(tid)


def save_produced(assistant: Any, tid: str, name: str, data: bytes) -> dict[str, Any]:
    """Store one produced file under the thread's files folder; its link and preview.

    Why: produced files persist with the thread, under the app-support path only.
    Test: ``test_transcript.ProducedFileTests.test_a_produced_text_file_is_linked_with_its_first_lines``.
    """
    if len(data) > MAX_PRODUCED:
        raise ThreadError(HTTPStatus.REQUEST_ENTITY_TOO_LARGE, "produced file over 5 MB")
    folder = files_dir(assistant, tid)
    clean = safe_filename(name)
    folder.mkdir(parents=True, exist_ok=True)
    path = folder / clean
    if path.resolve().parent != folder.resolve():
        raise ThreadError(HTTPStatus.BAD_REQUEST, "bad file name")
    tmp = folder / f".{clean}.{secrets.token_hex(4)}.tmp"
    tmp.write_bytes(data)
    os.replace(tmp, path)
    meta: dict[str, Any] = {
        "name": clean, "size": len(data), "kind": kind_of(clean),
        "url": f"/api/assistants/{assistant.id}/threads/{tid}/files/{urllib.parse.quote(clean)}",
    }
    if meta["kind"] == "text":
        lines = data[: PREVIEW_CHARS * 2].decode("utf-8", "replace").splitlines()[:PREVIEW_LINES]
        meta["preview"] = "\n".join(lines)[:PREVIEW_CHARS]
    return meta


def _read_plain(folder: Path, name: str) -> Optional[bytes]:
    """The bytes of ``folder/name`` when it is a regular file directly inside ``folder``; else None."""
    if name != safe_filename(name) or name.startswith("."):
        return None
    path = folder / name
    try:
        if path.resolve().parent != folder.resolve():
            return None
        fd = os.open(path, os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0))
    except OSError:
        return None
    with os.fdopen(fd, "rb") as fh:
        if not stat.S_ISREG(os.fstat(fh.fileno()).st_mode):
            return None
        return fh.read(MAX_PRODUCED)


def _send(handler: Any, data: bytes, name: str) -> None:
    handler.send_response(HTTPStatus.OK)
    handler.send_header("Content-Type", content_type(name))
    handler.send_header("Content-Length", str(len(data)))
    handler.send_header("Cache-Control", "no-store")
    handler.send_header("X-Content-Type-Options", "nosniff")
    handler.send_header("Content-Security-Policy", "sandbox; default-src 'none'; img-src 'self'")
    handler.end_headers()
    handler.wfile.write(data)


def serve_get(handler: Any, assistant: Any, path: str) -> bool:
    """A produced-file or attachment GET; False when ``path`` is neither."""
    m = FILE_RE.match(path)
    if m is not None:
        name = urllib.parse.unquote(m.group(2))
        try:
            data = _read_plain(files_dir(assistant, m.group(1)), name)
        except ThreadError:
            data = None
        if data is None:
            handler._json(HTTPStatus.NOT_FOUND, {"error": "no such file"})
        else:
            _send(handler, data, name)
        return True
    m = ATT_RE.match(path)
    if m is None:
        return False
    found = assistant.workspace.find_attachment(m.group(1))
    data = None if found is None else _read_plain(found.parent, found.name)
    if data is None:
        handler._json(HTTPStatus.NOT_FOUND, {"error": "no such attachment"})
    else:
        _send(handler, data, found.name)
    return True
