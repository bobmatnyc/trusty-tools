"""Root guard for configured document folders (#12595; #12602 reuses it).

Why: the chat page may browse and read files the owner keeps on disk, but
only under the folders named with ``--doc-root``. A path from the browser is
untrusted, so every lookup is resolved and checked here, in one place.
What: ``DocRoots`` holds the realpath of each configured root, addressed by
its index as a string id (``"0"``, ``"1"``); the browser never sends a root
path. ``resolve(root_id, rel_path)`` answers the realpath of a relative path
inside that root or raises ``DocRootError`` carrying an HTTP status:

- 400: an unconfigured root id, a NUL byte, an absolute path or a ``..``
  segment;
- 403: a hidden (dot) segment in the request or in its realpath (a visible
  link to a hidden name), or a path whose realpath, or the realpath of any
  parent directory on the way to it, leaves the root (symlink escape). A
  symlink into another configured root still leaves this one.

``listdir`` and ``read`` resolve first, then open by ``walk_dirs``: from an
fd on the root, one segment of the resolved path at a time with
``O_NOFOLLOW`` (``open_folder``, ``open_parent``), so a folder swapped for a
symlink after ``resolve`` is refused (#12595). They only list and read:
names, a dir flag and sizes, dotfiles and escaping or hidden-target entries
left out; ``read`` refuses non-files (400), missing files (404) and files
over the caller's limit (413). Error messages name the relative path only.
Nothing here writes, moves or deletes.
Test: ``test_doc_roots.GuardTests``, ``test_doc_roots.HiddenLinkTests``,
``test_doc_roots.WalkTests``.

All custom prototype code will be ported to Tauri and Rust.
"""

from __future__ import annotations

import os
import stat
from contextlib import contextmanager
from pathlib import Path
from typing import Any, Iterable, Iterator, Optional, Sequence, Union

MAX_ENTRIES = 2000  # one folder listing; the rest is cut off


class DocRootError(Exception):
    """A refused or failed lookup; ``status`` is the HTTP status to answer."""

    def __init__(self, status: int, message: str) -> None:
        super().__init__(message)
        self.status = status


def _inside(real: str, root: str) -> bool:
    return os.path.commonpath([real, root]) == root


def segments(rel_path: str) -> list[str]:
    """Split a browser-sent relative path; raise on NUL, absolute, ``..`` or hidden parts."""
    if not isinstance(rel_path, str) or "\x00" in rel_path:
        raise DocRootError(400, "path refused: not a plain relative path")
    if rel_path.startswith(("/", "\\")) or os.path.isabs(rel_path):
        raise DocRootError(400, "path refused: absolute paths are not accepted")
    parts = [p for p in rel_path.split("/") if p not in ("", ".")]
    if ".." in parts:
        raise DocRootError(400, f"path refused: '..' in {rel_path}")
    if any(p.startswith(".") for p in parts):
        raise DocRootError(403, f"path refused: hidden name in {rel_path}")
    return parts


