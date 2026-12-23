"""Top-level Markdown blocks of a ``.md`` file, as byte ranges (#12602).

Why: long-form writing edits one block at a time and the file on disk is the
only source, so a block must be an exact byte range of that file: an edit
replaces those bytes and leaves every other byte, the line endings and the
final newline as they were.
What: ``split`` cuts the file into blocks separated by blank lines. Front
matter (``---`` on line 1 up to the next ``---`` or ``...``), a fenced code
block (to its closing fence, or the end of the file), and a list (items
separated by blank lines, and indented continuation lines) each stay whole,
blank lines included. A heading (``#`` to ``######``) is its own block, even
next to other text. Any other run of non-blank lines is one block: a
``table`` when its first line starts with ``|``, else a ``paragraph``. Blank
lines belong to no block. A block's range ends before its last line's line
ending; its hash is the sha256 of exactly those bytes. ``splice`` replaces
one block's bytes with new text written in the line ending that follows the
block (else the file's first, else ``\\n``).
Test: ``test_longform.BlockTests``.

All custom prototype code will be ported to Tauri and Rust.
"""

from __future__ import annotations

import hashlib
import re
from dataclasses import dataclass
from typing import Any

EOL_RE = re.compile(rb"\r\n|\n|\r")
FENCE_RE = re.compile(r"^ {0,3}(`{3,}|~{3,})")
HEADING_RE = re.compile(r"^ {0,3}#{1,6}(\s|$)")
LIST_RE = re.compile(r"^ {0,3}([-*+]|\d{1,9}[.)])(\s|$)")
TABLE_RE = re.compile(r"^ {0,3}\|")


@dataclass(frozen=True)
class Block:
    """One block: 1-based inclusive lines, byte range ``[start, end)``, hash and text."""

    index: int
    kind: str
    start_line: int
    end_line: int
    start: int
    end: int
    hash: str
    text: str

    def as_dict(self) -> dict[str, Any]:
        return {"index": self.index, "kind": self.kind, "start_line": self.start_line,
                "end_line": self.end_line, "hash": self.hash, "text": self.text}


@dataclass(frozen=True)
class _Line:
    start: int  # first byte
    stop: int  # byte after the content, before the line ending
    text: str


def sha(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def _lines(data: bytes) -> list[_Line]:
    out, pos = [], 0
    for m in EOL_RE.finditer(data):
        out.append(_Line(pos, m.start(), data[pos:m.start()].decode("utf-8")))
        pos = m.end()
    if pos < len(data):
        out.append(_Line(pos, len(data), data[pos:].decode("utf-8")))
    return out


def _blank(text: str) -> bool:
    return not text.strip()


def _breaks(text: str) -> bool:
    """A heading or a fence opens a new block even without a blank line before it."""
    return bool(HEADING_RE.match(text) or FENCE_RE.match(text))


def _front_matter_end(lines: list[_Line]) -> int:
    """Index of the closing line of front matter on line 1; -1 when there is none."""
    if not lines or lines[0].text.lstrip("﻿").rstrip() != "---":
        return -1
    for j in range(1, len(lines)):
        if lines[j].text.rstrip() in ("---", "..."):
            return j
    return -1


def _fence_end(lines: list[_Line], i: int, fence: str) -> int:
    close = re.compile(r"^ {0,3}" + re.escape(fence[0]) + "{%d,}\\s*$" % len(fence))
    for j in range(i + 1, len(lines)):
        if close.match(lines[j].text):
            return j
    return len(lines) - 1


def _list_end(lines: list[_Line], i: int) -> int:
    end, k, n = i, i + 1, len(lines)
    while k < n:
        text = lines[k].text
        if _blank(text):
            nxt = k
            while nxt < n and _blank(lines[nxt].text):
                nxt += 1
            if nxt < n and (LIST_RE.match(lines[nxt].text) or lines[nxt].text[:1] in (" ", "\t")):
                k = nxt
                continue
            break
        if text[:1] not in (" ", "\t") and _breaks(text):
            break
        end, k = k, k + 1
    return end


def _run_end(lines: list[_Line], i: int) -> int:
    end = i
    while end + 1 < len(lines) and not _blank(lines[end + 1].text) and not _breaks(lines[end + 1].text):
        end += 1
    return end


def split(data: bytes) -> list[Block]:
    """The file's blocks in order; ``ValueError`` when it is not UTF-8."""
    data.decode("utf-8")  # strict: a non-UTF-8 file is not edited
    lines = _lines(data)
    spans: list[tuple[str, int, int]] = []
    i = 0
    fm = _front_matter_end(lines)
    if fm > 0:
        spans.append(("front_matter", 0, fm))
        i = fm + 1
    while i < len(lines):
        text = lines[i].text
        if _blank(text):
            i += 1
            continue
        fence = FENCE_RE.match(text)
        if fence:
            kind, end = "code", _fence_end(lines, i, fence.group(1))
        elif HEADING_RE.match(text):
            kind, end = "heading", i
        elif LIST_RE.match(text):
            kind, end = "list", _list_end(lines, i)
        else:
            kind, end = ("table" if TABLE_RE.match(text) else "paragraph"), _run_end(lines, i)
        spans.append((kind, i, end))
        i = end + 1
    blocks = []
    for index, (kind, a, b) in enumerate(spans):
        start, stop = lines[a].start, lines[b].stop
        raw = data[start:stop]
        blocks.append(Block(index, kind, a + 1, b + 1, start, stop, sha(raw), raw.decode("utf-8")))
    return blocks


def line_ending(data: bytes, at: int = 0) -> bytes:
    """The line ending at or after byte ``at``; else the file's first; else ``\\n``."""
    m = EOL_RE.match(data, at) or EOL_RE.search(data)
    return m.group(0) if m else b"\n"


def normalize(text: str, eol: bytes) -> bytes:
    """Browser text as file bytes: outer blank lines dropped, newlines as ``eol``; empty is ``ValueError``."""
    if not isinstance(text, str):
        raise ValueError("block text must be a string")
    lines = text.replace("\r\n", "\n").replace("\r", "\n").split("\n")
    while lines and _blank(lines[0]):
        lines.pop(0)
    while lines and _blank(lines[-1]):
        lines.pop()
    if not lines:
        raise ValueError("a block cannot be empty")
    return eol.join(line.encode("utf-8") for line in lines)


def splice(data: bytes, block: Block, text: str) -> bytes:
    """``data`` with ``block``'s bytes replaced by ``text``; every other byte is kept."""
    return data[:block.start] + normalize(text, line_ending(data, block.end)) + data[block.end:]


def outline(blocks: list[Block]) -> list[str]:
    """The heading blocks' text, in order."""
    return [b.text for b in blocks if b.kind == "heading"]
