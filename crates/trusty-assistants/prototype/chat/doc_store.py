"""Conditional block writes to Markdown files under ``--doc-root`` (#12602).

Why: the owner's ``.md`` file is the only copy of a document, and Obsidian
or another app may change it while TA has it open. A write must change one
block and nothing else, must not overwrite a change it never saw, and must
leave the file whole if the save fails.
What: ``DocStore`` opens every file through ``DocRoots.open_parent`` (the
#12595 guard and fd walk) and opens the leaf with ``O_NOFOLLOW``. A write
carries the file hash and the block hash it was based on; under one lock
the store re-reads the file:

- file unchanged: the block at ``index`` must carry that hash;
- file changed: the one block carrying that hash, wherever it moved;
- no such block (changed, gone, or two equal blocks): ``DocConflict``
  (409) with the file's current blocks, the disk block at ``index`` and
  the caller's text. Nothing is written.

``atomic_save`` writes a hidden temp file in the same folder through the
parent fd, fsyncs it, keeps the file mode, and renames it over the file
with ``os.replace(..., src_dir_fd=, dst_dir_fd=)``; on any failure it
removes the temp file and the original stays as it was. Each write pushes
``(hash before, text before, text after)`` on a per-document undo stack;
``undo`` puts the text before back only where the text after still is (else
409). The stacks and the recent list (root id and relative path only) live
in ``state_dir``, the assistant's app-support dir, never beside a document.
When that state cannot be saved, the error is logged and the write still
answers, with ``undo_unavailable`` and ``undo_reason``; a failed document
write pushes no undo entry. A failed create removes the file it made.
Only ``.md`` files are opened. Nothing here deletes, renames or moves.
Test: ``test_longform.StoreTests``.

All custom prototype code will be ported to Tauri and Rust.
"""

from __future__ import annotations

import hashlib
import json
import os
import secrets
import stat
import sys
import threading
from pathlib import Path
from typing import Any, Optional

import md_blocks
from doc_roots import DocRootError, DocRoots, _open_at, segments
from workspace import MAX_ATTACHMENT_BYTES

MAX_DOC_BYTES = MAX_ATTACHMENT_BYTES  # 5 MB, the read route's limit
MAX_UNDO = 50
MAX_RECENT = 20
STUB = "# {title}\n"
_LOCK = threading.RLock()  # one writer at a time in this server


class DocConflict(DocRootError):
    """A write based on text the file no longer holds; ``body`` is the 409 answer."""

    def __init__(self, message: str, body: dict[str, Any]) -> None:
        super().__init__(409, message)
        self.body = {"error": message, "conflict": True, **body}


def _norm(rel: str) -> str:
    return "/".join(segments(rel))


def _check_md(rel: str) -> str:
    norm = _norm(rel)
    if not norm.endswith(".md"):
        raise DocRootError(400, f"not a Markdown file: {norm}")
    return norm


def check_name(name: str) -> None:
    """A new file's name: one plain segment ending in ``.md`` (400), not hidden (403)."""
    if not isinstance(name, str) or any(c in name for c in "/\\\x00") or name in (".", ".."):
        raise DocRootError(400, "file name refused: one plain name, no folders")
    if not name.endswith(".md") or len(name) <= 3:
        raise DocRootError(400, f"file name refused: {name} does not end in .md")
    if name.startswith("."):
        raise DocRootError(403, f"file name refused: hidden name {name}")


def _read_at(parent: int, leaf: str, rel: str) -> tuple[bytes, int]:
    """``(bytes, mode)`` of one regular file of at most ``MAX_DOC_BYTES``."""
    fd = _open_at(parent, leaf, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, rel)
    with os.fdopen(fd, "rb") as fh:
        st = os.fstat(fh.fileno())
        if not stat.S_ISREG(st.st_mode):
            raise DocRootError(400, f"not a file: {rel}")
        if st.st_size > MAX_DOC_BYTES:
            raise DocRootError(413, f"{rel} is over {MAX_DOC_BYTES // (1024 * 1024)} MB")
        data = fh.read(MAX_DOC_BYTES + 1)
    if len(data) > MAX_DOC_BYTES:
        raise DocRootError(413, f"{rel} is over {MAX_DOC_BYTES // (1024 * 1024)} MB")
    return data, st.st_mode