class DocRoots:
    """The configured roots; an empty list serves nothing."""

    def __init__(self, paths: Iterable[Union[str, os.PathLike[str]]]) -> None:
        self._roots: list[str] = []
        for p in paths:
            real = os.path.realpath(os.path.expanduser(os.fspath(p)))
            if not os.path.isdir(real):
                raise ValueError(f"document root {os.fspath(p)!r} is not a folder")
            self._roots.append(real)

    def describe(self) -> list[dict[str, str]]:
        """``[{"id", "name"}]`` per root; the name is the folder's own name, never its path."""
        return [{"id": str(i), "name": os.path.basename(r) or r} for i, r in enumerate(self._roots)]

    def folders(self) -> list[tuple[str, str]]:
        """``(name, realpath)`` per root, for the server's own registry lookup; never sent as is (#12453)."""
        return [(os.path.basename(r) or r, r) for r in self._roots]

    def contains(self, path: Union[str, os.PathLike[str]]) -> bool:
        """True when ``path`` is a configured root or sits inside one (#12617: no state under a root)."""
        real = os.path.realpath(os.fspath(path))
        return any(_inside(real, r) or _inside(r, real) for r in self._roots)

    def _root(self, root_id: str) -> str:
        ids = [str(i) for i in range(len(self._roots))]
        if not isinstance(root_id, str) or root_id not in ids:
            raise DocRootError(400, "unknown document root")
        return self._roots[int(root_id)]

    def resolve(self, root_id: str, rel_path: str) -> Path:
        """The realpath of ``rel_path`` inside root ``root_id``; raises ``DocRootError``.

        Every prefix is resolved, so a symlinked parent that leaves the root is
        refused even when the final target would land back inside it. The
        realpath is also checked for hidden segments, so a visible link to a
        hidden folder or file is refused (#12595).
        """
        root = self._root(root_id)
        parts = segments(rel_path)
        real = root
        for i in range(1, len(parts) + 1):
            real = os.path.realpath(os.path.join(root, *parts[:i]))
            if not _inside(real, root):
                raise DocRootError(403, f"path refused: {'/'.join(parts)} leaves its document root")
        if _hidden(os.path.relpath(real, root)):
            raise DocRootError(403, f"path refused: {'/'.join(parts)} leads to a hidden name")
        return Path(real)

    def locate(self, file: str) -> tuple[str, str]:
        """The ``(root_id, rel_path)`` of the absolute path ``file``; raises ``DocRootError`` (#12832).

        An assistant's reply names a manuscript by its absolute path. The
        file's realpath must sit inside a root; its path relative to that root
        then passes ``resolve`` with every guard above. A non-absolute path is
        400; a path under no root, or no file there, is 404 naming no path.
        """
        if not isinstance(file, str) or "\x00" in file or not os.path.isabs(file):
            raise DocRootError(400, "file refused: not an absolute path")
        real = os.path.realpath(file)
        for i, root in enumerate(self._roots):
            if real != root and _inside(real, root):
                rel = os.path.relpath(real, root).replace(os.sep, "/")
                if not self.resolve(str(i), rel).is_file():
                    break
                return str(i), rel
        raise DocRootError(404, "no such file under a document folder")

    def _walk_parts(self, root_id: str, rel_path: str) -> tuple[str, list[str]]:
        """The root and the segments of ``resolve()``'s answer, relative to it, for the fd walk."""
        root = self._root(root_id)
        rel = os.path.relpath(self.resolve(root_id, rel_path), root)
        return root, [] if rel == "." else rel.split(os.sep)

    @contextmanager
    def open_folder(self, root_id: str, rel_path: str) -> Iterator[int]:
        """An fd on the resolved folder, opened by the fd walk; closed on exit."""
        root, parts = self._walk_parts(root_id, rel_path)
        fd = walk_dirs(root, parts, rel_path)
        try:
            yield fd
        finally:
            os.close(fd)

    @contextmanager
    def open_parent(self, root_id: str, rel_path: str) -> Iterator[tuple[int, str]]:
        """``(parent_fd, leaf)`` for the resolved path, the parent opened by the fd walk.

        The caller opens ``leaf`` with ``dir_fd=parent_fd`` and ``O_NOFOLLOW``.
        A write (#12602) creates its temp file the same way and renames it with
        ``os.replace(tmp, leaf, src_dir_fd=parent_fd, dst_dir_fd=parent_fd)``.
        """
        root, parts = self._walk_parts(root_id, rel_path)
        if not parts:
            raise DocRootError(400, f"not a file: {rel_path}")
        _plain_name(parts[-1], rel_path)
        fd = walk_dirs(root, parts[:-1], rel_path)
        try:
            yield fd, parts[-1]
        finally:
            os.close(fd)

    def listdir(self, root_id: str, rel_path: str = "", *, dates: bool = False) -> list[dict[str, Any]]:
        """Folders first, then files, by name: ``{"name", "dir", "size"}`` (size None for a folder)."""
        root = self._root(root_id)
        folder = self.resolve(root_id, rel_path)
        out: list[dict[str, Any]] = []
        with self.open_folder(root_id, rel_path) as fd:
            try:
                scan = list(os.scandir(fd))
            except OSError:
                raise DocRootError(403, f"unreadable: {rel_path}") from None
            for entry in scan:
                if entry.name.startswith("."):
                    continue
                try:
                    st = entry.stat(follow_symlinks=False)  # fstatat on the walked fd
                    if stat.S_ISLNK(st.st_mode):
                        st = _stat_link(root, os.path.join(folder, entry.name))
                except OSError:
                    continue  # a dangling link or a vanished entry
                if st is None:
                    continue  # a link out of the root or to a hidden name is not offered
                if stat.S_ISDIR(st.st_mode):
                    out.append({"name": entry.name, "dir": True, "size": None})
                elif stat.S_ISREG(st.st_mode):
                    row = {"name": entry.name, "dir": False, "size": st.st_size}
                    if dates:
                        row["modified"] = st.st_mtime
                        if hasattr(st, "st_birthtime"):
                            row["created"] = st.st_birthtime
                    out.append(row)
        out.sort(key=lambda e: (not e["dir"], e["name"].casefold(), e["name"]))
        return out[:MAX_ENTRIES]

    def read(self, root_id: str, rel_path: str, max_bytes: int) -> tuple[str, bytes]:
        """``(name, bytes)`` of one regular file of at most ``max_bytes``."""
        with self.open_parent(root_id, rel_path) as (parent, leaf):
            fd = _open_at(parent, leaf, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, rel_path)
        name = (segments(rel_path) or [""])[-1]  # the name the owner picked, not a link target's
        st = os.fstat(fd)
        if not stat.S_ISREG(st.st_mode):
            os.close(fd)
            raise DocRootError(400, f"not a file: {rel_path}")
        with os.fdopen(fd, "rb") as fh:
            data = b"" if st.st_size > max_bytes else fh.read(max_bytes + 1)
        if st.st_size > max_bytes or len(data) > max_bytes:
            raise DocRootError(413, f"{name} is over {max_bytes // (1024 * 1024)} MB")
        return name, data


