"""The files of a live turn: checked when it is posted, handed to the ask when it runs (#14330).

Why: the model must read a file the owner attached, or the owner must see why
not. A turn is refused when it is posted, so the page keeps the draft; a text
answer never hides a dropped file.
What: ``check`` refuses, with ``WorkspaceError``, a file the ask daemon would
refuse: a type other than PNG, JPEG, WebP or UTF-8 text, a name that says
another type than the bytes, a file over a limit, and an image for a model
not known to read images. The bytes decide the type, so a file with no name
or no extension is accepted by its content. ``staged`` copies the turn's
files into ``<assistants-dir>/<assistant>/attachments/<thread>/uploads/`` for
the length of the ask and yields the names the ask carries. The daemon
(``src/ask/attachments_input.rs``) checks every file again and trusts nothing
from here; the tables and limits below are its own.
Test: ``test_ask_attachments.py``.
"""

from __future__ import annotations

import contextlib
import os
import re
import secrets
import sys
import time
import tomllib
from http import HTTPStatus
from pathlib import Path
from typing import Any, Iterator, Optional

import turn_files
from console_backend import BackendError
from threads import ThreadError
from workspace import WorkspaceError

UPLOADS_DIR = "uploads"
# A copy older than this belongs to no running ask: an ask ends within 180 s (console_backend.ASK_TIMEOUT).
STALE_SECS = 3600.0
_STAGED_NAME = re.compile(r"att_[0-9a-f]{16}-.+|\.[0-9a-f]{16}\.tmp", re.S)  # the only names ``staged`` writes
# Model limits: 3.75 MB and 8,000 pixels a side.
# https://docs.aws.amazon.com/bedrock/latest/APIReference/API_runtime_Message.html
MAX_IMAGE_BYTES = 3_750_000
MAX_IMAGE_SIDE = 8_000
MAX_IMAGE_PIXELS = 24_000_000  # the daemon's decode limit (trusty-common decode_image)
MAX_IMAGES_TOTAL_BYTES = 10 * 1024 * 1024
MAX_TEXT_TOTAL_BYTES = 131_072
FALLBACK_MODEL = "anthropic/claude-sonnet-4-6"  # src/agents/model.rs

IMAGE_EXTS = {"png": "image/png", "jpg": "image/jpeg", "jpeg": "image/jpeg", "webp": "image/webp"}
TEXT_EXTS = frozenset("txt md markdown csv tsv json jsonl yaml yml toml xml html log".split())
UNSUPPORTED_EXTS = frozenset(
    "heic heif avif gif bmp tif tiff pdf doc docx xls xlsx ppt pptx zip gz mp3 mp4 mov".split())
_BINARY_CONTROL = re.compile("[\\x00-\\x08\\x0b\\x0e-\\x1a\\x1c-\\x1f\\x7f]")
_CODE_COMMANDS = ("/code", "/code-status")


def _refuse(name: str, why: str) -> WorkspaceError:
    return WorkspaceError(HTTPStatus.BAD_REQUEST, f"{name}: {why}")


def classify(name: str, data: bytes) -> str:
    """The media type of ``data``; ``ValueError`` with the reason when the ask cannot take it.

    Test: ``test_ask_attachments.ClassifyTests``.
    """
    if not data:
        raise ValueError("the file is empty")
    if data.startswith(b"\x89PNG\r\n\x1a\n"):
        kind = "image/png"
    elif data.startswith(b"\xff\xd8\xff"):
        kind = "image/jpeg"
    elif data[:4] == b"RIFF" and data[8:12] == b"WEBP":
        kind = "image/webp"
    elif data[4:8] == b"ftyp" and data[8:10] in (b"he", b"mi", b"ms"):
        raise ValueError("HEIC images are not supported; send a PNG or JPEG")
    elif data.startswith(b"%PDF-"):
        raise ValueError("PDF files are not supported; send an image or a text file")
    elif data.startswith(b"GIF8"):
        raise ValueError("GIF images are not supported; send a PNG or JPEG")
    else:
        try:
            binary = _BINARY_CONTROL.search(data.decode("utf-8")) is not None
        except UnicodeDecodeError:
            binary = True
        if binary:
            raise ValueError("this type of file is not supported; send an image or a text file")
        kind = "text/plain"
    ext = name.rpartition(".")[2].lower() if "." in name else ""
    promised = IMAGE_EXTS.get(ext) or ("text/plain" if ext in TEXT_EXTS else None)
    if ext in UNSUPPORTED_EXTS or promised not in (None, kind):
        raise ValueError("the content does not match the file name's type")
    return kind


def takes_images(model: str) -> bool:
    """Whether ``model`` is known to read images; the rule of the daemon's ``takes_images``."""
    model = model.strip().lower()
    if model.startswith("lemonade/"):
        return False
    name = model.rpartition("/")[2].rpartition("anthropic.")[2]
    return (name.startswith("claude-") and any(f in name[7:] for f in ("opus", "sonnet", "haiku", "fable"))
            and not any(t in name[7:] for t in ("3-5-haiku", "3.5-haiku", "haiku-3-5", "haiku-3.5")))


def ask_model(home: Path) -> str:
    """The model of an everyday ask: ``[ask] model`` of ``home/config.toml``, else the default.

    Raises ``WorkspaceError`` for a file that cannot be read: an unknown model is not known to read images.
    """
    try:
        ask = tomllib.loads((home / "config.toml").read_text("utf-8")).get("ask")
    except FileNotFoundError:
        return FALLBACK_MODEL
    except (OSError, ValueError) as e:
        sys.stderr.write(f"ask_attachments: config.toml of {home.name} unreadable: {type(e).__name__}\n")
        raise WorkspaceError(HTTPStatus.INTERNAL_SERVER_ERROR,
                             "the assistant's model cannot be read, so files cannot be sent") from None
    model = ask.get("model") if isinstance(ask, dict) else None
    return model.strip() if isinstance(model, str) and model.strip() else FALLBACK_MODEL