def _split(data: bytes, rel: str) -> list[md_blocks.Block]:
    try:
        return md_blocks.split(data)
    except ValueError:
        raise DocRootError(415, f"{rel} is not UTF-8 text") from None


def atomic_save(parent: int, leaf: str, data: bytes, mode: int, rel: str) -> None:
    """Replace ``leaf`` in folder fd ``parent`` with ``data``, all or nothing.

    Why: a crash or a full disk mid-write must not leave half a document.
    What: temp file ``.<leaf>.ta-<hex>.tmp`` created with ``O_EXCL |
    O_NOFOLLOW`` beside ``leaf``, written, ``fchmod`` to ``mode``, fsynced,
    closed, then ``os.replace`` onto ``leaf`` by the same fd, then the folder
    fsynced. Any failure before the rename removes the temp file and raises
    ``DocRootError(500)``; the original is untouched.
    Test: ``test_longform.StoreTests.test_a_failure_before_replace_leaves_the_original_and_no_temp_file``.
    """
    tmp = f".{leaf}.ta-{secrets.token_hex(6)}.tmp"
    try:
        fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600, dir_fd=parent)
    except OSError:
        raise DocRootError(500, f"save failed: {rel}") from None
    try:
        try:
            view = memoryview(data)
            while view:
                view = view[os.write(fd, view):]
            os.fchmod(fd, stat.S_IMODE(mode))
            os.fsync(fd)
        finally:
            os.close(fd)
        os.replace(tmp, leaf, src_dir_fd=parent, dst_dir_fd=parent)
    except BaseException as e:
        try:
            os.unlink(tmp, dir_fd=parent)
        except OSError:
            pass
        if isinstance(e, OSError):
            raise DocRootError(500, f"save failed: {rel}") from None
        raise
    try:
        os.fsync(parent)
    except OSError:
        pass  # the rename is done; a folder fsync is best effort


def _find(blocks: list[md_blocks.Block], data: bytes, file_hash: str, block_hash: str,
          index: int) -> Optional[md_blocks.Block]:
    """The write's target block in the current file, or None (a conflict)."""
    if md_blocks.sha(data) == file_hash:
        ok = isinstance(index, int) and 0 <= index < len(blocks) and blocks[index].hash == block_hash
        return blocks[index] if ok else None
    found = [b for b in blocks if b.hash == block_hash]
    return found[0] if len(found) == 1 else None


