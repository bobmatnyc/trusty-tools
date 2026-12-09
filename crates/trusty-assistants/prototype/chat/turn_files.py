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
first ``PREVIEW_LINES`` lines; an image's ``width`` and ``height`` come from
its header (``image_size``; absent when the header is not one it reads), so
the terminal chat (``ta tui``, #12453 I6) can show them without fetching the
file. Two GET routes read them back:

- ``<prefix>/threads/<thread id>/files/<name>``: a produced file, else a
  file a live ask saved for that thread under
  ``<assistants-dir>/<assistant>/attachments/<thread id>/`` (#12832 Dc4,
  ``ask_saved`` links them);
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
import struct
import sys
import urllib.parse
from http import HTTPStatus
from pathlib import Path
from typing import Any, Iterable, Optional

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


def image_size(data: bytes) -> Optional[tuple[int, int]]:
    """``(width, height)`` from a PNG, GIF, JPEG or WebP header; None for anything else.

    Test: ``test_tui_contract.ImageSizeTests``.
    """
    if data[:8] == b"\x89PNG\r\n\x1a\n" and data[12:16] == b"IHDR" and len(data) >= 24:
        return struct.unpack(">II", data[16:24])
    if data[:6] in (b"GIF87a", b"GIF89a") and len(data) >= 10:
        return struct.unpack("<HH", data[6:10])
    if data[:4] == b"RIFF" and data[8:12] == b"WEBP" and len(data) >= 30:
        kind, body = data[12:16], data[20:30]
        if kind == b"VP8X":
            return 1 + int.from_bytes(body[4:7], "little"), 1 + int.from_bytes(body[7:10], "little")
        if kind == b"VP8L" and body[0] == 0x2F:
            bits = int.from_bytes(body[1:5], "little")
            return 1 + (bits & 0x3FFF), 1 + ((bits >> 14) & 0x3FFF)
        if kind == b"VP8 " and body[3:6] == b"\x9d\x01\x2a":
            w, h = struct.unpack("<HH", body[6:10])
            return w & 0x3FFF, h & 0x3FFF
        return None
    if data[:2] == b"\xff\xd8":
        i = 2
        while i + 9 <= len(data) and data[i] == 0xFF:
            marker, seg = data[i + 1], int.from_bytes(data[i + 2:i + 4], "big")
            if 0xC0 <= marker <= 0xCF and marker not in (0xC4, 0xC8, 0xCC):
                h, w = struct.unpack(">HH", data[i + 5:i + 9])
                return w, h
            i += 2 + seg
    return None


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
    return _meta(assistant, tid, clean, data)


def ask_dir(assistants_dir: Optional[Path], assistant: Any, tid: str) -> Optional[Path]:
    """``<assistants-dir>/<aid>/attachments/<tid>``: where a live ask saves its files (#12832 Dc4)."""
    return None if assistants_dir is None else Path(assistants_dir) / assistant.id / "attachments" / check_thread_id(tid)


def ask_saved(assistants_dir: Optional[Path], assistant: Any, tid: Optional[str], names: Iterable[str]) -> list[dict[str, Any]]:
    """The files a live ask saved for thread ``tid``, as ``save_produced`` answers them (#12832 Dc4).

    Why: the console names what the ask saved; the turn links each like a produced file.
    What: each name is read from ``ask_dir``; one it cannot read there is
    logged to stderr and left out, since its link would answer 404.
    Test: ``test_threads.AskFilesTests.test_the_files_an_ask_saved_join_the_turn``.
    """
    out: list[dict[str, Any]] = []
    for name in names:
        folder = None if tid is None else ask_dir(assistants_dir, assistant, tid)
        data = None if folder is None else _read_plain(folder, name)
        if data is None:
            sys.stderr.write(f"turn_files: ask file {name!r} of thread {tid} not found under {folder}\n")
            continue
        out.append(_meta(assistant, tid, name, data))
    return out


def _meta(assistant: Any, tid: str, clean: str, data: bytes) -> dict[str, Any]:
    """A thread file's link, kind, size and preview."""
    meta: dict[str, Any] = {
        "name": clean, "size": len(data), "kind": kind_of(clean),
        "url": f"/api/assistants/{assistant.id}/threads/{tid}/files/{urllib.parse.quote(clean)}",
    }
    size = image_size(data) if meta["kind"] == "image" else None
    if size:  # #12453 I6: the terminal shows an image as "[image] <name> <WxH>"
        meta["width"], meta["height"] = size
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
            # #12832 Dc4: else a file the live ask saved for this thread.
            folder = ask_dir(handler.server.assistants_dir, assistant, m.group(1))
            if data is None and folder is not None:
                data = _read_plain(folder, name)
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