def _hidden(rel: str) -> bool:
    return rel != "." and any(p.startswith(".") for p in rel.split(os.sep))


def _plain_name(seg: str, rel_path: str) -> None:
    """Refuse a walk segment that is not one plain, visible name."""
    if seg in ("", ".", "..") or "/" in seg or "\x00" in seg:
        raise DocRootError(400, f"path refused: {rel_path}")
    if seg.startswith("."):
        raise DocRootError(403, f"path refused: hidden name in {rel_path}")


def _open_at(parent: int, seg: str, flags: int, rel_path: str) -> int:
    """``os.open(seg, flags, dir_fd=parent)`` with the guard's statuses; a symlink is 403."""
    try:
        return os.open(seg, flags, dir_fd=parent)
    except FileNotFoundError:
        raise DocRootError(404, f"not found: {rel_path}") from None
    except OSError as e:
        try:
            is_link = stat.S_ISLNK(os.stat(seg, dir_fd=parent, follow_symlinks=False).st_mode)
        except OSError:
            is_link = False
        if is_link:
            raise DocRootError(403, f"path refused: {rel_path} leaves its document root") from None
        if isinstance(e, NotADirectoryError):
            raise DocRootError(400, f"not a folder: {rel_path}") from None
        raise DocRootError(403, f"unreadable: {rel_path}") from None


def walk_dirs(root_real: str, parts: Sequence[str], rel_path: str) -> int:
    """Open ``root_real`` then each of ``parts`` as a folder, one segment at a time.

    Why: a realpath check followed by an open by path can be raced: a parent
    folder swapped for a symlink between the two sends the open outside the
    root, and ``O_NOFOLLOW`` guards only the last component (#12595).
    What: opens the root with ``O_DIRECTORY``, then each segment relative to
    the previous fd with ``O_DIRECTORY | O_NOFOLLOW``, so no symlink is
    followed anywhere on the way. Each segment must be a plain, visible name.
    Returns the last folder's fd, which the caller closes; every other fd is
    closed here, also on a refusal (``DocRootError``: 403 symlink or hidden,
    404 missing, 400 not a folder). ``rel_path`` is only for messages.
    Test: ``test_doc_roots.WalkTests``.
    """
    try:
        fd = os.open(root_real, os.O_RDONLY | os.O_DIRECTORY)
    except OSError:
        raise DocRootError(403, "document root unreadable") from None
    try:
        for seg in parts:
            _plain_name(seg, rel_path)
            nxt = _open_at(fd, seg, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, rel_path)
            os.close(fd)
            fd = nxt
    except BaseException:
        os.close(fd)
        raise
    return fd


def _stat_link(root: str, path: str) -> Optional[os.stat_result]:
    """Stat a listed symlink's target by the fd walk; None when it leaves the root or is hidden."""
    real = os.path.realpath(path)
    if not _inside(real, root):
        return None
    rel = os.path.relpath(real, root)
    if rel == "." or _hidden(rel):
        return None
    parts = rel.split(os.sep)
    try:
        parent = walk_dirs(root, parts[:-1], rel)
    except DocRootError:
        return None
    try:
        return os.stat(parts[-1], dir_fd=parent, follow_symlinks=False)
    finally:
        os.close(parent)