class DocStore:
    """Block reads and conditional writes under ``roots``; undo and recent in ``state_dir``."""

    def __init__(self, roots: DocRoots, state_dir: Path) -> None:
        self.roots = roots
        self.state_dir = Path(state_dir)

    # -- reads ------------------------------------------------------------
    def _describe(self, root: str, rel: str, data: bytes) -> dict[str, Any]:
        blocks = _split(data, rel)
        return {"root": root, "path": rel, "name": rel.rsplit("/", 1)[-1], "file_hash": md_blocks.sha(data),
                "blocks": [b.as_dict() for b in blocks]}

    def _read(self, root: str, rel: str) -> bytes:
        with self.roots.open_parent(root, rel) as (parent, leaf):
            return _read_at(parent, leaf, rel)[0]

    def load(self, root: str, rel: str) -> dict[str, Any]:
        """The file's blocks and hash; the document goes to the top of the recent list."""
        norm = _check_md(rel)
        out = self._describe(root, norm, self._read(root, norm))
        self._touch(root, norm)
        return out

    def context(self, root: str, rel: str, *, file_hash: str, block_hash: str, index: int) -> dict[str, Any]:
        """The target block, the heading outline and the blocks either side, for a block prompt."""
        norm = _check_md(rel)
        data = self._read(root, norm)
        blocks = _split(data, norm)
        target = _find(blocks, data, file_hash, block_hash, index)
        if target is None:
            raise DocConflict("the block changed on disk", self._conflict(root, norm, data, blocks, index, ""))
        i = target.index
        return {"name": norm.rsplit("/", 1)[-1], "file_hash": md_blocks.sha(data), "block": target,
                "outline": md_blocks.outline(blocks), "prev": blocks[i - 1].text if i > 0 else None,
                "next": blocks[i + 1].text if i + 1 < len(blocks) else None}

    def doc_context(self, root: str, rel: str) -> dict[str, Any]:
        """The outline and the last block, for a whole-document prompt."""
        norm = _check_md(rel)
        data = self._read(root, norm)
        blocks = _split(data, norm)
        return {"name": norm.rsplit("/", 1)[-1], "file_hash": md_blocks.sha(data),
                "outline": md_blocks.outline(blocks), "last": blocks[-1].text if blocks else None}

    def _conflict(self, root: str, rel: str, data: bytes, blocks: list[md_blocks.Block], index: int,
                  mine: str) -> dict[str, Any]:
        at = min(index, len(blocks) - 1) if isinstance(index, int) and blocks else -1
        return {"doc": self._describe(root, rel, data), "disk_block": blocks[at].as_dict() if at >= 0 else None,
                "mine": mine}

    # -- writes -----------------------------------------------------------
    def write_block(self, root: str, rel: str, *, file_hash: str, block_hash: str, index: int,
                    text: str) -> dict[str, Any]:
        """Replace one block if it still holds the text the caller saw; the new blocks."""
        norm = _check_md(rel)
        with _LOCK, self.roots.open_parent(root, norm) as (parent, leaf):
            data, mode = _read_at(parent, leaf, norm)
            blocks = _split(data, norm)
            target = _find(blocks, data, file_hash, block_hash, index)
            if target is None:
                raise DocConflict("the block changed on disk since it was read",
                                  self._conflict(root, norm, data, blocks, index, text))
            try:
                new = md_blocks.splice(data, target, text)
            except ValueError as e:
                raise DocRootError(400, str(e)) from None
            atomic_save(parent, leaf, new, mode, norm)
            after = new[target.start:target.end + len(new) - len(data)].decode("utf-8")
            note = self._push(root, norm, {"kind": "block", "hash_before": target.hash, "before": target.text,
                                           "after": after})
        return {**self._describe(root, norm, new), **note}

    def append(self, root: str, rel: str, *, file_hash: str, text: str) -> dict[str, Any]:
        """New blocks after the last one. No block is targeted, so a changed file still takes them."""
        norm = _check_md(rel)
        del file_hash  # carried for the record; the end of the file has no block to conflict with
        with _LOCK, self.roots.open_parent(root, norm) as (parent, leaf):
            data, mode = _read_at(parent, leaf, norm)
            eol = md_blocks.line_ending(data)
            try:
                body = md_blocks.normalize(text, eol)
            except ValueError as e:
                raise DocRootError(400, str(e)) from None
            sep = b"" if not data else (b"" if data.endswith((b"\n", b"\r")) else eol) + eol
            added = sep + body + eol
            new = data + added
            atomic_save(parent, leaf, new, mode, norm)
            note = self._push(root, norm, {"kind": "append", "hash_before": md_blocks.sha(b""), "before": "",
                                           "after": added.decode("utf-8")})
        return {**self._describe(root, norm, new), **note}

    def undo(self, root: str, rel: str) -> dict[str, Any]:
        """Put back the text before the last write, where its text after still stands; else 409."""
        norm = _check_md(rel)
        with _LOCK:
            stack = self._stack(root, norm)
            if not stack:
                raise DocRootError(409, f"nothing to undo in {norm}")
            top = stack[-1]
            with self.roots.open_parent(root, norm) as (parent, leaf):
                data, mode = _read_at(parent, leaf, norm)
                new = _undone(data, top, norm)
                if new is None:
                    blocks = _split(data, norm)
                    raise DocConflict("the text to undo changed on disk",
                                      self._conflict(root, norm, data, blocks, len(blocks) - 1, top["before"]))
                atomic_save(parent, leaf, new, mode, norm)
            note = self._save_stack(root, norm, stack[:-1])
        return {**self._describe(root, norm, new), **note}

    def create(self, root: str, folder: str, name: str) -> dict[str, Any]:
        """A new ``name`` (``.md``) in ``folder`` holding a one-heading stub; 409 if it exists."""
        check_name(name)
        if not isinstance(folder, str):
            raise DocRootError(400, "folder must be a relative path")
        # #12602: check the folder on its own, so "" (a root's top level) is not joined into "/name"
        norm = "/".join([*segments(folder), name])
        with _LOCK, self.roots.open_parent(root, norm) as (parent, leaf):
            try:
                fd = os.open(leaf, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o644, dir_fd=parent)
            except FileExistsError:
                raise DocRootError(409, f"{norm} already exists") from None
            except OSError:
                raise DocRootError(403, f"cannot create {norm}") from None
            try:  # #12602: a failed write must not leave an empty or partial file
                try:
                    view = memoryview(STUB.format(title=name[:-3]).encode("utf-8"))
                    while view:
                        view = view[os.write(fd, view):]
                    os.fsync(fd)
                finally:
                    os.close(fd)
            except BaseException as e:
                try:
                    os.unlink(leaf, dir_fd=parent)
                except OSError:
                    pass
                if isinstance(e, OSError):
                    raise DocRootError(500, f"create failed: {norm}") from None
                raise
        self._touch(root, norm)
        return {"root": root, "path": norm}

    # -- app-support state --------------------------------------------------
    def _stack_path(self, root: str, rel: str) -> Path:
        key = hashlib.sha256(f"{root}\0{rel}".encode("utf-8")).hexdigest()[:32]
        return self.state_dir / "undo" / f"{key}.json"

    def _stack(self, root: str, rel: str) -> list[dict[str, Any]]:
        got = _read_json(self._stack_path(root, rel))
        entries = got.get("entries") if isinstance(got, dict) else None
        return entries if isinstance(entries, list) else []

    def _save_stack(self, root: str, rel: str, entries: list[dict[str, Any]]) -> dict[str, Any]:
        """Save the undo stack; ``{}``, or ``undo_unavailable`` and a reason when it cannot be saved.

        Why: the stack is saved after the document, so its failure must not fail or undo that write (#12602).
        Test: ``test_longform_failures.UndoStateTests``.
        """
        try:
            _write_json(self._stack_path(root, rel), {"root": root, "path": rel, "entries": entries[-MAX_UNDO:]})
        except OSError as e:
            sys.stderr.write(f"undo history not saved for {rel}: {e}\n")
            return {"undo_unavailable": True, "undo_reason": "the undo history could not be saved"}
        return {}

    def _push(self, root: str, rel: str, entry: dict[str, Any]) -> dict[str, Any]:
        return self._save_stack(root, rel, self._stack(root, rel) + [entry])

    def recent(self) -> list[dict[str, str]]:
        """Recently opened or created documents, newest first: ``{"root", "path"}`` only."""
        got = _read_json(self.state_dir / "recent.json")
        items = got.get("recent") if isinstance(got, dict) else None
        if not isinstance(items, list):
            return []
        return [{"root": i["root"], "path": i["path"]} for i in items
                if isinstance(i, dict) and isinstance(i.get("root"), str) and isinstance(i.get("path"), str)]

    def _touch(self, root: str, rel: str) -> None:
        """Move ``(root, rel)`` to the top of the recent list; a failed write is logged, not fatal."""
        with _LOCK:
            items = [i for i in self.recent() if i != {"root": root, "path": rel}]
            try:
                _write_json(self.state_dir / "recent.json", {"recent": [{"root": root, "path": rel}, *items][:MAX_RECENT]})
            except OSError as e:
                sys.stderr.write(f"recent documents list not saved: {e}\n")


def _undone(data: bytes, entry: dict[str, Any], rel: str) -> Optional[bytes]:
    """``data`` with ``entry`` reverted, or None when its text after is not there exactly once."""
    after = str(entry.get("after", "")).encode("utf-8")
    before = str(entry.get("before", "")).encode("utf-8")
    if entry.get("kind") == "append":
        return data[:-len(after)] if after and data.endswith(after) else None
    blocks = _split(data, rel)
    starts, ends = {b.start for b in blocks}, {b.end for b in blocks}
    hits, pos = [], data.find(after)
    while after and pos >= 0:
        if pos in starts and pos + len(after) in ends:
            hits.append(pos)
        pos = data.find(after, pos + 1)
    if len(hits) != 1:
        return None
    return data[:hits[0]] + before + data[hits[0] + len(after):]


def _read_json(path: Path) -> Any:
    try:
        return json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return None


def _write_json(path: Path, body: Any) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_name(f".{path.name}.{secrets.token_hex(4)}.tmp")
    try:
        tmp.write_text(json.dumps(body), encoding="utf-8")
        os.replace(tmp, path)
    except BaseException:
        tmp.unlink(missing_ok=True)
        raise