def check(server: Any, assistant: Any, body: dict[str, Any], text: str, atts: list[dict[str, Any]]) -> None:
    """Refuse a live turn whose files cannot reach the model; nothing for a turn without files.

    Raises ``WorkspaceError`` naming the file and the reason.
    Test: ``test_ask_attachments.PostTests``.
    """
    if not atts:
        return
    if server.assistants_dir is None:
        raise WorkspaceError(HTTPStatus.BAD_REQUEST, "this chat server is not set up to send files to the assistant")
    if "kind" in body or text.split(maxsplit=1)[0] in _CODE_COMMANDS:
        raise WorkspaceError(HTTPStatus.BAD_REQUEST, "files go with an ordinary message only")
    model: Optional[str] = None
    images = texts = 0
    for att in atts:
        name = att["name"]
        try:
            data = assistant.workspace.attachment_path(att["id"]).read_bytes()
        except OSError:
            raise _refuse(name, "the file is no longer on this server; attach it again") from None
        try:
            kind = classify(name, data)
        except ValueError as e:
            raise _refuse(name, str(e)) from None
        if kind == "text/plain":
            texts += len(data)
            if texts > MAX_TEXT_TOTAL_BYTES:
                raise _refuse(name, f"the text is too long for one message (limit {MAX_TEXT_TOTAL_BYTES // 1024} KB)")
            continue
        model = model or ask_model(Path(server.assistants_dir) / assistant.id)
        if not takes_images(model):
            raise _refuse(name, "the assistant's model does not read images")
        images += len(data)
        if len(data) > MAX_IMAGE_BYTES:
            raise _refuse(name, "the image is over the model's limit of 3.75 MB")
        if images > MAX_IMAGES_TOTAL_BYTES:
            raise _refuse(name, "the images are over 10 MB together")
        size = turn_files.image_size(data)
        if size is None or not all(size):
            raise _refuse(name, "the image is damaged")
        if max(size) > MAX_IMAGE_SIDE or size[0] * size[1] > MAX_IMAGE_PIXELS:
            raise _refuse(name, "the image is over the limit of 8,000 pixels a side or 24 megapixels")


def sweep(assistants_dir: Optional[Path]) -> None:
    """Remove the copies a stopped or crashed chat server left in any thread's uploads directory.

    Why: ``staged`` removes its copies when the ask ends; a server that dies in between cannot.
    What: a regular file with a name ``staged`` writes and no change for ``STALE_SECS``. A younger file can
    belong to a running ask, of this server or another one, and stays. No symlink is followed. The
    directory stays, since a turn may be about to write there. An error leaves the file for the next sweep.
    Test: ``test_ask_attachments.SweepTests``.
    """
    if assistants_dir is None:
        return
    cutoff = time.time() - STALE_SECS
    for uploads in Path(assistants_dir).glob(f"*/attachments/*/{UPLOADS_DIR}"):
        if any(p.is_symlink() for p in (uploads, *uploads.parents[:3])):
            continue
        with contextlib.suppress(OSError), os.scandir(uploads) as entries:
            for entry in entries:
                if _STAGED_NAME.fullmatch(entry.name) and entry.is_file(follow_symlinks=False) \
                        and entry.stat(follow_symlinks=False).st_mtime < cutoff:
                    os.unlink(entry.path)


@contextlib.contextmanager
def staged(server: Any, assistant: Any, tid: Optional[str], atts: list[dict[str, Any]]) -> Iterator[list[str]]:
    """The turn's files where the ask daemon reads them, for the length of the ask; their names.

    Why: the ask carries names only; the daemon reads the thread's own directory and nothing else.
    What: each file is written to a temporary name and renamed, mode 0600, and removed at the end,
    whatever the ask did; ``sweep`` first removes what an earlier server left. ``BackendError`` when a copy fails, so the turn fails and no ask runs.
    Test: ``test_ask_attachments.LiveTurnTests``.
    """
    if not atts:
        yield []
        return
    sweep(server.assistants_dir)
    made: list[Path] = []
    try:
        try:
            folder = None if tid is None else turn_files.ask_dir(server.assistants_dir, assistant, tid)
            if folder is None:
                raise BackendError("the attached files could not be handed to the assistant")
            uploads = folder / UPLOADS_DIR
            if folder.is_symlink() or uploads.is_symlink():  # the daemon refuses these too
                raise OSError("a symlink in place of the uploads directory")
            uploads.mkdir(mode=0o700, parents=True, exist_ok=True)
            for att in atts:
                source = assistant.workspace.attachment_path(att["id"])
                tmp = uploads / f".{secrets.token_hex(8)}.tmp"
                made.append(tmp)
                fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_EXCL | getattr(os, "O_NOFOLLOW", 0), 0o600)
                with os.fdopen(fd, "wb") as out:
                    out.write(source.read_bytes())
                made[-1] = uploads / source.name
                os.replace(tmp, made[-1])
        except (OSError, KeyError, ThreadError) as e:
            sys.stderr.write(f"ask_attachments: files of thread {tid} not staged: {type(e).__name__}: {e}\n")
            raise BackendError("the attached files could not be handed to the assistant") from None
        yield [p.name for p in made]
    finally:
        for path in made:
            with contextlib.suppress(OSError):
                path.unlink(missing_ok=True)
        if made:
            with contextlib.suppress(OSError):  # not empty: another turn's files
                made[0].parent.rmdir()
